// Shared library for the runtime binary; the platform binary keeps its own module tree
// (main.rs) and can also use `runtime` for embedded local execution.
pub mod acp;
pub mod cli_probe;
pub mod codex;
pub mod pi;
pub mod runtime;
