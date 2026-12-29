//! What the conformance tests share: a machine of its own for each test, whose state directory's
//! path has a space in it and whose configuration leaves the room the test names; clients of it,
//! whose command is the test program itself; and a reader of the state directory. The reader
//! follows PROTOCOL.md sections 4, 6 and 7 and shares no parser with evenkeel, so that a defect of
//! evenkeel's reading cannot hide behind the same defect here. A test signals only the processes
//! it started, and each of them ends with the test: a client is killed when the test lets go of
//! it, and a command that outlives its client ends once the test's directory is gone.
#![allow(dead_code)]

#[path = "run.rs"]
mod run;
#[path = "script.rs"]
mod script;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use evenkeel_sys::fs::try_lock_exclusive;
use evenkeel_sys::host::wall_ns;
use evenkeel_sys::signal::{SIGCONT, SIGKILL};
use evenkeel_sys::spawn::{Child, Exit, Group, Search, SpawnSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[allow(unused_imports)]
pub use run::{BIN, until, within};
use run::{BOUND, Killed, Scratch};

/// The headroom every evenkeel of these tests reads, in MiB. The reserve is what it has above the
/// room a test names, so the holds share exactly that room, whatever this Mac's memory is doing.
pub const HEADROOM: u64 = 4096;
/// The exit status of a refusal.
pub const REFUSED: i32 = 75;
/// SIGSTOP, which evenkeel itself never sends to another process.
pub const SIGSTOP: i32 = if cfg!(target_os = "macos") { 17 } else { 19 };
/// The directories a client publishes into, the state directory itself first.
pub const LAYOUT: [&str; 8] = [
    "", "queue", "holds", "cancel", "start", "order", "quiet", "nostop",
];
/// Set for a run's command: the path its files start with.
const COMMAND: &str = "CONFORM_COMMAND";

/// The configuration that leaves `room` MiB to the holds, with `more` after it. Its first line is
/// the queue rule these tests are about: what they prove is the memory rule's.
pub fn config(room: u64, more: &str) -> String {
    let reserve = HEADROOM - room;
    format!("[queue]\nrule = \"memory\"\n[memory]\nreserve = \"{reserve}M\"\n{more}")
}

/// Waits for `what` as [`until`] does; when it does not come, the test fails with what `said` says
/// by then.
pub fn until_or(what: &str, said: impl Fn() -> String, mut came: impl FnMut() -> bool) {
    let end = Instant::now() + BOUND;
    while !came() {
        assert!(
            Instant::now() < end,
            "no {what} after {BOUND:?}: {}",
            said()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Says why a test is skipped, past the harness, which shows nothing of a test that passes.
pub fn skipped(why: &str) {
    let line = format!("skipped: {why}\n");
    io::stderr().write_all(line.as_bytes()).unwrap();
}

/// What a run's command found as it started: one line of `<COMMAND>.started` for each start.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Started {
    pub pid: i32,
    /// The wall clock then, never shifted by a test.
    pub at: i64,
    pub hold: String,
    pub unbudgeted: String,
    /// Its open descriptors, and the file at 3.
    pub fds: Vec<i32>,
    pub fd3: Option<(u64, u64)>,
    /// When its run arrived, as the hold at 3 says.
    pub arrived: Option<i64>,
}

/// The command of a run: this test program again, running its test `command` alone.
pub fn command_line() -> Vec<OsString> {
    let exe = std::env::current_exe().unwrap().into_os_string();
    let harness = "--exact command --nocapture --test-threads=1 --quiet";
    let harness = harness.split(' ').map(OsString::from);
    std::iter::once(exe).chain(harness).collect()
}

/// What that command does; each test program calls it from its test `command`. With `COMMAND`
/// set it adds what it inherited to `<COMMAND>.started`, waits for the file `<COMMAND>.release`,
/// adds the wall clock to `<COMMAND>.ended` and returns, so that it exits 0. It goes on when its
/// run is killed. Without its directory it ends, and after a minute at the latest. Without
/// `COMMAND` it does nothing.
pub fn play() {
    let Some(base) = std::env::var_os(COMMAND).map(PathBuf::from) else {
        return;
    };
    let var = |name| std::env::var_os(name).map_or(String::new(), |v| v.to_string_lossy().into());
    let fds = if cfg!(target_os = "macos") {
        "/dev/fd"
    } else {
        "/proc/self/fd"
    };
    // On a loaded Mac a stat of an open descriptor's path fails now and then with EBADF; asked
    // again it answers.
    let open = |n: &i32| (0..3).any(|_| fs::metadata(format!("{fds}/{n}")).is_ok());
    // Opened, not stat'ed: macOS gives `/dev/fd/3` itself the device of `/dev`.
    let at = std::env::var("EVENKEEL_HOLD_FD").unwrap_or_else(|_| "3".to_owned());
    let fd3 = File::open(format!("{fds}/{at}")).ok();
    let body = fd3.as_ref().and_then(|hold| {
        let mut body = vec![0; 1 << 16];
        let n = hold.read_at(&mut body, 0).ok()?;
        serde_json::from_slice::<Value>(&body[..n]).ok()
    });
    let fd3 = fd3.and_then(|hold| hold.metadata().ok());
    let started = Started {
        pid: std::process::id().cast_signed(),
        at: wall_ns(),
        hold: var("EVENKEEL_HOLD"),
        unbudgeted: var("EVENKEEL_UNBUDGETED"),
        fds: (0..64).filter(open).collect(),
        fd3: fd3.map(|m| (m.dev(), m.ino())),
        arrived: body.and_then(|b| b["arrival_ns"].as_i64()),
    };
    let add = |file: &str, line: &str| {
        let to = OpenOptions::new()
            .create(true)
            .append(true)
            .open(beside(&base, file));
        // The directory is gone when the test has ended meanwhile.
        let _ = to.and_then(|mut to| to.write_all(line.as_bytes()));
    };
    add(
        "started",
        &(serde_json::to_string(&started).unwrap() + "\n"),
    );
    let (release, dir) = (beside(&base, "release"), base.parent().unwrap());
    let end = Instant::now() + Duration::from_secs(60);
    while !release.exists() && dir.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    add("ended", &format!("{}\n", wall_ns()));
}

/// The path `<base>.<file>`.
fn beside(base: &Path, file: &str) -> PathBuf {
    let mut path = base.as_os_str().to_owned();
    path.push(".");
    path.push(file);
    path.into()
}

/// The files the command of a run and its test talk through, which start with one path.
#[derive(Clone)]
pub struct Journal(PathBuf);

impl Journal {
    /// Tells the command to end.
    pub fn release(&self) {
        // The directory is gone when the test ends before its job.
        let _ = File::create(beside(&self.0, "release"));
    }

    /// What each start of the command found.
    pub fn starts(&self) -> Vec<Started> {
        let text = fs::read_to_string(beside(&self.0, "started")).unwrap_or_default();
        let whole = text.split_inclusive('\n').filter(|l| l.ends_with('\n'));
        whole.map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// The wall clock as the command ended by itself.
    pub fn ended(&self) -> Option<i64> {
        let text = fs::read_to_string(beside(&self.0, "ended")).ok()?;
        text.strip_suffix('\n')?.parse().ok()
    }
}

/// One machine: a state directory and the files of its clients, in a directory of the test's own
/// that is removed when the test ends.
pub struct Machine {
    dir: Scratch,
    started: AtomicU32,
}

impl Machine {
    /// The machine of the test `name`, calm, with `room` MiB for its holds.
    pub fn new(name: &str, room: u64) -> Machine {
        let dir = Scratch::new(&format!("conform {name}"));
        DirBuilder::new().mode(0o700).create(dir.state()).unwrap();
        let started = AtomicU32::new(0);
        let machine = Machine { dir, started };
        machine.calm(1000, "");
        machine.configure(&config(room, ""));
        machine
    }

    /// The path `name` in the test's directory, outside the state directory.
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    /// The path `name` in the state directory.
    pub fn state(&self, name: &str) -> PathBuf {
        self.dir.state().join(name)
    }

    /// The state directory's path, as `EVENKEEL_STATE_DIR` gives it.
    pub fn dir(&self) -> String {
        self.dir.state().into_os_string().into_string().unwrap()
    }

    /// Replaces `config.toml` in one step.
    pub fn configure(&self, text: &str) {
        self.replace("config.toml", text);
    }

    /// Replaces the file `name` of the state directory in one step, written outside it and then
    /// renamed into it: a client may read it at any moment.
    pub fn replace(&self, name: &str, text: &str) {
        let aside = self.path(&format!("{name}.new"));
        let mut to = OpenOptions::new();
        let to = to.write(true).create(true).truncate(true).mode(0o600);
        to.open(&aside).unwrap().write_all(text.as_bytes()).unwrap();
        fs::rename(aside, self.state(name)).unwrap();
    }

    /// The machine is calm, with `used` MiB of swap in use, for every client from its next reading
    /// on; `more` is readings besides, a line each. A restart then waits for no calm time.
    pub fn calm(&self, used: u64, more: &str) {
        let calm = run::calm(used) + "PressureLevel 1\n";
        self.dir.readings(&(calm + more));
    }

    /// The machine has no swap room left and its swap use grew to `used` MiB, more than it was: the
    /// first sample of it is at the floor, and those of the next 30 s.
    pub fn floor(&self, used: u64) {
        self.dir.readings(&run::floor(used));
    }

    /// Steps the wall clock of every client to `by` (a Go duration) off the real one.
    pub fn step_clock(&self, by: &str) {
        self.dir.hook("realtime-offset", by);
    }

    /// A client of this machine: its environment is the test's with no evenkeel context, and its
    /// home directory is the test's own.
    pub fn client(&self) -> Client<'_> {
        let mut env = self.dir.env();
        env.retain(|(name, _)| name != "HOME");
        env.push(("HOME".into(), self.dir.0.clone().into()));
        let headroom = HEADROOM.to_string();
        env.push(("EVENKEEL_TESTHOOK_HEADROOM_MIB".into(), headroom.into()));
        Client { machine: self, env }
    }

    /// `evenkeel run --restart=yes --label NAME FLAGS -- COMMAND`, started.
    pub fn run(&self, name: &str, flags: &[&str]) -> Job {
        self.client().run(name, flags)
    }

    /// `evenkeel run --label NAME FLAGS -- docker COMMAND`, started: container work, by the name of
    /// its program. `docker` is a script that starts what follows it.
    pub fn docker(&self, name: &str, flags: &[&str]) -> Job {
        let docker = self.path("docker");
        if !docker.exists() {
            script::script(&docker, "#!/bin/sh\nexec \"$@\"\n");
        }
        let run = [&["run", "--label", name], flags, &["--"]].concat();
        let args = run.iter().map(OsString::from).chain([docker.into()]);
        self.client()
            .start(name, args.chain(command_line()).collect())
    }

    /// `evenkeel ARGS`, run to its end: its exit status and its stderr.
    pub fn evenkeel(&self, args: &[&str]) -> (i32, String) {
        self.client().evenkeel(args)
    }

    /// What `evenkeel ARGS` prints, which must exit 0.
    pub fn prints(&self, args: &[&str]) -> String {
        let n = self.started.fetch_add(1, SeqCst);
        let args = args.iter().map(OsString::from).collect();
        let job = self.client().start(&format!("client{n}"), args);
        job.exits(0);
        job.stdout()
    }

    /// The document `evenkeel status --json` prints.
    pub fn status(&self) -> Value {
        serde_json::from_str(&self.prints(&["status", "--json"])).unwrap()
    }

    /// The journal of the command of the job `name`, whether or not there is one yet.
    pub fn journal(&self, name: &str) -> Journal {
        Journal(self.path(name))
    }

    /// The entries of the directory `sub` in name order, which without overrides is the queue's,
    /// and the names that are neither an entry's nor a temporary's.
    fn listing(&self, sub: &str) -> (Vec<Entry>, Vec<String>) {
        let dir = self.state(sub);
        let mut files: Vec<String> = fs::read_dir(&dir).map_or(Vec::new(), |files| {
            files
                .flatten()
                .map(|f| f.file_name().into_string().unwrap())
                .collect()
        });
        files.retain(|f| !f.starts_with(".tmp-"));
        files.sort();
        let (names, strays): (Vec<_>, Vec<_>) =
            files.into_iter().partition(|f| fields(f).is_some());
        let read = |f: String| Entry::read(&dir, f);
        (names.into_iter().filter_map(read).collect(), strays)
    }

    /// The tickets, live and dead, in name order.
    pub fn tickets(&self) -> Vec<Entry> {
        let (tickets, strays) = self.listing("queue");
        assert!(strays.is_empty(), "strays in queue/: {strays:?}");
        tickets
    }

    /// The holds, live and dead, in the order they started.
    pub fn holds(&self) -> Vec<Entry> {
        let (holds, strays) = self.listing("holds");
        assert!(strays.is_empty(), "strays in holds/: {strays:?}");
        holds
    }

    /// The live ticket of `label`.
    pub fn ticket(&self, label: &str) -> Option<Entry> {
        let mut tickets = self.tickets().into_iter();
        tickets.find(|t| t.live && t.label() == label)
    }

    /// The live hold of `label`.
    pub fn hold(&self, label: &str) -> Option<Entry> {
        let mut holds = self.holds().into_iter();
        holds.find(|h| h.live && h.label() == label)
    }

    /// The live ticket of `label`, once there is one.
    pub fn queued(&self, label: &str) -> Entry {
        let mut ticket = None;
        until(&format!("ticket of {label}"), || {
            ticket = self.ticket(label);
            ticket.is_some()
        });
        ticket.unwrap()
    }

    /// The live hold of `label`, once there is one.
    pub fn held(&self, label: &str) -> Entry {
        let mut hold = None;
        until(&format!("hold of {label}"), || {
            hold = self.hold(label);
            hold.is_some()
        });
        hold.unwrap()
    }

    /// The live hold of `label`, once its run has measured its command and a shared sample lists it
    /// with what it measured: from then on a stop round finds the hold among the running ones.
    pub fn ticked(&self, label: &str) -> Entry {
        let mut hold = None;
        until(&format!("sample of {label}"), || {
            hold = self.hold(label);
            let watch = self.json("watch.json").unwrap_or_default();
            let jobs = watch["sample"]["jobs"].as_array();
            hold.as_ref().is_some_and(|h| {
                let of = |j: &Value| j["hold"] == *h.file && j["footprint_mib"].as_u64() > Some(0);
                h.number("sampled_ns") > 0 && jobs.is_some_and(|jobs| jobs.iter().any(of))
            })
        });
        hold.unwrap()
    }

    /// What the last stop round decided, `detector` of `watch.json`, once a round has listed the
    /// holds it stops, or that it stops none.
    pub fn round(&self) -> Value {
        let mut detector = Value::Null;
        until("stop round", || {
            detector = self.json("watch.json").unwrap_or_default()["detector"].take();
            detector["last_round_ns"].as_i64() > Some(0)
        });
        detector
    }

    /// Lists the hold of `label` in `watch.json` as stopped by a floor round, as another client's
    /// tick would: its run stops its command at its next tick, 2 s away at most.
    pub fn order_stop(&self, label: &str) {
        let hold = self.held(label).file;
        let _section = self.enter();
        let mut watch = self.json("watch.json").unwrap_or_default();
        let round = &mut watch["detector"];
        let last = round["last_round_ns"].as_i64().unwrap_or(0);
        round["last_round_ns"] = (last + 1).into();
        round["round_floor"] = true.into();
        round["observed"] = false.into();
        round["stop"] = vec![hold].into();
        self.replace("watch.json", &watch.to_string());
    }

    /// Fails the test when `label` has a hold.
    pub fn no_hold(&self, label: &str, why: &str) {
        assert!(self.hold(label).is_none(), "{label} has a hold: {why}");
    }

    /// Waits until the waiting run `label` has held an election that began after this call, or
    /// has left the queue. A waiter refreshes its ticket before its election, so between two
    /// refreshes seen here lies a whole one.
    pub fn elected(&self, label: &str) {
        for _ in 0..2 {
            let Some(before) = self.ticket(label) else {
                return;
            };
            until(&format!("refresh of {label}"), || {
                let now = self.ticket(label);
                now.is_none_or(|t| t.mtime_ns != before.mtime_ns)
            });
        }
    }

    /// What the live holds reserve together, in MiB.
    pub fn reserved(&self) -> i64 {
        let live = self.holds().into_iter().filter(|h| h.live);
        live.map(|h| h.reserves(wall_ns())).sum()
    }

    /// The labels of the live entries of `queue/` or `holds/`, in name order.
    pub fn labels(&self, sub: &str) -> Vec<String> {
        let live = self.listing(sub).0.into_iter().filter(|e| e.live);
        live.map(|e| e.label().to_owned()).collect()
    }

    /// The names in the directory `sub`, sorted.
    pub fn names(&self, sub: &str) -> Vec<String> {
        let files = fs::read_dir(self.state(sub))
            .into_iter()
            .flatten()
            .flatten();
        let mut names: Vec<String> = files
            .map(|f| f.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Every file of the state directory by its path there, with what it holds.
    pub fn files(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
            for file in fs::read_dir(dir).unwrap() {
                let path = file.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, found);
                    continue;
                }
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                found.insert(name.to_owned(), fs::read(&path).unwrap());
            }
        }
        let mut found = BTreeMap::new();
        walk(&self.state(""), &self.state(""), &mut found);
        found
    }

    /// Fails the test unless the state directory's files are those `before` found, name by name
    /// and byte by byte.
    pub fn untouched_since(&self, before: &BTreeMap<String, Vec<u8>>) {
        let after = self.files();
        let names = |of: &BTreeMap<String, Vec<u8>>| of.keys().cloned().collect::<Vec<_>>();
        assert_eq!(names(&after), names(before), "a file came or went");
        for (name, body) in &after {
            let [was, is] = [&before[name], body].map(|b| String::from_utf8_lossy(b));
            assert_eq!(is, was, "{name} was written");
        }
    }

    /// The temporary files of the whole layout, those of `pid` alone when it is given.
    pub fn temporaries(&self, pid: Option<i32>) -> Vec<String> {
        let of = pid.map_or(".tmp-".to_owned(), |pid| format!(".tmp-{pid:010}-"));
        let all = LAYOUT.iter().flat_map(|sub| {
            let names = self.names(sub).into_iter();
            names.map(move |name| (sub, name))
        });
        let all = all.filter(|(_, name)| name.starts_with(&of));
        all.map(|(sub, name)| format!("{sub}/{name}")).collect()
    }

    /// The JSON object in the file `name` of the state directory; `None` when there is no file.
    pub fn json(&self, name: &str) -> Option<Value> {
        let text = fs::read(self.state(name)).ok()?;
        Some(serde_json::from_slice(&text).unwrap())
    }

    /// The number `key` of the file `gen`.
    fn generation(&self, key: &str) -> i64 {
        let file = self.json("gen").expect("no file gen");
        file[key].as_i64().unwrap()
    }

    /// The generation: how often a ticket or a hold came or went.
    pub fn changes(&self) -> i64 {
        self.generation("gen")
    }

    /// The lines of the run log, oldest first.
    pub fn log(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.state("log/runs.jsonl")).unwrap_or_default();
        let lines = text.lines().map(serde_json::from_str);
        lines.map(Result::unwrap).collect()
    }

    /// The run-log line of `label`, once its run wrote one.
    pub fn logged(&self, label: &str) -> Value {
        let mut line = None;
        until(&format!("run-log line of {label}"), || {
            line = self.log().into_iter().find(|l| l["label"] == label);
            line.is_some()
        });
        line.unwrap()
    }

    /// Adds `n` finished runs of `label` to the run log, with the keys `more` of their lines: what
    /// the next run of the label learns from.
    pub fn learn(&self, label: &str, n: usize, more: &str) {
        let _ = DirBuilder::new().mode(0o700).create(self.state("log"));
        let line = format!(
            r#"{{"time_ns":{},"label":"{label}","waited_s":0,"ran_s":1,"exit":0,"fail_open":"",{more}}}"#,
            wall_ns()
        );
        let mut log = OpenOptions::new();
        let log = log.append(true).create(true).mode(0o600);
        let mut log = log.open(self.state("log/runs.jsonl")).unwrap();
        log.write_all(format!("{line}\n").repeat(n).as_bytes())
            .unwrap();
    }

    /// The admission lock, once it is this process's: no client is inside the section until the
    /// file is dropped.
    pub fn enter(&self) -> File {
        let mut lock = OpenOptions::new();
        let lock = lock.read(true).write(true).create(true).truncate(false);
        let lock = lock.mode(0o600).open(self.state("admit.lock")).unwrap();
        until("free section", || try_lock_exclusive(lock.as_fd()).unwrap());
        lock
    }

    /// The pid `admit.lock` names while some client is inside the section, 0 while it names none:
    /// the client rewrites the file as it enters.
    pub fn inside(&self) -> Option<i64> {
        let lock = File::open(self.state("admit.lock")).ok()?;
        if try_lock_exclusive(lock.as_fd()).unwrap() {
            return None;
        }
        let body = fs::read(self.state("admit.lock")).unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        Some(body["pid"].as_i64().unwrap_or(0))
    }

    /// Waits until no client is inside the section.
    pub fn section_left(&self) {
        until("free section", || self.inside().is_none());
    }

    /// Has a client reconcile now: one whose clock is a minute ahead, so that the last
    /// reconciliation is due and every temporary file old, cancels a ticket nobody has. The
    /// refusal alone does not show that it reconciled; `reconciled_ns` does.
    pub fn reconcile(&self) {
        let before = self.generation("reconciled_ns");
        let nobody = "00000000000000000000-0000000001-000000";
        let ahead = self.client().offset("1m");
        let (code, err) = ahead.evenkeel(&["cancel", nobody]);
        assert_eq!(code, REFUSED, "{err}");
        assert_ne!(self.generation("reconciled_ns"), before, "{err}");
    }

    /// Publishes, as a client would, a live hold of `need` MiB labelled `label` of the run [`other`]:
    /// a holder that starts and ends at once. Dropping the file ends it.
    pub fn publish_hold(&self, label: &str, need: u64) -> File {
        let section = self.enter();
        let (start, pid) = (wall_ns(), other());
        let body = format!(
            r#"{{"label":"{label}","pid":{pid},"start_ns":{start},"arrival_ns":{start},"need_mib":{need},"stops":0,"footprint_mib":0,"d_user_ns":0,"d_sys_ns":0,"d_page_wait_ns":0,"normal_share":0,"sampled_ns":0,"victim":false,"learned":false,"child_exited":false}}"#
        );
        let _ = DirBuilder::new().mode(0o700).create(self.state("holds"));
        let aside = self.path("hold.new");
        let mut hold = OpenOptions::new();
        let hold = hold.read(true).write(true).create_new(true).mode(0o600);
        let mut hold = hold.open(&aside).unwrap();
        assert!(try_lock_exclusive(hold.as_fd()).unwrap());
        hold.write_all(body.as_bytes()).unwrap();
        let name = format!("holds/{start:020}-{pid:010}-000000-{label}");
        fs::rename(aside, self.state(&name)).unwrap();
        drop(section);
        hold
    }
}

/// The pid of a process that is above no run these tests start, unlike this one, inside whose hold
/// they would be: it ends with this process, whose end of its stdin it reads.
fn other() -> u32 {
    use std::process::{Child, Stdio};
    static OTHER: std::sync::OnceLock<Child> = std::sync::OnceLock::new();
    let mut cat = Command::new("cat");
    let cat = cat.stdin(Stdio::piped()).stdout(Stdio::null());
    OTHER.get_or_init(|| cat.spawn().unwrap()).id()
}

impl Drop for Machine {
    fn drop(&mut self) {
        // A command that was just told to end may add its last file while the others are removed.
        let (dir, end) = (&self.dir.0, Instant::now() + Duration::from_secs(2));
        while fs::remove_dir_all(dir).is_err() && dir.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The order key or start, the pid and the id of an entry's file name; `None` for a name that
/// does not follow the grammar.
fn fields(file: &str) -> Option<(i64, i32, &str)> {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = file.split('-').collect();
    let (&[key, pid, seq] | &[key, pid, seq, _]) = parts.as_slice() else {
        return None;
    };
    let shown = parts.get(3).is_none_or(|d| {
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'.' || b == b'_';
        (1..=32).contains(&d.len()) && d.bytes().all(word)
    });
    let fits = digits(key, 20) && digits(pid, 10) && digits(seq, 6) && shown;
    fits.then(|| (key.parse().unwrap(), pid.parse().unwrap(), &file[..38]))
}

/// A ticket or a hold as its file was when it was read.
#[derive(Clone, Debug)]
pub struct Entry {
    pub file: String,
    /// The first three fields of its name.
    pub id: String,
    pub pid: i32,
    /// The order key or the start its name begins with.
    pub key: i64,
    pub body: Value,
    /// Its lock is held, so some process holds it.
    pub live: bool,
    pub mtime_ns: i64,
    /// Its device and inode.
    pub inode: (u64, u64),
}

impl Entry {
    /// The entry `file` of `dir`; `None` once it is gone. A live one's body that does not parse is
    /// read again for a second: its holder rewrites it in place.
    fn read(dir: &Path, file: String) -> Option<Entry> {
        let (key, pid, id) = fields(&file).map(|(key, pid, id)| (key, pid, id.to_owned()))?;
        let end = Instant::now() + Duration::from_secs(1);
        loop {
            let open = File::open(dir.join(&file)).ok()?;
            let live = !try_lock_exclusive(open.as_fd()).unwrap();
            let at = open.metadata().unwrap();
            let body = fs::read(dir.join(&file)).ok()?;
            let body = match serde_json::from_slice(&body) {
                Ok(body) => body,
                Err(_) if live && Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(_) => Value::Null,
            };
            return Some(Entry {
                id,
                pid,
                key,
                body,
                live,
                mtime_ns: at.mtime() * 1_000_000_000 + at.mtime_nsec(),
                inode: (at.dev(), at.ino()),
                file,
            });
        }
    }

    pub fn label(&self) -> &str {
        self.body["label"].as_str().unwrap_or("")
    }

    /// The whole number `key` of its body; an absent one is 0.
    pub fn number(&self, key: &str) -> i64 {
        self.body[key].as_i64().unwrap_or(0)
    }

    /// What a live hold reserves at the wall clock `now` (PROTOCOL.md section 12.1): its need while
    /// its run measures it, and at least the need asked otherwise.
    pub fn reserves(&self, now: i64) -> i64 {
        let (need, sampled) = (self.number("need_mib"), self.number("sampled_ns"));
        let measured = (0..=6_000_000_000).contains(&(now - sampled)) && sampled > 0;
        if measured && self.body["child_exited"] != true {
            need
        } else {
            need.max(self.number("asked_mib"))
        }
    }
}

/// The one entry of the list `list` of a status document that is labelled `label`.
pub fn shown<'s>(status: &'s Value, list: &str, label: &str) -> &'s Value {
    let all = status[list].as_array().unwrap();
    let mut of = all.iter().filter(|e| e["label"] == label);
    let one = of.next().unwrap_or_else(|| panic!("no {label}: {status}"));
    assert!(of.next().is_none(), "two {label}: {status}");
    one
}

/// An evenkeel to start on a machine, with what the test adds to its environment.
pub struct Client<'m> {
    machine: &'m Machine,
    env: Vec<(OsString, OsString)>,
}

