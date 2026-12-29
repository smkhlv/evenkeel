//! A run inside another run's command (PROTOCOL.md section 18): one that passes through, and
//! what an ordinary run does with a hold descriptor it inherited.

use std::ffi::OsString;
use std::fs::File;

use evenkeel_core::config::paths::env_value;
use evenkeel_core::engine::env::TELEMETRY;
use evenkeel_core::engine::nested::Nested;
use evenkeel_core::spec::{HoldName, Locks, Mib, Request, format_mib};
use evenkeel_core::store::Store;
use evenkeel_sys::spawn::InheritedHold;

use super::child::Launch;
use super::record::{Of, Record};
use crate::exit::{ExitStatus, Io};
use crate::text::escaped;

/// Runs the command of a pass-through, inside its parent's reservation, or under a parent that
/// runs outside the budget, which a notice says, as `nested` decided: it takes no ticket and
/// writes nothing in the state directory `store` but its events, when its parent's run records
/// them, and the command of `launch` gets the environment `inherited` unchanged and the parent's
/// descriptor, when the run inherited it. It takes no lock either: a notice names those it asks for
/// that its parent does not hold.
pub fn pass_through(
    io: &mut Io,
    launch: &mut Launch<'_>,
    nested: &Nested,
    (store, req): (Option<&Store>, &Request),
    inherited: &[(OsString, OsString)],
) -> ExitStatus {
    let (parent, code) = match nested {
        Nested::PassThrough { parent } => (Some(parent), "parent_hold"),
        Nested::Unbudgeted { .. } | Nested::Own { .. } => (None, "parent_unbudgeted"),
    };
    if let Nested::Unbudgeted { reason } = nested {
        let reason = escaped(reason.as_encoded_bytes());
        let need = format_mib(req.need);
        let line = format!(
            "evenkeel: the parent run is unbudgeted ({reason}); running unbudgeted with mem={need}"
        );
        if let Err(status) = io.err(&line) {
            return status;
        }
    }
    if let Some(Err(status)) = untaken(store, parent, &req.locks).map(|l| io.err(&l)) {
        return status;
    }
    let on = env_value(inherited, TELEMETRY).is_some_and(|v| v == "1");
    let mut rec = store.map(|s| Record::new(s, &req.label, on));
    if let Some(r) = &mut rec {
        r.outside("pass_through", code, req.need, parent);
    }
    let e = super::start_ticking(io, launch, inherited, None, (None, None));
    if let Some(r) = &mut rec {
        let outside = parent.is_none().then(|| (String::new(), code));
        let of = Of {
            hold: None,
            need: Mib(0),
            stops: 0,
            outside,
            log: false,
        };
        r.ended(io, &e, of);
    }
    e.status
}

/// What a run inside the run of `parent` says of the `locks` it asks for that its parent's hold does
/// not name; nothing when there is none.
fn untaken(store: Option<&Store>, parent: Option<&HoldName>, locks: &Locks) -> Option<String> {
    if locks.is_empty() {
        return None;
    }
    let live = store.and_then(|s| s.live_holds_unlocked().ok());
    let body = live
        .into_iter()
        .flatten()
        .filter(|h| Some(&h.name) == parent);
    let held = body.filter_map(|h| h.body).map(|b| b.locks).next();
    let held = held.unwrap_or_default();
    let untaken = locks.beyond(&held);
    let first = untaken.first()?;
    let (names, s) = (untaken.join(", "), if untaken.len() > 1 { "s" } else { "" });
    Some(format!(
        "evenkeel: lock{s} {names} not taken: a run inside another run takes none; \
         give --lock {first} to the outer run"
    ))
}

/// Closes the inherited descriptor `kept` of a run that is not a pass-through when it is a
/// regular file, as a hold is. It stops a command from keeping alive the hold of a run that is not its parent,
/// which a stale `EVENKEEL_HOLD` names; its anchor is this close, before the run starts anything
/// that could inherit the descriptor. A descriptor that is not a regular file cannot be a hold's
/// (a launcher closed the original and its number was reused) and stays open.
pub fn close_inherited(kept: &mut Option<InheritedHold>) {
    let regular = |kept: &mut InheritedHold| {
        let meta = kept.fd.try_clone().and_then(|fd| File::from(fd).metadata());
        meta.is_ok_and(|m| m.is_file())
    };
    drop(kept.take_if(regular));
}
