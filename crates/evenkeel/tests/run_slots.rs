//! The slots rule and the locks, through the built binary on a temporary state directory: how many
//! heavy runs go on at once, what a light run passes, who waits for a lock and who goes past, and
//! what the status says of it.

#[path = "support/run.rs"]
mod support;

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::File;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use evenkeel_core::context::Context;
use evenkeel_core::spec::{Kib, Label, WallNs};
use evenkeel_core::store::runlog::RunRecord;
use evenkeel_sys::host::wall_ns;
use serde_json::Value;
use support::{Run, Scratch, until};

/// Long enough for a run that may start to have started, and for one that may not to have asked
/// more than once.
const SETTLED: Duration = Duration::from_millis(1500);

/// A directory for the test `name`, configured with `queue` as its `[queue]` table.
fn scratch(name: &str, queue: &str) -> Scratch {
    use std::os::unix::fs::DirBuilderExt;
    let s = Scratch::new(name);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(s.state())
        .unwrap();
    std::fs::write(s.state().join("config.toml"), format!("[queue]\n{queue}\n")).unwrap();
    s
}

impl Scratch {
    /// `evenkeel run OPTIONS --label LABEL` of a command that ends once the file `LABEL.end` is
    /// there, and makes `LABEL.on` when it starts.
    fn job(&self, label: &str, options: &[&str]) -> Run {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        let n = RUNS.fetch_add(1, Ordering::Relaxed);
        let (err, release) = (
            self.0.join(format!("err-{n}")),
            self.0.join(format!("{label}.end")),
        );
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
            release,
        }
    }

    fn on(&self, label: &str) -> bool {
        self.0.join(format!("{label}.on")).exists()
    }

    fn started(&self, label: &str) {
        until(&format!("start of {label}"), || self.on(label));
    }

    /// Fails when `label` starts within the time a run that may start needs.
    fn stays(&self, label: &str) {
        std::thread::sleep(SETTLED);
        assert!(!self.on(label), "{label} started");
    }

    /// How many tickets wait.
    fn waiting(&self) -> usize {
        let queue = std::fs::read_dir(self.state().join("queue"));
        queue.into_iter().flatten().count()
    }

    /// `evenkeel status`, as text and as the document.
    fn status(&self) -> (String, Value) {
        let said = |args: &[&str]| self.command().args(args).output().unwrap().stdout;
        let text = String::from_utf8(said(&["status"])).unwrap();
        let doc = serde_json::from_slice(&said(&["status", "--json"])).unwrap();
        (text, doc)
    }

    /// Runs `true` as `label` as often as makes the label's next run light.
    fn short(&self, label: &str) {
        for _ in 0..5 {
            let mut cmd = self.command();
            cmd.args(["run", "--label", label, "--", "sleep", "0.05"]);
            assert!(cmd.status().unwrap().success());
        }
    }
}

/// Two heavy runs go on at once and the third waits until one ends, saying how many slots are
/// taken; the status says the same, and when the third can expect to start once the runs ahead
/// have typical times. What the run's memory came to it does not say, since that decided nothing.
/// Mutations: count a slot free at two holds; leave the slots out of the waiting line; end a run that
/// waited for a slot with its memory.
#[test]
fn a_third_heavy_run_waits_for_a_slot() {
    let s = scratch("slots", "rule = \"slots\"");
    let (a, b) = (s.job("a", &[]), s.job("b", &[]));
    s.started("a");
    s.started("b");
    let c = s.job("c", &[]);
    until("the ticket", || s.waiting() == 1);
    s.stays("c");
    let said = c.stderr();
    assert!(
        said.starts_with("evenkeel: waiting for a slot: position 1 (")
            && said.contains("; 2 of 2 slots are taken; holders: "),
        "{said}"
    );
    let (text, doc) = s.status();
    assert!(text.contains("\nslots: 2 of 2 slots are taken\n"), "{text}");
    let got = [
        &doc["rule"],
        &doc["slots"],
        &doc["slots_taken"],
        &doc["run_mode"],
    ];
    assert_eq!(
        got,
        [
            &Value::from("slots"),
            &2.into(),
            &2.into(),
            &"decide".into()
        ]
    );
    assert_eq!(doc["tickets"][0]["expected_wait_s"], Value::Null);
    assert_eq!(a.finish(), 0);
    s.started("c");
    assert_eq!((b.finish(), c.finish()), (0, 0));
    assert!(!c.stderr().contains("peaked at"), "{}", c.stderr());
}