impl Client<'_> {
    /// `name` set to `value` in its environment.
    pub fn set(mut self, name: &str, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// It pauses at each of `points` (comma-separated), its command too when that is evenkeel.
    pub fn pausing(self, points: &str) -> Self {
        self.set("EVENKEEL_TESTHOOK_PAUSE", points)
    }

    /// Its wall clock is `by` (a Go duration) off the real one.
    pub fn offset(self, by: &str) -> Self {
        self.set("EVENKEEL_TESTHOOK_REALTIME_OFFSET", by)
    }

    /// The program `program` with this client's environment, for a test to start it its own way.
    pub fn command(self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(self.env);
        command
    }

    /// `evenkeel run --restart=yes --label NAME FLAGS -- COMMAND`, started.
    pub fn run(self, name: &str, flags: &[&str]) -> Job {
        self.run_under(name, flags, &[])
    }

    /// [`Client::run`] with `wrapper` before the command: a program that starts what follows it.
    pub fn run_under(self, name: &str, flags: &[&str], wrapper: &[&OsStr]) -> Job {
        let run = ["run", "--restart=yes", "--label", name];
        let run = run.iter().chain(flags).chain(&["--"]);
        let args = run.map(OsString::from);
        let args = args.chain(wrapper.iter().map(|&w| w.to_owned()));
        self.start(name, args.chain(command_line()).collect())
    }

    /// `evenkeel ARGS`, started in a process group of its own with no input and its output in files.
    /// `name` tells it from the test's other jobs.
    pub fn start(mut self, name: &str, args: Vec<OsString>) -> Job {
        let journal = self.machine.journal(name);
        self.env.push((COMMAND.into(), journal.0.clone().into()));
        let null = File::open("/dev/null").unwrap();
        let [out, err] = ["out", "err"].map(|f| File::create(beside(&journal.0, f)).unwrap());
        let child = Child::spawn(&SpawnSpec {
            program: OsStr::new(BIN),
            args: &args,
            env: &self.env,
            pass: &[(0, null.as_fd()), (1, out.as_fd()), (2, err.as_fd())],
            group: Group::Own,
            close_others: true,
            search: Search::NoRelativeEntries,
        });
        Job {
            name: name.to_owned(),
            child: Killed(child.unwrap()),
            released: Cell::new(false),
            hooks: self.machine.path("hooks"),
            state: self.machine.state(""),
            journal,
        }
    }

    /// `evenkeel ARGS`, run to its end: its exit status and its stderr.
    pub fn evenkeel(self, args: &[&str]) -> (i32, String) {
        let n = self.machine.started.fetch_add(1, SeqCst);
        let name = format!("client{n}");
        let job = self.start(&name, args.iter().map(OsString::from).collect());
        (job.code(), job.stderr())
    }
}

