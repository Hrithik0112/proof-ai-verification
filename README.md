# Proof

Local verification for AI-written code. Turn approved requirements into
isolated checks, then inspect the logs, browser observations, and artifacts
behind each verdict.

![Proof Desktop showing the requirements editor and acceptance criteria panel](docs/assets/proof-desktop.png)

## Quick start

From the repository root, with [Rust](https://rust-lang.org/tools/install/) installed:

```sh
cargo build --locked -p proof-cli
./target/debug/proof run --plan proof.toml
```

The bundled demo needs neither Docker nor an API key. One check fails
intentionally, so exit code `1` is expected.

- **Desktop** — [Build and run the macOS app](docs/guide.md#2-use-the-macos-desktop-app).
- **Your repository** — [Run an approved Docker plan](docs/guide.md#3-run-an-approved-docker-plan-without-an-api-key).
- **Automation** — [Use GitHub Actions, MCP, and agent hooks](docs/guide.md#ci-and-agent-integrations).

## Architecture

![Proof system architecture showing desktop, CLI and MCP clients; the Rust verification engine; Docker isolation; and the local evidence store](docs/assets/proof-architecture.svg)

The React desktop app calls Rust through restricted Tauri commands. The CLI
and MCP server use the same engine, with CI and agent hooks invoking the CLI.
Proof snapshots committed Git source, checks approved plans, and runs project
checks in disposable Docker containers. Readiness, HTTP, and browser checks
use separate sidecars with loopback access. Optional OpenAI planning uses a
reviewed request, with credentials stored in macOS Keychain.

SQLite tracks approvals and run records. The local artifact store keeps hashed
snapshots, logs, screenshots, and traces. Reports verify evidence integrity.
Exact reruns use archived source and the recorded Playwright image when needed.

## Documentation

[Usage guide](docs/guide.md) · [Report schema](docs/report-v1.schema.json) ·
[Benchmarks](benchmarks/README.md) · [CI example](examples/github-actions/proof.yml)
