//! A run's command: its start through the spawn primitive, and the wait for its end in the run's
//! event loop.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use evenkeel_core::spec::MonoNs;
use evenkeel_sys::event::{Event, EventLoop};
use evenkeel_sys::spawn::{Child, Exit, Group, Search, SpawnError, SpawnSpec};

use super::signals::{self, Place};
use crate::exit::ExitStatus;
use crate::text::escaped;

/// How often a run looks for its command's end when its event loop cannot report it.
const POLL: Duration = Duration::from_millis(100);

/// What every start of a run's command shares.
pub struct Launch<'a> {
    /// The command and its arguments, as given.
    pub argv: &'a [OsString],
    /// Whether the run raises its OOM score before the start: not for a `no_restart` label, a
    /// container command or `--restart=no`.
    pub oom: bool,
    /// The inherited descriptor the run kept and its number: a pass-through's parent hold, or one
    /// that came where a stale hold's would and is not a regular file. The command gets it there.
    pub kept: Option<(i32, BorrowedFd<'a>)>,
    /// Where the command gets the run's own hold: 3, or a number that is not in use.
    pub hold_at: i32,
    /// The run passes through: its command stays in the run's process group whatever its stdin, so
    /// that a stop round's kill of its parent's command's group reaches it.
    pub passes: bool,
    /// A stop round may kill the command, which then leads a process group of its own. A command
    /// nothing may stop stays in the group of whoever started the run, whose kill of the group so
    /// ends it as it would without evenkeel.
    pub stoppable: bool,
    /// The loop the run waits in, for its grant and then for its command.
    pub events: EventLoop,
    /// The file of `EVENKEEL_STARTED`, made just before the command starts.
    pub started: Option<PathBuf>,
    /// When the run began, from which `--timeout` counts.
    pub began: MonoNs,
}

/// The variable with the file by which a script that runs its command through evenkeel learns
/// whether the command ever started, and so whether it must run it itself: a client that was
/// killed, or could not run at all, made none. The command does not get the variable.
pub const STARTED: &str = "EVENKEEL_STARTED";

/// A command that did not start: the run's status, and the notice that says why.
pub struct NotStarted {
    pub status: ExitStatus,
    pub notice: String,
}

/// Starts the command of `launch` with the environment `env` and the run's `hold`, at `place`: in
/// a process group of its own or in the run's.
/// Every descriptor the run inherited without close-on-exec is the command's too, at its number;
/// the run's own are all close-on-exec. A program named without a slash is looked up in the run's
/// `PATH` as a shell does.
pub fn start(
    launch: &Launch<'_>,
    env: &[(OsString, OsString)],
    hold: Option<BorrowedFd<'_>>,
    place: Place,
) -> Result<Child, NotStarted> {
    let Some((program, args)) = launch.argv.split_first() else {
        let notice = "evenkeel: cannot run the command: there is none".to_owned();
        let status = ExitStatus::Internal;
        return Err(NotStarted { status, notice });
    };
    if let Some(file) = &launch.started
        && let Err(e) = std::fs::write(file, b"")
    {
        // Whoever asked would run the command a second time.
        let file = escaped(file.as_os_str().as_encoded_bytes());
        let notice = format!("evenkeel: the command was not started: {STARTED} {file}: {e}");
        let status = ExitStatus::Internal;
        return Err(NotStarted { status, notice });
    }
    if launch.oom {
        raise_oom_score();
    }
    let hold = hold.map(|fd| (launch.hold_at, fd));
    let pass: Vec<(i32, BorrowedFd<'_>)> = launch.kept.into_iter().chain(hold).collect();
    let group = match place {
        Place::Apart => Group::Own,
        Place::Foreground | Place::Beside => Group::Callers,
    };
    let spec = SpawnSpec {
        program,
        args,
        env,
        pass: &pass,
        group,
        close_others: false,
        search: Search::AnyEntry,
    };
    Child::spawn(&spec).map_err(|e| not_started(program, e))
}

/// The status and notice of `program` that could not start for `e`: 127 for a
/// program not found, 126 for one not executable, and 70 for any other failure.
fn not_started(program: &OsStr, e: SpawnError) -> NotStarted {
    let bytes = program.as_encoded_bytes();
    let name = escaped(bytes);
    let (status, why) = match e {
        SpawnError::NotFound if !bytes.contains(&b'/') => (
            ExitStatus::NotFound,
            format!("exec: \"{name}\": executable file not found in $PATH"),
        ),
        SpawnError::NotFound if Path::new(program).exists() => (
            ExitStatus::NotFound,
            format!("fork/exec {name}: the interpreter that its first line names does not exist"),
        ),
        SpawnError::NotFound | SpawnError::RelativePathEntry => (
            ExitStatus::NotFound,
            format!("fork/exec {name}: no such file or directory"),
        ),
        SpawnError::NotExecutable => (
            ExitStatus::NotExecutable,
            format!("fork/exec {name}: permission denied"),
        ),
        SpawnError::Other(e) => (ExitStatus::Internal, format!("fork/exec {name}: {e}")),
    };
    let notice = format!("evenkeel: cannot run {name}: {why}");
    NotStarted { status, notice }
}

/// Waits in `events` for `child` to end, and returns its exit code, or 128 and the signal that
/// ended it. A signal the run receives meanwhile is relayed to the command at `place`, or stops the
/// run, and each period of the run's timer goes to `tick`. Where the
/// loop cannot report the command's end, the run looks for it every 100 ms.
pub fn supervise(
    child: &Child,
    events: &mut EventLoop,
    place: Place,
    tick: &mut dyn FnMut(&Child),
) -> ExitStatus {
    let mut watched = events.watch_child(child.pid()).is_ok();
    loop {
        match child.try_reap() {
            Ok(Some((Exit::Code(code), _))) => return ExitStatus::Child(code),
            Ok(Some((Exit::Signal(sig), _))) => return ExitStatus::ChildSignal(sig),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return ExitStatus::Internal,
        }
        match events.wait((!watched).then_some(POLL)) {
            Ok(Some(Event::Signal(sig))) => signals::while_running(child, sig, place),
            Ok(Some(Event::Timer)) => tick(child),
            // The exit is reported once; a reap that does not find it yet looks again.
            Ok(Some(Event::ChildExited)) => watched = false,
            Ok(None) => {}
            Err(_) => std::thread::sleep(POLL),
        }
    }
}

/// Raises this process's `oom_score_adj` to 500 before the command starts and inherits it: the
/// kernel's out-of-memory kill then takes a evenkeel job rather than the desktop. A score it
/// cannot write stays as it is.
#[cfg(target_os = "linux")]
fn raise_oom_score() {
    let _ = evenkeel_sys::proc::raise_oom_score_adj(500);
}

/// macOS has no OOM score.
#[cfg(not(target_os = "linux"))]
fn raise_oom_score() {}
