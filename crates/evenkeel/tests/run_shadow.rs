//! Runs in shadow and what every run writes down to learn from, through the built binary on a
//! temporary state directory: the command starts at once whatever the queue says, the answer is in
//! the run log, and a script learns from a file whether its command ever started.

#[path = "support/run.rs"]
mod support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{BOUND, Scratch, until};

/// More than any machine has: beside another job the queue keeps such a run waiting.
const HUGE: &str = "999999G";

impl Scratch {
    /// `evenkeel ARGS` to its end, in this directory.
    fn said(&self, args: &[&str]) -> Output {
        let mut cmd = self.command();
        cmd.args(args).current_dir(&self.0).output().unwrap()
    }

    /// The lines of the run log.
    fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.state().join("log/runs.jsonl"));
        let text = text.unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The run log's last line.
    fn last(&self) -> Value {
        self.log().pop().expect("no run was logged")
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A run in shadow that the queue would have kept starts at once, silently, inside the budget and
/// never as a victim, and its line says why it would have waited; alone, one says it would have
/// started. An ordinary run says neither. Mutations: leave out the forced start, and the first run
/// waits out its bound and runs outside the budget; write `would` for every run.
#[test]
fn a_run_in_shadow_starts_whatever_the_queue_says() {
    let s = Scratch::new("shadow").memory_rule();
    let (_, lock) = s.publish_hold(b"other");
    let begun = Instant::now();
    let line = [
        "run",
        "--shadow",
        "--restart=yes",
        "--queued",
        "90s",
        "--mem",
        HUGE,
    ];
    let args = [&line[..], &["--label", "a", "--", "true"]].concat();
    let out = s.said(&args);
    assert_eq!(
        (out.status.code(), text(&out.stderr)),
        (Some(0), String::new())
    );
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
    let r = s.last();
    let got = [&r["would"], &r["queued_s"], &r["fail_open"], &r["exit"]];
    assert_eq!(
        got,
        [
            &Value::from("room_short"),
            &90.0.into(),
            &"".into(),
            &0.into()
        ]
    );
    let store = s.store();
    let sec = store.enter(BOUND).ok().unwrap();
    lock.release(&sec).ok().unwrap();
    drop(sec);
    s.said(&["run", "--shadow", "--mem", "1M", "--", "true"]);
    assert_eq!(s.last()["would"], "start");
    s.said(&["run", "--mem", "1M", "--", "true"]);
    assert_eq!(s.last().get("would"), None);
}

/// `evenkeel mode` is one switch for the machine: in shadow every run starts at once, back in
/// `decide` the queue decides again, and printing the mode where nothing has run creates nothing.
/// Mutation: read the switch only for `--shadow`.
#[test]
fn the_mode_is_one_switch_for_every_run() {
    let s = Scratch::new("mode");
    let mode = |s: &Scratch| text(&s.said(&["mode"]).stdout);
    assert_eq!((mode(&s).as_str(), s.state().exists()), ("decide\n", false));
    let s = s.memory_rule();
    let mode = || mode(&s);
    let out = s.said(&["mode", "shadow"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(mode(), "shadow\n");
    let _held = s.publish_hold(b"other");
    let huge = ["run", "--no-wait", "--mem", HUGE, "--", "true"];
    assert_eq!(s.said(&huge).status.code(), Some(0));
    assert_eq!(s.last()["would"], "room_short");
    assert_eq!(s.said(&["mode", "decide"]).status.code(), Some(0));
    assert_eq!(mode(), "decide\n");
    assert_eq!(s.said(&huge).status.code(), Some(75));
    assert_eq!(s.log().len(), 1);
}

/// The file a script names in `EVENKEEL_STARTED` is made when the command starts and not when the
/// run is refused, the command does not see the variable, and a command whose file cannot be made
/// is not started, for the script will run it. Mutations: make the file when the run begins; pass
/// the variable on.
#[test]
fn a_script_learns_whether_its_command_started() {
    let s = Scratch::new("started").memory_rule();
    let marker = s.0.join("marker");
    let run = |at: &Path, args: &[&str]| {
        let mut cmd = s.command();
        cmd.env("EVENKEEL_STARTED", at).current_dir(&s.0);
        cmd.args(["run", "--mem", "1M"])
            .args(args)
            .output()
            .unwrap()
    };
    let seen = [
        "--",
        "/bin/sh",
        "-c",
        "echo \"<$EVENKEEL_STARTED>\"; test -e marker",
    ];
    let out = run(&marker, &seen);
    let got = (out.status.code(), text(&out.stdout));
    assert_eq!(got, (Some(0), "<>\n".into()), "{}", text(&out.stderr));
    std::fs::remove_file(&marker).unwrap();
    let _held = s.publish_hold(b"other");
    let out = run(&marker, &["--no-wait", "--mem", HUGE, "--", "touch", "ran"]);
    assert_eq!((out.status.code(), marker.exists()), (Some(75), false));
    let nowhere = s.0.join("none/marker");
    let out = run(&nowhere, &["--shadow", "--", "touch", "ran"]);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(70), "{err}");
    assert!(
        err.contains("the command was not started: EVENKEEL_STARTED "),
        "{err}"
    );
    assert!(!s.0.join("ran").exists());
}

/// What a run's line carries: the hashed words of its command, the directory it ran in first, its
/// worktree, its CPU time and the machine's state, and nothing of the command itself. Two worktrees
/// differ in the tree alone. Mutations: write a word as it is; leave out the counters' difference.
#[test]
fn a_run_writes_what_a_model_learns_from() {
    let s = Scratch::new("context");
    let burn = "i=0; while [ $i -lt 60000 ]; do i=$((i+1)); done";
    for tree in ["one", "two"] {
        let dir = s.0.join(tree).join("core");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(s.0.join(tree).join(".git"), "gitdir: elsewhere\n").unwrap();
        let mut cmd: Command = s.command();
        cmd.args([
            "run", "--mem", "1M", "--label", "l", "--", "/bin/sh", "-c", burn,
        ]);
        assert!(
            cmd.arg("secretword")
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    let log = s.log();
    let [one, two] = log.as_slice() else {
        panic!("{log:?}")
    };
    let words = one["words"].as_array().unwrap();
    assert!(
        words.len() > 10
            && words
                .iter()
                .all(|w| w.as_u64().is_some_and(|w| w < 1 << 32))
    );
    assert_eq!(one["words"], two["words"]);
    assert_ne!(one["tree"], two["tree"]);
    for r in [one, two] {
        assert!(
            r["cpu_s"].as_f64().is_some_and(|c| c > 0.0 && c < 60.0),
            "{r}"
        );
        for key in ["swap_mib", "load", "decomp", "swapins"] {
            assert!(r[key].is_number(), "{key}: {r}");
        }
        #[cfg(target_os = "macos")]
        assert!(
            r["pressure"].is_number() && r["room_mib"].is_number(),
            "{r}"
        );
        assert!(
            r.get("queued_s").is_none() && r.get("would").is_none(),
            "{r}"
        );
    }
    let raw = std::fs::read_to_string(s.state().join("log/runs.jsonl")).unwrap();
    assert!(
        !raw.contains("secretword") && !raw.contains("while"),
        "{raw}"
    );
}

/// A shadow run beside a request that waits does not wait behind it either: it asks once the queue
/// has had time to answer, and starts. Mutation: take only the reasons that are about the machine.
#[test]
fn a_run_in_shadow_passes_a_waiting_one() {
    let s = Scratch::new("shadow-behind").memory_rule();
    let _held = s.publish_hold(b"other");
    let mut first = s.command();
    first.args(["run", "--mem", HUGE, "--label", "waits", "--", "true"]);
    let mut first = first.stderr(std::process::Stdio::null()).spawn().unwrap();
    until("a ticket", || {
        let queue = std::fs::read_dir(s.state().join("queue"));
        queue.is_ok_and(|q| q.count() == 1)
    });
    let begun = Instant::now();
    let out = s.said(&[
        "run", "--shadow", "--mem", HUGE, "--label", "b", "--", "true",
    ]);
    let took = begun.elapsed();
    let _ = first.kill();
    let _ = first.wait();
    assert_eq!(
        (out.status.code(), text(&out.stderr)),
        (Some(0), String::new())
    );
    assert!(took < Duration::from_millis(2900), "{took:?}");
    let would = s.last()["would"].clone();
    assert!(
        would == "behind_ticket" || would == "behind_head",
        "{would}"
    );
}
