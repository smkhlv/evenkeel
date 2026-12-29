//! What the commands share: the engine opened or the reason it was not, the one place a refusal
//! is printed, the texts they render from the view model, the waits for a run's answer outside
//! the section, the command's clock, and `git`.

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind::PermissionDenied};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use evenkeel_core::config::Mode;
use evenkeel_core::engine::Engine;
use evenkeel_core::engine::decide::Clock;
use evenkeel_core::engine::errors::{ExitClass, Misuse, Refusal, Verb};
use evenkeel_core::engine::report::{HoldView, SectionInfo, Snapshot, WaitReason, section_info};
use evenkeel_core::engine::tunables::line_s;
use evenkeel_core::errors::StateError;
use evenkeel_core::hooks::realtime_offset_ns;
use evenkeel_core::memsample::Sampler;
use evenkeel_core::spec::{HoldName, HostNs, Mib, MonoNs, Request, TicketId, WallNs, format_mib};
use evenkeel_core::store::side::hold_id;
use evenkeel_core::store::{Ignored, Store};
use evenkeel_core::watch::Level;
use evenkeel_core::wire::admitlock::AdmitLock;
use evenkeel_sys::host;
use evenkeel_sys::spawn::{Exit, Input, Output, capture};

use crate::cli::MOVE_USAGE;
use crate::exit::{ExitStatus, Io};
use crate::text::{duration_text, escaped, label_text, plural};

/// How long a verb waits to enter the admission section, so that a client stopped inside it
/// cannot keep the verb waiting; then it refuses.
pub const CANCEL_WAIT: Duration = Duration::from_secs(1);

/// How long `start` and `trim` wait for the run to answer their request.
pub const ANSWER_WAIT: Duration = Duration::from_secs(8);

/// What a command says after a state error that runs fail open on.
pub const FAILS_OPEN: &str = "runs fail open until it is fixed (`evenkeel doctor` checks it)";

/// More than any output of `git` read here: the longest is a snapshot's list of names left out.
const GIT_MAX: usize = 64 << 20;

/// How often a command looks for a run's answer outside the section.
const ANSWER_POLL: Duration = Duration::from_millis(250);

/// What a wait for a hold's answer saw last: the view of the hold its predicate held for; no
/// such hold in a snapshot; or nothing before its bound.
pub enum Awaited {
    Done(Box<HoldView>),
    Gone,
    GaveUp,
}

/// Opens the state directory for `command` read only, creating nothing: `None` is a machine
/// where nothing has run, which each command says in its own words. Another format opens: a
/// snapshot shows its notice (PROTOCOL.md section 15.2), a reset recreates it, and a verb's write
/// refuses it. A directory that cannot be used is said once on stderr and ends the command: with
/// `strict` as `command`'s refusal (a verb), exit 75; without it as `status` says it, exit 3,
/// since runs fail open while it lasts. A run opens with `Engine::open`, which creates it.
pub fn open_engine(io: &mut Io, command: &str, strict: bool) -> Result<Option<Engine>, ExitStatus> {
    let r = match Engine::open_read_only() {
        Ok(e) => return Ok(e),
        Err(e) => Refusal::Strict(StateError::Unopened(Box::new(e))),
    };
    if strict {
        return Err(refusal(io, command, &r, None));
    }
    let said = io.err(&format!("evenkeel: {command}: {}; {FAILS_OPEN}", r.text()));
    Err(said.err().unwrap_or(ExitStatus::Degraded))
}

/// Prints `line` on stdout and ends the command with 0.
pub fn said(io: &mut Io, line: &str) -> ExitStatus {
    io.out(line).map_or_else(|s| s, |()| ExitStatus::Ok)
}

/// Says on stderr what `cmd` could not read; the command exits 1.
pub fn problem(io: &mut Io, cmd: &str, text: &str) -> ExitStatus {
    let said = io.err(&format!("evenkeel: {cmd}: {text}"));
    said.map_or_else(|s| s, |()| ExitStatus::Problem)
}

/// Why a waiter asking `req` waits, for a person, from `snap`, in this order: who keeps the queue to
/// itself, then the room it lacks while a hold is live, then the memory level that holds admissions,
/// then a restart's wait for calm; empty when none applies. A quiet window (`r`) says until whose end
/// instead, and a held lock by whom. Under the slots rule only a run kept for its memory gives the
/// figures: one that has others ahead of it says nothing beside its position.
pub fn reason_text(r: &WaitReason, snap: &Snapshot, req: &Request) -> String {
    let stuck = stuck_text(&snap.section, snap.now.wall);
    if let (WaitReason::SectionBusy, Some(why)) = (r, stuck) {
        return why;
    }
    match r {
        WaitReason::MemoryRefresh => return "waiting for a fresh memory reading".into(),
        WaitReason::Quiet => {
            let until = Some(quiet_labels(snap)).filter(|q| !q.is_empty());
            let until = until.unwrap_or_else(|| "a quiet job ends".into());
            return format!("a quiet window is open: no job starts until {until}");
        }
        WaitReason::LockHeld => {
            let by = snap.lock_holder(&req.locks).map(|(lock, h)| {
                let (label, pid) = (label_text(h.label.as_bytes()), h.pid.get());
                let held = duration_text(since(snap.now.wall, h.start_ns));
                format!("{label} pid {pid} has the lock {lock} ({held})")
            });
            return by.unwrap_or_default();
        }
        WaitReason::Pressure => return "the machine's memory pressure is critical".into(),
        WaitReason::SlotsFull => return slots_text(snap).unwrap_or_default(),
        WaitReason::BehindHead | WaitReason::BehindTicket | WaitReason::SectionBusy
            if snap.slots().is_some() =>
        {
            return String::new();
        }
        _ => {}
    }
    let mem = snap.mem.as_ref();
    let room = mem.and_then(|m| if req.real_memory { m.real_room } else { m.room });
    let free = room.map(|r| Mib(u64::try_from(r).unwrap_or(0)));
    let w = &snap.watch;
    match free {
        Some(free) if !snap.holds.is_empty() && req.need.0 > free.0 => {
            format!("needs {}, {} free", format_mib(req.need), format_mib(free))
        }
        _ if w.fresh && w.level >= Level::Yellow => format!("memory is {}", w.level.name()),
        _ if req.restart => {
            "a stopped command restarts when memory has been calm for a while".into()
        }
        _ => String::new(),
    }
}

