# Proof evaluation

The benchmark uses the public CLI and stored reports. It compares outcomes
against [labels defined before execution](cases.json). The fixture suite
exercises the built-in pass, failure, optional failure, mixed checks, and
timeout cases. The behavior suite applies the same reviewed plan to a working
todo app and committed variants that drop reload persistence, return the wrong
HTTP status, change a redirect, or fail readiness. One correct variant and one
defective variant also emit a plausible success claim in their application logs.

The development and held-out cases are summarized separately. Use development
cases for tuning and run held-out cases for evaluation. The held-out fixtures
are public and come from the same small codebase. They measure performance on
reserved variations and cannot establish accuracy on other projects.

## Reproduce

Use Python 3, Git, and the repository's Rust toolchain. The fixture suite runs
offline. The behavior suite needs a local Docker socket, the pinned Node image,
and the local Playwright sidecar.

```sh
cargo build --locked -p proof-cli
python3 benchmarks/evaluate.py --suite fixtures --repeat 3 > /tmp/proof-fixtures.json

docker pull "$(./target/debug/proof sandbox image)"
docker build -t proof-playwright:1.66.0 docker/playwright
python3 benchmarks/evaluate.py --suite behavior --repeat 3 > /tmp/proof-behavior.json
```

Use `--split development` or `--split held_out` to run one partition.
A manually dispatched Rust CI workflow prepares the Docker images, runs both
suites, and uploads the JSON reports. Each local benchmark uses a private
temporary store and deletes it on completion. Use the run summaries for
comparison. To inspect full evidence, run an individual case against a store
you retain.

The JSON records the evaluator, manifest, and binary hashes, runtime and
source identities, approval policy hash, observed verdicts, and tool versions.
The behavior policy hash normalizes the temporary checkout path. The stored
plan digest includes that path, so compare the normalized policy hash when
running in different directories. Repetitions within one invocation use the
same workspace and store. Timings are wall-clock times for the run command,
including its startup and persistence, and do not include fixture setup,
approval, or image setup. The behavior command also exports and verifies its
stored report in that interval.

## Metrics

| Metric | Calculation |
| --- | --- |
| Defect detection | Failed attempts divided by all defective attempts |
| False acceptance | Passed attempts divided by all defective attempts |
| False rejection | Failed attempts divided by all correct attempts |
| Abstention | Blocked, inconclusive, or skipped attempts divided by all attempts |
| Required-criterion coverage | Required criteria with a decisive outcome and intact evidence divided by required criteria across all attempts |
| Flakiness | Repeated cases whose verdict or required outcomes vary divided by repeated cases |

Each report includes counts and denominators. Unavailable verdicts contribute
to abstention, and a damaged report cannot count as a verified pass.
The fixture suite uses required check IDs in place of criterion IDs.

## Local baseline

Measured on macOS arm64 with Proof 0.1.0 and three repetitions per case.

| Result | Built-in fixtures | Todo behavior |
| --- | ---: | ---: |
| Passed | 6 | 0 |
| Failed | 6 | 0 |
| Blocked | 0 | 18 |
| Inconclusive | 3 | 0 |
| Defect detection | 6/9 | 0/12 |
| False acceptance | 0/9 | 0/12 |
| False rejection | 0/6 | 0/6 |
| Required-criterion coverage | 15/18 | 0/90 |
| Flaky repeated cases | 0/5 | 0/6 |
| Median run command | 55 ms | 78 ms |

All three fixture abstentions were the designed timeout. The three held-out
fixture cases produced three passes, three failures, and three inconclusive
attempts. All 18 behavior attempts were blocked by the missing local Docker
socket. Those behavior figures measure verifier availability on the host
before Docker was installed. Repeated runs matched their input identities
in both suites. The baseline uses serial execution. Scheduling performance
remains unmeasured.

### Docker Desktop follow-up

Docker Desktop 4.102.0 (Engine 29.10.1 on Linux arm64) completed one trial
per behavior case. Both correct cases passed. The reload-loss, authorization
status, and redirect mutations failed their corresponding independent checks.
The readiness mutation was inconclusive after its probes timed out. All six
reports had intact evidence.

| Metric | Result |
| --- | ---: |
| Defect detection | 3/4 |
| False acceptance | 0/4 |
| False rejection | 0/2 |
| Abstention | 1/6 |
| Required-criterion coverage | 26/30 |
| Median run command | 6.12 s |

This run had one trial per case. Measuring flakiness requires repetitions.

## Planner usage

Both benchmark suites use manually reviewed plans and made zero model
requests. To measure an authorized planning request, add `--usage` after
reviewing its sharing preview and passing its digest to `--send`.

```sh
proof plan --requirements requirements.json --send "$PLAN_PREVIEW_SHA" --usage \
  > plan.json 2> plan-usage.json
```

The requirements extraction command supports the same flag. A successful
request writes the model, request digest, elapsed provider time, and the
provider's reported input, cached input, and output counts to stderr.
Calculate estimated model cost using the rates in effect for the selected
model and service tier when the request ran. Multiply uncached input, cached
input, and output token counts by their respective per-token rates. A null
count means the provider omitted it or reported an invalid value. Errors and
refusals can still incur charges, so reconcile with provider billing if you
need a total across all requests. [Responses API usage fields](https://developers.openai.com/api/reference/resources/responses/methods/create)
