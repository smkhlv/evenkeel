//! `evenkeel mode`.

use evenkeel_core::engine::Engine;
use evenkeel_core::engine::errors::{Open, Refusal};
use evenkeel_core::store::settings::Change;

use crate::cli::RunMode;
use crate::exit::{ExitStatus, Io};
use crate::support::{CANCEL_WAIT, open_engine, refusal, said};

/// Sets who decides when this machine's runs start, in its settings (PROTOCOL.md section 7.15),
/// until set again or a reset; with nothing to set prints it as one word, for a script. A setting
/// creates the state directory, as a run does; a print creates nothing, and where nothing has run
/// the queue decides. A section held past its bound and a state directory or a configuration that
/// cannot be used are refusals, 75.
pub fn run(to: Option<RunMode>, io: &mut Io) -> ExitStatus {
    let Some(to) = to else {
        let engine = match open_engine(io, "mode", true) {
            Ok(engine) => engine,
            Err(status) => return status,
        };
        let shadow = engine
            .as_ref()
            .map_or(Ok(false), |e| e.config().map(|c| c.shadow));
        return match shadow {
            Ok(true) => said(io, RunMode::Shadow.name()),
            Ok(false) => said(io, RunMode::Decide.name()),
            Err(e) => refusal(io, "mode", &Refusal::Strict(e), engine.as_ref()),
        };
    };
    let engine = match Engine::open() {
        Ok(engine) => engine,
        Err(Open::State(e)) => return refusal(io, "mode", &Refusal::Strict(e), None),
        Err(Open::OtherFormat(n)) => return refusal(io, "mode", &Refusal::OtherFormat(n), None),
    };
    let shadow = to == RunMode::Shadow;
    if let Err(r) = engine.update_settings(Change::Shadow(shadow), CANCEL_WAIT) {
        return refusal(io, "mode", &r, Some(&engine));
    }
    let line = match to {
        RunMode::Shadow => {
            "evenkeel: runs start at once on this machine, and evenkeel records what its queue \
             would have decided (`evenkeel mode decide` lets it decide)"
        }
        RunMode::Decide => {
            "evenkeel: the queue decides when a run starts on this machine (`evenkeel mode \
             shadow` only records)"
        }
    };
    said(io, line)
}