/// Under the slots rule, `2 of 2 slots are taken`.
pub fn slots_text(snap: &Snapshot) -> Option<String> {
    let (taken, of) = snap.slots()?;
    let are = plural(usize::try_from(of).unwrap_or(0), "slot is", "slots are");
    Some(format!("{taken} of {of} {are} taken"))
}

/// What a hold reserves, for a person: `mem 3 GiB`, or `unbudgeted` for a run outside the budget.
pub fn hold_need_text(h: &HoldView) -> String {
    match h.reserved {
        Mib(0) => "unbudgeted".into(),
        n => format!("mem {}", format_mib(n)),
    }
}

/// The live holds that keep others waiting: under the slots rule those that take a slot, which a
/// light run and one whose command has ended do not.
pub fn holding(snap: &Snapshot) -> Vec<&HoldView> {
    let slots = snap.slots().is_some();
    let holds = snap.holds.iter();
    holds
        .filter(|h| !slots || !(h.light || h.child_exited))
        .collect()
}

/// The holders of a waiting line at `now`: `; holders: gate pid 4711 mem 3 GiB (3m12s), …`, or
/// empty without holders.
pub fn holders_text(holds: &[&HoldView], now: WallNs) -> String {
    let each = holds.iter().map(|h| {
        let held = duration_text(since(now, h.start_ns));
        let (label, pid) = (label_text(h.label.as_bytes()), h.pid.get());
        format!("{label} pid {pid} {} ({held})", hold_need_text(h))
    });
    let each: Vec<String> = each.collect();
    let each = (!each.is_empty()).then(|| format!("; holders: {}", each.join(", ")));
    each.unwrap_or_default()
}

/// The admission section from `admit.lock`'s informational body, which may be stale, at `now`:
/// `free`, or `held by pid 4711 for 3s (as recorded in admit.lock)`.
pub fn section_holder_text(s: &SectionInfo, now: WallNs) -> String {
    let recorded = s.recorded.as_ref().filter(|a| a.pid != 0);
    match recorded {
        _ if !s.held => "free".into(),
        Some(&AdmitLock { pid, .. }) if !alive(pid) => {
            format!("held; holder unknown (last recorded pid {pid} has exited)")
        }
        Some(&AdmitLock { pid, entered_ns }) => {
            let held = (entered_ns.0 != 0).then(|| since(now, entered_ns));
            let held = duration_text(held.unwrap_or_default());
            format!("held by pid {pid} for {held} (as recorded in admit.lock)")
        }
        None => "held (the holder is not recorded)".into(),
    }
}

/// How long a client is in the admission section before that is said: one that works is out again in
/// milliseconds, and one that is stopped there keeps everybody waiting.
pub fn held_long() -> Duration {
    Duration::from_secs(line_s().min(10))
}

/// That the process which `admit.lock` names has been in the section for [`held_long`] at `now`, and
/// what to do about it.
pub fn stuck_text(s: &SectionInfo, now: WallNs) -> Option<String> {
    let there = |a: &&AdmitLock| s.held && a.pid != 0 && a.entered_ns.0 != 0 && alive(a.pid);
    let &AdmitLock { pid, entered_ns } = s.recorded.as_ref().filter(there)?;
    let held = since(now, entered_ns);
    (held >= held_long()).then(|| {
        let held = duration_text(held);
        format!(
            "pid {pid} has kept the queue to itself for {held}; if it was stopped, `kill -CONT \
             {pid}` lets it go on"
        )
    })
}

/// That a process keeps the section which `admit.lock` does not name, and how to find it. A client
/// writes itself there as soon as it is in, so two looks are enough.
pub fn nameless_text(store: &Store) -> Option<String> {
    let named = |s: &SectionInfo| {
        s.recorded
            .as_ref()
            .is_some_and(|a| a.pid != 0 && alive(a.pid))
    };
    let nameless = || section_info(store).is_ok_and(|s| s.held && !named(&s));
    let kept = nameless() && {
        std::thread::sleep(Duration::from_millis(300));
        nameless()
    };
    kept.then(|| {
        let lock = store.path().join("admit.lock");
        let lock = escaped(quoted(lock.as_os_str().as_bytes()));
        format!("a process that is no evenkeel keeps the queue to itself; `lsof {lock}` names it")
    })
}

/// The file of `hold` in the state directory `dir`, as one word for a shell and safe to print.
pub fn hold_file(dir: &Path, hold: &HoldName) -> String {
    let file = dir.join("holds").join(hold.format().unwrap_or_default());
    escaped(quoted(file.as_os_str().as_bytes()))
}