/// A client a test started. When the test lets go of it its command is told to end and it is
/// killed and reaped.
pub struct Job {
    pub name: String,
    child: Killed,
    journal: Journal,
    hooks: PathBuf,
    state: PathBuf,
    released: Cell<bool>,
}

impl Job {
    pub fn pid(&self) -> i32 {
        self.child.pid()
    }

    /// Its end, once it has ended.
    pub fn ended(&self) -> Option<Exit> {
        self.child.try_reap().unwrap().map(|(exit, _)| exit)
    }

    /// Its exit status once it has ended by itself.
    pub fn code(&self) -> i32 {
        let ended = || self.ended().is_some();
        until_or(&format!("end of {}", self.name), || self.stderr(), ended);
        match self.ended() {
            Some(Exit::Code(code)) => code,
            end => panic!("{} ended by {end:?}: {}", self.name, self.stderr()),
        }
    }

    /// Fails the test unless it ends by itself with `code`.
    pub fn exits(&self, code: i32) {
        assert_eq!(self.code(), code, "{}: {}", self.name, self.stderr());
    }

    /// Tells its command to end.
    pub fn release(&self) {
        self.released.set(true);
        self.journal.release();
    }

    /// Ends its command, and fails the test unless it then exits 0.
    pub fn finish(&self) {
        self.release();
        self.exits(0);
    }