/// A light run, one whose label's last runs were all short, takes no slot and waits for no one: it
/// starts beside two heavy runs and past a waiting one, which goes on waiting. Mutations: count a
/// light hold as a taken slot; make the light run wait behind the head.
#[test]
fn a_light_run_takes_no_slot_and_waits_for_no_one() {
    let s = scratch("light", "slots = 1");
    s.short("lint");
    let heavy = s.job("heavy", &[]);
    s.started("heavy");
    let next = s.job("next", &[]);
    until("the ticket", || s.waiting() == 1);
    let lint = s.job("lint", &[]);
    s.started("lint");
    let (text, doc) = s.status();
    assert!(text.contains("\nslots: 1 of 1 slot is taken\n"), "{text}");
    let holds = doc["holds"].as_array().unwrap();
    let light = |l: &str| holds.iter().find(|h| h["label"] == l).map(|h| &h["light"]);
    let want = (Some(&Value::from(true)), Some(&Value::from(false)));
    assert_eq!((light("lint"), light("heavy")), want);
    s.stays("next");
    assert_eq!(heavy.finish(), 0);
    s.started("next");
    assert_eq!((lint.finish(), next.finish()), (0, 0));
}

/// Two runs that ask for the same lock do not go on together; the one that waits for it keeps no
/// one else waiting, and starts once the first ended, or was killed. Under the memory rule too.
/// Mutations: leave the lock out of the hold; make a run behind the waiting one wait with it.
#[test]
fn a_lock_is_held_by_one_run_at_a_time() {
    for rule in ["slots", "memory"] {
        let s = scratch(&format!("lock-{rule}"), &format!("rule = \"{rule}\""));
        let mem = ["--mem", "1M"];
        let phone = [&mem[..], &["--lock", "phone"]].concat();
        let both = [&mem[..], &["--lock", "stack", "--lock", "phone"]].concat();
        let a = s.job("a", &phone);
        s.started("a");
        let b = s.job("b", &both);
        until("the ticket", || s.waiting() == 1);
        until("the line", || !b.stderr().is_empty());
        let said = b.stderr();
        assert!(
            said.contains(": waiting for the lock phone: position 1 ("),
            "{rule}: {said}"
        );
        assert!(
            said.contains("; a pid ") && said.contains(" has the lock phone ("),
            "{said}"
        );
        let c = s.job("c", &mem);
        s.started("c");
        s.stays("b");
        let (text, doc) = s.status();
        assert!(text.contains("  lock phone  id ") && text.contains("  lock phone  lock stack"));
        assert_eq!(
            doc["tickets"][0]["locks"],
            serde_json::json!(["phone", "stack"])
        );
        // Killed, `evenkeel run` leaves its command holding the slot and the lock until it ends.
        a.child.borrow_mut().kill().unwrap();
        a.child.borrow_mut().wait().unwrap();
        std::fs::write(&a.release, "").unwrap();
        s.started("b");
        assert_eq!((b.finish(), c.finish()), (0, 0), "{rule}");
    }
}

/// The locks of a label's entry in needs.toml are asked for with those of `--lock`; an entry with
/// a bad one is a notice, and the run goes on without the entry. Mutation: read the entry's locks
/// only without `--lock`.
#[test]
fn needs_toml_names_a_labels_locks() {
    let s = scratch("needs", "rule = \"slots\"");
    let needs = "[needs.ios]\nlock = \"phone\"\n[needs.bad]\nlock = \"The Phone\"\n";
    std::fs::write(s.state().join("needs.toml"), needs).unwrap();
    let a = s.job("ios", &["--lock", "stack"]);
    s.started("ios");
    let doc = s.status().1;
    assert_eq!(
        doc["holds"][0]["locks"],
        serde_json::json!(["phone", "stack"])
    );
    let b = s.job("bad", &[]);
    s.started("bad");
    assert_eq!((a.finish(), b.finish()), (0, 0));
    let said = b.stderr();
    assert!(said.contains("\"bad\"") && said.contains("lock"), "{said}");
}