/// `path` as one word for a shell. No backslash: the terminal's escaping would double it.
pub fn quoted(path: &[u8]) -> String {
    let path = String::from_utf8_lossy(path).replace('\'', r#"'"'"'"#);
    format!("'{path}'")
}

/// Whether the process `pid` exists: it can be read, or it is another user's.
fn alive(pid: i64) -> bool {
    let pid = i32::try_from(pid).ok().filter(|&p| p > 0);
    let read = pid.map(evenkeel_sys::proc::proc_usage);
    read.is_some_and(|r| r.map_or_else(|e| e.kind() == PermissionDenied, |_| true))
}

/// The time from `then` to `now`, never below 0.
pub fn since(now: WallNs, then: WallNs) -> Duration {
    Duration::from_nanos(u64::try_from(now.0.saturating_sub(then.0)).unwrap_or(0))
}

/// The entries ignored per directory of the layout, `queue 1, holds 2`, leaving out a directory
/// with none; empty when nothing was ignored.
pub fn ignored_text(i: &Ignored) -> String {
    let dirs = ["queue", "holds", "cancel", "start", "order"];
    let counts = [i.queue, i.holds, i.cancel, i.start, i.order];
    let each = dirs.iter().zip(counts).filter(|(_, n)| *n > 0);
    let each: Vec<String> = each.map(|(dir, n)| format!("{dir} {n}")).collect();
    each.join(", ")
}

/// The live quiet holds by label, `check ends` or `check and e2e end`; empty when none is.
pub fn quiet_labels(snap: &Snapshot) -> String {
    let quiet = snap.holds.iter().filter(|h| h.quiet);
    let labels: Vec<String> = quiet.map(|h| label_text(h.label.as_bytes())).collect();
    match labels.as_slice() {
        [] => String::new(),
        [one] => format!("{one} ends"),
        [first @ .., last] => format!("{} and {last} end", first.join(", ")),
    }
}

/// The mode `m` while this machine's override sets it, with `configured` the configuration's
/// own mode (`WatchView::configured`): switched by hand, which lasts until switched back. The
/// configuration's mode and the default (`None`) say nothing.
pub fn mode_text(m: Mode, configured: Option<Mode>) -> String {
    let m = m.name();
    let text = configured.map(|c| {
        format!(
            "{m} mode switched by hand until switched back, the configuration says {} \
             (`evenkeel watch config` returns to it)",
            c.name()
        )
    });
    text.unwrap_or_default()
}

/// The command for a message: escaped for a terminal, cut at 200 characters, between backquotes.
pub fn command_text(argv: &[OsString]) -> String {
    let words: Vec<&[u8]> = argv.iter().map(|a| a.as_bytes()).collect();
    let text = escaped(words.join(&b' '));
    let mut cut: String = text.chars().take(200).collect();
    if text.chars().nth(200).is_some() {
        cut.push_str("...");
    }
    format!("`{cut}`")
}

/// The ids of the live tickets `snap` lists.
pub fn waiting_tickets(snap: &Snapshot) -> Vec<TicketId> {
    let live = snap.tickets.iter().filter(|t| t.position > 0);
    live.map(|t| t.name.id).collect()
}

/// Prints the refusal `r` of `command` on stderr, once, in that command's frame, and returns its
/// exit status. A held section names its holder from a snapshot of `engine` read now, a run refused
/// at once names the holders, and a move next to itself shows the usage.
pub fn refusal(io: &mut Io, command: &str, r: &Refusal, engine: Option<&Engine>) -> ExitStatus {
    use Refusal::*;
    let text = r.text();
    let refused = |t: &str| format!("evenkeel: {command} refused: {t}");
    let now = RealClock.now();
    let read = |sampler: Option<&mut Sampler>| engine?.snapshot(sampler, || RealClock.now()).ok();
    let line = match r {
        Usage(Misuse::NextToItself) => format!("evenkeel: {text}\n{MOVE_USAGE}"),
        Usage(_)
        | Timeout(..)
        | Cancelled
        | GaveUp(_)
        | NotAdmittedAtOnce {
            restart: Some(_), ..
        } => format!("evenkeel: {text}"),
        NotAdmittedAtOnce { container, .. } => {
            // A container request waits on no hold, so its holders are not listed.
            let tail = read(Some(&mut Sampler::new())).map_or_else(String::new, |s| {
                let holds = if *container { Vec::new() } else { holding(&s) };
                let pid = s.section.recorded.map(|a| a.pid).filter(|&p| p != 0);
                let by = pid.map_or_else(String::new, |p| format!(" by pid {p}"));
                let held = format!("; the admission section is held{by}");
                let holders = holders_text(&holds, s.now.wall);
                holders + if s.section.held { &held } else { "" }
            });
            format!("evenkeel: {text}{tail}")
        }
        // A run says "state error" before the system's error too.
        Strict(e) if command == "run" => {
            format!("evenkeel: state error: {}; refusing (--strict)", e.text())
        }
        OtherFormat(_) if command == "run" => format!("evenkeel: {text}; refusing (--strict)"),
        Strict(_) | OtherFormat(_) | Live { .. } => refused(&text),
        SectionHeld if command == "doctor --reset" => {
            let section = read(None).map(|s| s.section).filter(|s| s.held);
            let recorded = section.and_then(|s| s.recorded);
            let pid = recorded.map(|a| a.pid).filter(|&p| p != 0);
            let pid = pid.map_or_else(String::new, |p| format!(" (admit.lock records pid {p})"));
            let why = format!("another client is inside the admission section{pid}");
            refused(&why)
        }
        SectionHeld => {
            let section = read(None).map(|s| s.section).filter(|s| s.held);
            let holder = section.map_or_else(String::new, |s| {
                format!("; it is {}", section_holder_text(&s, now.wall))
            });
            let waited = duration_text(CANCEL_WAIT);
            let nothing = nothing_done(command);
            refused(&format!("{text} for {waited}{holder}; {nothing}"))
        }
        NoSuchHold {
            verb: Verb::Stop, ..
        }
        | NotStoppable(..)
        | ListingFailed(_)
        | PidReused(..)
        | SignalFailed(..) => refused(&format!("{text}; nothing was sent")),
        NoSuchTicket { .. }
        | Ambiguous { .. }
        | NotLive(_)
        | NoMark(_)
        | NoSuchHold { .. }
        | CommandExited(_)
        | NotQuiet(..)
        | DoctorState(_) => format!("evenkeel: {command}: {text}"),
    };
    let status = match r.exit() {
        ExitClass::Usage => ExitStatus::Usage,
        ExitClass::Refusal => ExitStatus::Refusal,
        ExitClass::Problem => ExitStatus::Problem,
    };
    io.err(&line).map_or_else(|s| s, |()| status)
}

/// What a verb whose section stayed held left undone.
fn nothing_done(command: &str) -> &'static str {
    match command.split(' ').next() {
        Some("cancel") => "no cancel request was published",
        Some("start") => "no start request was published",
        Some("move") => "nothing was moved",
        Some("trim") => "no request was written",
        Some("watch") => "the mode was not changed",
        _ => "nothing was changed",
    }
}

