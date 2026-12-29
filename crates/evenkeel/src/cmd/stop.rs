//! `evenkeel stop`.

use evenkeel_core::memsample::Sampler;
use evenkeel_core::spec::HoldName;
use evenkeel_core::store::side::hold_id;

use crate::cmd::cancel::opened;
use crate::exit::{ExitStatus, Io};
use crate::support::{refusal, said};

/// Sends SIGTERM to the run of the live hold `hold`, through the engine, which signals only the
/// process the listing just confirmed, and then to what its command left behind. It writes nothing; a
/// refusal sends nothing, 75.
pub fn run(hold: HoldName, io: &mut Io) -> ExitStatus {
    let engine = match opened(io, "stop", "so no hold is live") {
        Ok(engine) => engine,
        Err(status) => return status,
    };
    let mut sampler = Sampler::new();
    let stopped = match engine.stop(&hold, &mut sampler) {
        Ok(stopped) => stopped,
        Err(r) => return refusal(io, "stop", &r, Some(&engine)),
    };
    let id = hold_id(&hold).map_or_else(|| "?".into(), |id| id.format());
    let pid = stopped.pid.get();
    let line = format!("evenkeel: sent SIGTERM to pid {pid}, the run of hold {id}");
    let status = said(io, &line);
    let rest = stopped.end_rest(&mut sampler);
    if rest.is_empty() {
        return status;
    }
    let rest: Vec<String> = rest.iter().map(|p| p.get().to_string()).collect();
    said(
        io,
        &format!(
            "evenkeel: and to what it left behind: pid {}",
            rest.join(", ")
        ),
    )
}
