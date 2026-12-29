//! What still holds heavy commands back when the queue is out of order (PROTOCOL.md section 14.1),
//! each step broken on purpose, through the built binary: the state directory, the lock beside it, a
//! client stopped inside the admission section, and the history.
#![cfg_attr(not(feature = "testhooks"), allow(dead_code))]

#[path = "support/run.rs"]
mod support;

use std::cell::RefCell;
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
#[cfg(feature = "testhooks")]
use std::time::Instant;

use support::{Run, Scratch, until};

/// Long enough for a run that may start to have started.
const SETTLED: Duration = Duration::from_millis(1200);

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A directory for the test `name` whose state directory no client accepts: it is open to others.
fn broken(name: &str) -> Scratch {
    let s = Scratch::new(name);
    std::fs::create_dir(s.state()).unwrap();
    mode(&s.state(), 0o755);
    s
}

impl Scratch {
    /// `evenkeel run OPTIONS --label LABEL` of a command that ends once `LABEL.end` is there and makes
    /// `LABEL.on` when it starts.
    fn job(&self, label: &str, options: &[&str]) -> Run {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        let n = RUNS.fetch_add(1, Ordering::Relaxed);
        let err = self.0.join(format!("err-{n}"));
        // It ends with the directory too, so that a test that fails leaves nothing running.
        let going = format!("test -e {label}.on && ! test -e {label}.end");
        let script = format!("touch {label}.on; while {going}; do sleep 0.02; done");
        let mut cmd = self.command();
        cmd.arg("run").args(options).args(["--label", label]);
        cmd.args(["--", "/bin/sh", "-c", &script]);
        cmd.current_dir(&self.0).stdin(Stdio::null());
        let child = cmd.stderr(File::create(&err).unwrap()).spawn().unwrap();
        Run {
            child: RefCell::new(child),
            err,
            release: self.0.join(format!("{label}.end")),
        }
    }

    fn on(&self, label: &str) -> bool {
        self.0.join(format!("{label}.on")).exists()
    }

    fn started(&self, label: &str) {
        until(&format!("start of {label}"), || self.on(label));
    }

    fn stays(&self, label: &str) {
        std::thread::sleep(SETTLED);
        assert!(!self.on(label), "{label} started");
    }

    fn spare(&self) -> std::path::PathBuf {
        self.0.join("state.spare")
    }
}

/// With the state directory unusable, heavy commands go one at a time: the second says what it waits
/// for and why, and starts when the first ends. One in shadow waits for no one. Mutation: start
/// without the lock.
#[test]
fn heavy_commands_go_one_at_a_time_without_a_queue() {
    let s = broken("ladder");
    let a = s.job("a", &[]);
    s.started("a");
    let b = s.job("b", &[]);
    until("the line", || !b.stderr().is_empty());
    let said = b.stderr();
    let why = format!(
        "{} is open to group or others (mode 0755)",
        s.state().display()
    );
    let want = format!(
        "evenkeel: waiting for the heavy command that runs (0s): the queue cannot decide ({why}), \
         so they go one at a time; `evenkeel doctor` checks it\n"
    );
    assert_eq!(said, want);
    let shadow = s.job("shadow", &["--shadow"]);
    s.started("shadow");
    s.stays("b");
    assert_eq!((a.finish(), shadow.finish()), (0, 0));
    s.started("b");
    assert_eq!(b.finish(), 0);
    let end = "running unbudgeted with mem=";
    assert!(
        b.stderr().contains(end) && a.stderr().contains(end),
        "{}",
        b.stderr()
    );
}

/// While the history can still be read, a light run starts at once without a queue, but not one that asks
/// for a lock: that goes one at a time with the heavy ones. Mutations: hold every light run back;
/// let one with a lock go.
#[test]
fn a_light_run_without_a_queue_waits_only_for_a_lock() {
    use std::os::unix::fs::DirBuilderExt;
    let s = Scratch::new("ladder-light");
    let made = std::fs::DirBuilder::new().mode(0o700).create(s.state());
    made.unwrap();
    std::fs::write(s.state().join("config.toml"), "[queue]\nrule = \"slots\"\n").unwrap();
    let clear = || {
        for left in ["quick.on", "quick.end"] {
            std::fs::remove_file(s.0.join(left)).unwrap();
        }
    };
    for _ in 0..5 {
        let warm = s.job("quick", &[]);
        s.started("quick");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(warm.finish(), 0);
        drop(warm); // it leaves the file that ends its command
        clear();
    }
    // A directory nobody can write to takes no ticket.
    mode(&s.state().join("queue"), 0o500);
    let a = s.job("a", &[]);
    s.started("a");
    let quick = s.job("quick", &[]);
    s.started("quick");
    assert_eq!(quick.finish(), 0);
    let said = quick.stderr();
    assert!(!said.contains("waiting"), "{said}");
    assert!(said.contains("running unbudgeted"), "{said}");
    clear();
    let phone = s.job("quick", &["--lock", "phone"]);
    until("the line", || !phone.stderr().is_empty());
    s.stays("quick");
    assert_eq!(a.finish(), 0);
    s.started("quick");
    assert_eq!(phone.finish(), 0);
    mode(&s.state().join("queue"), 0o700);
}

