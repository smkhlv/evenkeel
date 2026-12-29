#![forbid(unsafe_code)]

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("evenkeel does not support this system: it runs on macOS and Linux only");

pub mod config;
pub mod context;
pub mod daemons;
pub mod docker;
pub mod engine;
pub mod errors;
pub mod free;
pub mod hooks;
pub mod learn;
pub mod memsample;
pub mod needs;
pub mod replay;
pub mod runstats;
pub mod slow;
pub mod spare;
pub mod spec;
pub mod state;
pub mod store;
pub mod telemetry;
pub mod watch;
pub mod wire;
