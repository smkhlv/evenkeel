//! A run at a terminal, through the built binary on temporary state directories (PROTOCOL.md
//! sections 8, 13.2 and 19): what the keys that interrupt, quit and stop a job do to the run and to
//! its command, alone and in a pipeline a shell started, and that a signal reaches the command once,
//! there and without a terminal. What else a run does with the signals it gets without one is in
//! `run_signals.rs`.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use conform::{BIN, Client, Machine, until, until_or};
use evenkeel_sys::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, inherited};
use evenkeel_sys::testhook::on_new_terminal;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

const INTERRUPT: &str = "\x03";
const STOP: &str = "\x1a";
const QUIT: &str = "\x1c";

/// The command of these runs: a shell that adds each signal it gets to `$0.signals`, writes its
/// process id to `$0.pid` and ends once `$0.release` is there or its directory is gone; SIGHUP ends
/// it once it is added, and so does any signal that finds `$0.last` there. It lets go of its copy of
/// the hold first, which a program it is just starting would keep for a moment after a signal ended
/// them all. The `/bin/sh` of macOS drops a SIGINT that comes while it handles another signal: a test
/// sends SIGINT before all others.
const LOGGING: &str = r#"
eval "exec ${EVENKEEL_HOLD_FD:-3}<&-"
got() {
    end=
    if [ $1 = HUP ] || [ -e "$0.last" ]; then end=now; fi
    echo $1 >> "$0.signals"
    if [ $end ]; then trap - $1; kill -$1 $$; fi
}
for s in INT QUIT TERM HUP; do trap "got $s" $s; done
echo $$ > "$0.new"; mv "$0.new" "$0.pid"
while [ ! -e "$0.release" ] && [ -d "${0%/*}" ]; do sleep 1 & wait $!; done
"#;

/// What the shell of [`at_a_shell`] prints when it takes the next line.
const PROMPT: &str = "next$ ";

/// The files the command [`LOGGING`] of a run and its test talk through, by the path they start with.
struct Files(PathBuf);

impl Files {
    fn of(m: &Machine) -> Files {
        Files(m.path("cmd"))
    }

    fn path(&self, end: &str) -> PathBuf {
        self.0.with_extension(end)
    }

    fn read(&self, end: &str) -> String {
        fs::read_to_string(self.path(end)).unwrap_or_default()
    }

    /// Tells the command to end: now, by itself, with `release`, or by its next signal with `last`.
    fn tell(&self, end: &str) {
        // The directory is gone when the test ends before this.
        let _ = File::create(self.path(end));
    }

    /// The process id of the command, once it has started; `said` is what its run said by then.
    fn command(&self, said: impl Fn() -> String) -> i32 {
        until_or("command", said, || self.path("pid").exists());
        self.read("pid").trim().parse().unwrap()
    }