/// A run inside another takes no lock and says so, unless the outer one holds it. Mutation: say it
/// of every lock the inner run names.
#[test]
fn a_run_inside_another_takes_no_lock() {
    let s = scratch("nested", "slots = 1");
    let inner = |locks: &[&str]| {
        let mut cmd = s.command();
        cmd.args(["run", "--lock", "phone", "--"]).arg(support::BIN);
        let out = cmd.arg("run").args(locks).args(["--", "true"]).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    assert_eq!(inner(&[]), "");
    assert_eq!(inner(&["--lock", "phone"]), "");
    let said = inner(&["--lock", "sim,phone,stack"]);
    let want = "evenkeel: locks sim, stack not taken: a run inside another run takes none; \
                give --lock sim to the outer run\n";
    assert_eq!(said, want);
}

/// A process its command left behind keeps the hold and neither its slot nor its lock. Mutation:
/// count every live hold.
#[test]
fn a_process_left_behind_keeps_no_slot_and_no_lock() {
    let s = scratch("left", "slots = 1");
    let mut cmd = s.command();
    // The process inherits the hold's descriptor, as an adb server or a build daemon would.
    let script = "sleep 20 3>&3 >/dev/null 2>&1 & echo $!";
    cmd.args([
        "run", "--lock", "phone", "--label", "a", "--", "/bin/sh", "-c", script,
    ]);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let b = s.job("b", &["--lock", "phone"]);
    s.started("b");
    assert_eq!(b.finish(), 0);
    let left = String::from_utf8(out.stdout).unwrap();
    let _ = std::process::Command::new("kill").arg(left.trim()).status();
}

/// Once there is a model, the words of a command say whether it is light and how long it will take,
/// where the history of its label has quick and long runs as one. The first run that ends learns from
/// the log by itself. Mutations: no `learn` at a run's end; `light` that never asks the model; the
/// model asked about a label it has seen no run of.
#[test]
fn the_model_tells_a_quick_run_of_a_label_from_a_long_one() {
    let s = scratch("model", "rule = \"slots\"");
    let script = "touch t.on; while test -e t.on && ! test -e t.end; do sleep 0.02; done";
    let argv = |word: &str| ["/bin/sh", "-c", script, word].map(OsString::from);
    let store = s.store();
    let words = |word: &str| {
        let key = store.words_key().unwrap();
        key.words(s.0.file_name().unwrap(), &argv(word))
    };
    let (quick, full) = (words("quick"), words("full"));
    let hour_ago = WallNs(wall_ns() - 3_600_000_000_000);
    for i in 0..400 {
        let long = i % 3 == 0;
        let run = RunRecord {
            time_ns: WallNs(hour_ago.0 - (400 - i) * 700_000_000_000),
            label: Label::new(b"t".to_vec()).unwrap(),
            ran_s: if long { 600.0 } else { 5.0 },
            mem_peak_kib: Some(Kib(if long { 3 << 20 } else { 200 << 10 })),
            ctx: Context {
                words: if long { full.clone() } else { quick.clone() },
                ..Context::default()
            },
            ..RunRecord::default()
        };
        store.append_run(&run).ok().unwrap();
    }
    let start = |word: &str| {
        let _ = std::fs::remove_file(s.0.join("t.end"));
        let mut cmd = s.command();
        cmd.args(["run", "--label", "t", "--"]).args(argv(word));
        let child = cmd.current_dir(&s.0).stdin(Stdio::null()).spawn();
        let mut hold = None;
        until("the hold", || {
            hold = s.hold_of("t");
            hold.is_some()
        });
        std::fs::write(s.0.join("t.end"), "").unwrap();
        assert!(child.unwrap().wait().unwrap().success());
        let hold = hold.unwrap().1;
        (hold.light, hold.typical_s)
    };
    // The label's own history: one run in three was long.
    assert_eq!(start("quick"), (false, 600));
    assert!(s.state().join("log/model.json").exists());
    let (light, typical_s) = start("quick");
    assert!(light && typical_s < 20, "{light} {typical_s}");
    let (light, typical_s) = start("full");
    assert!(!light && typical_s > 200, "{light} {typical_s}");
    // What it says to whoever asks first: nothing of a label it has seen no run of.
    let estimate = |label: &str| {
        let mut cmd = s.command();
        cmd.args(["estimate", "--json", "--label", label, "--"]);
        let out = cmd.args(argv("quick")).current_dir(&s.0).output().unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let known = estimate("t");
    assert_eq!(
        (&known["light"], known["ran_s"].as_u64() < Some(20)),
        (&true.into(), true)
    );
    let other = estimate("u");
    assert_eq!(
        (&other["light"], &other["ran_s"]),
        (&false.into(), &Value::Null)
    );
}
