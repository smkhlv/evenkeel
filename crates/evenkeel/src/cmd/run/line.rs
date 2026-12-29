//! The line a waiting run prints at the start of its wait and every 30 s after, such as
//! `evenkeel: waiting for a slot: position 2 (1m00s); 2 of 2 slots are taken; starts within about
//! 6 min; holders: gate pid 4711 mem 1 GiB (3m12s)`, or under the memory rule `evenkeel: waiting
//! for mem 3 GiB: position 2 (1m00s); needs 3 GiB, 1 GiB free; holders: …`, and the line a run that
//! waited or was stopped ends with.

use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileTypeExt;
use std::time::Duration;

use evenkeel_core::engine::report::{Snapshot, WaitReason};
use evenkeel_core::engine::ticket::Waiting;
use evenkeel_core::spec::{Mib, Request, Untrusted, WallNs, format_mib};

use crate::exit::Io;
use crate::support::{holders_text, holding, reason_text};
use crate::text::{about_text, duration_text, label_text};

/// What the first line adds when stdin is a pipe: the command writing it may hold the memory this
/// run waits for and block until this run reads, and evenkeel cannot see the pipe's other end.
const PIPE_NOTE: &str = "; stdin is a pipe: if the command writing it holds a grant, it may be \
waiting for this run to read; run the whole pipeline under one evenkeel run";
/// What the first line alone adds.
const ADVICE: &str =
    "; if your tool has a time limit, run this in the background or raise the limit";

/// The waiting lines of one wait: what the first one adds is said once.
pub struct WaitingLine {
    first: bool,
    pipe: bool,
}

impl WaitingLine {
    /// The lines of a wait whose stdin is `io`'s.
    pub fn new(io: &Io) -> WaitingLine {
        let stdin = io
            .stdin
            .as_ref()
            .and_then(|s| s.as_fd().try_clone_to_owned().ok());
        let meta = stdin.and_then(|fd| File::from(fd).metadata().ok());
        WaitingLine {
            first: true,
            pipe: meta.is_some_and(|m| m.file_type().is_fifo()),
        }
    }

    /// The line of a run asking `req` that has waited `waited` and was left waiting as `w`
    /// says. Why it waits, when it can expect to start and the holders come from one snapshot,
    /// `snap`; under the memory rule a container request with a hold live waits on neither the
    /// queue nor the holds, so its line gives neither. A snapshot that failed, `None`, leaves them
    /// out. Every label passes through the escaper.
    pub fn render(
        &mut self,
        req: &Request,
        w: &Waiting,
        waited: Duration,
        snap: Option<&Snapshot>,
    ) -> String {
        let why = snap.map(|s| reason_text(&w.reason, s, req));
        let why = why.filter(|t| !t.is_empty()).map(|t| format!("; {t}"));
        let now = snap.map_or(WallNs(0), |s| s.now.wall);
        let mut holds = snap.map(holding).unwrap_or_default();
        let mut place = format!(": position {}", w.position);
        let slots = snap.is_some_and(|s| s.slots().is_some());
        if req.real_memory && !slots && !holds.is_empty() {
            (place, holds) = (String::new(), Vec::new());
        }
        let what = match w.reason {
            WaitReason::LockHeld => {
                let held = snap.and_then(|s| s.lock_holder(&req.locks));
                let lock = held.map_or_else(|| req.locks.to_string(), |(lock, _)| lock.to_owned());
                format!("the lock {lock}")
            }
            _ if slots => "a slot".to_owned(),
            _ => format!("mem {}", format_mib(req.need)),
        };
        let me = i64::from(std::process::id());
        let mine =
            snap.and_then(|s| (s.tickets.iter()).find(|t| i64::from(t.name.id.pid.get()) == me));
        let starts = mine.filter(|_| slots).and_then(|t| t.expected_wait);
        let starts = starts.map(|d| format!("; starts within about {}", about_text(d)));
        let first = std::mem::replace(&mut self.first, false);
        let pipe = if first && self.pipe { PIPE_NOTE } else { "" };
        format!(
            "evenkeel: waiting for {what}{place} ({}){}{}{}{pipe}{}",
            duration_text(waited),
            why.unwrap_or_default(),
            starts.unwrap_or_default(),
            holders_text(&holds, now),
            if first { ADVICE } else { "" },
        )
    }
}

/// What a label's next run reserves: what admission learns from its runs, or the need `--mem` or
/// the needs file fixes.
pub enum Next {
    Learned(Mib),
    Fixed(Mib),
}

/// The line a run that waited or was stopped ends with: the run's `peak`, and `next`.
pub fn summary_line(label: &Untrusted, peak: Mib, next: Next) -> String {
    let head = format!(
        "evenkeel: {} peaked at {}",
        label_text(label.as_bytes()),
        format_mib(peak)
    );
    match next {
        Next::Learned(n) => format!("{head}; its next run reserves {}", format_mib(n)),
        Next::Fixed(n) => format!("{head}; its need is fixed at {}", format_mib(n)),
    }
}
