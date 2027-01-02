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
use support::{BIN, Run, Scratch, until};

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

    /// Runs the job `label` as often as makes its next run light.
    fn short(&self, label: &str) {
        self.past(label, 5);
    }

    /// Runs the job `label` so many `times`, each time for a moment.
    fn past(&self, label: &str, times: u32) {
        for _ in 0..times {
            let run = self.job(label, &[]);
            self.started(label);
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(run.finish(), 0);
            drop(run); // it leaves the file that ends its command
            for left in ["on", "end"] {
                std::fs::remove_file(self.0.join(format!("{label}.{left}"))).unwrap();
            }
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

/// A run that outlives its usual time does not end the next moment: who asks meanwhile is not told that
/// a command would start at once, nor the one that waits that it does. Mutation: take such a run for
/// ended.
#[test]
fn a_run_that_takes_longer_than_usual_is_not_taken_for_ended() {
    let s = scratch("late", "slots = 1");
    s.past("a", 2);
    let a = s.job("a", &[]);
    s.started("a");
    std::thread::sleep(Duration::from_millis(2100));
    let asked = |more: &[&str]| {
        let mut cmd = s.command();
        cmd.arg("estimate")
            .args(more)
            .args(["--label", "b", "--", "true"]);
        String::from_utf8(cmd.current_dir(&s.0).output().unwrap().stdout).unwrap()
    };
    let said = asked(&[]);
    assert!(
        said.contains("in about 1 min: 1 of 1 slot is taken"),
        "{said}"
    );
    let doc: Value = serde_json::from_str(&asked(&["--json"])).unwrap();
    assert!(doc["starts_in_s"].as_u64() >= Some(1), "{doc}");
    let b = s.job("b", &[]);
    until("the ticket", || s.waiting() == 1);
    let doc = s.status().1;
    let hold = &doc["holds"][0];
    assert_eq!(
        (&hold["typical_s"], &hold["left_s"]),
        (&1.into(), &0.into())
    );
    assert!(
        doc["tickets"][0]["expected_wait_s"].as_u64() >= Some(1),
        "{doc}"
    );
    assert_eq!(a.finish(), 0);
    s.started("b");
    assert_eq!(b.finish(), 0);
}

/// A light run, one of a command whose last runs were all short, takes no slot and waits for no one:
/// it starts beside a heavy run and past a waiting one, which goes on waiting. A time limit does not
/// make it another command; another command under its label is heavy. Mutations: count a light hold as a
/// taken slot; make the light run wait behind the head; judge by the label.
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
    let asked = |argv: &[&str]| {
        let mut cmd = s.command();
        cmd.args(["estimate", "--json", "--label", "lint", "--"]);
        let out = cmd.args(argv).current_dir(&s.0).output().unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["light"] == true
    };
    let script = "touch lint.on; while test -e lint.on && ! test -e lint.end; do sleep 0.02; done";
    let same = ["timeout", "-k", "5", "60", "/bin/sh", "-c", script];
    let got = [&same[4..], &same, &["/bin/sh", "-c", "sleep 600"]].map(asked);
    assert_eq!(got, [true, true, false]);
    s.stays("next");
    assert_eq!(heavy.finish(), 0);
    s.started("next");
    assert_eq!((lint.finish(), next.finish()), (0, 0));
}

/// A run inside another's command takes no slot: also when the command cleared its environment, and
/// when a process that is not below the run started it with the run's environment, as a build daemon
/// does. With one slot, which the outer run has, it would wait for ever. Mutations: do not look for a
/// run above; let only the hold of a run above count.
#[test]
fn a_run_inside_another_takes_no_slot_however_it_was_started() {
    let s = scratch("inside", "rule = \"slots\"\nslots = 1");
    let inner = "\"$0\" run --label inner --timeout 3s -- touch inner.ran";
    let kept = "PATH=\"$PATH\" EVENKEEL_STATE_DIR=\"$EVENKEEL_STATE_DIR\"";
    let ran = "n=0; until test -e inner.ran || test $n = 100; do sleep 0.05; n=$((n + 1)); done";
    let rows = [
        ("plain", inner.to_owned()),
        ("cleared", format!("env -i {kept} {inner}")),
        ("detached", format!("((sleep 0.2; {inner}) &); {ran}")),
    ];
    for (name, script) in rows {
        let _ = std::fs::remove_file(s.0.join("inner.ran"));
        let mut cmd = s.command();
        cmd.args(["run", "--label", name, "--", "/bin/sh", "-c", &script, BIN]);
        let out = cmd.current_dir(&s.0).stdin(Stdio::null()).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(s.0.join("inner.ran").exists(), "{name}: {err}");
        assert_eq!((out.status.code(), &*err), (Some(0), ""), "{name}");
    }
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

/// A process its command left behind keeps the hold and neither its slot nor its lock, and whoever
/// waits is told of the run that has the slot alone. Mutations: count every live hold; name every one.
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
    let c = s.job("c", &[]);
    until("the waiting line", || c.stderr().contains("; holders: "));
    assert_eq!(b.finish(), 0);
    s.started("c");
    assert_eq!(c.finish(), 0);
    let left = String::from_utf8(out.stdout).unwrap();
    let _ = std::process::Command::new("kill").arg(left.trim()).status();
    let said = c.stderr();
    let (_, holders) = said.split_once("; holders: ").unwrap();
    assert!(holders.starts_with("b pid "), "{said}");
    assert!(!holders.contains("a pid "), "{said}");
}

/// What becomes of a run of the crowd below.
#[derive(Clone, Copy, PartialEq)]
enum Fate {
    Lives,
    /// It waits a second at most.
    GivesUp,
    /// It is killed this long after its start, wherever it then is.
    Killed(Duration),
    /// It is killed as its command starts, which goes on.
    KilledRunning,
}

/// A crowd at two slots: some runs ask for locks, some are light, some give up and some are killed,
/// whose commands go on. Never do more heavy commands go on than there are slots, nor two with one
/// lock, and each run that nobody harmed runs its command once and exits 0. A command writes a line
/// as it starts and one as it ends, so the lines are in the order of what happened. Mutations: no
/// hold takes a slot; no lock counts as held; a killed run frees its slot although its command goes
/// on.
#[test]
fn a_crowd_keeps_to_the_slots_and_the_locks() {
    use Fate::{GivesUp, Killed, KilledRunning, Lives};
    let s = scratch("crowd", "rule = \"slots\"\nslots = 2");
    let ms = Duration::from_millis;
    let run = |n: &str, label: &str, options: &[&str], lasts: Duration| {
        let mut cmd = s.command();
        cmd.args(["run", "--label", label]).args(options);
        cmd.args(["--", "/bin/sh", "-c"]);
        cmd.arg("echo \"+ $N\" >> lines; sleep $LASTS; echo \"- $N\" >> lines");
        cmd.env("N", n)
            .env("LASTS", lasts.as_secs_f64().to_string());
        cmd.current_dir(&s.0)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    };
    for _ in 0..5 {
        let warm = run("0", "light", &[], ms(50)).status();
        assert!(warm.unwrap().success());
    }
    std::fs::remove_file(s.0.join("lines")).unwrap();
    // Locks, whether it is light, when it starts, how long its command runs, and its fate.
    let crowd = [
        ("", false, 0, 300, Lives),
        ("phone", false, 10, 1500, KilledRunning),
        ("", false, 20, 200, Lives),
        ("phone", true, 60, 100, Lives),
        ("", false, 80, 1500, KilledRunning),
        ("stack", false, 90, 200, Killed(ms(400))),
        ("", true, 100, 50, Lives),
        ("phone,stack", false, 120, 200, Lives),
        ("", false, 150, 400, GivesUp),
        ("", false, 200, 300, Lives),
        ("stack", false, 250, 100, GivesUp),
        ("", false, 300, 250, Killed(ms(900))),
        ("stack", true, 350, 150, Lives),
        ("phone", false, 400, 100, Lives),
        ("", false, 450, 300, Lives),
        ("", true, 500, 50, Lives),
        ("", false, 550, 200, Lives),
        ("phone,stack", false, 600, 100, Lives),
    ];
    let lines = || std::fs::read_to_string(s.0.join("lines")).unwrap_or_default();
    let ends: Vec<Option<i32>> = std::thread::scope(|scope| {
        let one = |n: usize| {
            let (locks, light, after, lasts, fate) = crowd[n];
            std::thread::sleep(ms(after));
            let label = if light {
                "light".into()
            } else {
                format!("heavy{n}")
            };
            let mut options = Vec::new();
            for lock in locks.split(',').filter(|l| !l.is_empty()) {
                options.extend(["--lock", lock]);
            }
            if fate == GivesUp {
                options.extend(["--timeout", "1s"]);
            }
            let mut child = run(&n.to_string(), &label, &options, ms(lasts))
                .spawn()
                .unwrap();
            match fate {
                Lives | GivesUp => {}
                Killed(after) => std::thread::sleep(after),
                KilledRunning => {
                    let started = format!("+ {n}");
                    until("the start", || lines().lines().any(|l| l == started));
                }
            }
            if matches!(fate, Killed(_) | KilledRunning) {
                let _ = child.kill();
            }
            child.wait().unwrap().code()
        };
        let all: Vec<_> = (0..crowd.len())
            .map(|n| scope.spawn(move || one(n)))
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    until("the end of what the killed ones left", || {
        let lines = lines();
        let count = |sign| lines.lines().filter(|l| l.starts_with(sign)).count();
        count('+') == count('-')
    });
    let lines = lines();
    let mut on: Vec<usize> = Vec::new();
    let mut starts = vec![0; crowd.len()];
    for line in lines.lines() {
        let (sign, n) = line.split_once(' ').unwrap();
        let n: usize = n.parse().unwrap();
        if sign == "-" {
            on.retain(|o| *o != n);
            continue;
        }
        starts[n] += 1;
        let held = |lock: &str| on.iter().any(|o| crowd[*o].0.split(',').any(|l| l == lock));
        let mut asked = crowd[n].0.split(',').filter(|l| !l.is_empty());
        assert!(
            !asked.any(held),
            "{n} came to a lock in use, {on:?} on:\n{lines}"
        );
        on.push(n);
        let heavy = on.iter().filter(|o| !crowd[**o].1).count();
        assert!(heavy <= 2, "{on:?} at once:\n{lines}");
    }
    for (n, (.., fate)) in crowd.iter().enumerate() {
        let (end, starts) = (ends[n], starts[n]);
        let fine = match fate {
            Lives => (end, starts) == (Some(0), 1),
            GivesUp => (end, starts) == (Some(0), 1) || (end, starts) == (Some(75), 0),
            Killed(_) => starts <= 1,
            KilledRunning => starts == 1,
        };
        assert!(
            fine,
            "run {n} ended with {end:?} after {starts} starts:\n{lines}"
        );
    }
}

/// Once there is a model, the words of a command say whether it is light and how long it will take,
/// also when it never ran with all of them before, of which history says nothing. The first run that
/// ends learns from the log by itself. Mutations: no `learn` at a run's end; `light` that never asks the
/// model; the model asked about a label it has seen no run of, or without the command's form; a run whose
/// line does not say its form.
#[test]
fn the_model_tells_a_quick_run_of_a_label_from_a_long_one() {
    let s = scratch("model", "rule = \"slots\"");
    let script = "touch t.on; while test -e t.on && ! test -e t.end; do sleep 0.02; done";
    let argv =
        |word: &str, n: i64| ["/bin/sh", "-c", script, word, &n.to_string()].map(OsString::from);
    let store = s.store();
    let key = store.words_key().unwrap();
    let command = |word: &str, n: i64| Context {
        words: key.words(s.0.file_name().unwrap(), &argv(word, n)),
        form: Some(key.form(&argv(word, n))),
        ..Context::default()
    };
    let hour_ago = WallNs(wall_ns() - 3_600_000_000_000);
    for i in 0..400 {
        let long = i % 3 == 0;
        let run = RunRecord {
            time_ns: WallNs(hour_ago.0 - (400 - i) * 700_000_000_000),
            label: Label::new(b"t".to_vec()).unwrap(),
            ran_s: if long { 600.0 } else { 5.0 },
            mem_peak_kib: Some(Kib(if long { 3 << 20 } else { 200 << 10 })),
            ctx: command(if long { "full" } else { "quick" }, i),
            ..RunRecord::default()
        };
        store.append_run(&run).ok().unwrap();
    }
    let start = |word: &str, n: i64| {
        let _ = std::fs::remove_file(s.0.join("t.end"));
        let mut cmd = s.command();
        cmd.args(["run", "--label", "t", "--"]).args(argv(word, n));
        let mut child = cmd.current_dir(&s.0).stdin(Stdio::null()).spawn().unwrap();
        // Its own hold: under load the one of the run before can still be there.
        let mut hold = None;
        until("the hold", || {
            let mut holds = s.holds_of("t").into_iter();
            hold = holds.find(|(name, _)| u32::try_from(name.pid.get()) == Ok(child.id()));
            hold.is_some()
        });
        std::fs::write(s.0.join("t.end"), "").unwrap();
        assert!(child.wait().unwrap().success());
        let hold = hold.unwrap().1;
        (hold.light, hold.typical_s)
    };
    // The label's own history: one run in three was long, and none was this command.
    assert_eq!(start("quick", 1000), (false, 600));
    let last = store.read_runs().ok().unwrap().0.pop().unwrap();
    assert_eq!(last.ctx.form, command("quick", 1000).form);
    assert!(s.state().join("log/model.json").exists());
    let (light, typical_s) = start("quick", 1001);
    assert!(light && typical_s < 20, "{light} {typical_s}");
    let (light, typical_s) = start("full", 1002);
    assert!(!light && typical_s > 200, "{light} {typical_s}");
    // What it says to whoever asks first: nothing of a label it has seen no run of, and a command that is
    // unlike all before it is not light, however quick its words sound.
    let estimate = |label: &str, more: &[&str]| {
        let mut cmd = s.command();
        cmd.args(["estimate", "--json", "--label", label, "--"]);
        let cmd = cmd.args(argv("quick", 1003)).args(more);
        let out = cmd.current_dir(&s.0).output().unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let known = estimate("t", &[]);
    assert_eq!(
        (&known["light"], known["ran_s"].as_u64() < Some(20)),
        (&true.into(), true)
    );
    assert_eq!(estimate("t", &["--all"])["light"], false);
    let other = estimate("u", &[]);
    assert_eq!(
        (&other["light"], &other["ran_s"]),
        (&false.into(), &Value::Null)
    );
}
