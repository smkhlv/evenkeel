//! `evenkeel stop`.

use evenkeel_core::engine::stop::After;
use evenkeel_core::memsample::Sampler;
use evenkeel_core::spec::HoldName;
use evenkeel_core::store::side::hold_id;

use crate::cmd::cancel::opened;
use crate::exit::{ExitStatus, Io};
use crate::support::{hold_file, refusal, said};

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
    let pid = stopped.hold.pid.get();
    let line = format!("evenkeel: sent SIGTERM to pid {pid}, the run of hold {id}");
    let mut status = said(io, &line);
    let (told, kept) = match engine.see_out(&stopped, &mut sampler) {
        After::Runs => {
            let line = "evenkeel: its command has not ended yet; it may be cleaning up";
            return said(io, line);
        }
        After::Ended { told, kept } => (told, kept),
    };
    if !told.is_empty() {
        let told: Vec<String> = told.iter().map(|p| p.get().to_string()).collect();
        let told = told.join(", ");
        status = said(
            io,
            &format!("evenkeel: and to what it left behind: pid {told}"),
        );
    }
    if kept {
        let file = hold_file(engine.store().path(), &stopped.hold);
        status = said(
            io,
            &format!("evenkeel: a process that it left behind goes on; `lsof {file}` names it"),
        );
    }
    status
}
