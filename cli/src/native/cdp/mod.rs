pub mod chrome;
pub mod client;
mod coherent;
// Fork: CDP errors with string codes (Bright Data's Browser API).
pub mod discovery;
mod error_compat;
pub mod lightpanda;
pub mod obscura;
pub mod types;
#[cfg(windows)]
pub(crate) mod windows_process;
