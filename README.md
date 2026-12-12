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

The P0 CLI exposes help and version. Check execution starts in P1. The synthetic
fixtures can be exercised directly from the repository root.

```sh
/bin/sh fixtures/passing/check.sh # Writes to stdout and exits 0.
/bin/sh fixtures/failing/check.sh # Writes to stderr and exits 1.
```