/// Looks for `hold` outside the section every 0.25 s, up to `bound`, until `done` holds for its
/// view or a snapshot no longer shows it; a snapshot that fails is read again.
pub fn await_hold(
    engine: &Engine,
    hold: &HoldName,
    bound: Duration,
    done: impl Fn(&HoldView) -> bool,
) -> Awaited {
    let (mut sampler, id) = (Sampler::new(), hold_id(hold));
    let seen = poll(bound, |_| {
        let snap = engine
            .snapshot(Some(&mut sampler), || RealClock.now())
            .ok()?;
        let mut holds = snap.holds.into_iter();
        match holds.find(|h| id.is_some() && hold_id(&h.name) == id) {
            None => Some(Awaited::Gone),
            Some(h) if done(&h) => Some(Awaited::Done(Box::new(h))),
            Some(_) => None,
        }
    });
    seen.unwrap_or(Awaited::GaveUp)
}

/// Whether the ticket `id` left the queue within `bound`, looking outside the section every
/// 0.25 s; a snapshot that fails is read again.
pub fn await_ticket_gone(engine: &Engine, id: &TicketId, bound: Duration) -> bool {
    let gone = poll(bound, |now| {
        let snap = engine.snapshot(None, || now).ok()?;
        (!waiting_tickets(&snap).contains(id)).then_some(())
    });
    gone.is_some()
}

/// Calls `look` with the clock every 0.25 s until it answers, up to `bound` after the first look.
fn poll<T>(bound: Duration, mut look: impl FnMut(Clock) -> Option<T>) -> Option<T> {
    let (clock, start) = (RealClock, RealClock.now().mono);
    loop {
        let now = clock.now();
        let waited = Duration::from_nanos(now.mono.0.saturating_sub(start.0));
        match (look(now), bound.saturating_sub(waited)) {
            (Some(seen), _) => return Some(seen),
            (None, Duration::ZERO) => return None,
            (None, left) => std::thread::sleep(ANSWER_POLL.min(left)),
        }
    }
}

/// The command's clock: the only reader of the real clocks above the engine.
pub struct RealClock;

impl RealClock {
    /// The wall clock (shifted by the test hook's offset in a test build, as the store's is), the
    /// monotonic clock and the host clock, each read once.
    pub fn now(&self) -> Clock {
        let wall = host::wall_ns().saturating_add(realtime_offset_ns());
        Clock {
            wall: WallNs(wall),
            mono: MonoNs(host::mono_ns()),
            host: HostNs(host::host_clock_ns()),
        }
    }
}

