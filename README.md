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
