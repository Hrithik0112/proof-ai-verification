# Proof

Proof is a local verification runtime for AI coding agents. The workspace contains
shared verification types (`proof-core`), the runtime crate (`proof-engine`), and
the `proof` command (`proof-cli`).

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
| `130` | Interrupted by Ctrl-C |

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

History lists recorded outcomes. A run interrupted before finalization stays
inconclusive. The JSON export checks each artifact against its SHA-256 hash and
includes check results, plan and source identities, command arguments, environment
metadata, and run events. Evidence paths are relative to the store. A report with
damaged or missing evidence exits `2`. If required evidence is affected, the report
downgrades a recorded pass to inconclusive.

Reruns use the stored plan and the same built-in fixture bytes or archived source
snapshot. A sandbox rerun verifies every archived file before execution and uses the
original image and dependency-fetch settings. Each rerun creates a new record that
links back to the original run.

Proof redacts known credential environment values from saved logs and metadata.
Use `--redact-env NAME` for additional variables. A plan or snapshot containing a
known sensitive value is unavailable for exact replay, and a run that cannot retain
its plan or source cannot produce a stored passing verdict.

## Plan checks from a specification

Proof uses the OpenAI Responses API with structured outputs. On macOS, save an
API key to Keychain through the hidden prompt.

```sh
proof provider set-key
proof requirements --spec fixtures/planner/todo.md
proof requirements --spec fixtures/planner/todo.md --send "$REQUIREMENTS_PREVIEW_SHA" > requirements.json
proof approve --requirements requirements.json
proof plan --requirements requirements.json
proof plan --requirements requirements.json --send "$PLAN_PREVIEW_SHA" > plan.json
proof approve --plan plan.json
proof run --approved-plan plan.json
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

## Desktop app for macOS

Proof Desktop uses Tauri 2 with the same Rust verifier and local evidence store as
the CLI. The fixture demo runs immediately. For Git projects, start Docker Desktop
and select **Prepare images** in Proof's settings. To use AI planning, save an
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

The app uses native dialogs for repository selection and export. Report text is
displayed as text, and screenshot previews must pass evidence integrity checks.
The browser view has no general-purpose shell or filesystem permission.
