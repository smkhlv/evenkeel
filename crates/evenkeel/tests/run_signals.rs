//! The signals a run receives while its command runs, through the built binary on a temporary
//! state directory: each of SIGINT, SIGQUIT, SIGTERM and SIGHUP reaches the command's group and
//! the run exits with the command's status; the run does not act on one itself; one that arrives
//! before the start ends the run without its command; one that arrives once the command is
//! reaped reaches nobody. Every run and every command ends by itself or is killed within 25 s;
//! the tests signal only the runs they started.
// Without the hooks only the tests that need no pause point are built.
#![cfg_attr(not(feature = "testhooks"), allow(dead_code))]

#[path = "support/run.rs"]
mod support;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use evenkeel_sys::fs::try_lock_exclusive;
use evenkeel_sys::signal::{SIGCONT, SIGTSTP};
use evenkeel_sys::spawn::{Child, Exit, Group, Search, SpawnSpec};
use support::{BIN, Killed, Scratch, until, within};

const SIGNALS: [(i32, &str); 4] = [(2, "INT"), (3, "QUIT"), (15, "TERM"), (1, "HUP")];

impl Scratch {
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// `evenkeel run --restart=yes --mem 1M --label sig -- /bin/sh -c SCRIPT ARGS` on this
    /// state directory, with no evenkeel context inherited but `pause`, stdin from `/dev/null`
    /// and its output in files.
    fn start(&self, script: &str, args: &[&Path], pause: Option<&'static str>) -> Run {
        let mut env = self.env();
        env.extend(pause.map(|p| ("EVENKEEL_TESTHOOK_PAUSE".into(), p.into())));
        let run = [
            "run",
            "--restart=yes",
            "--mem",
            "1M",
            "--label",
            "sig",
            "--",
        ];
        let run = run.into_iter().chain(["/bin/sh", "-c", script]);
        let argv: Vec<OsString> = run
            .map(OsString::from)
            .chain(args.iter().map(|p| p.as_os_str().to_owned()))
            .collect();
        let null = File::options()
            .read(true)
            .write(true)
            .open("/dev/null")
            .unwrap();
        let out = File::create(self.path("out")).unwrap();
        let err = File::create(self.path("err")).unwrap();
        let pass = [(0, null.as_fd()), (1, out.as_fd()), (2, err.as_fd())];
        let spec = SpawnSpec {
            program: OsStr::new(BIN),
            args: &argv,
            env: &env,
            pass: &pass,
            group: Group::Callers,
            close_others: true,
            search: Search::NoRelativeEntries,
        };
        let child = Killed(Child::spawn(&spec).unwrap());
        let hooks = self.path("hooks");
        Run { child, hooks }
    }
}

/// A run this test started; killed and reaped when the test lets go of it.
struct Run {
    child: Killed,
    hooks: PathBuf,
}

impl Run {
    fn signal(&self, sig: i32) {
        assert!(self.child.signal(sig).unwrap(), "the run had ended");
    }

    fn handshake(&self, point: &str, end: &str) -> PathBuf {
        let pid = self.child.pid();
        self.hooks.join(format!("{pid}.{point}.{end}"))
    }

    /// Waits until the run has paused at `point`.
    fn paused(&self, point: &str) {
        until(point, || self.handshake(point, "reached").exists());
    }

    /// Lets the run paused at `point` go on, and waits until it has.
    fn go(&self, point: &str) {
        std::fs::write(self.handshake(point, "go"), "").unwrap();
        until("pause's end", || !self.handshake(point, "go").exists());
    }

    /// Its exit code once it has ended, let go at each pause at `point` meanwhile; killed, and
    /// the test failed, after 25 s.
    fn finish_past(&self, point: &str) -> i32 {
        let mut exit = None;
        until("the run's end", || {
            exit = self.child.try_reap().unwrap().map(|(e, _)| e);
            if exit.is_none() && self.handshake(point, "reached").exists() {
                self.go(point);
            }
            exit.is_some()
        });
        match exit {
            Some(Exit::Code(c)) => c,
            other => panic!("the run ended {other:?}"),
        }
    }
}

/// The pid a shell wrote to `path`, once it has.
fn pid_in(path: &Path) -> i32 {
    let mut pid = None;
    until("pid file", || {
        pid = std::fs::read_to_string(path)
            .unwrap_or_default()
            .trim()
            .parse()
            .ok();
        pid.is_some()
    });
    pid.unwrap()
}

