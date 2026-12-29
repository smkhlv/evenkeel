//! `evenkeel version`.

use evenkeel_core::spec::FORMAT;

use crate::exit::{ExitStatus, Io};

/// Prints the version and the protocol format this evenkeel implements: `evenkeel 1.0.0
/// (protocol formats: 8)`.
pub fn run(io: &mut Io) -> ExitStatus {
    let line = format!(
        "evenkeel {} (protocol formats: {FORMAT})",
        env!("CARGO_PKG_VERSION")
    );
    io.out(&line).map_or_else(|s| s, |()| ExitStatus::Ok)
}
