//! `evenkeel run`: the options made into a request, the wait for its grant, then the command
//! inside it.

pub mod child;
pub mod context;
pub mod failopen;
pub mod label;
pub mod ladder;
pub mod line;
pub mod nested;
pub mod peak;
pub mod record;
pub mod request;
pub mod restart;
pub mod signals;
pub mod tick;
pub mod wait;
pub mod watchdog;

use std::ffi::OsString;
use std::os::fd::{AsFd, BorrowedFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use evenkeel_core::config;
use evenkeel_core::engine::Engine;
use evenkeel_core::engine::env::child_env;
use evenkeel_core::engine::errors::{Open, Refusal};
use evenkeel_core::engine::grant::Grant;
use evenkeel_core::engine::nested::{Nested, NestedMiss, decide_nested};
use evenkeel_core::errors::StateError;
use evenkeel_core::hooks;
use evenkeel_core::memsample::{Reading, Sampler};
use evenkeel_core::spare::Spare;
use evenkeel_core::spec::{Pid, ProcRoot, Request, WallNs};
use evenkeel_core::store::Store;
use evenkeel_core::telemetry::{Event, Fields};
use evenkeel_sys::event::EventLoop;
use evenkeel_sys::spawn::{
    Child, free_hold_fd, shield_inherited_hold, stdin_is_foreground_terminal,
};

use crate::cli::{OnTimeout, RunOpts};
use crate::exit::{ExitStatus, Io};
use crate::support::{self, RealClock};
use child::{Launch, STARTED};
use failopen::Outside;
use record::{Ended, Of, Record};
use request::{Asked, NeedSource};
use signals::Place;
use tick::{Attempt, Emit, Tick};

/// The period of a granted run's timer: its command's tree is listed every second.
const LISTING_EVERY: Duration = Duration::from_secs(1);
/// The period of the `live` event of a run outside the budget, which no sample sees.
const LIVE_EVERY: Duration = Duration::from_secs(30);

/// The longest a run in shadow is kept from its command by evenkeel itself.
const SHADOW_BOUND: Duration = Duration::from_secs(3);

/// Runs `opts`. Its first act shields an inherited hold's descriptor, before anything can start
/// a process. It builds the request reading what it needs of the state directory, and decides
/// from its environment whether it runs inside another run's (PROTOCOL.md section 18). Otherwise
/// it opens the state directory, creating what is missing of it, waits for its grant, and runs
/// the command inside it. A refusal is printed in the run's frame and exits 75; a signal that
/// ends the wait exits 128 and its number; a state error without `--strict` runs the command
/// outside the budget.
pub fn run(opts: &RunOpts, io: &mut Io) -> ExitStatus {
    let mut kept = shield_inherited_hold();
    let began = RealClock.now().mono;
    let (marker, env): (Vec<_>, Vec<_>) = std::env::vars_os().partition(|(k, _)| k == STARTED);
    let started = marker.into_iter().map(|(_, v)| v.into()).next_back();
    let paths = config::paths().ok();
    let seen = paths.as_ref().map(|p| Store::open_read_only(&p.state_dir));
    let seen = seen.and_then(Result::ok).flatten();
    let asked = request::request(opts, paths.as_ref(), seen.as_ref(), io);
    let events = match EventLoop::new(&signals::watched()) {
        Ok(events) => events,
        Err(e) => return said(io, &format!("evenkeel: run: cannot watch signals: {e}")),
    };
    let nested = decide_nested(&env, &mut Sampler::new(), seen.as_ref());
    if let Nested::Own { .. } = nested {
        nested::close_inherited(&mut kept);
    }
    let mut launch = Launch {
        argv: &opts.argv,
        oom: !asked.no_restart && opts.restart != Some(false),
        hold_at: free_hold_fd(kept.as_ref().map(|k| k.at)),
        kept: kept.as_ref().map(|k| (k.at, k.fd.as_fd())),
        passes: matches!(nested, Nested::PassThrough { .. }),
        stoppable: asked.stoppable,
        events,
        started,
        began,
    };
    let req = &asked.request;
    let Nested::Own { miss } = nested else {
        return nested::pass_through(io, &mut launch, &nested, (seen.as_ref(), req), &env);
    };
    drop(seen);
    own(io, &mut launch, opts, (&asked, miss), &env)
}

/// The run of `asked` with its own ticket, on the state directory it opens.
fn own(
    io: &mut Io,
    launch: &mut Launch<'_>,
    opts: &RunOpts,
    (asked, miss): (&Asked, Option<NestedMiss>),
    env: &[(OsString, OsString)],
) -> ExitStatus {
    let req = &asked.request;
    let engine = match Engine::open() {
        Ok(engine) => engine,
        Err(e) => return failed(io, launch, opts, e, (None, None), req, env),
    };
    if opts.shadow || engine.config().is_ok_and(|c| c.shadow) {
        let opts = in_shadow(opts);
        launch.stoppable = false;
        return restart::queued(io, launch, &engine, (asked, miss), &opts, env);
    }
    if let Some(Err(s)) = request::over(req, &engine).map(|l| io.err(&l)) {
        return s;
    }
    restart::queued(io, launch, &engine, (asked, miss), opts, env)
}

/// `opts` for a run in shadow: nothing refuses it, nothing stops it, and a queue that cannot be
/// used keeps it for [`SHADOW_BOUND`] at most.
fn in_shadow(opts: &RunOpts) -> RunOpts {
    RunOpts {
        shadow: true,
        timeout: Some(SHADOW_BOUND),
        on_timeout: OnTimeout::Run,
        no_wait: false,
        strict: false,
        ..opts.clone()
    }
}

/// A state error or another format `e` of the run of `req`: under `--strict` a refusal,
/// otherwise the run fails open.
pub(super) fn failed(
    io: &mut Io,
    launch: &mut Launch<'_>,
    opts: &RunOpts,
    e: Open,
    (engine, rec): (Option<&Engine>, Option<&mut Record<'_>>),
    req: &Request,
    env: &[(OsString, OsString)],
) -> ExitStatus {
    if !opts.strict {
        let mut rec = rec;
        let may = ladder::climb(io, &mut launch.events, opts, req, launch.began, &e);
        let lock = match may {
            Ok(lock) => lock,
            Err(stop) => return kept(io, stop, (engine, rec)),
        };
        ladder::count(req, &e);
        let why = Outside::Failed(e);
        let status = failopen::run_outside(io, launch, why, (engine, rec.take()), req, env);
        drop(lock);
        return status;
    }
    let r = match e {
        Open::State(e) => Refusal::Strict(e),
        Open::OtherFormat(n) => Refusal::OtherFormat(n),
    };
    support::refusal(io, "run", &r, engine)
}

/// The end of a run that a broken queue still kept from starting: what stopped its wait.
fn kept(
    io: &mut Io,
    stop: ladder::Stop,
    (engine, rec): (Option<&Engine>, Option<&mut Record<'_>>),
) -> ExitStatus {
    let fields = Fields::default();
    let (event, fields, status) = match stop {
        ladder::Stop::Output(status) => return status,
        ladder::Stop::Signal(sig) => {
            if sig == signals::SIGINT {
                let _ = io.err("evenkeel: interrupted while waiting");
            }
            let fields = fields.with("signal", record::signal_name(sig));
            (Event::Interrupted, fields, ExitStatus::ChildSignal(sig))
        }
        ladder::Stop::Refused(r) => {
            let (event, fields) = match r {
                Refusal::Timeout(..) => (Event::Timeout, fields.with("on_timeout", "fail")),
                _ => (Event::Refused, fields.with("reason", "no_wait")),
            };
            (event, fields, support::refusal(io, "run", &r, engine))
        }
    };
    if let Some(r) = rec {
        r.wait_end(event, fields);
    }
    status
}

/// Runs the command inside the grant of `engine`, with the tick of the run
/// `asked` with `opts` after `stops` memory stops, releases the grant and records the attempt in
/// `rec`, and returns how the command ended. A release that finds the hold's name no longer names
/// its file has written nothing into the state directory as it now exists, and neither does the
/// run, not even its run-log line; the release's other failures leave its hold to reconciliation. A
/// slow run then says why.
pub(super) fn run_granted(
    io: &mut Io,
    launch: &mut Launch<'_>,
    (engine, grant): (&Engine, Grant<'_>),
    inherited: &[(OsString, OsString)],
    (opts, asked): (&RunOpts, &Asked),
    (rec, stops): (&mut Record<'_>, usize),
) -> Ended {
    Spare::beside(&engine.paths().state_dir).queue_works();
    let hold = Some((&grant.name, launch.hold_at));
    let env = child_env(hold, None, rec.on(), inherited);
    let emit = &mut |e, f: Fields| rec.emit(e, &f);
    let attempt = Attempt {
        engine,
        hold: &grant.hold,
        name: &grant.name,
        need: grant.need,
        argv: &opts.argv,
        pinned: matches!(asked.source, NeedSource::Flag | NeedSource::Pin),
        stoppable: launch.stoppable,
        stops: u64::try_from(stops).unwrap_or(u64::MAX),
        stats: &asked.stats,
        emit,
    };
    let mut e = start_ticking(
        io,
        launch,
        &env,
        Some(grant.hold.as_fd()),
        (Some(attempt), None),
    );
    let stopped = e.measured.as_ref().is_some_and(|m| m.stopped.is_some());
    if e.killed() && !stopped {
        let _ = io.err("evenkeel: ended by SIGKILL from outside evenkeel; not restarted");
    }
    let (name, need) = (grant.name.clone(), grant.need);
    if let Err(err @ (StateError::NotLinked { .. } | StateError::OtherInode { .. })) =
        grant.release()
    {
        let line = format!(
            "evenkeel: state error at release: {}; nothing more was written into the state \
             directory, not even the run log",
            err.text()
        );
        let _ = io.err(&line);
        rec.stop();
        e.unlogged = true;
        return e;
    }
    let stops = u32::try_from(stops).unwrap_or(u32::MAX).saturating_add(1);
    let of = Of {
        hold: Some(&name),
        need,
        stops,
        outside: None,
        log: true,
    };
    if let Some(r) = rec.ended(io, &e, of) {
        crate::slow::tell(io, engine.store(), &r);
    }
    e
}

/// Starts the command of `launch` with the environment `env`, the inherited descriptor the run
/// kept and `hold`, with `attempt`, a granted run's, its tick every second
/// while the command runs, or with `live`, a run's outside the budget, its `live` event every 30 s,
/// and returns how the command ended: its own status, or 127, 126 or 70, said, for a command that
/// did not start. A signal that arrived before the start ends the run with 128 and its number, the
/// command not started.
pub(super) fn start_ticking(
    io: &mut Io,
    launch: &mut Launch<'_>,
    env: &[(OsString, OsString)],
    hold: Option<BorrowedFd<'_>>,
    (attempt, live): (Option<Attempt<'_>>, Option<Emit<'_>>),
) -> Ended {
    let ended = |status| Ended {
        status,
        started: None,
        measured: None,
        unlogged: false,
    };
    hooks::point("run.before-start");
    if let Some(sig) = signals::pending(&mut launch.events) {
        return ended(ExitStatus::ChildSignal(sig));
    }
    let place = match launch.passes || stdin_is_foreground_terminal() {
        true => Place::Foreground,
        false if launch.stoppable => Place::Apart,
        false => Place::Beside,
    };
    // The kernel's clock, unshifted: the tree is found by the start time the kernel lists.
    let (started, at) = (WallNs(evenkeel_sys::host::wall_ns()), RealClock.now().mono);
    let child = match child::start(launch, env, hold, place) {
        Ok(child) => child,
        Err(e) => {
            return ended(io.err(&e.notice).map_or_else(|s| s, |()| e.status));
        }
    };
    let mut tick = attempt.and_then(|a| Tick::start(a, &child, started, place));
    let mut live = live.map(|emit| (emit, Sampler::new()));
    let every = if live.is_some() {
        LIVE_EVERY
    } else {
        LISTING_EVERY
    };
    if (tick.is_some() || live.is_some()) && launch.events.arm_timer(every).is_err() {
        (tick, live) = (None, None);
    }
    let on_timer = &mut |c: &Child| match &mut live {
        Some((emit, sampler)) => live_line(emit, sampler, c, started),
        None => second(&mut tick, c, io),
    };
    let status = child::supervise(&child, &mut launch.events, place, on_timer);
    // A restart's wait steps when its ticket is due, not on the attempt's timer.
    let _ = launch.events.disarm_timer();
    let usage = child.try_reap().ok().flatten().map(|(_, u)| u);
    Ended {
        status,
        started: Some((at, usage)),
        measured: tick.map(Tick::ended),
        unlogged: false,
    }
}

/// One second of `tick` while `child` runs. A panic in it is caught here, at the run's
/// boundary: the tick ends, the run says so on `io` and goes on supervising its command.
fn second(tick: &mut Option<Tick<'_>>, child: &Child, io: &mut Io) {
    let Some(t) = tick else {
        return;
    };
    if catch_unwind(AssertUnwindSafe(|| t.second(child, io))).is_err() {
        *tick = None;
        let line =
            "evenkeel: the watchdog stopped on an internal error; the command runs on unwatched";
        let _ = io.err(line);
    }
}

/// Writes the `live` event of a run outside the budget: the footprint of `child`'s tree, started
/// at `started`, at this listing. A listing that fails writes none.
fn live_line(emit: Emit<'_>, sampler: &mut Sampler, child: &Child, started: WallNs) {
    let Some(pid) = Pid::new(i64::from(child.pid())) else {
        return;
    };
    if let Reading::Measured(t) = sampler.tree(ProcRoot {
        pid,
        start: started,
    }) {
        emit(
            Event::Live,
            Fields::default().with("footprint_mib", t.footprint.0),
        );
    }
}

/// Says `line` and ends the run as an internal error.
fn said(io: &mut Io, line: &str) -> ExitStatus {
    io.err(line).map_or_else(|s| s, |()| ExitStatus::Internal)
}