    pub fn stdout(&self) -> String {
        fs::read_to_string(beside(&self.journal.0, "out")).unwrap_or_default()
    }

    pub fn stderr(&self) -> String {
        fs::read_to_string(beside(&self.journal.0, "err")).unwrap_or_default()
    }

    /// What each start of its command found.
    pub fn starts(&self) -> Vec<Started> {
        self.journal.starts()
    }

    pub fn has_started(&self) -> bool {
        !self.starts().is_empty()
    }

    /// What its command found at its first start, once it has started.
    pub fn running(&self) -> Started {
        let started = || self.has_started();
        until_or(
            &format!("start of {}", self.name),
            || self.stderr(),
            started,
        );
        self.starts().remove(0)
    }

    /// Sends `sig` to it alone, not to its command.
    pub fn signal(&self, sig: i32) {
        let sent = self.child.signal(sig).unwrap();
        assert!(sent, "{} had ended: {}", self.name, self.stderr());
    }

    /// Stops it with SIGSTOP.
    pub fn stop(&self) {
        self.signal(SIGSTOP);
    }

    /// Lets it go on after [`Job::stop`].
    pub fn cont(&self) {
        self.signal(SIGCONT);
    }

    /// Kills it alone and reaps it; its command goes on.
    pub fn kill(&self) {
        self.signal(SIGKILL);
        until(&format!("end of {}", self.name), || self.ended().is_some());
    }

