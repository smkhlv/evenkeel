//! The wait for a grant: the ticket published, then stepped whenever it next has work due, with
//! the waiting line at the start and every 30 s, until it is admitted, refused, out of time
//! or interrupted. Between steps the process sleeps in its event loop, which also
//! watches the signals that end a wait. A run in shadow takes the queue's answer and starts.

use std::time::Duration;

use evenkeel_core::engine::Engine;
use evenkeel_core::engine::errors::Refusal;
use evenkeel_core::engine::grant::Grant;
use evenkeel_core::engine::report::{Snapshot, WaitReason, section_info};
use evenkeel_core::engine::ticket::{Step, Ticket, Waiting};
use evenkeel_core::engine::tunables::{line_s, stuck_s};
use evenkeel_core::memsample::Sampler;
use evenkeel_core::spec::{MonoNs, Request};
use evenkeel_core::wire::names::TicketName;
use evenkeel_sys::event::{Event, EventLoop};

use super::line::WaitingLine;
use super::signals;
use crate::cli::RunOpts;
use crate::exit::Io;
use crate::support::{RealClock, held_long, nameless_text, stuck_text};

/// How long `--no-wait` tries to publish its ticket.
const NO_WAIT_FOR: Duration = Duration::from_secs(1);
/// How long a run in shadow asks again when the queue's answer is not yet one about the machine.
const SHADOW_ASKS: Duration = Duration::from_secs(1);
/// The longest one try to enter the section to publish waits, so that a signal or the timeout
/// ends a wait for a held section soon.
const ENQUEUE_SLICE: Duration = Duration::from_millis(250);

/// How a wait ended.
pub enum Waited<'e> {
    Granted(Grant<'e>),
    Refused(Refusal),
    /// `--timeout` passed.
    TimedOut,
    /// This signal arrived.
    Interrupted(i32),
}

/// What a run does around the steps of its wait, such as a restart's own tick; each does nothing
/// unless it is given.
pub trait Around {
    /// Once the ticket named `_name` is published.
    fn enqueued(&mut self, _name: &TicketName) {}
    /// Just before each step.
    fn before_step(&mut self) {}
    /// After each step, with what left the ticket waiting; `None` when it did not wait.
    fn stepped(&mut self, _w: Option<&Waiting>) {}
    /// With each waiting line a person reads, and the snapshot it was read from.
    fn line(&mut self, _w: &Waiting, _snap: Option<&Snapshot>) {}
    /// In shadow, with what the queue would have done: start the run, or keep it for a reason.
    fn would(&mut self, _what: &'static str) {}
}

/// Waits for `req`'s grant on `engine` until `end`, the run's `--timeout`, with `opts`'s
/// `--no-wait`, and the signals `events` watches ending it; `around` is told of each step. A
/// ticket that leaves the wait without a grant is withdrawn first. `--no-wait` makes one attempt
/// once its ticket is published, within 1 s. In shadow it asks as any run does, tells `around` the
/// answer and starts whatever it was, with no line. A section that one client keeps is said, and
/// once it stays held for as long as only a stopped client holds it (`tunables::stuck_s`) it is a state
/// error: the run gives the queue up.
pub fn wait<'e>(
    engine: &'e Engine,
    (req, end): (&Request, Option<MonoNs>),
    opts: &RunOpts,
    events: &mut EventLoop,
    io: &mut Io,
    around: &mut dyn Around,
) -> Waited<'e> {
    let start = RealClock.now().mono;
    let not_at_once = Waited::Refused(Refusal::NotAdmittedAtOnce {
        container: req.real_memory,
        restart: None,
    });
    let enqueued_by = match opts.no_wait {
        true => end.into_iter().chain([after(start, NO_WAIT_FOR)]).min(),
        false => end,
    };
    let mut next_line = after(start, held_long());
    let mut ticket = loop {
        if let Some(sig) = signal(events, Duration::ZERO) {
            return Waited::Interrupted(sig);
        }
        let now = RealClock.now();
        if now.mono >= next_line {
            let section = section_info(engine.store()).unwrap_or_default();
            let why = stuck_text(&section, now.wall);
            if let Some(why) = why.or_else(|| nameless_text(engine.store())) {
                let _ = io.err(&format!("evenkeel: waiting to join the queue: {why}"));
            }
            next_line = after(now.mono, Duration::from_secs(line_s()));
        }
        if let Some(stuck) = stuck(engine, start, now.mono) {
            return Waited::Refused(stuck);
        }
        let left = enqueued_by.map(|by| gap(by, now.mono));
        let bound = left.map_or(ENQUEUE_SLICE, |l| l.min(ENQUEUE_SLICE));
        match engine.enqueue(req, &mut || RealClock.now(), bound) {
            Ok(t) => break t,
            Err(Refusal::SectionHeld) if left.is_none_or(|l| l > bound) => {}
            Err(Refusal::SectionHeld) if opts.no_wait => return not_at_once,
            Err(Refusal::SectionHeld) => return Waited::TimedOut,
            Err(r) => return Waited::Refused(r),
        }
    };
    around.enqueued(ticket.name());
    let mut sampler = Sampler::new();
    if opts.no_wait {
        return match step(&mut ticket, around, &mut sampler).0 {
            Ok(Step::Admitted(g)) => Waited::Granted(g),
            Ok(Step::Waiting(_)) => leave(ticket, not_at_once),
            Err(r) => leave(ticket, Waited::Refused(r)),
        };
    }
    let waiting = RealClock.now().mono;
    let (mut line, mut next_line) = (WaitingLine::new(io), waiting);
    let mut asked = !opts.shadow;
    let mut busy_since = None;
    loop {
        let now = RealClock.now().mono;
        let left = end.map(|end| gap(end, now));
        if left == Some(Duration::ZERO) {
            return leave(ticket, Waited::TimedOut);
        }
        let (w, read) = match step(&mut ticket, around, &mut sampler) {
            (Ok(Step::Admitted(g)), _) => {
                if !asked {
                    around.would("start");
                }
                return Waited::Granted(g);
            }
            (Ok(Step::Waiting(w)), read) => (w, read),
            (Err(r), _) => return leave(ticket, Waited::Refused(r)),
        };
        let now = RealClock.now().mono;
        busy_since = busy_since.filter(|_| w.reason == WaitReason::SectionBusy);
        let since = busy_since.unwrap_or(now);
        if w.reason == WaitReason::SectionBusy {
            busy_since = Some(since);
        }
        if let Some(stuck) = stuck(engine, since, now) {
            return leave(ticket, Waited::Refused(stuck));
        }
        if !asked && (!passing(w.reason) || gap(now, waiting) >= SHADOW_ASKS) {
            around.would(w.reason.text());
            ticket.start_now();
            asked = true;
            continue;
        }
        if now >= next_line && !opts.shadow {
            let snap = engine.snapshot(Some(&mut sampler), || RealClock.now()).ok();
            let text = line.render(req, &w, gap(now, waiting), snap.as_ref());
            let _ = io.err(&text);
            around.line(&w, snap.as_ref());
            next_line = after(now, Duration::from_secs(line_s()));
        }
        // `due` counts from the clock the step last read; the time since is taken off.
        let due = ticket.due().saturating_sub(gap(RealClock.now().mono, read));
        let pause = left.map_or(due, |l| l.min(due));
        if let Some(sig) = signal(events, pause) {
            return leave(ticket, Waited::Interrupted(sig));
        }
    }
}