/// `pid`'s state as `ps` shows it: `None` once it is reaped.
fn state(pid: i32) -> Option<String> {
    let pid = pid.to_string();
    let ps = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid])
        .output();
    let out = String::from_utf8_lossy(&ps.unwrap().stdout)
        .trim()
        .to_owned();
    (!out.is_empty()).then_some(out)
}

/// `evenkeel stop` ends an ordinary run, which the watchdog may not stop, and its command with it, and
/// nothing starts it again. Mutation: ask for a victim, and it refuses.
#[test]
fn a_run_that_nobody_marked_can_be_stopped_by_name() {
    let s = Scratch::new("signals-stop");
    let mut cmd = s.command();
    cmd.args(["run", "--label", "plain", "--", "/bin/sh", "-c"]);
    // It ends with the directory too, so that a test that fails leaves nothing running.
    let script = "echo $$ > pid; while test -e pid; do sleep 0.02; done";
    cmd.arg(script).current_dir(&s.0);
    let run = support::Run {
        child: std::cell::RefCell::new(cmd.spawn().unwrap()),
        err: s.path("err"),
        release: s.path("release"),
    };
    let command = pid_in(&s.path("pid"));
    let hold = s.hold_of("plain").unwrap();
    assert!(!hold.1.victim);
    let id = evenkeel_core::store::side::hold_id(&hold.0).unwrap();
    let out = s.command().args(["stop", &id.format()]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(run.exited(support::BOUND), Some(143));
    assert_eq!(state(command), None);
    let (runs, _) = s.store().read_runs().ok().unwrap();
    let ends: Vec<_> = runs.iter().map(|r| (r.exit, r.stops)).collect();
    assert_eq!(ends, [(143, 0)]);
}

/// A shell's line that writes the pid of its shell to the file that `$0` names, and runs on while the
/// file `on` exists: a test that fails leaves nothing running, since its folder goes.
const ON: &str = "echo $$ > $0; while test -e on; do sleep 0.02; done";

impl Scratch {
    /// Starts `cmd` in this directory, waits for the hold of `label`, runs `ready`, and returns what
    /// `evenkeel stop` says of that hold, with the run.
    fn stopped(
        &self,
        mut cmd: Command,
        label: &str,
        ready: impl FnOnce(),
    ) -> (String, support::Run) {
        std::fs::write(self.path("on"), "").unwrap();
        let child = cmd.current_dir(&self.0).spawn().unwrap();
        let run = support::Run {
            child: std::cell::RefCell::new(child),
            err: self.path("err"),
            release: self.path("release"),
        };
        ready();
        let hold = self.hold_of(label).unwrap();
        let id = evenkeel_core::store::side::hold_id(&hold.0).unwrap();
        let out = self
            .command()
            .args(["stop", &id.format()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        (String::from_utf8(out.stdout).unwrap(), run)
    }

    /// `evenkeel run --label LABEL -- /bin/bash -c SCRIPT`.
    fn scripted(&self, label: &str, script: &str) -> Command {
        let mut cmd = self.command();
        cmd.args(["run", "--label", label, "--", "/bin/bash", "-c", script]);
        cmd
    }
}

/// A script that is stopped by name dies, and what it had started, which nothing told, ends with it: the
/// build it waits for and what that runs. What left the script's group to outlive it goes on, and so
/// does what had lost its parent before; the command prints whom it told, and that something goes
/// on. Mutations: leave the rest alone; end what left the group too; keep quiet about the others.
#[test]
fn what_a_stopped_script_had_started_ends_too() {
    let s = Scratch::new("signals-rest");
    // With `-m` a background job has a group of its own.
    let script = format!(
        "set -m; sh -c '{ON}' apart & set +m; (sh -c '{ON}' orphan &); \
         sh -c 'sh -c \"$1\" deep & {ON}' build '{ON}'; touch next"
    );
    let pids = std::cell::Cell::new([0; 4]);
    let (said, run) = s.stopped(s.scripted("script", &script), "script", || {
        pids.set(["apart", "orphan", "build", "deep"].map(|f| pid_in(&s.path(f))));
    });
    let [apart, orphan, build, deep] = pids.get();
    assert_eq!(run.exited(support::BOUND), Some(143));
    until("the end of what it had started", || {
        !alive(build) && !alive(deep)
    });
    assert!(alive(apart) && alive(orphan), "{said}");
    let told = format!("\nevenkeel: and to what it left behind: pid {build}, {deep}\n");
    assert!(said.contains(&told), "{said}");
    let file = said.split_once("goes on; `lsof '").unwrap().1;
    let file = Path::new(file.split_once("'` names it\n").unwrap().0);
    assert!(file.starts_with(s.state().join("holds")) && file.exists());
    std::fs::remove_file(s.path("on")).unwrap();
    until("the end of the others", || !alive(apart) && !alive(orphan));
    assert!(!s.path("next").exists());
}

/// A shell that ends in `exec evenkeel run` leaves its earlier jobs to the run as children. They are not
/// the command's: a stop tells none of them, waits for none, and says nothing of them. Mutation:
/// take every child of the run for its command, and the server that a job had started is told.
#[test]
fn a_stop_leaves_the_callers_own_jobs_alone() {
    let s = Scratch::new("signals-jobs");
    // The job ends once the script has: only then what it had started has no parent left.
    let job = format!(
        "sh -c '{ON}' server & until test -s build; do sleep 0.02; done; \
         while kill -0 $(cat build); do sleep 0.02; done 2> /dev/null"
    );
    let run = s.scripted("script", &format!("sh -c '{ON}' build; touch next"));
    let mut cmd = Command::new("/bin/bash");
    cmd.env_clear().envs(s.env());
    cmd.args(["-c", "sh -c \"$0\" & exec \"$@\"", &job]);
    cmd.arg(run.get_program()).args(run.get_args());
    let pids = std::cell::Cell::new([0; 2]);
    let (said, run) = s.stopped(cmd, "script", || {
        pids.set(["server", "build"].map(|f| pid_in(&s.path(f))));
    });
    let [server, build] = pids.get();
    assert_eq!(run.exited(support::BOUND), Some(143));
    let told = format!("\nevenkeel: and to what it left behind: pid {build}\n");
    assert!(said.ends_with(&told), "{said}");
    assert!(alive(server));
    std::fs::remove_file(s.path("on")).unwrap();
    until("the server's end", || !alive(server));
}

/// A run inside a script that is stopped passes the signal on to its own command, so that one is not
/// told a second time, which can cut its clean-up short. Mutation: tell all that is left at once.
#[test]
fn a_stop_tells_a_nested_runs_command_once() {
    let s = Scratch::new("signals-nested");
    let inner = "echo $PPID > inner; trap 'sleep 0.5; exit 0' TERM; while :; do sleep 0.02; done";
    let script = format!("{BIN} run --label inner -- /bin/bash -c \"$0\"; touch next");
    let mut cmd = s.scripted("outer", &script);
    cmd.arg(inner);
    let pid = std::cell::Cell::new(0);
    let (said, run) = s.stopped(cmd, "outer", || pid.set(pid_in(&s.path("inner"))));
    assert_eq!(run.exited(support::BOUND), Some(143));
    let told = format!(
        "\nevenkeel: and to what it left behind: pid {}\n",
        pid.get()
    );
    assert!(said.ends_with(&told), "{said}");
}

/// A command that does not end at the signal keeps its place, and the stop says so rather than look
/// done. Mutation: say nothing.
#[test]
fn a_stop_says_when_the_command_goes_on() {
    let s = Scratch::new("signals-deaf");
    let script = format!("trap '' TERM; sh -c '{ON}' deaf");
    let (said, run) = s.stopped(s.scripted("deaf", &script), "deaf", || {
        pid_in(&s.path("deaf"));
    });
    let want = "\nevenkeel: its command has not ended yet; it may be cleaning up\n";
    assert!(said.ends_with(want), "{said}");
    std::fs::remove_file(s.path("on")).unwrap();
    assert_eq!(run.exited(support::BOUND), Some(0));
}

/// Whether `pid` is stopped.
fn stopped(pid: i32) -> bool {
    state(pid).is_some_and(|s| s.starts_with('T'))
}

/// Whether the state directory's section is held: a fresh description cannot take its lock.
fn held(dir: &Scratch) -> bool {
    let file = File::open(dir.path("state").join("admit.lock")).unwrap();
    !try_lock_exclusive(file.as_fd()).unwrap()
}

/// Whether `pid` has not exited: listed, and not as a zombie.
fn alive(pid: i32) -> bool {
    state(pid).is_some_and(|s| !s.starts_with('Z'))
}

/// Each of SIGINT, SIGQUIT, SIGTERM and SIGHUP sent to the run's pid reaches the command's own
/// group, a shell and the grandchild it runs in the foreground: both die, and the run exits 128
/// and the number, the shell's status, with no hold left. The grandchild closes the hold's
/// descriptor: one that still held it as the run released (a dump of its core can keep it alive
/// that long) would leave the hold to reconciliation. Mutation: relay to the command's pid alone
/// (the grandchild lives on, and the shell waits for it).
#[test]
fn a_signal_to_the_run_reaches_the_command_group() {
    let dir = Scratch::new("group");
    let script = "ulimit -c 0; echo $$ > \"$0\"; \
                  sh -c 'echo $$ > \"$0\"; eval \"exec sleep 5 ${EVENKEEL_HOLD_FD:-3}>&-\"' \"$1\"; :";
    for (n, (sig, name)) in SIGNALS.into_iter().enumerate() {
        let (sh_file, gc_file) = (dir.path(&format!("sh{n}")), dir.path(&format!("gc{n}")));
        let run = dir.start(script, &[&sh_file, &gc_file], None);
        let (sh, gc) = (pid_in(&sh_file), pid_in(&gc_file));
        run.signal(sig);
        assert_eq!(
            run.finish_past(""),
            128 + sig,
            "SIG{name}: the run's status"
        );
        assert!(!alive(sh), "SIG{name}: the shell lives");
        until("grandchild's end", || !alive(gc));
        assert_eq!(dir.holds(), 0, "SIG{name}: a hold is left");
    }
}

/// A SIGINT the run receives while its command runs is relayed, once, and the run itself does
/// not act on it: the command traps it and exits 7, and the run exits 7. Mutations: the run ends
/// with 130 on a SIGINT (it exits 130); the run drops SIGINT outside terminal mode (the command
/// is never interrupted and exits 3).
#[test]
fn sigint_reaches_the_command_and_not_the_run() {
    let dir = Scratch::new("int");
    let (log, pid) = (dir.path("log"), dir.path("pid"));
    let script = "trap 'echo int >> \"$0\"; exit 7' INT; echo $$ > \"$1\"; i=0; \
                  while [ $i -lt 40 ]; do sleep 0.1; i=$((i+1)); done; exit 3";
    let run = dir.start(script, &[&log, &pid], None);
    pid_in(&pid);
    run.signal(2);
    assert_eq!(run.finish_past(""), 7);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "int\n");
}

/// A signal that arrives after the run was let in and before its command starts ends the run
/// with 128 and its number: the command never runs, and the grant is released. The run is
/// paused at `run.before-start` and sent SIGTERM there; a run that started its command would
/// then pause at `reap.after-wait`. Mutation: start the command whatever is pending (the run
/// reaches `reap.after-wait`).
#[cfg(feature = "testhooks")]
#[test]
fn a_signal_before_the_start_ends_the_run_without_its_command() {
    const POINT: &str = "run.before-start";
    let dir = Scratch::new("before");
    let ran = dir.path("ran");
    let run = dir.start(
        ": > \"$0\"",
        &[&ran],
        Some("run.before-start,reap.after-wait"),
    );
    run.paused(POINT);
    run.signal(15);
    run.go(POINT);
    let (mut exit, started) = (None, run.handshake("reap.after-wait", "reached"));
    until("the run's end or its command's start", || {
        exit = run.child.try_reap().unwrap().map(|(e, _)| e);
        exit.is_some() || started.exists()
    });
    assert!(!started.exists(), "the command started");
    assert_eq!(exit, Some(Exit::Code(143)));
    assert!(!ran.exists(), "the command ran");
    assert_eq!(dir.holds(), 0, "a hold is left");
}

/// With the run paused at `reap.after-wait` once its command is reaped, a SIGTERM to the run
/// sends nothing: a process the command left in its group lives on, and the run exits with the
/// command's own status. The point follows every look for the command's end; the run is let go
/// at each until one finds the command gone from the process table.
#[cfg(feature = "testhooks")]
#[test]
fn a_signal_once_the_command_is_reaped_sends_nothing() {
    const POINT: &str = "reap.after-wait";
    let dir = Scratch::new("reaped");
    let (pid, left) = (dir.path("pid"), dir.path("left"));
    let script = "echo $$ > \"$0\"; sleep 3 & echo $! > \"$1\"; exit 0";
    let run = dir.start(script, &[&pid, &left], Some(POINT));
    loop {
        run.paused(POINT);
        let reaped = std::fs::read_to_string(&pid).ok();
        let reaped = reaped.and_then(|p| p.trim().parse().ok());
        if reaped.is_some_and(|p| state(p).is_none()) {
            break;
        }
        run.go(POINT);
    }
    let left = pid_in(&left);
    run.signal(15);
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(left), "the process left in the command's group died");
    run.go(POINT);
    assert_eq!(run.finish_past(""), 0);
    assert!(alive(left), "the process left in the command's group died");
}

/// SIGTSTP to a run whose command has a group of its own stops that group, then the run; SIGCONT
/// to the run continues both, and the run ends with its command's status; `conform_terminal` does the
/// same with a shell at a terminal. Mutations: the run stops without
/// relaying SIGTSTP (the command keeps ticking); the run does not relay SIGCONT (the command
/// never ticks again); the run ignores a stop (it never stops).
#[test]
fn a_stopped_run_stops_its_command_and_a_continued_one_continues_it() {
    let dir = Scratch::new("stop");
    let (pid, end, ticks) = (dir.path("pid"), dir.path("end"), dir.path("ticks"));
    let script = "echo $$ > \"$0\"; i=0; while [ ! -e \"$1\" ] && [ $i -lt 100 ]; do \
                  printf t >> \"$2\"; sleep 0.05; i=$((i+1)); done";
    let run = dir.start(script, &[&pid, &end, &ticks], None);
    let (cmd, cs) = (pid_in(&pid), run.child.pid());
    let ticked = || std::fs::metadata(&ticks).map_or(0, |m| m.len());
    run.signal(SIGTSTP);
    until("run and command stopped", || stopped(cmd) && stopped(cs));
    let before = ticked();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ticked(), before, "the command ran while stopped");
    run.signal(SIGCONT);
    until("the command ticking again", || ticked() > before + 2);
    assert!(!stopped(cs), "the run is still stopped");
    std::fs::write(&end, "").unwrap();
    assert_eq!(run.finish_past(""), 0);
}