    /// Kills its process group, which is its command's too unless a stop round may stop that.
    pub fn kill_group(&self) {
        let sent = self.child.signal_group(SIGKILL).unwrap();
        assert!(sent, "{} had ended: {}", self.name, self.stderr());
        until(&format!("end of {}", self.name), || self.ended().is_some());
    }

    fn handshake(&self, point: &str, end: &str) -> PathBuf {
        self.hooks.join(format!("{}.{point}.{end}", self.pid()))
    }

    /// Whether it waits at `point` and was not let go. It removes `reached` before `go`, so once
    /// `go` is gone a `reached` is a later pause's; asked the other way round, it could remove
    /// both between the two looks.
    pub fn is_paused(&self, point: &str) -> bool {
        !self.handshake(point, "go").exists() && self.handshake(point, "reached").exists()
    }

    /// Waits until it is paused at `point`.
    pub fn paused(&self, point: &str) {
        until(&format!("pause of {} at {point}", self.name), || {
            assert!(self.ended().is_none(), "ended: {}", self.stderr());
            self.is_paused(point)
        });
    }

    /// Lets it go on from `point`, without waiting: it may be stopped.
    pub fn let_go(&self, point: &str) {
        File::create(self.handshake(point, "go")).unwrap();
    }

    /// Lets it go on from `point`, and waits until it does.
    pub fn go(&self, point: &str) {
        self.let_go(point);
        until("end of the pause", || {
            !self.handshake(point, "go").exists() || self.ended().is_some()
        });
    }