/// The state error of a section that has kept this run out from `since` to `now`, once that is longer
/// than any client is in it.
fn stuck(engine: &Engine, since: MonoNs, now: MonoNs) -> Option<Refusal> {
    let held_s = gap(now, since).as_secs();
    (held_s >= stuck_s()).then(|| Refusal::Strict(engine.stuck(held_s)))
}

/// Whether `why` says only that the queue has not decided yet: another client holds the section,
/// the reading of the memory is not fresh, or a ticket published a moment ago is still ahead.
fn passing(why: WaitReason) -> bool {
    use WaitReason::{BehindTicket, MemoryRefresh, SectionBusy};
    matches!(why, SectionBusy | MemoryRefresh | BehindTicket)
}

/// One step of `ticket`, `around` told before and after, and the monotonic clock it last read.
fn step<'e>(
    ticket: &mut Ticket<'e>,
    around: &mut dyn Around,
    sampler: &mut Sampler,
) -> (Result<Step<'e>, Refusal>, MonoNs) {
    around.before_step();
    let mut read = MonoNs(0);
    let clock = &mut || {
        let now = RealClock.now();
        read = now.mono;
        now
    };
    let step = ticket.step(clock, sampler);
    around.stepped(match &step {
        Ok(Step::Waiting(w)) => Some(w),
        _ => None,
    });
    (step, read)
}

/// Withdraws `ticket`, which leaves the wait as `how`.
fn leave<'e>(ticket: Ticket<'e>, how: Waited<'e>) -> Waited<'e> {
    // A ticket that cannot be withdrawn now is dead once its lock is gone, for reconciliation.
    let _ = ticket.withdraw();
    how
}

/// The signal that ends the wait if `events` delivers one within `pause`; a stop signal stops the
/// run, and the wait goes on. A loop that cannot be waited on sleeps out the pause instead.
pub fn signal(events: &mut EventLoop, pause: Duration) -> Option<i32> {
    match events.wait(Some(pause)) {
        Ok(Some(Event::Signal(sig))) if signals::between_steps(sig) => Some(sig),
        Ok(_) => None,
        Err(_) => {
            std::thread::sleep(pause);
            None
        }
    }
}

pub fn after(t: MonoNs, d: Duration) -> MonoNs {
    MonoNs(t.0.saturating_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)))
}

/// The time from `earlier` to `later`, never below 0.
pub fn gap(later: MonoNs, earlier: MonoNs) -> Duration {
    Duration::from_nanos(later.0.saturating_sub(earlier.0))
}