/// A run that holds the admission section defers SIGTSTP until it has left it, and then stops:
/// a run stopped inside the section blocks every other admission. The run pauses inside the
/// section and is sent SIGTSTP there; let go at each pause there, it stops with the section
/// free. Mutation: the run's loop leaves the stop signals out (the kernel stops the run inside
/// the section at once).
#[cfg(feature = "testhooks")]
#[test]
fn a_stop_while_the_section_is_held_waits_until_it_is_left() {
    const POINT: &str = "section.entered";
    let dir = Scratch::new("held");
    let run = dir.start("exit 0", &[], Some(POINT));
    run.paused(POINT);
    assert!(held(&dir), "the paused run does not hold the section");
    run.signal(SIGTSTP);
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !stopped(run.child.pid()),
        "the run stopped inside the section"
    );
    while !stopped(run.child.pid()) {
        run.go(POINT);
        let reached = run.handshake(POINT, "reached");
        until("a stop or a pause", || {
            stopped(run.child.pid()) || reached.exists()
        });
    }
    assert!(!held(&dir), "the run stopped holding the section");
    run.signal(SIGCONT);
    assert_eq!(run.finish_past(POINT), 0);
}

/// A run that waits to enter a section another holds stops on SIGTSTP while it waits, and holds
/// nothing then: once the holder lets go, the section is free while the run stays stopped. The
/// test holds the section; the run pauses after a busy try and is sent SIGTSTP there. The stop
/// waits for the end of the try (at most 250 ms), as every try is one step. The test's lock is free once no description holds it, and a child
/// another test forks holds a copy until its exec: the stopped run, which can neither take nor
/// leave the section, must find it free within the bound. Mutation: the wait ignores a stop
/// signal (the run never stops).
#[cfg(feature = "testhooks")]
#[test]
fn a_stop_while_waiting_for_the_section_leaves_it_free() {
    const POINT: &str = "section.busy";
    let dir = Scratch::new("busy");
    assert_eq!(dir.start("exit 0", &[], None).finish_past(""), 0);
    let lock = File::open(dir.path("state").join("admit.lock")).unwrap();
    assert!(try_lock_exclusive(lock.as_fd()).unwrap());
    let run = dir.start("exit 0", &[], Some(POINT));
    run.paused(POINT);
    run.signal(SIGTSTP);
    run.go(POINT);
    until("the waiting run stopped", || stopped(run.child.pid()));
    drop(lock);
    until("the section free", || !held(&dir));
    assert!(stopped(run.child.pid()), "the run went on while stopped");
    run.signal(SIGCONT);
    assert_eq!(run.finish_past(POINT), 0);
}

