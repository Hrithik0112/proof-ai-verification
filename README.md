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
