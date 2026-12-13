"""Stop hook shared by Codex CLI and Claude Code."""

import json
import os
from pathlib import Path
import subprocess
import sys


def check(event):
    if event.get("stop_hook_active"):
        return None

    proof, plan, store = (
        Path(os.environ[name]) for name in ("PROOF_BIN", "PROOF_PLAN", "PROOF_STORE")
    )
    if not all(path.is_absolute() for path in (proof, plan, store)):
        return "Proof hook needs absolute paths for PROOF_BIN, PROOF_PLAN and PROOF_STORE."

    event_directory = Path(event["cwd"]).resolve()
    # Scope a user-level hook to the operator's configured project.
    project = Path(os.environ["PROOF_PROJECT"])
    if not project.is_absolute():
        return "Proof hook needs an absolute PROOF_PROJECT path."
    if not event_directory.is_relative_to(project.resolve()):
        return None
    if Path(json.loads(plan.read_text())["repository"]).resolve() != project.resolve():
        return "Proof hook plan does not match PROOF_PROJECT."

    args = [str(proof), "--store", str(store), "run", "--approved-plan", str(plan), "--report"]
    if os.environ.get("PROOF_FETCH_DEPS") == "1":
        args.append("--fetch-deps")
    result = subprocess.run(args, cwd=plan.parent, stdin=subprocess.DEVNULL, capture_output=True)
    if not result.stdout:
        return "Proof could not start verification. Check the local plan and its approval."

    report = json.loads(result.stdout)
    if (result.returncode == 0 and report.get("schema_version") == 1
            and report.get("status") == "finished" and report.get("verdict") == "passed"
            and report.get("exit_code") == 0 and report.get("evidence_intact") is True):
        return None

    run_id = report.get("run_id")
    if type(run_id) is int and run_id > 0:
        return f"Proof run {run_id} did not verify the change. Inspect its report or run proof feedback {run_id} with the configured store."
    return "Proof did not produce a usable verification report."


try:
    reason = check(json.load(sys.stdin))
except (KeyError, ValueError, TypeError, OSError, AttributeError, RuntimeError):
    reason = "Proof hook could not read its configuration or verification report."

print(json.dumps({"decision": "block", "reason": reason} if reason else {}))