    /// The signals the command got, one after the other.
    fn signals(&self) -> String {
        self.read("signals")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Waits until the last signal the command got is `name`.
    fn got(&self, name: &str) {
        let last = || self.signals().ends_with(name);
        until(&format!("{name} of the command"), last);
    }
}

/// `run FLAGS --label cmd --mem 256M -- COMMAND`, with the command [`LOGGING`] and its `files`.
fn logging_run(flags: &str, files: &Files) -> Vec<OsString> {
    let run = format!("run {flags} --label cmd --mem 256M -- /bin/sh -c");
    let run = run.split_whitespace().chain([LOGGING]).map(OsString::from);
    run.chain([files.0.clone().into()]).collect()
}

/// A program that leads the session of a terminal of its own, its input and its output. When the test
/// lets go of it, it is killed and its terminal hung up, which ends what it left there.
struct AtTerminal {
    leader: Child,
    keys: File,
    screen: Screen,
    files: Files,
}

/// What a terminal has shown so far. A thread reads it all the time: a program waits until its
/// terminal has shown everything, even as it exits.
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Screen {
    fn of(keys: &File) -> Screen {
        // Both ends of a terminal's master share one file description, where a read that waits keeps
        // every write out. This sets it not to wait, whatever kind of file it is.
        let master = UnixStream::from(OwnedFd::from(keys.try_clone().unwrap()));
        master.set_nonblocking(true).unwrap();
        let mut master = File::from(OwnedFd::from(master));
        let screen = Screen(Arc::new(Mutex::new(Vec::new())));
        let shown = Arc::downgrade(&screen.0);
        std::thread::spawn(move || {
            let mut some = [0; 4096];
            while let Some(shown) = shown.upgrade() {
                // It fails while there is nothing to show, and once nobody has the terminal open.
                if let Ok(n) = master.read(&mut some) {
                    shown.lock().unwrap().extend(&some[..n]);
                }
                drop(shown);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        screen
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// `program` with `args` as `client` starts it, at a new terminal.
fn at_terminal(m: &Machine, client: Client<'_>, program: &str, args: &[OsString]) -> AtTerminal {
    signals_are_heard();
    let mut command = client.command("/bin/sh");
    command.args(["-c", "exec \"$@\" >&0 2>&0", "sh", program]);
    command.args(args);
    let keys = on_new_terminal(&mut command).unwrap().into();
    let screen = Screen::of(&keys);
    AtTerminal {
        leader: command.spawn().unwrap(),
        keys,
        screen,
        files: Files::of(m),
    }
}

/// Fails the test where its processes would inherit SIGINT or SIGQUIT as ignored: a shell cannot
/// trap a signal that was ignored as it started.
fn signals_are_heard() {
    let ignored = &inherited().ignored;
    let heard = !ignored.contains(SIGINT) && !ignored.contains(SIGQUIT);
    assert!(
        heard,
        "these tests were started with SIGINT or SIGQUIT ignored, as by `sh -c 'x &'`"
    );
}

/// [`logging_run`] of a stoppable command at a new terminal, in the foreground there.
fn run_at_terminal(m: &Machine) -> AtTerminal {
    let args = logging_run("--restart=yes", &Files::of(m));
    at_terminal(m, m.client(), BIN, &args)
}

/// An interactive shell at a new terminal, once it takes a line. [`typed_run`] is what a run is in
/// one.
fn at_a_shell(m: &Machine) -> AtTerminal {
    let client = m.client().set("ENV", "").set("TERM", "dumb");
    let client = client.set("BIN", BIN).set("LOG", LOGGING);
    let client = client.set("AS", m.path("cmd"));
    // The shell that starts it would drop a `PS1` of its own environment.
    let prompt = format!("PS1={PROMPT}");
    let shell = [&prompt, "/bin/sh", "-i"].map(OsString::from);
    let shell = at_terminal(m, client, "env", &shell);
    until("prompt", || shell.prompts() == 1);
    shell
}

/// `evenkeel run FLAGS --label cmd --mem 256M -- COMMAND` as a person types it at [`at_a_shell`],
/// with the command [`LOGGING`].
fn typed_run(flags: &str) -> String {
    format!(r#""$BIN" run {flags} --label cmd --mem 256M -- /bin/sh -c "$LOG" "$AS""#)
}

impl AtTerminal {
    fn press(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    /// The process id of the run's command, once it has started.
    fn command(&self) -> i32 {
        self.files.command(|| self.screen.text())
    }

    /// Presses `key` and waits until the run's command got another signal.
    fn press_for_a_signal(&mut self, key: &str) {
        let before = self.files.signals();
        self.press(key);
        until("signal of the command", || self.files.signals() != before);
    }

    /// How often the shell asked for a line.
    fn prompts(&self) -> usize {
        self.screen.text().matches(PROMPT).count()
    }

    /// The exit status of the program at the terminal, once it has ended by itself.
    fn code(&mut self) -> i32 {
        let mut end = None;
        let ended = || {
            end = self.leader.try_wait().unwrap();
            end.is_some()
        };
        until_or("end", || self.screen.text(), ended);
        let end = end.unwrap();
        end.code().unwrap_or_else(|| panic!("ended by {end:?}"))
    }
}

impl Drop for AtTerminal {
    fn drop(&mut self) {
        self.files.tell("release");
        let _ = self.leader.kill();
        let _ = self.leader.wait();
        // What a failed test left stopped never ends by itself: the command, and the run over it.
        // Each has the path of the test's files among its arguments, so the pid is still theirs.
        let Ok(command) = self.files.read("pid").trim().parse::<i32>() else {
            return;
        };
        let run = ps(command, "ppid=").and_then(|of| of[0].parse().ok());
        for pid in [Some(command), run].into_iter().flatten() {
            let line = ps(pid, "command=").unwrap_or_default().join(" ");
            if line.contains(&*self.files.0.to_string_lossy()) {
                kill(pid, "KILL");
            }
        }
    }
}

/// The fields `of` of the process `pid`, one the test started, as `ps` shows them; none once it has
/// ended.
fn ps(pid: i32, of: &str) -> Option<Vec<String>> {
    let pid = pid.to_string();
    let ps = Command::new("ps")
        .args(["-ww", "-o", of, "-p", &pid])
        .output();
    let text = String::from_utf8(ps.unwrap().stdout).unwrap();
    let fields: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    (!fields.is_empty()).then_some(fields)
}

fn stopped(pid: i32) -> bool {
    ps(pid, "stat=").is_some_and(|state| state[0].starts_with('T'))
}

/// The process ids of the parent and of the group of `pid`.
fn parent_and_group(pid: i32) -> (i32, i32) {
    let both = ps(pid, "ppid=,pgid=").unwrap();
    (both[0].parse().unwrap(), both[1].parse().unwrap())
}

/// Sends the signal `name` to `pid` alone, a process this test started.
fn kill(pid: i32, name: &str) {
    let args = [format!("-{name}"), pid.to_string()];
    let _ = Command::new("kill").args(args).status();
}

/// Fails the test unless nothing a run published is left.
fn nothing_left(m: &Machine) {
    m.section_left();
    assert_eq!((m.names("queue"), m.names("holds")), (vec![], vec![]));
}

/// At a terminal the command is in the run's own group, which Ctrl-C and Ctrl-\ signal as a whole:
/// each key reaches the command once, as the run passes neither on. A SIGTERM and a SIGHUP somebody
/// sends to the run alone it does pass on, once each, after which its status is the command's. It
/// handles what it gets in that order, so once SIGTERM is there no signal of a key can still come.
/// Mutations: pass SIGINT on at a terminal too, and the command gets some of them twice; pass on
/// nothing there, and SIGTERM never comes.
#[test]
fn each_signal_reaches_a_command_at_a_terminal_once() {
    let m = Machine::new("terminal", 256);
    let mut run = run_at_terminal(&m);
    let pid = i32::try_from(run.leader.id()).unwrap();
    assert_eq!(parent_and_group(run.command()), (pid, pid));
    // Two at one moment may reach a shell as one: with several keys a second one shows.
    for key in [INTERRUPT, INTERRUPT, INTERRUPT, QUIT, QUIT, QUIT] {
        run.press_for_a_signal(key);
    }
    for name in ["TERM", "HUP"] {
        kill(pid, name);
        run.files.got(name);
    }
    assert_eq!(run.code(), 128 + SIGHUP, "{}", run.screen.text());
    let want = "INT INT INT QUIT QUIT QUIT TERM HUP";
    assert_eq!(run.files.signals(), want);
    nothing_left(&m);
}

/// Without a terminal the command is in a group of its own, and the run passes on to it each signal
/// it gets itself, once; its status is the command's. Mutation: pass each on again as long as the
/// command lives, and it gets a second one.
#[test]
fn each_signal_reaches_a_command_without_a_terminal_once() {
    signals_are_heard();
    let m = Machine::new("no terminal", 256);
    let files = Files::of(&m);
    let run = m.client();
    let run = run.start("cmd", logging_run("--restart=yes", &files));
    let command = files.command(|| run.stderr());
    assert_eq!(parent_and_group(command), (run.pid(), command));
    for (sig, name) in [
        (SIGINT, "INT"),
        (SIGQUIT, "QUIT"),
        (SIGTERM, "TERM"),
        (SIGHUP, "HUP"),
    ] {
        run.signal(sig);
        files.got(name);
    }
    run.exits(128 + SIGHUP);
    assert_eq!(files.signals(), "INT QUIT TERM HUP");
    nothing_left(&m);
}

/// A command that a signal ends at a terminal gives its run 128 and the signal's number, and the run
/// log says the same: Ctrl-C, which reaches both, and a SIGTERM to the run alone. Mutation: call a
/// command that a signal ended a success.
#[test]
fn a_command_a_signal_ends_at_a_terminal_gives_the_run_its_status() {
    for (sig, name) in [(SIGINT, "INT"), (SIGTERM, "TERM")] {
        let m = Machine::new(&format!("ended by {name}"), 256);
        let mut run = run_at_terminal(&m);
        let (pid, _) = parent_and_group(run.command());
        run.files.tell("last");
        if sig == SIGINT {
            run.press(INTERRUPT);
        } else {
            kill(pid, name);
        }
        assert_eq!(run.code(), 128 + sig, "{name}: {}", run.screen.text());
        assert_eq!(run.files.signals(), name);
        assert_eq!(m.logged("cmd")["exit"], 128 + sig, "{name}");
        nothing_left(&m);
    }
}

/// Ctrl-C ends a run that waits at a terminal with 130, its command never started and its ticket
/// withdrawn. Mutation: a wait that goes on whatever signal comes.
#[test]
fn an_interrupt_ends_a_wait_at_a_terminal() {
    let m = Machine::new("terminal wait", 256);
    let holder = m.run("holder", &["--mem", "256M"]);
    holder.running();
    let mut run = run_at_terminal(&m);
    m.queued("cmd");
    run.press(INTERRUPT);
    assert_eq!(run.code(), 130, "{}", run.screen.text());
    let said = "evenkeel: interrupted while waiting\r\n";
    until("line of the interrupted run", || {
        run.screen.text().ends_with(said)
    });
    assert!(!run.files.path("pid").exists(), "its command started");
    holder.finish();
    nothing_left(&m);
}

/// Ctrl-Z stops the job, the run and its command alike, so that the shell takes the next line, and
/// `fg` has both go on: at the terminal, and in a pipeline, with a command in a group of its own,
/// which only the run can signal, and with one in the job's. The command gets no other signal.
/// Mutations: the run does not stop itself, and the shell never asks again; it does not pass the
/// stop on to a command in a group of its own; it does not have it continue.
#[test]
fn a_stop_key_stops_the_job_and_fg_continues_it() {
    std::thread::scope(|s| {
        for (name, line, own_group) in [
            ("alone", "RUN", false),
            ("pipe apart", "true | RUN | cat", true),
            ("pipe beside", "true | RUN | cat", false),
        ] {
            s.spawn(move || stop_and_continue(name, line, own_group));
        }
    });
}

fn stop_and_continue(name: &str, line: &str, own_group: bool) {
    let m = Machine::new(&format!("stop key {name}"), 256);
    let mut shell = at_a_shell(&m);
    let run = typed_run(if own_group { "--restart=yes" } else { "" });
    shell.press(&(line.replace("RUN", &run) + "\n"));
    let command = shell.command();
    let (run, group) = parent_and_group(command);
    assert_eq!(group == command, own_group, "{name}: the command's group");
    let prompts = shell.prompts();
    shell.press(STOP);
    until(&format!("prompt over the stopped job {name}"), || {
        shell.prompts() > prompts
    });
    until(&format!("stop of both in {name}"), || {
        stopped(run) && stopped(command)
    });
    shell.press("fg\n");
    until(&format!("return of both in {name}"), || {
        !stopped(run) && !stopped(command)
    });
    shell.files.tell("release");
    let said = || shell.screen.text();
    until_or(&format!("end of {name}"), said, || {
        ps(run, "pid=").is_none()
    });
    assert_eq!(m.logged("cmd")["exit"], 0, "{name}");
    assert_eq!(shell.files.signals(), "", "{name}");
    nothing_left(&m);
    until(&format!("prompt after {name}"), || {
        shell.prompts() > prompts + 1
    });
    shell.press("exit 0\n");
    assert_eq!(shell.code(), 0, "{name}: {}", shell.screen.text());
}

/// In a pipeline a stoppable command has a group of its own, which the terminal does not signal: a
/// Ctrl-C reaches it through the run alone, once each time, and the one that ends it is the run's
/// status. Mutation: the run drops SIGINT whatever the command's place, as at a terminal, and the
/// command never gets one.
#[test]
fn an_interrupt_reaches_a_command_in_a_pipeline_once() {
    let m = Machine::new("pipeline", 256);
    let mut shell = at_a_shell(&m);
    let run = typed_run("--restart=yes");
    shell.press(&format!("true | {run} | cat\n"));
    let command = shell.command();
    let (run, group) = parent_and_group(command);
    assert_eq!(group, command, "the command's group");
    for _ in 0..3 {
        shell.press_for_a_signal(INTERRUPT);
    }
    shell.files.tell("last");
    shell.press(INTERRUPT);
    let said = || format!("{}; {}", shell.files.signals(), shell.screen.text());
    until_or("end of the run", said, || ps(run, "pid=").is_none());
    assert_eq!(shell.files.signals(), "INT INT INT INT");
    assert_eq!(m.logged("cmd")["exit"], 128 + SIGINT);
    nothing_left(&m);
}