/// A run inside a live hold of its parent passes through, and its command stays in the process
/// group it inherited whatever its stdin, here not a terminal: a SIGKILL to that group, as a stop
/// round sends to its parent's command's, ends the command too, which would otherwise keep the
/// parent's descriptor. The run leads a group of its own, the caller's for its command; the test
/// holds the parent's hold. Mutation: start a pass-through's command in a group of its own (it
/// lives on).
#[test]
fn a_pass_through_command_stays_in_the_group_it_inherited() {
    let dir = Scratch::new("nested");
    let (name, lock) = dir.publish_hold(b"parent");
    let pid = dir.path("pid");
    let mut env = dir.env();
    env.push(("EVENKEEL_HOLD".into(), name.format().unwrap().into()));
    let run = ["run", "--restart=yes", "--mem", "1M", "--", "/bin/sh", "-c"];
    let script = "echo $$ > \"$0\"; exec sleep 20";
    let argv = run.into_iter().chain([script]).map(OsString::from);
    let argv: Vec<OsString> = argv.chain([pid.clone().into_os_string()]).collect();
    let null = File::options()
        .read(true)
        .write(true)
        .open("/dev/null")
        .unwrap();
    let pass = [(0, null.as_fd()), (1, null.as_fd()), (2, null.as_fd())];
    let pass = [&pass[..], &[(3, lock.as_fd())]].concat();
    let spec = SpawnSpec {
        program: OsStr::new(BIN),
        args: &argv,
        env: &env,
        pass: &pass,
        group: Group::Own,
        close_others: true,
        search: Search::NoRelativeEntries,
    };
    let run = Killed(Child::spawn(&spec).unwrap());
    let read = || std::fs::read_to_string(&pid).ok()?.trim().parse().ok();
    within(Duration::from_secs(5), "the command's pid", || {
        read().is_some()
    });
    let cmd = Sleeper(read().unwrap());
    assert!(run.signal_group(9).unwrap(), "the run had ended");
    within(Duration::from_secs(5), "the command's end", || {
        !alive(cmd.0)
    });
}

