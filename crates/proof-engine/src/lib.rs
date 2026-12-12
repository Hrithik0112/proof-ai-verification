//! Runtime crate for verification check execution and scheduling.

// Compile the runtime dependencies now so P1 can build on a verified toolchain.
use {proof_core as _, thiserror as _, tokio as _, tracing as _};
