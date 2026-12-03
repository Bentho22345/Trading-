//! MIRROR core: the hot-path engine plus process plumbing (keystore, live
//! gate, runtime wiring). The binary in `main.rs` assembles these.
pub mod engine;
pub mod gate;
pub mod keystore;
pub mod replay;
pub mod runtime;
pub mod version_guard;