/// A run killed while its command goes on lets the next one start: the kernel frees the lock with the
/// process. Mutation: keep the lock in a file's existence.
#[test]
fn a_killed_holder_keeps_no_one_waiting() {
    let s = broken("ladder-killed");
    let a = s.job("a", &[]);
    s.started("a");
    let b = s.job("b", &[]);
    until("the line", || !b.stderr().is_empty());
    a.child.borrow_mut().kill().unwrap();
    s.started("b");
    assert_eq!(b.finish(), 0);
    std::fs::write(&a.release, "").unwrap();
}

/// `--no-wait` and `--timeout` mean the same as in the queue, and a signal ends the wait: the
/// command does not start. Mutations: start at the timeout whatever `--on-timeout` says; leave the
/// signals to the command.
#[test]
fn the_wait_without_a_queue_ends_as_any_wait() {
    let s = broken("ladder-ends");
    let a = s.job("a", &[]);
    s.started("a");
    let refused = s.job("no", &["--no-wait"]);
    assert_eq!(refused.exited(support::BOUND), Some(75));
    let not_at_once = "evenkeel: not admitted at once (--no-wait)";
    assert!(
        refused.stderr().starts_with(not_at_once),
        "{}",
        refused.stderr()
    );
    let late = s.job("late", &["--timeout", "1s", "--on-timeout", "fail"]);
    assert_eq!(late.exited(support::BOUND), Some(75));
    let term = s.job("term", &[]);
    until("the line", || !term.stderr().is_empty());
    let pid = term.child.borrow().id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(term.exited(support::BOUND), Some(128 + 15));
    assert!(!s.on("no") && !s.on("late") && !s.on("term"));
    let goes = s.job("goes", &["--timeout", "1s", "--on-timeout", "run"]);
    s.started("goes");
    assert_eq!((goes.finish(), a.finish()), (0, 0));
}

