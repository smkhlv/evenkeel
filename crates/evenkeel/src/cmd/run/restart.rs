//! A run's attempts (PROTOCOL.md section 24): it waits for its grant and runs its command inside
//! it; a command a stop round killed comes back to the queue at the run's first arrival, until its
//! third stop. One `--timeout` bounds all the waits together.

use std::ffi::OsString;

use evenkeel_core::config::Rule;
use evenkeel_core::engine::Engine;
use evenkeel_core::engine::errors::{Open, Refusal, Stopped};
use evenkeel_core::engine::nested::NestedMiss;
use evenkeel_core::engine::report::Snapshot;
use evenkeel_core::engine::ticket::Waiting;
use evenkeel_core::runstats;
use evenkeel_core::spec::{Kib, MAX_NEED_MIB, MAX_STOPS, Mib, Request, Untrusted};
use evenkeel_core::telemetry::{Event, Fields};
use evenkeel_core::wire::names::TicketName;

use super::child::Launch;
use super::failopen::{self, Outside};
use super::line::{Next, summary_line};
use super::record::{Ended, Record, on_timeout, signal_name};
use super::request::{Asked, NeedSource};
use super::signals::SIGINT;
use super::tick::Shared;
use super::wait::{self, Around, Waited, after};
use crate::cli::{OnTimeout, RunOpts};
use crate::exit::{ExitStatus, Io};
use crate::support::{self, command_text};

/// What a run stopped at the floor asks of the agent.
const FLOOR_ASK: &str = "; the whole machine ran out of memory (swap nearly full); free memory \
outside evenkeel (close something)";

/// Runs `asked` with `opts` on `engine`: waits for its grant and runs the command of `launch`
/// with the environment `env` inside it, again after each stop round that killed it, and returns
/// the run's status; `miss` says why an inherited `EVENKEEL_HOLD` did not make it a pass-through.
/// A restart waits as any request does, under the restart's conditions, its need at least the
/// peak its stopped command reached; it gives up after the third stop, and a `--no-wait` run does
/// not come back, since a restart waits for calm.
pub fn queued(
    io: &mut Io,
    launch: &mut Launch<'_>,
    engine: &Engine,
    (asked, miss): (&Asked, Option<NestedMiss>),
    opts: &RunOpts,
    env: &[(OsString, OsString)],
) -> ExitStatus {
    let on = engine.config().is_ok_and(|c| c.telemetry);
    let mut rec = Record::new(engine.store(), &asked.request.label, on);
    rec.command(&asked.request, &opts.argv, opts.queued);
    let end = opts.timeout.map(|t| after(launch.began, t));
    let (mut req, mut source) = (asked.request.clone(), source_name(asked.source));
    let (mut reasons, mut floor, mut least) = (Vec::new(), false, Mib(0));
    let cmd = command_text(&opts.argv);
    // Whether the run printed a waiting line, after which it ends with its summary where memory is
    // what it waited for.
    let mut said = false;
    let by_memory = || engine.config().is_ok_and(|c| c.rule == Rule::Memory);
    loop {
        rec.attempt(u32::try_from(reasons.len()).unwrap_or(MAX_STOPS) + 1);
        let tick = req.restart.then(|| Shared::new(engine, &req.label));
        let mut own = Steps {
            rec: &mut rec,
            engine,
            req: &req,
            source,
            opts,
            tick,
            miss,
            said: &mut said,
        };
        let waited = wait::wait(engine, (&req, end), opts, &mut launch.events, io, &mut own);
        let grant = match waited {
            Waited::Granted(g) => g,
            w => {
                let stop = reasons.last().map(|why: &String| Stopped {
                    command: cmd.clone(),
                    why: why.clone(),
                    floor,
                });
                return not_granted(io, launch, (engine, &mut rec), (&req, opts, env), w, stop);
            }
        };
        rec.admitted(engine, &grant, &req);
        let (first, name) = (grant.arrival_ns, grant.name.clone());
        let stops = reasons.len();
        let mut e = super::run_granted(
            io,
            launch,
            (engine, grant),
            env,
            (opts, asked),
            (&mut rec, stops),
        );
        let killed = e.killed();
        let stop = e.measured.as_mut().filter(|_| killed);
        let Some(stopped) = stop.and_then(|m| m.stopped.take()) else {
            if (!reasons.is_empty() || said && by_memory()) && !e.unlogged {
                summary(io, engine, asked, &e);
            }
            return e.status;
        };
        reasons.push(stopped.why);
        floor = stopped.floor;
        let (why, ask) = (reasons.last().map_or("", String::as_str), ask(floor));
        if opts.no_wait {
            let restart = Some(Stopped {
                command: cmd,
                why: why.to_owned(),
                floor,
            });
            let container = req.real_memory;
            let r = Refusal::NotAdmittedAtOnce { container, restart };
            return support::refusal(io, "run", &r, Some(engine));
        }
        if reasons.len() >= MAX_STOPS as usize {
            let status = support::refusal(io, "run", &Refusal::GaveUp(name), Some(engine));
            for (i, why) in reasons.iter().enumerate() {
                let _ = io.err(&format!("evenkeel: stop {}: {why}", i + 1));
            }
            let _ = io.err(&format!("evenkeel: run {cmd} alone, or narrow it{ask}"));
            return status;
        }
        let back = [ask, " before it comes back"].concat();
        let back = if ask.is_empty() { "" } else { &back };
        let n = reasons.len();
        let _ = io.err(&format!(
            "evenkeel: memory stop {n} of {MAX_STOPS}: {cmd} was stopped ({why}){back}. This is not \
             a failure of its code: it was declared restartable (--restart=yes), so evenkeel runs \
             it again by itself; do not run it again"
        ));
        if asked.source == NeedSource::Learned && n == 1 {
            // A learned need comes back with the label's bursts reserved.
            let runs = engine.store().read_runs_of(&req.label).unwrap_or_default();
            least = runstats::peak_need_of(&runstats::of(&req.label, &runs)).unwrap_or(Mib(0));
        }
        let peak = e.measured.and_then(|m| m.peak.max);
        let need = restart_need(peak, asked.request.need.max(least));
        (req.need, req.restart, req.arrival) = (need.min(Mib(MAX_NEED_MIB)), true, Some(first));
        source = "restart_peak";
    }
}