/// `git <-C or --git-dir> <path> <args>` to its end within `deadline`, with this process's
/// environment and `env`, its stdin and stdout as `io` says: its stdout when it exits 0, else its
/// stderr as the error. A `git` found through a relative or empty `PATH` entry is not run.
pub fn git(
    at: (&str, &Path),
    args: &[&str],
    env: &[(&str, &OsStr)],
    (input, output): (Input<'_>, Output<'_>),
    deadline: Duration,
) -> io::Result<Vec<u8>> {
    let mut argv: Vec<OsString> = vec![at.0.into(), at.1.into()];
    argv.extend(args.iter().map(OsString::from));
    let mut all: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    all.extend(env.iter().map(|(n, v)| (n.into(), v.into())));
    let got = capture(
        OsStr::new("git"),
        &argv,
        &all,
        input,
        output,
        deadline,
        GIT_MAX,
    )?;
    match got.exit {
        Exit::Code(0) => Ok(got.stdout),
        _ => Err(io::Error::other(format!(
            "git: {}",
            String::from_utf8_lossy(&got.stderr).trim()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use evenkeel_core::config::{Rule, Slots};
    use evenkeel_core::engine::cancel::TicketRef;
    use evenkeel_core::engine::errors::{LiveJob, Misuse, Stopped};
    use evenkeel_core::engine::report::{MemView, WatchView};
    use evenkeel_core::errors::{Op, StateError};
    use evenkeel_core::spec::{Label, Locks, Pid, Untrusted};
    use evenkeel_core::store::format::FormatState;
    use evenkeel_core::store::r#gen::Gen;
    use evenkeel_core::store::holds::LiveHold;

    use super::*;
    use crate::exit::tests::captured;

    const NOW: i64 = 1_791_720_600_000_000_000;
    const S: i64 = 1_000_000_000;

    fn label(l: &[u8]) -> Label {
        Label::new(l.to_vec()).unwrap()
    }

    fn hold(label_: &str, pid: i64, held_s: i64, reserved: u64, quiet: bool) -> HoldView {
        let (pid, start) = (Pid::new(pid).unwrap(), WallNs(NOW - held_s * S));
        HoldView {
            name: HoldName::new(start, pid, 2, &label(b"x")).unwrap(),
            label: Untrusted::new(label_.as_bytes().to_vec()),
            pid,
            start_ns: start,
            arrival_ns: None,
            reserved: Mib(reserved),
            asked: Mib(reserved),
            target: None,
            footprint: None,
            typical_s: None,
            left_s: None,
            stops: 0,
            sampled_ns: None,
            measured: false,
            follows: false,
            trimmed: false,
            forced: false,
            stoppable: false,
            container: false,
            quiet,
            no_stop: false,
            child_exited: false,
            owner_exited: None,
            no_cpu_s: 0,
            light: false,
            locks: Locks::default(),
        }
    }

    /// A snapshot with `holds`, the rooms `(room, real_room)` when the headroom is known, and a
    /// sample at `level`, fresh or not.
    fn snap(
        holds: Vec<HoldView>,
        rooms: Option<(i64, i64)>,
        level: Level,
        fresh: bool,
    ) -> Snapshot {
        let (wall, zero) = (WallNs(NOW), Mib(0));
        let mem = rooms.map(|(room, real)| MemView {
            reserved: zero,
            reserve: zero,
            reserve_pct: 0,
            total: Mib(8192),
            headroom: Some(zero),
            room: Some(room),
            real_room: Some(real),
            outside: None,
        });
        let watch = WatchView {
            level,
            sampled_ns: wall,
            fresh,
            mode: Mode::Enforce,
            ..WatchView::default()
        };
        let r#gen = Gen {
            n: 1,
            reconciled_ns: wall,
        };
        Snapshot {
            r#gen,
            mem,
            watch,
            holds,
            rule: Rule::Memory,
            ..Snapshot::empty(FormatState::Ours, RealClock.now())
        }
    }

    fn request(need: u64, restart: bool, real_memory: bool) -> Request {
        let (need, label, typical_s) = (Mib(need), label(b"r"), 0);
        Request {
            need,
            label,
            restart,
            real_memory,
            typical_s,
            arrival: None,
            light: false,
            locks: Locks::default(),
        }
    }

    /// What each text said for the rows of `each_shared_text`, one per line.
    const TEXTS: &str = "\
needs 2.4 GiB, 1.1 GiB free
memory is yellow
a stopped command restarts when memory has been calm for a while


memory is yellow
needs 1 MiB, 0 MiB free
needs 1 MiB, 0 MiB free

check ends | a quiet window is open: no job starts until check ends
 | a quiet window is open: no job starts until a quiet job ends
check, e\\x1b[2J and (no label) end | a quiet window is open: no job starts until check, e\\x1b[2J and (no label) end
; holders: go test@repo pid 4711 mem 2 GiB (3m12s), (no label) pid 4712 unbudgeted (5s), x\\x1b[2J pid 9 mem 1 MiB (0s)

free
held by pid ME for 3s (as recorded in admit.lock)
held by pid ME for 0s (as recorded in admit.lock)
held; holder unknown (last recorded pid 2147483647 has exited)
held (the holder is not recorded)
held (the holder is not recorded)
queue 1, holds 2, order 3

observe mode switched by hand until switched back, the configuration says enforce (`evenkeel watch config` returns to it)

`go test ./...`
`printf \\x1b[2J`
";

    /// Each shared text: the wait's reason in its order (the room first, then the level, then a
    /// restart's calm), the quiet window's holders, the holders of a
    /// waiting line with each hold's need, the section's holder, the ignored entries, the mode's
    /// source and a command cut at 200 characters, every label escaped. Mutation: print a label
    /// without the escaper, and the label rows redden.
    #[test]
    fn each_shared_text() {
        let why = |rooms, level, fresh, need, restart, real| {
            let snap = snap(vec![hold("a", 4711, 192, 1024, false)], rooms, level, fresh);
            reason_text(&WaitReason::RoomShort, &snap, &request(need, restart, real))
        };
        let quiet = |labels: &[&str]| {
            let quiet = labels.iter().map(|l| hold(l, 7, 1, 1, true));
            let holds = quiet.chain([hold("loud", 8, 1, 1, false)]).collect();
            let snap = snap(holds, None, Level::Green, false);
            let why = reason_text(&WaitReason::Quiet, &snap, &request(1, false, false));
            format!("{} | {why}", quiet_labels(&snap))
        };
        let me = i64::from(std::process::id());
        let section = |held, rec: Option<(i64, WallNs)>| {
            let recorded = rec.map(|(pid, entered_ns)| AdmitLock { pid, entered_ns });
            section_holder_text(&SectionInfo { held, recorded }, WallNs(NOW))
        };
        let command = |a: &[&str]| command_text(&a.iter().map(OsString::from).collect::<Vec<_>>());
        let (yellow, green, red) = (Level::Yellow, Level::Green, Level::Red);
        let (room, short) = (Some((1126, 1126)), Some((-5, 512)));
        let holds = [
            hold("go test@repo", 4711, 192, 2048, false),
            hold("", 4712, 5, 0, false),
            hold("x\x1b[2J", 9, 0, 1, false),
        ];
        let mut ignored = Ignored::default();
        (ignored.queue, ignored.holds, ignored.order) = (1, 2, 3);
        let got = [
            why(room, yellow, true, 2458, false, false),
            why(room, yellow, true, 512, false, false),
            why(room, green, true, 512, true, false),
            why(room, red, false, 512, false, false),
            why(short, green, false, 1, false, true),
            why(short, yellow, true, 1, false, true),
            why(short, green, false, 1, false, false),
            why(Some((0, 0)), green, false, 1, false, true),
            why(None, green, false, 1, false, true),
            quiet(&["check"]),
            quiet(&[]),
            quiet(&["check", "e\x1b[2J", ""]),
            holders_text(&holds.iter().collect::<Vec<_>>(), WallNs(NOW)),
            holders_text(&[], WallNs(NOW)),
            section(false, Some((me, WallNs(NOW)))),
            section(true, Some((me, WallNs(NOW - 3 * S)))),
            section(true, Some((me, WallNs(0)))),
            section(true, Some((i64::from(i32::MAX), WallNs(NOW)))),
            section(true, Some((0, WallNs(NOW)))),
            section(true, None),
            ignored_text(&ignored),
            ignored_text(&Ignored::default()),
            mode_text(Mode::Observe, Some(Mode::Enforce)),
            mode_text(Mode::Enforce, None),
            command(&["go", "test", "./..."]),
            command(&["printf", "\x1b[2J"]),
        ];
        let got = got.join("\n").replace(&format!("pid {me} "), "pid ME ");
        assert_eq!(got + "\n", TEXTS);
        let long = "a".repeat(300);
        assert_eq!(command(&[&long]), format!("`{}...`", &long[..200]));
    }

    /// Why a run waits under the slots rule and for a lock: how many slots are taken, who has the
    /// lock, that the pressure is critical; nothing beside its position when others are ahead, and
    /// the memory rule's figures only for a run kept for its memory. Mutation: give the figures
    /// whatever the reason, and the row behind the head reads `needs 2 GiB, 1 GiB free`.
    #[test]
    fn why_a_run_waits_for_a_slot_or_a_lock() {
        let mut busy = hold("ios\x1b[2J", 4711, 192, 2048, false);
        busy.locks = Locks::parse("phone,sim").unwrap();
        let rooms = Some((1024, 1024));
        let mut s = snap(vec![busy], rooms, Level::Green, false);
        s.rule = Rule::Slots(Slots::default());
        s.now.wall = WallNs(NOW);
        let live = |pid: i64| {
            let (pid, start) = (Pid::new(pid).unwrap(), WallNs(1));
            let name = HoldName::new(start, pid, 1, &label(b"x")).unwrap();
            LiveHold { name, body: None }
        };
        s.live = vec![live(1), live(2)];
        let mut req = request(2048, false, false);
        req.locks = Locks::parse("sim,stack").unwrap();
        use WaitReason::*;
        let each = [
            SlotsFull,
            LockHeld,
            Pressure,
            BehindHead,
            BehindTicket,
            RoomShort,
        ];
        let got = each.map(|why| reason_text(&why, &s, &req)).join("\n");
        let want = "2 of 2 slots are taken\n\
                    ios\\x1b[2J pid 4711 has the lock sim (3m12s)\n\
                    the machine's memory pressure is critical\n\n\n\
                    needs 2 GiB, 1 GiB free";
        assert_eq!(got, want);
        s.rule = Rule::Slots(Slots {
            heavy: 1,
            ..Slots::default()
        });
        assert_eq!(slots_text(&s).unwrap(), "2 of 1 slot is taken");
        s.rule = Rule::Memory;
        assert_eq!(slots_text(&s), None);
        assert_eq!(
            reason_text(&BehindHead, &s, &req),
            "needs 2 GiB, 1 GiB free"
        );
    }

    /// The line each refusal prints, after its exit status, for the command before it; `ID`, `ID2`
    /// and `HOLD` are the ids of the table's ticket and hold.
    const REFUSALS: &str = "\
75 run: evenkeel: not admitted at once (--no-wait)
75 run: evenkeel: not admitted within 1s (--timeout); refusing
75 run: evenkeel: not admitted within 1m30.5s (--timeout); refusing
75 run: evenkeel: not admitted within 1h0m0s (--timeout); refusing
75 run: evenkeel: not admitted within 250ms (--timeout); refusing
75 run: evenkeel: `make` was stopped for memory (swap room under the floor, at 1 GiB) and not restarted because of --no-wait; the whole machine ran out of memory (swap nearly full); free memory outside evenkeel (close something)
75 run: evenkeel: `make` was stopped for memory (swap room under the floor, at 1 GiB) and not restarted: the run's --timeout of 5s ran out; the whole machine ran out of memory (swap nearly full); free memory outside evenkeel (close something)
75 run: evenkeel: `make` was stopped for memory (red) and not restarted because of --no-wait
75 run: evenkeel: the request was cancelled
75 run: evenkeel: state error: mkdir /s: gone; refusing (--strict)
75 run: evenkeel: state error: open /s/queue: permission denied; refusing (--strict)
75 run: evenkeel: state format 9 is not supported; run evenkeel doctor --reset; refusing (--strict)
75 run: evenkeel: gave up after 3 memory stops (run HOLD-a_b)
75 cancel: evenkeel: cancel refused: state format 9 is not supported; run evenkeel doctor --reset
75 cancel: evenkeel: cancel refused: state error: mkdir /s: gone
75 cancel: evenkeel: cancel refused: open /s/queue: permission denied
75 stop: evenkeel: stop refused: state error: /s is group- or world-writable (mode 0770)
75 cancel: evenkeel: cancel refused: state error: /s/x\\ny\\x1b[31m is not a directory (----------)
75 cancel: evenkeel: cancel: no waiting ticket has the label x
75 cancel: evenkeel: cancel refused: open /s/holds: permission denied
75 cancel: evenkeel: cancel refused: evenkeel state error: /s/queue is a symlink
75 cancel: evenkeel: cancel refused: rename /s/cancel/x: no space left on device
75 move: evenkeel: move refused: write /s/order/x: no space left on device
75 quiet: evenkeel: quiet refused: EIO
75 cancel: evenkeel: cancel refused: the admission section stayed held for 1s; no cancel request was published
75 quiet --off: evenkeel: quiet --off refused: the admission section stayed held for 1s; nothing was changed
75 watch: evenkeel: watch refused: the admission section stayed held for 1s; the mode was not changed
75 cancel: evenkeel: cancel: no waiting ticket ID (it was admitted, withdrawn or removed)
75 start: evenkeel: start: no waiting ticket has the label ci\\x1b[2J
75 move: evenkeel: move: ticket ID or the one it is placed by is not waiting (admitted, withdrawn or removed)
75 cancel: evenkeel: cancel: 2 waiting tickets have the label twin; cancel one by id: ID, ID2
75 move: evenkeel: move: 2 waiting tickets have the label t\\x1b[2J; move one by id: ID, ID2
75 quiet: evenkeel: quiet: no live ticket or hold ID (it ended, or was cancelled or removed)
75 quiet --off: evenkeel: quiet --off: ID carries no such mark, and no live hold of its run does
75 trim: evenkeel: trim: no live hold HOLD (it has ended, or the id is not a hold's)
75 trim: evenkeel: trim: the command of exited has exited; its run is releasing the hold
75 trim: evenkeel: trim: the command of (no label) has exited; its run is releasing the hold
75 stop: evenkeel: stop refused: hold HOLD: no such live hold; `evenkeel cancel` ends a run that still waits; nothing was sent
75 stop: evenkeel: stop refused: hold HOLD: its command has exited; nothing was sent
75 stop: evenkeel: stop refused: hold HOLD: not known to be the run's process: the process table cannot be read; nothing was sent
75 stop: evenkeel: stop refused: hold HOLD: not known to be the run's process: pid 4711 is gone or started after the hold; `evenkeel doctor` tells how to find what it left; nothing was sent
75 stop: evenkeel: stop refused: hold HOLD: no such process; nothing was sent
75 stop: evenkeel: stop refused: hold HOLD: operation not permitted; nothing was sent
75 doctor --reset: evenkeel: doctor --reset refused: 1 live hold (pid 4711, hold:three); 2 live tickets (pid 7, ci:o-r\\x1b[2J, pid 8)
75 doctor --reset: evenkeel: doctor --reset refused: 1 live ticket (pid 7, a)
75 doctor --reset: evenkeel: doctor --reset refused: another client is inside the admission section
1 doctor --reset: evenkeel: doctor --reset: state error: mkdir /s: gone
1 doctor --reset: evenkeel: doctor --reset: open /s/queue: permission denied
1 doctor --clear: evenkeel: doctor --clear: open /s/gen: permission denied
64 trim: evenkeel: trim --to: at most the 2 GiB it asked for
64 move: evenkeel: move: a ticket cannot be moved next to itself
MOVE_USAGE
";

    /// Every refusal, one row each, prints once its line for that command, naming every subject it
    /// names (the verb, the label, the ids), its labels escaped, with PROTOCOL.md section 19's
    /// status: 75, a usage error 64 and doctor's problem 1, through the refusal's text and exit
    /// class. Mutations: give every command cancel's tail for a held section, and the quiet row
    /// reddens; print a label without the escaper, and the label rows redden; drop the label from
    /// an ambiguous label's text, and its rows redden; say `state error: ` before an entry that
    /// cannot be opened, and its verb and doctor rows redden.
    #[test]
    fn each_refusal_prints_its_line_once() {
        use Refusal::*;
        let (pid, mut lines) = (Pid::new(4711).unwrap(), String::new());
        let id =
            |n| TicketId::parse(format!("01791720600000000000-0000004711-00000{n}").as_bytes());
        let (id, id2) = (id(1).unwrap(), id(2).unwrap());
        let label = |l: &[u8]| Label::new(l.to_vec()).unwrap();
        let h = || HoldName::new(WallNs(NOW), pid, 3, &label(b"a b")).unwrap();
        let gone = || StateError::Unopened(Box::new(Op::Mkdir.at("/s".as_ref(), "gone")));
        // What the store gives for an entry it cannot open, and for a directory open to others.
        let denied = |p: &str| Op::Open.at(p.as_ref(), "permission denied");
        let open = || {
            let (path, mode) = (b"/s".to_vec(), 0o770);
            StateError::Unopened(Box::new(StateError::Mode { path, mode }))
        };
        let not_dir = || {
            let (path, mode) = (b"/s/x\ny\x1b[31m".to_vec(), 0o100_600);
            let e = StateError::WrongType {
                path,
                want_dir: true,
                mode,
            };
            StateError::Unopened(Box::new(e))
        };
        let symlink = || StateError::Symlink {
            path: b"/s/queue".to_vec(),
        };
        let failed =
            |op: Op, p: &str, errno| op.at(p.as_ref(), std::io::Error::from_raw_os_error(errno));
        let job = |pid, l: &[u8]| LiveJob {
            pid: Pid::new(pid).unwrap(),
            label: Untrusted::new(l.to_vec()),
        };
        use Verb::{Cancel as C, Move as M};
        let (none, no_hold) = (
            |verb, target| NoSuchTicket { verb, target },
            |verb| NoSuchHold { verb, hold: h() },
        );
        let twins = |verb, l: &[u8]| Ambiguous {
            verb,
            label: label(l),
            ids: vec![id, id2],
        };
        let live = |holds, tickets| Live { holds, tickets };
        let at_once = |restart| NotAdmittedAtOnce {
            container: false,
            restart,
        };
        let floor = "swap room under the floor, at 1 GiB";
        let stopped = |why: &str, floor| {
            let (command, why) = ("`make`".to_owned(), why.to_owned());
            Some(Stopped {
                command,
                why,
                floor,
            })
        };
        let (ms, s) = (Duration::from_millis, Duration::from_secs);
        let rows = [
            ("run", at_once(None)),
            ("run", Timeout(s(1), None)),
            ("run", Timeout(ms(90_500), None)),
            ("run", Timeout(s(3600), None)),
            ("run", Timeout(ms(250), None)),
            ("run", at_once(stopped(floor, true))),
            ("run", Timeout(s(5), stopped(floor, true))),
            ("run", at_once(stopped("red", false))),
            ("run", Cancelled),
            ("run", Strict(gone())),
            ("run", Strict(denied("/s/queue"))),
            ("run", OtherFormat(9)),
            ("run", GaveUp(h())),
            ("cancel", OtherFormat(9)),
            ("cancel", Strict(gone())),
            ("cancel", Strict(denied("/s/queue"))),
            ("stop", Strict(open())),
            ("cancel", Strict(not_dir())),
            ("cancel", none(C, TicketRef::Label(label(b"x")))),
            ("cancel", Strict(denied("/s/holds"))),
            ("cancel", Strict(symlink())),
            ("cancel", Strict(failed(Op::Rename, "/s/cancel/x", 28))),
            ("move", Strict(failed(Op::Write, "/s/order/x", 28))),
            ("quiet", Strict(failed(Op::Read, "/s/holds/x", 5))),
            ("cancel", SectionHeld),
            ("quiet --off", SectionHeld),
            ("watch", SectionHeld),
            ("cancel", none(C, TicketRef::Id(id))),
            (
                "start",
                none(Verb::Start, TicketRef::Label(label(b"ci\x1b[2J"))),
            ),
            ("move", none(M, TicketRef::Id(id))),
            ("cancel", twins(C, b"twin")),
            ("move", twins(M, b"t\x1b[2J")),
            ("quiet", NotLive(id)),
            ("quiet --off", NoMark(id)),
            ("trim", no_hold(Verb::Trim)),
            ("trim", CommandExited(label(b"exited"))),
            ("trim", CommandExited(label(b""))),
            ("stop", no_hold(Verb::Stop)),
            ("stop", NotStoppable(h(), "its command has exited")),
            ("stop", ListingFailed(h())),
            ("stop", PidReused(h(), pid)),
            ("stop", SignalFailed(h(), 3)),
            ("stop", SignalFailed(h(), 1)),
            (
                "doctor --reset",
                live(
                    vec![job(4711, b"hold:three")],
                    vec![job(7, b"ci:o-r\x1b[2J"), job(8, b"")],
                ),
            ),
            ("doctor --reset", live(vec![], vec![job(7, b"a")])),
            ("doctor --reset", SectionHeld),
            ("doctor --reset", DoctorState(gone())),
            ("doctor --reset", DoctorState(denied("/s/queue"))),
            ("doctor --clear", DoctorState(denied("/s/gen"))),
            ("trim", Usage(Misuse::TrimAboveAsked(Mib(2048)))),
            ("move", Usage(Misuse::NextToItself)),
        ];
        for (command, r) in rows {
            let (mut io, out, err) = captured();
            let code = refusal(&mut io, command, &r, None).code();
            lines += &format!("{code} {command}: {}{}", out.text(), err.text());
        }
        let (hold, id, id2) = (hold_id(&h()).unwrap().format(), id.format(), id2.format());
        let lines = lines
            .replace(MOVE_USAGE, "MOVE_USAGE")
            // Each C library has its own words for this one.
            .replace(&failed(Op::Read, "/s/holds/x", 5).text(), "EIO")
            .replace(&hold, "HOLD");
        let lines = lines.replace(&id2, "ID2").replace(&id, "ID");
        assert_eq!(lines, REFUSALS);
    }

    const MODE: &str = "EVENKEEL_SUPPORT_TEST_HELPER";

    /// Runs the helper `what` in a process of this test executable with `EVENKEEL_STATE_DIR` set
    /// to `dir`, and returns the lines it printed after `@`. It is killed and the test fails when
    /// it has not ended within 30 s.
    fn run_helper(what: &str, dir: &OsStr) -> Vec<String> {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "support::tests::helper", "--nocapture"]);
        cmd.env(MODE, what).env("EVENKEEL_STATE_DIR", dir);
        let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the helper {what} still runs after 30 s");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "the helper {what} failed: {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        let lines = text.lines().filter_map(|l| l.strip_prefix('@'));
        lines.map(str::to_owned).collect()
    }

    /// The helper's body; without `MODE` it does nothing. It prints its own pid as `ME`.
    #[test]
    fn helper() {
        let Some(what) = std::env::var_os(MODE) else {
            return;
        };
        let me = format!("pid {}", std::process::id());
        macro_rules! say {
            ($($t:tt)*) => { println!("@{}", format!($($t)*).replace(&me, "pid ME")) };
        }
        let opened = |command, strict| {
            let (mut io, _, err) = captured();
            let e = open_engine(&mut io, command, strict);
            (e, err.text().replace('\n', "|"))
        };
        assert_eq!(what, "open");
        for (command, strict) in [("cancel", true), ("status", false)] {
            let (e, err) = opened(command, strict);
            let opened = e.map(|e| e.map_or("nothing has run", |_| "opened"));
            say!("{opened:?} {err}");
        }
    }

    /// A state directory that cannot be used refuses a verb with 75 and is a degraded state for
    /// `status`, exit 3. Mutation: print the state error as a refusal for `status` too, and its
    /// row reads 75.
    #[test]
    fn an_engine_not_opened_says_why_once() {
        let fails = "runs fail open until it is fixed (`evenkeel doctor` checks it)";
        let why = "state error: EVENKEEL_STATE_DIR=\"state\" is not an absolute path";
        let want = [
            format!("Err(Refusal) evenkeel: cancel refused: {why}|"),
            format!("Err(Degraded) evenkeel: status: {why}; {fails}|"),
        ];
        assert_eq!(run_helper("open", OsStr::new("state")), want);
    }
}
