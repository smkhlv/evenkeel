//! What still holds a heavy command back while the queue cannot decide (PROTOCOL.md section 14.1).
//! Starting everything at once is what overloads a machine, so the queue's protection goes one step
//! at a time: heavy commands go one at a time through a lock beside the state directory, and when
//! that cannot be used either, each waits while the memory pressure is critical, 10 min at most.

use std::time::Duration;

use evenkeel_core::config;
use evenkeel_core::engine::errors::{Open, Refusal};
use evenkeel_core::engine::ticket::pressure;
use evenkeel_core::engine::tunables::{line_s, pressure_wait_s};
use evenkeel_core::spare::{Held, Spare};
use evenkeel_core::spec::{MonoNs, Request};
use evenkeel_sys::event::EventLoop;

use super::wait::{after, gap, signal};
use crate::cli::{OnTimeout, RunOpts};
use crate::exit::{ExitStatus, Io};
use crate::notify;
use crate::support::RealClock;
use crate::text::{duration_text, escaped};

/// How often a waiting command looks whether it may start.
const POLL: Duration = Duration::from_millis(500);
/// The kernel's memory pressure level at which nothing starts for as long as it may be kept.
const CRITICAL: u32 = 4;
/// So many starts in a row outside the queue show a notification.
const ROW: u64 = 3;

/// Why a command that waited here does not start.
pub enum Stop {
    /// This signal arrived.
    Signal(i32),
    Refused(Refusal),
    /// A line could not be printed.
    Output(ExitStatus),
}

/// Waits until the run of `req` with `opts`, which began at `began`, may start its command although
/// the queue cannot decide, for `why`: at once for one in shadow and for a light run that asks for no
/// lock, which nobody could now keep for it, else once the spare lock is its own, which it then
/// holds until that is dropped. `--no-wait` refuses instead,
/// `--timeout` ends the wait as it ends the queue's, and so do the signals of `events`.
pub fn climb(
    io: &mut Io,
    events: &mut EventLoop,
    opts: &RunOpts,
    req: &Request,
    began: MonoNs,
    why: &Open,
) -> Result<Option<Held>, Stop> {
    if opts.shadow || (req.light && req.locks.is_empty()) {
        return Ok(None);
    }
    let why = reason(why);
    let asks = "`evenkeel doctor` checks it";
    let end = opts.timeout.map(|t| after(began, t));
    let start = RealClock.now().mono;
    let eases_by = Duration::from_secs(pressure_wait_s());
    let mut next_line = start;
    loop {
        let now = RealClock.now().mono;
        let waited = gap(now, start);
        let so_far = duration_text(waited);
        let line = match lock() {
            Ok(Some(held)) => return Ok(Some(held)),
            Ok(None) => format!(
                "waiting for the heavy command that runs ({so_far}): the queue cannot decide \
                 ({why}), so they go one at a time; {asks}"
            ),
            Err(e) if pressure().is_none_or(|p| p < CRITICAL) || waited >= eases_by => {
                let line = format!(
                    "evenkeel: the spare lock cannot be used either ({e}): nothing keeps heavy \
                     commands apart"
                );
                io.err(&line).map_err(Stop::Output)?;
                return Ok(None);
            }
            Err(e) => format!(
                "waiting for the memory pressure to ease ({so_far} of {} at most): the queue \
                 cannot decide ({why}), nor can the spare lock ({e}); {asks}",
                duration_text(eases_by)
            ),
        };
        if opts.no_wait {
            return Err(Stop::Refused(Refusal::NotAdmittedAtOnce {
                container: false,
                restart: None,
            }));
        }
        let left = end.map(|end| gap(end, now));
        if left == Some(Duration::ZERO) {
            return match opts.on_timeout {
                OnTimeout::Run => Ok(None),
                OnTimeout::Fail => {
                    let timeout = opts.timeout.unwrap_or_default();
                    Err(Stop::Refused(Refusal::Timeout(timeout, None)))
                }
            };
        }
        if now >= next_line {
            io.err(&format!("evenkeel: {line}")).map_err(Stop::Output)?;
            next_line = after(now, Duration::from_secs(line_s()));
        }
        if let Some(sig) = signal(events, left.map_or(POLL, |l| l.min(POLL))) {
            return Err(Stop::Signal(sig));
        }
    }
}

/// The spare lock, `None` while another run has it, or why it cannot be used.
fn lock() -> Result<Option<Held>, String> {
    let paths = config::paths().map_err(|e| escaped(e.text()))?;
    let spare = Spare::beside(&paths.state_dir);
    spare.try_lock().map_err(|e| {
        let path = escaped(spare.path().as_os_str().as_encoded_bytes());
        format!("{path}: {e}")
    })
}

/// Counts the start of the run of `req` outside the queue, for `why`, and at the third in a row shows
/// a notification: whoever reads the output of the commands may be nobody.
pub fn count(req: &Request, why: &Open) {
    let Ok(paths) = config::paths() else { return };
    let why = reason(why);
    let started = Spare::beside(&paths.state_dir).started(&req.label, &why, RealClock.now().wall);
    if started.is_ok_and(|n| n == ROW) {
        notify::show(&format!(
            "The queue is out of order: {ROW} commands in a row started outside it. \
             Run: evenkeel doctor. The reason: {why}"
        ));
    }
}

fn reason(why: &Open) -> String {
    let text = match why {
        Open::State(e) => e.text(),
        Open::OtherFormat(n) => Refusal::OtherFormat(*n).text(),
    };
    escaped(text)
}