/// What a wait that gave no grant ends the run of `req` with, after `stop`, the last stop, for a
/// restart: a restart's timeout refuses, and never runs outside the budget. The record writes how
/// the wait ended.
fn not_granted(
    io: &mut Io,
    launch: &mut Launch<'_>,
    (engine, rec): (&Engine, &mut Record<'_>),
    (req, opts, env): (&Request, &RunOpts, &[(OsString, OsString)]),
    w: Waited<'_>,
    stop: Option<Stopped>,
) -> ExitStatus {
    let timeout = opts.timeout.unwrap_or_default();
    let fields = Fields::default();
    let failure = match w {
        Waited::Granted(_) => return ExitStatus::Internal,
        Waited::Interrupted(sig) => {
            if sig == SIGINT {
                let _ = io.err("evenkeel: interrupted while waiting");
            }
            rec.wait_end(Event::Interrupted, fields.with("signal", signal_name(sig)));
            return ExitStatus::ChildSignal(sig);
        }
        Waited::TimedOut => {
            let on = on_timeout(opts.on_timeout);
            rec.wait_end(Event::Timeout, fields.with("on_timeout", on));
            if stop.is_none() && opts.on_timeout == OnTimeout::Run {
                let why = Outside::TimedOut(timeout);
                return failopen::run_outside(io, launch, why, (Some(engine), Some(rec)), req, env);
            }
            Refusal::Timeout(timeout, stop)
        }
        Waited::Refused(Refusal::Strict(e)) => {
            if opts.strict {
                rec.wait_end(Event::Refused, fields.with("reason", "strict"));
            }
            let e = Open::State(e);
            return super::failed(io, launch, opts, e, (Some(engine), Some(rec)), req, env);
        }
        Waited::Refused(Refusal::OtherFormat(n)) => {
            let e = Open::OtherFormat(n);
            return super::failed(io, launch, opts, e, (Some(engine), Some(rec)), req, env);
        }
        Waited::Refused(r) => {
            match r {
                Refusal::Cancelled => rec.wait_end(Event::Cancelled, fields),
                Refusal::NotAdmittedAtOnce { .. } => {
                    rec.wait_end(Event::Refused, fields.with("reason", "no_wait"));
                }
                _ => {}
            }
            r
        }
    };
    support::refusal(io, "run", &failure, Some(engine))
}

/// What the run does around its wait's steps: the record of each, and a restart's own tick.
struct Steps<'r, 'e> {
    rec: &'r mut Record<'e>,
    engine: &'e Engine,
    req: &'r Request,
    source: &'static str,
    opts: &'r RunOpts,
    /// A restart's part in the shared tick.
    tick: Option<Shared<'e>>,
    miss: Option<NestedMiss>,
    /// Set once a waiting line reaches stderr.
    said: &'r mut bool,
}

impl Around for Steps<'_, '_> {
    fn enqueued(&mut self, name: &TicketName) {
        let (engine, why) = (self.engine, (self.source, self.miss));
        self.rec.enqueued(engine, name, self.req, why, self.opts);
    }

    /// A restart takes its part in the tick in a section entry of its own just before each step,
    /// while a hold is live, so that the watch state its step reads is fresh and calm is measured
    /// when no command's run ticks: the step itself does not tick.
    fn before_step(&mut self) {
        if let Some(own) = &mut self.tick {
            own.tick(true);
        }
    }

    fn stepped(&mut self, w: Option<&Waiting>) {
        self.rec.stepped(w.map(|w| w.reason));
    }

    fn line(&mut self, w: &Waiting, snap: Option<&Snapshot>) {
        self.rec.waiting(self.req, w, snap);
        *self.said = true;
    }

    fn would(&mut self, what: &'static str) {
        self.rec.would(what);
    }
}

/// Says what the run of `asked`, ended as `e` after a wait or a stop, peaked at and what its
/// label's next run reserves: its fixed need, or what admission learns from the run log the run's
/// record has just joined. Nothing without a peak or a learned need.
fn summary(io: &mut Io, engine: &Engine, asked: &Asked, e: &Ended) {
    let rss = e.started.and_then(|s| s.1?.max_rss_kib).map(Kib);
    let Some(peak) = e.measured.as_ref().and_then(|m| m.peak.max).max(rss) else {
        return;
    };
    let label = &asked.request.label;
    let next = match asked.source {
        NeedSource::Flag | NeedSource::Pin => Next::Fixed(asked.request.need),
        _ => {
            let runs = engine.store().read_runs_of(label).unwrap_or_default();
            let Some(need) = runstats::need_of(&runstats::of(label, &runs)) else {
                return;
            };
            Next::Learned(need)
        }
    };
    let label = Untrusted::new(label.as_bytes().to_vec());
    let _ = io.err(&summary_line(&label, Mib(peak.0.div_ceil(1024)), next));
}

/// The need of a stopped command coming back: the larger of its `peak` before the stop, rounded
/// up to a whole MiB, and `need`.
fn restart_need(peak: Option<Kib>, need: Mib) -> Mib {
    Mib(peak.map_or(0, |k| k.0.div_ceil(1024))).max(need)
}

/// What a line about a stop at the floor asks of the agent; nothing after a red stop.
fn ask(floor: bool) -> &'static str {
    if floor { FLOOR_ASK } else { "" }
}

/// Where a need came from, as the record names it.
fn source_name(s: NeedSource) -> &'static str {
    match s {
        NeedSource::Flag => "flag",
        NeedSource::Pin => "pin",
        NeedSource::Learned => "learned",
        NeedSource::Container => "container",
        NeedSource::Cold => "cold",
    }
}

#[cfg(test)]
mod tests {
    use super::super::peak::Peak;
    use super::*;

    /// A stopped command comes back with its peak rounded up to a whole MiB, or the need when it
    /// is larger: a 2047.5 MiB peak asks for 2048. Mutation: cut
    /// the peak to whole MiB (it asks for 2047).
    #[test]
    fn a_restart_asks_for_its_peak_rounded_up() {
        let mut p = Peak::default();
        p.listing(Some(Kib(2_096_640)), Kib(0));
        assert_eq!(restart_need(p.max, Mib(1)), Mib(2048));
        assert_eq!(restart_need(Some(Kib(2 << 20)), Mib(1)), Mib(2048));
        assert_eq!(restart_need(p.max, Mib(3000)), Mib(3000));
        assert_eq!(restart_need(None, Mib(5)), Mib(5));
    }
}