/// Damaged and empty history costs a run nothing but its lightness and its learned need: the queue
/// goes on deciding. Mutation: make a line that does not parse a state error.
#[test]
fn a_damaged_history_leaves_the_queue_working() {
    for (name, text) in [
        ("damaged", "{\"label\":\"a\",\n\0\0\nnonsense\n"),
        ("empty", ""),
    ] {
        let s = Scratch::new(name);
        assert!(
            s.command()
                .args(["run", "--", "true"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(s.state().join("log/runs.jsonl"), text).unwrap();
        let a = s.job("a", &["--mem", "1M"]);
        s.started("a");
        assert_eq!(a.finish(), 0);
        assert_eq!(a.stderr(), "", "{name}");
        assert!(!s.spare().exists());
    }
}

/// When the lock beside the state directory cannot be used either, nothing keeps commands apart but
/// critical memory pressure: they start at once below it, wait while it lasts, and start after the
/// bound. Mutations: wait at a warning; wait without a bound.
#[cfg(feature = "testhooks")]
#[test]
fn without_a_lock_only_critical_pressure_waits() {
    let s = broken("ladder-pressure");
    std::fs::write(s.spare(), "in the way").unwrap();
    s.readings("PressureLevel 2\nPressureWaitS 600\n");
    let (a, b) = (s.job("a", &[]), s.job("b", &[]));
    s.started("a");
    s.started("b");
    assert!(
        b.stderr().contains("nothing keeps heavy commands apart"),
        "{}",
        b.stderr()
    );
    assert_eq!((a.finish(), b.finish()), (0, 0));
    s.readings("PressureLevel 4\nPressureWaitS 600\n");
    let c = s.job("c", &[]);
    until("the line", || !c.stderr().is_empty());
    let said = c.stderr();
    let want = "evenkeel: waiting for the memory pressure to ease (0s of 10m00s at most): ";
    assert!(said.starts_with(want), "{said}");
    s.stays("c");
    s.readings("PressureLevel 2\nPressureWaitS 600\n");
    s.started("c");
    assert_eq!(c.finish(), 0);
    s.readings("PressureLevel 4\nPressureWaitS 1\n");
    let begun = Instant::now();
    let d = s.job("d", &[]);
    s.started("d");
    assert!(
        begun.elapsed() > Duration::from_millis(900),
        "{:?}",
        begun.elapsed()
    );
    assert_eq!(d.finish(), 0);
}

/// The third start in a row outside the queue shows one notification, `doctor` counts them, and a run
/// the queue lets in ends the row. Mutations: notify at every start; never end the row.
#[cfg(feature = "testhooks")]
#[test]
fn three_starts_in_a_row_outside_the_queue_are_told() {
    let s = broken("ladder-row");
    let (notifier, shown) = (s.0.join("notifier"), s.0.join("shown"));
    let script = format!("#!/bin/sh\nshift 2\necho \"$1\" >> '{}'\n", shown.display());
    std::fs::write(&notifier, script).unwrap();
    mode(&notifier, 0o700);
    let run = || {
        let mut cmd = s.command();
        cmd.env("EVENKEEL_TESTHOOK_NOTIFIER", &notifier);
        // The run outlives its notifier's start.
        let out = cmd
            .args(["run", "--label", "x", "--", "sleep", "0.5"])
            .output();
        assert!(out.unwrap().status.success());
    };
    let told = || std::fs::read_to_string(&shown).unwrap_or_default();
    let doctor = || {
        let out = s.command().arg("doctor").output().unwrap().stdout;
        String::from_utf8(out).unwrap()
    };
    run();
    run();
    assert_eq!(told(), "");
    run();
    until("the notification", || !told().is_empty());
    run();
    let lines = told();
    assert_eq!(lines.lines().count(), 1, "{lines}");
    assert!(
        lines.contains("3 commands in a row") && lines.contains("evenkeel doctor"),
        "{lines}"
    );
    let said = doctor();
    assert!(
        said.contains("\noutside the queue: the last 4 runs, each named in "),
        "{said}"
    );
    mode(&s.state(), 0o700);
    run();
    assert!(!doctor().contains("outside the queue"));
    let named = std::fs::read_to_string(s.spare().join("starts.jsonl")).unwrap();
    assert_eq!(named.lines().count(), 4);
}

/// While one client keeps the admission section, a run that wants to join the queue names it, and so
/// does one that waits in it, and `doctor`, as a problem, with what lets the client go on. Of a process
/// that `admit.lock` does not name, a run that wants to join and `doctor` say how to find it. Mutations:
/// leave the line out of either wait; let `doctor` say it as a fact; say nothing of who has no name.
#[cfg(feature = "testhooks")]
#[test]
fn a_client_that_keeps_the_section_is_named() {
    let s = Scratch::new("ladder-held");
    let first = s.job("first", &[]);
    s.started("first");
    std::fs::write(s.state().join("config.toml"), "[queue]\nslots = 1\n").unwrap();
    s.readings("LineS 1\n");
    let waits = s.job("waits", &[]);
    until("the wait", || waits.stderr().contains("waiting for a slot"));
    let store = s.store();
    let section = store.enter(support::BOUND).ok().unwrap();
    let joins = s.job("joins", &[]);
    let me = std::process::id();
    let why = format!("pid {me} has kept the queue to itself for ");
    let joining = format!("evenkeel: waiting to join the queue: {why}");
    until("the line of a run outside the queue", || {
        joins.stderr().contains(&joining)
    });
    until("the line of a run in the queue", || {
        waits.stderr().contains(&format!("); {why}"))
    });
    let out = s.command().arg("doctor").output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    let problem = format!("\nPROBLEM: admission section: {why}");
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(
        said.contains(&problem) && said.contains(&format!("`kill -CONT {me}` lets it go on\n")),
        "{said}"
    );
    drop(section);
    until("the last one in the queue", || {
        joins.stderr().contains("waiting for a slot")
    });
    let path = s.state().join("admit.lock");
    std::fs::write(&path, "{\"pid\":2147483647,\"entered_ns\":1}").unwrap();
    let lock = std::fs::File::open(&path).unwrap();
    until("the lock without a name", || {
        evenkeel_sys::fs::try_lock_exclusive(std::os::fd::AsFd::as_fd(&lock)).unwrap()
    });
    let late = s.job("late", &[]);
    let why = format!(
        "a process that is no evenkeel keeps the queue to itself; `lsof '{}'` names it",
        path.display()
    );
    until("the line about a process without a name", || {
        (late.stderr()).contains(&format!("evenkeel: waiting to join the queue: {why}"))
    });
    let out = s.command().arg("doctor").output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(
        said.contains(&format!("\nPROBLEM: admission section: {why}\n")),
        "{said}"
    );
    drop(lock);
    for (run, label) in [
        (first, "first"),
        (waits, "waits"),
        (joins, "joins"),
        (late, "late"),
    ] {
        s.started(label);
        assert_eq!(run.finish(), 0, "{label}");
    }
}

/// A client stopped inside the admission section keeps the machine waiting only so long: then the run
/// gives the queue up, naming the client, and starts through the spare lock. Mutation: wait for the
/// section for ever.
#[cfg(feature = "testhooks")]
#[test]
fn a_client_stopped_in_the_section_is_given_up_on() {
    let s = Scratch::new("ladder-stuck");
    assert!(
        s.command()
            .args(["run", "--", "true"])
            .status()
            .unwrap()
            .success()
    );
    s.readings("StuckS 1\n");
    let store = s.store();
    let section = store.enter(support::BOUND).ok().unwrap();
    let a = s.job("a", &[]);
    s.started("a");
    let said = a.stderr();
    let by = format!("by pid {}, which may be stopped", std::process::id());
    assert!(
        said.contains("the admission section has been held for 1 s ") && said.contains(&by),
        "{said}"
    );
    drop(section);
    assert_eq!(a.finish(), 0);
}
