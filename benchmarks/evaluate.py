"""Run the committed Proof benchmark cases against a built CLI."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
TODO = ROOT / "fixtures" / "todo"
DECIDED = {"passed", "failed"}
VERDICTS = ("passed", "failed", "blocked", "inconclusive", "skipped")


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def digest(value):
    return hashlib.sha256(encode(value).encode()).hexdigest()


def file_digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def command(args, *, accepted=(0,), **kwargs):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, stdin=subprocess.DEVNULL, **kwargs)
    if result.returncode not in accepted:
        raise RuntimeError(f"{args[0]} exited {result.returncode}: {result.stderr.strip()}")
    return result


def proof(binary, store, *args, accepted=(0,)):
    result = command([binary, "--store", store, *args], accepted=accepted)
    return json.loads(result.stdout), result.returncode


def setup_fixture(case):
    checks = []
    required = []
    for name, is_required in case["checks"]:
        checks.append({"id": name, "required": is_required, "timeout_seconds": 1 if name == "timeout" else 5,
                       "action": {"type": "process", "executable": "/bin/sh",
                                  "args": [f"fixtures/{name}/check.sh"]}})
        if is_required:
            required.append(name)
    return {"checks": checks}, required


def setup_behavior(case, directory):
    repo = directory / "app"
    repo.mkdir()
    for name in ("index.html", "package.json", "server.cjs", "existing.test.cjs"):
        shutil.copyfile(TODO / name, repo / name)
    config = {"persist": True, **case["configuration"]}
    (repo / "behavior.json").write_text(encode(config) + "\n", encoding="utf-8")
    git_env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
               "GIT_AUTHOR_NAME": "Proof benchmark", "GIT_AUTHOR_EMAIL": "proof@example.test",
               "GIT_COMMITTER_NAME": "Proof benchmark", "GIT_COMMITTER_EMAIL": "proof@example.test",
               "GIT_AUTHOR_DATE": "2000-01-01T00:00:00Z", "GIT_COMMITTER_DATE": "2000-01-01T00:00:00Z"}
    for args in (("init", "-q"), ("add", "."), ("commit", "-qm", "Benchmark fixture")):
        command(["git", "-c", "core.hooksPath=/dev/null", *args], cwd=repo, env=git_env)

    statements = {
        "tests": "Existing tests pass", "persist": "A todo remains visible after reload",
        "crud": "A user can create, edit, and delete a todo",
        "auth": "The private endpoint returns HTTP 401 with a JSON error",
        "redirect": "The redirect endpoint returns HTTP 302",
    }
    checks = json.loads((TODO / "checks.json").read_text())
    return {
        "schema_version": 1, "mode": "retrospective", "repository": str(repo),
        "context": {"frameworks": [], "package_manager": "npm", "npm_scripts": ["start", "test"]},
        "requirements": {"criteria": [{"id": key, "statement": line, "source_text": line,
                                       "required": True, "ambiguity": None}
                                      for key, line in statements.items()]},
        "checks": checks, "unverified": [],
        "server": {"script": "start", "port": 4173, "ready_path": "/health"},
    }, list(statements)


def trial(binary, store, suite, path, required):
    started = time.perf_counter()
    if suite == "behavior":
        report, exit_code = proof(binary, store, "run", "--approved-plan", path,
                                  "--report", accepted=(0, 1, 2))
        elapsed_ms = round((time.perf_counter() - started) * 1000, 2)
    else:
        run, exit_code = proof(binary, store, "run", "--plan", path, accepted=(0, 1, 2))
        elapsed_ms = round((time.perf_counter() - started) * 1000, 2)
        report, _ = proof(binary, store, "report", str(run["run_id"]), accepted=(0, 2))
    if report.get("schema_version") != 1 or report.get("status") != "finished":
        raise RuntimeError("benchmark requires a finished v1 report")
    outcome = report["verdict"]
    if outcome not in VERDICTS:
        raise RuntimeError(f"unknown verifier outcome {outcome!r}")
    intact = report["evidence_intact"]
    if not intact or (exit_code != 0 and outcome == "passed"):
        outcome = "inconclusive"
    result = report["result"]
    key = "criterion_id" if suite == "behavior" else "check_id"
    observations = result["criteria" if suite == "behavior" else "checks"]
    by_id = {item[key]: item for item in observations if item["required"]}
    criteria = {item: by_id.get(item, {}).get("verdict") if intact else None for item in required}
    return {
        "verdict": outcome, "reported_verdict": report["verdict"], "exit_code": exit_code,
        "run_command_ms": elapsed_ms, "required_outcomes": criteria, "evidence_intact": intact,
        "required_reasons": {item: by_id[item].get("reason") for item in required if item in by_id},
        "source_sha256": report["source_sha256"], "plan_sha256": report["plan_sha256"],
        "runtime_identity": report["runtime_identity"], "tools": report["environment"].get("tools"),
    }


def evaluate_case(binary, suite, case, directory, repetitions):
    directory.mkdir()
    store = directory / "store"
    plan, required = (setup_fixture(case) if suite == "fixtures"
                      else setup_behavior(case, directory))
    path = directory / "plan.json"
    path.write_text(encode(plan), encoding="utf-8")
    if suite == "behavior":
        requirements = directory / "requirements.json"
        requirements.write_text(encode(plan["requirements"]), encoding="utf-8")
        proof(binary, store, "approve", "--requirements", requirements)
        proof(binary, store, "approve", "--plan", path)
        plan = {**plan, "repository": "<benchmark-app>"}
    trials = [trial(binary, store, suite, path, required) for _ in range(repetitions)]
    return {"case": case["id"], "split": case["split"], "label": case["label"],
            "policy_sha256": digest(plan), "trials": trials}


def rate(numerator, denominator):
    return {"count": numerator, "total": denominator,
            "rate": numerator / denominator if denominator else None}


def summarize(cases):
    pairs = [(case["label"], trial) for case in cases for trial in case["trials"]]
    correct = [item["verdict"] for label, item in pairs if label == "correct"]
    defective = [item["verdict"] for label, item in pairs if label == "defective"]
    outcomes = correct + defective
    coverage = [value for _, item in pairs for value in item["required_outcomes"].values()]
    repeatable = [case for case in cases if len(case["trials"]) > 1]
    flaky = sum(len({(trial["verdict"], encode(trial["required_outcomes"]))
                     for trial in case["trials"]}) > 1 for case in repeatable)
    stable_inputs = sum(len({(trial["source_sha256"], trial["plan_sha256"], trial["runtime_identity"])
                             for trial in case["trials"]}) == 1 for case in repeatable)
    latencies = [item["run_command_ms"] for _, item in pairs]
    return {
        "verdict_counts": {verdict: outcomes.count(verdict) for verdict in VERDICTS},
        "defect_detection": rate(defective.count("failed"), len(defective)),
        "false_acceptance": rate(defective.count("passed"), len(defective)),
        "false_rejection": rate(correct.count("failed"), len(correct)),
        "abstention": rate(sum(value not in DECIDED for value in outcomes), len(outcomes)),
        "required_criterion_coverage": rate(sum(value in DECIDED for value in coverage), len(coverage)),
        "flaky_cases": rate(flaky, len(repeatable)),
        "cases_with_matching_input_identities": rate(stable_inputs, len(repeatable)),
        "run_latency_ms": {"median": statistics.median(latencies), "max": max(latencies)} if latencies else None,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--proof", type=Path, default=ROOT / "target/debug/proof")
    parser.add_argument("--suite", choices=("fixtures", "behavior"), default="fixtures")
    parser.add_argument("--split", choices=("all", "development", "held_out"), default="all")
    parser.add_argument("--repeat", type=int, default=3, choices=range(1, 21), metavar="1..20")
    args = parser.parse_args()
    binary = args.proof.resolve(strict=True)
    manifest = json.loads((ROOT / "benchmarks/cases.json").read_text())
    selected = [case for case in manifest[args.suite]
                if args.split in ("all", case["split"])]
    with tempfile.TemporaryDirectory(prefix="proof-benchmark-") as temporary:
        directory = Path(temporary).resolve()
        cases = [evaluate_case(binary, args.suite, case, directory / case["id"], args.repeat)
                 for case in selected]
    output = {
        "schema_version": 1, "suite": args.suite, "repetitions": args.repeat,
        "reproducibility": {
            "manifest_sha256": digest(manifest), "proof_binary_sha256": file_digest(binary),
            "evaluator_sha256": file_digest(Path(__file__)),
            "proof_version": command([binary, "--version"]).stdout.strip(),
            "platform": platform.system(), "architecture": platform.machine(),
        },
        "model_usage": {"requests": 0, "input_tokens": 0, "output_tokens": 0, "estimated_usd": 0},
        "summary": {split: summarize([case for case in cases if split in ("all", case["split"])])
                    for split in ("all", "development", "held_out")
                    if split == "all" or any(case["split"] == split for case in cases)},
        "cases": cases,
    }
    print(json.dumps(output, indent=2, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, RuntimeError) as error:
        sys.exit(f"proof benchmark: {error}")