/// A command nothing may stop stays in the group of whoever started the run: a SIGKILL to that group,
/// as a harness sends that gives up on a command, ends the command with the run, and a SIGINT to the
/// run alone still reaches it. A stoppable command leads a group of its own, where the kill of the
/// caller's does not reach. Mutations: start every command in a group of its own (the first row's
/// lives on); drop a SIGINT beside the run (its command is not interrupted).
#[test]
fn a_command_nothing_may_stop_ends_with_its_callers_group() {
    let dir = Scratch::new("beside");
    let start = |n: usize, flags: &[&str], script: &str| {
        let pid = dir.path(&format!("pid{n}"));
        let run = ["run", "--mem", "1M", "--label", "beside"];
        let command = ["--", "/bin/sh", "-c", script];
        let argv = run.iter().chain(flags).chain(&command).map(OsString::from);
        let argv: Vec<OsString> = argv.chain([pid.clone().into_os_string()]).collect();
        let null = File::options().read(true).write(true).open("/dev/null");
        let null = null.unwrap();
        let pass = [(0, null.as_fd()), (1, null.as_fd()), (2, null.as_fd())];
        let spec = SpawnSpec {
            program: OsStr::new(BIN),
            args: &argv,
            env: &dir.env(),
            pass: &pass,
            group: Group::Own,
            close_others: true,
            search: Search::NoRelativeEntries,
        };
        let run = Killed(Child::spawn(&spec).unwrap());
        (run, Sleeper(pid_in(&pid)))
    };
    let sleep = "echo $$ > \"$0\"; exec sleep 20";
    for (n, (flags, lives)) in [(&[][..], false), (&["--restart=yes"], true)]
        .into_iter()
        .enumerate()
    {
        let (run, cmd) = start(n, flags, sleep);
        assert!(run.signal_group(9).unwrap(), "the run had ended");
        until("the run's end", || run.try_reap().unwrap().is_some());
        match lives {
            true => assert!(alive(cmd.0), "{flags:?}"),
            false => until("the command's end", || !alive(cmd.0)),
        }
    }
    let trap = "trap 'exit 7' INT; echo $$ > \"$0\"; while :; do sleep 0.05; done";
    let (run, _cmd) = start(2, &[], trap);
    assert!(run.signal(2).unwrap(), "the run had ended");
    assert_eq!(run.code(), 7);
}

/// A command the test's run started, killed by its pid when the test lets go of it.
struct Sleeper(i32);

impl Drop for Sleeper {
    fn drop(&mut self) {
        if alive(self.0) {
            let pid = self.0.to_string();
            let _ = Command::new("kill").args(["-9", &pid]).status();
        }
    }
}
