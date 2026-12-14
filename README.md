# Proof

Proof is a local verification runtime for AI coding agents. The workspace contains
shared verification types (`proof-core`), the runtime crate (`proof-engine`), and
the `proof` command (`proof-cli`).

## How to use Proof

Start with the built-in demo to see a report. For a Git project, use the
desktop workflow or run an approved plan from the terminal.

### 1. Build the CLI and run the demo

Install [Rust](https://rustup.rs/) and Git, then run these commands from a
terminal. If you already have the repository, start at the `cd` command.

```sh
git clone https://github.com/Hrithik0112/proof-ai-verification.git
cd proof-ai-verification
cargo build --locked -p proof-cli
proof="$PWD/target/debug/proof"
"$proof" --help
"$proof" run --plan proof.toml
```

The demo runs without Docker or an API key. It prints one passing check and
one deliberately failing check, so exit code `1` is expected. Use the
`run_id` in the output to inspect the stored report.

### 2. Use the macOS desktop app

From the repository root, with Node.js 22 and the Xcode Command Line Tools
installed, build and open the development app.

```sh
npm ci --prefix desktop
npm --prefix desktop run tauri -- build --bundles app -- --locked
open desktop/src-tauri/target/release/bundle/macos/Proof.app
```

1. Select **Run demo** to explore the evidence view, or choose a Git repository
   from the top bar to verify your own code.
2. For a Git project, start Docker Desktop with Buildx available. Open
   **Settings** and select **Prepare images**. Save an OpenAI API key there
   if you want AI extraction or planning.
3. In **Requirements**, enter one observable behavior per line, or select
   **Use example** to load the sample specification. Select **Use checklist**
   or review and approve an OpenAI extraction request. Check the required
   criteria before selecting **Approve criteria**.
4. In **Plan review**, select **Create draft** to edit a plan locally or
   **Draft with OpenAI** to get proposed checks. Map each required criterion to
   a check or mark it unverified. Select **Approve plan**, then **Run verification**.
5. In **Run & evidence**, select a check to see its logs, observations, or
   artifacts. Export the report as JSON or use **Run history** to reopen it.

### 3. Run an approved Docker plan without an API key

This example provisions the pinned Node image, creates a temporary Git repo from
the todo fixture, and verifies its existing tests and health endpoint. Run it
from the Proof checkout with Docker running and `jq` installed. Keep the
`proof` variable from step 1 in the same shell.

```sh
docker pull "$("$proof" sandbox image)"

work="$(mktemp -d "${TMPDIR:-/tmp}/proof-todo.XXXXXX")"
mkdir "$work/todo"
repo="$(cd "$work/todo" && pwd -P)"
cp fixtures/todo/package.json fixtures/todo/index.html fixtures/todo/server.cjs \
  fixtures/todo/behavior.json fixtures/todo/existing.test.cjs "$repo/"
git -C "$repo" init -q
git -C "$repo" add .
git -C "$repo" -c user.name=Proof -c user.email=proof@example.test \
  -c commit.gpgsign=false commit -qm "Add todo verification fixture"

jq -n '{
  criteria: [
    {id:"R1", statement:"Existing tests pass", source_text:"Existing tests pass", required:true, ambiguity:null},
    {id:"R2", statement:"The health endpoint reports healthy", source_text:"The health endpoint reports healthy", required:true, ambiguity:null}
  ]
}' > "$work/requirements.json"

jq -n --arg repo "$repo" --slurpfile requirements "$work/requirements.json" '{
  schema_version:1, mode:"retrospective", repository:$repo,
  context:{frameworks:[], package_manager:"npm", npm_scripts:["start","test"]},
  requirements:$requirements[0], unverified:[],
  server:{script:"start", port:4173, ready_path:"/health"},
  checks:[
    {id:"tests", criterion_ids:["R1"], timeout_seconds:30,
     action:{type:"npm_script", script:"test"}},
    {id:"health", criterion_ids:["R2"], timeout_seconds:30,
     action:{type:"http", port:4173, path:"/health", method:"get", expected_status:200,
             json_assertions:[{pointer:"/healthy", equals:true}]}}
  ]
}' > "$work/plan.json"

"$proof" approve --requirements "$work/requirements.json"
"$proof" approve --plan "$work/plan.json"
"$proof" run --approved-plan "$work/plan.json" --report > "$work/report.json"
jq '{run_id, verdict, exit_code, evidence_intact}' "$work/report.json"
```

Expect `passed` and exit code `0`. An approved plan checks committed code, so
commit changes before verifying an updated project. If your project needs
locked public npm packages, add `--fetch-deps` to both plan approval and
execution. See [browser verification](#verify-http-and-browser-behavior) to
add Playwright checks and [AI planning](#plan-checks-from-a-specification) to
draft checks from a specification.

### 4. Read, export, and rerun a report

Use the original store for these commands. This example takes its run ID from
the Docker report above. For any other run, copy its ID from `history`.

```sh
"$proof" history --limit 10
run_id="$(jq -er '.run_id' "$work/report.json")"
"$proof" report "$run_id" > "$work/verified-report.json"
"$proof" feedback "$run_id" > "$work/feedback.json"
"$proof" rerun "$run_id"
```

`rerun` uses the archived source and original verification runtime.
Run the approved plan again to check a newer commit. For automation examples
and CLI exit codes, see [CI and agent integrations](#ci-and-agent-integrations).

## Architecture

The CLI and macOS app share the Rust engine, approval rules, and local evidence
store. Docker runs project code in a disposable workspace. Proof records the
verdict and evidence outside that workspace.

```mermaid
flowchart TB
    subgraph INTERFACES["User and automation interfaces"]
        direction LR
        DESKTOP["React desktop<br/>Restricted Tauri commands"]
        CLI["proof-cli<br/>Terminal commands and MCP over stdio"]
        AUTO["Actions, agent hooks,<br/>benchmark harness, and MCP clients"] --> CLI
    end

    ENGINE["Shared Rust verification<br/>proof-core · plan, verdict, and evidence types<br/>proof-engine · planning, snapshots, execution, and replay"]
    DESKTOP --> ENGINE
    CLI --> ENGINE

    GIT["Local Git repository"] -->|Committed source| ENGINE
    PROVIDER["OpenAI Responses API"] <-->|Consented planning requests| ENGINE
    KEYCHAIN["macOS Keychain"] -->|Provider key| ENGINE

    subgraph DOCKER["Docker · disposable verification"]
        direction TB
        FETCH["Optional npm dependency fetch"]
        TARGET["Offline project container"]
        PROBES["Separate readiness, HTTP, and Playwright sidecars"]
        FETCH -->|Locked dependencies| TARGET
        PROBES -->|Loopback requests| TARGET
    end

    STORE["Local Proof store<br/>SQLite · approvals, histories, and verdicts<br/>Hashed files · snapshots, logs, screenshots, and traces"]
    FIXTURES["Built-in demo fixtures"]
    ENGINE <-->|Approved checks and observations| DOCKER
    ENGINE <-->|Verified reports and archived replay| STORE
    ENGINE -->|Fixture demo| FIXTURES
```

The built-in demo uses bundled fixtures and needs neither Docker nor a provider
credential. Project verification uses committed source, and an exact rerun
restores the original snapshot and requires the recorded Playwright image
when browser checks are involved. CLI, desktop, and MCP reports read the same
stored run and verify its evidence hashes.

## Development

Install Rust via [rustup](https://rustup.rs/). The repository selects the stable
toolchain with `rustfmt` and `clippy`.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p proof-cli -- --help
```

## Run a fixture plan

```sh
cargo build --locked -p proof-cli
./target/debug/proof run --plan proof.toml
```

The example runs a passing fixture followed by a failing one. It prints a JSON
report to stdout and exits `1`. Plans can use TOML or JSON, with a `checks` array
as shown in [the example plan](proof.toml). Each check needs a unique ID and a
timeout from 1 to 300 seconds. A plan must include at least one required check.

The only approved executable is `/bin/sh` with exactly one fixture identifier in
`args`. The identifiers are `fixtures/passing/check.sh`, `fixtures/failing/check.sh`,
and `fixtures/timeout/check.sh`. Proof runs the bundled fixture contents with a
cleared environment and a fixed working directory. Each output stream retains
its first 64 KiB of bytes before UTF-8 decoding, with truncation recorded in the
report. Use the timeout fixture with `timeout_seconds = 1` to exercise cleanup, or
give it a longer timeout and press Ctrl-C to cancel.

| Exit | Result |
| --- | --- |
| `0` | All required checks passed |
| `1` | At least one required check returned a nonzero exit code |
| `2` | Invalid plan, or required checks remain unverified due to timeout or execution error |
| `130` | Cancelled by Ctrl-C or SIGTERM |

## Inspect a Git repository

```sh
./target/debug/proof inspect --repo /path/to/project
./target/debug/proof inspect --repo /path/to/project \
  --command 'build=["pnpm","run","build:ci"]'
```

The JSON report includes the Git root, HEAD, changed paths with Git porcelain status
codes, framework, package manager, lockfiles, and available scripts. Detection looks
for a Vite or Next.js project at the Git root. An explicit `packageManager` value takes
precedence over lockfiles. If neither is present, Proof uses npm. A project with
ambiguous or unsupported configuration includes an explanation in `project.issues`.
Each `--command` is an explicit argument vector for the report. Inspection executes
Git metadata commands and reads project files. Package scripts and command overrides
are recorded for review.

## Create a source snapshot

```sh
./target/debug/proof snapshot --repo /path/to/project \
  --output /tmp/proof-source-snapshot --include src/App.tsx --include src/new-file.ts
```

Use a new output directory outside the repository with an existing parent. Proof
copies regular files from HEAD into `source/`. Each `--include` overlays a single
repository-relative worktree file or applies the deletion of a tracked file. The
snapshot's `manifest.json` records the base commit, selected paths, file sizes,
executable bits, per-file SHA-256 hashes, and a digest of the ordered file manifest.
The same files and modes produce the same source digest.

Snapshots exclude symlinks, submodule contents, dependency directories, and common
credential paths such as `.env*`, `.npmrc`, and private-key extensions. Explicitly
selected untracked files must also pass Git's ignore rules. For secrets stored in
arbitrary tracked files, review the source paths before sharing a snapshot.

## Run a snapshot in Docker

Start a local Docker Engine or Docker Desktop and load the pinned Node 22 image.
Proof checks for a Linux daemon with CPU, memory, swap and PID limits and seccomp.

```sh
docker pull "$(./target/debug/proof sandbox image)"
./target/debug/proof sandbox run --repo /path/to/project --fetch-deps -- npm run build
./target/debug/proof sandbox serve --repo /path/to/project \
  --fetch-deps --port 4173 --ready-path /health -- npm run start
```

Both commands take a P2 source snapshot, with an optional `--include` for each
selected worktree path. Proof copies the staged source from a read-only mount into
an ephemeral workspace. Each container runs as UID 1000 with a read-only root,
dropped capabilities, one CPU, 1 GiB of memory, 128 process slots, and a 512 MiB
workspace. The runner stages at most 128 MiB of source. The Docker socket, host
credential directories, and host environment variables stay outside the
container. Use `--socket` to point Proof at a local Unix socket in a different
location.

The target runs with loopback-only networking. `--fetch-deps` explicitly starts
a separate, networked container with only `package.json` and `package-lock.json`.
It installs locked public npm dependencies with lifecycle scripts disabled and
exports a dependency archive into the offline run. Fetch accepts npm lockfile
versions 2 and 3 with registry dependencies and integrity hashes. Workspaces,
overrides, and private registries are outside this fetch mode's scope.

`sandbox serve` checks for a 2xx response on the specified loopback port and path
from a separate container that shares the target's network namespace. It then
removes both containers. Ctrl-C and the configurable `--timeout-seconds` also
trigger cleanup. The JSON report includes the snapshot digest, verdict, bounded
logs, and cleanup errors. An unavailable Docker daemon or missing pinned image
produces a blocked report and exit code `2`.

Run the Docker-backed integration test after pulling the image.

```sh
cargo test --locked -p proof-cli --test sandbox -- --include-ignored
```

## Run history and evidence

Fixture and sandbox runs record a local run ID and write to SQLite. On macOS
the default store is `~/Library/Application Support/Proof`. On Linux it is
`$XDG_DATA_HOME/proof` or `~/.local/share/proof`. Use `--store` or `PROOF_STORE` to
select another private directory.

```sh
./target/debug/proof history --limit 10
./target/debug/proof report 1 --format json
./target/debug/proof rerun 1
```

History and JSON reports verify evidence before showing a passing verdict.
A run interrupted before finalization stays inconclusive. The JSON export
checks each artifact against its SHA-256 hash and
includes check results, plan and source identities, command arguments, environment
metadata, and run events. Evidence paths are relative to the store. A report with
damaged or missing evidence exits `2`. If required evidence is affected, the report
downgrades affected passes to inconclusive and preserves their recorded verdicts.

Reruns use the stored plan and the same built-in fixture bytes or archived source
snapshot. A sandbox rerun verifies every archived file before execution and uses the
original image and dependency-fetch settings. Each rerun creates a new record that
links back to the original run. Browser runs record the Playwright image ID.
Exact reruns require that image to still be available locally. Start a new
verification for browser runs recorded before Proof captured the exact image ID.

Proof redacts known credential environment values from saved logs and metadata.
Use `--redact-env NAME` for additional variables. A plan or snapshot containing a
known sensitive value is unavailable for exact replay, and a run that cannot retain
its plan or source cannot produce a stored passing verdict.

## Plan checks from a specification

Proof uses the OpenAI Responses API with structured outputs. On macOS, use
the hidden prompt to save your key in Keychain. Replace the example project
path with the Git repository you want to verify.

```sh
"$proof" provider set-key
spec="$PWD/fixtures/planner/todo.md"
repo="/absolute/path/to/project"
"$proof" requirements --spec "$spec" > requirements-preview.json
jq '.request' requirements-preview.json
```

After reviewing the request, use its digest to authorize extraction. Review
and edit the resulting criteria before approving them. Then preview a planning
request for the selected repository.

```sh
requirements_sha="$(jq -er '.sha256' requirements-preview.json)"
"$proof" requirements --spec "$spec" --send "$requirements_sha" > requirements.json
# Review and edit requirements.json before approving it.
"$proof" approve --requirements requirements.json
"$proof" plan --requirements requirements.json --repo "$repo" --mode retrospective > plan-preview.json
jq '.request' plan-preview.json
```

Review the planning request before sending it. Check the resulting plan,
including its checks and any unverified criteria, before approving it.

```sh
plan_sha="$(jq -er '.sha256' plan-preview.json)"
"$proof" plan --requirements requirements.json --repo "$repo" \
  --mode retrospective --send "$plan_sha" > plan.json
# Review and edit plan.json before approving it.
"$proof" approve --plan plan.json
"$proof" run --approved-plan plan.json --report > report.json
```

Preview commands work offline and print the exact request for review. Use the
preview's `sha256` in the matching send command. Changes
to the specification, criteria, planning mode, or shared metadata require a new
preview digest. Edit the requirements and plan as JSON before approving each one.
Editing an approved document requires approving its new digest.

Pre-implementation planning can run with only requirements. Use `--repo PATH
--mode retrospective` to review checks for an existing project. Repository
context includes framework and package manager names and eligible npm script
names. Repo paths, file contents, and script bodies stay local.

Approved npm checks run against committed source in the sandbox. To enable the
separate public npm dependency fetch step, pass `--fetch-deps` to both plan approval
and execution. Ambiguous or unsupported criteria carry an explicit reason.
Approved runs are available through `history`, `report`, and `rerun`.

## Verify HTTP and browser behavior

Add a `server` to the plan before approval, with a detected npm `script`, its
`port`, and a loopback `ready_path`. Proof runs the script with `PORT` set to
the approved port. The script must listen on `127.0.0.1`. Each behavior check
starts a fresh server and waits for readiness. Plans without server settings
keep their HTTP and browser checks unverified.

```json
{
  "server": { "script": "start", "port": 4173, "ready_path": "/health" },
  "action": {
    "type": "http",
    "port": 4173,
    "path": "/api/private",
    "method": "get",
    "expected_status": 401,
    "json_assertions": [{ "pointer": "/error", "equals": "unauthorized" }]
  }
}
```

HTTP checks support GET and HEAD on the approved loopback port. GET can compare
JSON values by pointer. The checker records the original response status and
does not follow redirects.

For browser checks, prepare the pinned Playwright sidecar once.

```sh
docker build -t proof-playwright:1.66.0 docker/playwright
cargo test --locked -p proof-cli --test behavior -- --include-ignored
```

Browser checks can navigate, fill inputs, click, reload, take screenshots, and
assert visible or absent text. The verifier shares the app's loopback network
but has its own filesystem and process namespace. Chromium uses that container
as its isolation boundary. Reports include expected and actual observations and
references to bounded PNG screenshots and Playwright trace ZIPs in the local store.
Trace and screenshot files may contain captured app content.

The [todo fixture checks](fixtures/todo/checks.json) exercise CRUD, reload
persistence, an unauthenticated API request, and a redirect. The integration
test runs the same approved plan against a working fixture and a variant whose
existing test suite passes while the independent reload check fails.

## CI and agent integrations

Use a reviewed plan and the same store that holds its approval. This command
runs without prompts or provider credentials and emits the versioned stored
report. An optional public npm dependency fetch requires `--fetch-deps` on
both plan approval and execution.

```sh
proof run --approved-plan /path/to/approved-plan.json --report > report.json
proof report 42 > report.json
proof feedback 42 > feedback.json
```

The [v1 JSON Schema](docs/report-v1.schema.json) covers the stored report from
both CLI commands and MCP. Readers should check `schema_version` and allow
additive fields. `result` holds the recorded check and criterion outcomes and
is null while a run is unfinished. Use the top-level verdict for decisions.
For example, a required assertion mismatch has check reason code
`assertion_failed`, top-level verdict `failed`, and exit code `1`. Each
evidence entry identifies its kind, SHA-256, integrity, and path relative to
the store. The top-level `plan_sha256` identifies the stored execution recipe.
For approved plans, `result.approved_plan_sha256` is the approval digest.

| Exit | `run --approved-plan --report` |
| --- | --- |
| `0` | Required checks passed and the stored evidence is intact |
| `1` | At least one required check failed |
| `2` | Verification was blocked or inconclusive, evidence could not be verified for a would-be pass, or the command could not run |
| `130` | The run was interrupted |

CLI argument, approval, or startup errors can exit `2` before there is a run
to report. `report` and `feedback` use exit `0` to indicate a successful
export with intact evidence and exit `2` for an export or integrity error.
An intact export may still describe a failed, blocked, or unfinished run.
Feedback includes the required checks and criteria needing attention, evidence
references, and an exact rerun command when the original plan and source were
retained with intact evidence. Use the original store and verifier runtime.

### GitHub Actions

Copy the [verification workflow](examples/github-actions/proof.yml) into the
application repository under `.github/workflows/`. Set the repository
variable `PROOF_REVISION` to a reviewed full commit SHA of the Proof verifier.
Commit the reviewed plan at `.proof/approved-plan.json` on the protected
base branch. The job reads policy from the pull request base commit, binds it
to the canonical path of the candidate checkout, and seeds a private approval
store for that job. The candidate is verified from its committed snapshot.

Use branch protection or an organization ruleset to require the trusted Proof
workflow and review changes to the workflow and policy. The job fails on any
nonzero verification exit and independently requires a finished, intact pass
from the report. The artifact contains the report, diagnostics, and failure
feedback when available. Restrict artifact access to the intended readers
because reports can contain captured application output. [GitHub Actions artifacts](https://docs.github.com/en/actions/tutorials/store-and-share-data)

### MCP over stdio

Configure the client to launch a trusted Proof binary with these arguments.
Repeat `--approved-plan` to allow additional preapproved tasks. Include
`--fetch-deps` at launch if those plans were approved with dependency fetch.
Omit plans to serve reports only.

```sh
proof --store /path/to/dedicated-store mcp --approved-plan /path/to/approved-plan.json
```

| Tool | Input and result |
| --- | --- |
| `list_tasks` | No arguments. Returns operator-configured task IDs and their check counts. |
| `run_approved_plan` | Takes a `task_id` from the list. Runs the approved checks and returns the stored report. |
| `get_report` | Takes a positive integer `run_id`. Returns the stored report and evidence integrity. |

The operator chooses the store and plans at launch. Clients can read any
report in that store, so use a dedicated store when sharing access. The only
tool that writes records runs an approved task and appends its own run. Keep
the binary, plan files, and store outside agent-writable project directories.
Clients receive results as structured MCP tool content. [MCP stdio transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#stdio)

### Codex and Claude Code hooks

The [Stop hook example](examples/hooks/stop.hooks.json) uses the command-hook
format documented for Codex CLI 0.177.x and Claude Code 2.1.x. Install its
`Stop` entry in the user hook config for Codex (`~/.codex/hooks.json`)
or the user settings for Claude Code (`~/.claude/settings.json`).
Replace both command paths with trusted absolute paths to Python 3.9 or newer
and [the hook script](examples/hooks/proof-stop.py). Set `PROOF_BIN`,
`PROOF_PROJECT`, `PROOF_PLAN`, and `PROOF_STORE` to absolute paths in
the environment that launches the agent. Set `PROOF_FETCH_DEPS=1` if the
plan was approved for dependency fetch.

The example runs only for sessions under the configured project. On the
first stop with a failed or unverified result, it asks the agent to inspect
the report. It skips the follow-up stop to avoid repeated runs. Proof checks
committed content, so edits must be committed to be included. [Codex hooks](https://learn.chatgpt.com/docs/hooks#stop) · [Claude Code hooks](https://code.claude.com/docs/en/hooks#stop)

## Evaluation

Run the [verification benchmarks](benchmarks/README.md) to measure detection,
abstention, coverage, repeatability, and latency on labeled fixtures. The
benchmark guide includes reproduction steps, the local baseline, and how to
capture token usage for authorized planner requests.

## Desktop app for macOS

Proof Desktop uses Tauri 2 with the same Rust verifier and local evidence store as
the CLI. The fixture demo runs immediately. For Git projects, start Docker Desktop
with Buildx available and select **Prepare images** in Proof's settings. To use AI planning, save an
OpenAI key to macOS Keychain from the same settings screen.

1. Select a Git repository and enter a specification. Use a local checklist or
   approve the exact OpenAI request before extracting criteria.
2. Review and approve the criteria. Create a draft locally or draft with OpenAI.
   Edit the plan JSON, review the checks and gaps, and approve its digest.
3. Run verification and follow live check progress and bounded log output. Cancel
   an active run from its timeline.
4. Inspect coverage, logs, observations and available screenshots. Export a JSON
   report or Playwright trace through the save dialog, or rerun an archived run.

Build with Node.js 22, Rust, and the macOS Xcode Command Line Tools.

```sh
npm ci --prefix desktop
npm --prefix desktop run tauri -- build --bundles app
```

Open `desktop/src-tauri/target/release/bundle/macos/Proof.app` from Finder. This
target produces an ad-hoc-signed development bundle for the build Mac's architecture.
Distribution to other Macs requires your own signing and notarization. For a live
development session, use `npm --prefix desktop run tauri -- dev`.

If Tauri reports that it cannot run `cargo metadata`, check that Cargo is
available in the same terminal. With [rustup](https://rust-lang.org/tools/install/)
installed, load its shell environment and start the app from the repo root.

```sh
source "$HOME/.cargo/env"
cargo --version
npm --prefix desktop run tauri -- dev
```

The app uses native dialogs for repository selection and export. Report text is
displayed as text, and screenshot previews must pass evidence integrity checks.
The browser view has no general-purpose shell or filesystem permission.