    /// Lets it go at every pause at `point` until the answer is dropped.
    pub fn past(&self, point: &str) -> Past {
        let quit = Arc::new(AtomicBool::new(false));
        let stop = quit.clone();
        let [reached, go] = ["reached", "go"].map(|end| self.handshake(point, end));
        let release = move || {
            while !stop.load(SeqCst) {
                if !go.exists() && reached.exists() {
                    let _ = File::create(&go);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let thread = Some(std::thread::spawn(release));
        Past { quit, thread }
    }

    /// Waits until it is paused at `point` while `there` holds, letting it go at each earlier pause
    /// there.
    pub fn paused_where(&self, point: &str, there: impl Fn() -> bool) {
        loop {
            self.paused(point);
            if there() {
                return;
            }
            self.go(point);
        }
    }

    /// Waits until it is paused at `point` while it publishes into the layout's directory `sub`,
    /// where its temporary file then is.
    pub fn publishing(&self, point: &str, sub: &str) {
        self.paused_where(point, || !self.left_in(sub).is_empty());
    }

    /// Its temporary files in the layout's directory `sub`.
    pub fn left_in(&self, sub: &str) -> Vec<String> {
        let mine = format!(".tmp-{:010}-", self.pid());
        let files = fs::read_dir(self.state.join(sub)).into_iter().flatten();
        let names = files
            .flatten()
            .filter_map(|f| f.file_name().into_string().ok());
        names.filter(|name| name.starts_with(&mine)).collect()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.released.get() {
            self.release();
        }
    }
}

/// A thread that lets a job go at each pause at one point; it ends when this is dropped.
pub struct Past {
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Past {
    fn drop(&mut self) {
        self.quit.store(true, SeqCst);
        let _ = self.thread.take().map(JoinHandle::join);
    }
}
