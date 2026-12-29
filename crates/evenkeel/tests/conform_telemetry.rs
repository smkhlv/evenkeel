//! What a run records of itself when telemetry is on, through the built binary on temporary state
//! directories (docs/telemetry.md): the events of each kind of run in their order, each with the
//! keys it promises. Every test runs its runs on two machines side by side, one that records and
//! one that does not, and recording changes nothing: the runs end alike, the holds and the tickets
//! are the same, the run log has the same lines, and the machine that does not record has no file
//! of it.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

use conform::{BIN, Job, Machine, REFUSED, config, skipped, until};
use evenkeel_sys::signal::SIGTERM;
use serde_json::Value;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

const ON: &str = "[telemetry]\nenabled = true\n";
/// The room of each machine, which A fills in the tests that have others wait.
const ROOM: u64 = 1000;
/// The keys of a run-log line that come and go with how long its command ran: they take a listing
/// of its processes, or several, or the passing of a clock tick.
const TIMED: [&str; 6] = [
    "tick_share",
    "mem_peak_kib",
    "mem_window_s",
    "mem_sustained_kib",
    "daemon_peak_kib",
    "busy",
];

/// The events of the runs `trace` starts on a machine that records. It plays them at the same time
/// on one that does not, and fails unless both logged the same runs, line by line and key by key,
/// and the second has nothing under `telemetry/`.
fn events(name: &str, trace: impl Fn(&Machine) + Sync) -> Vec<Value> {
    let play = |on: bool| {
        let m = Machine::new(&format!("telemetry {name} {on}"), ROOM);
        m.configure(&config(ROOM, if on { ON } else { "" }));
        trace(&m);
        let mut logged: BTreeMap<String, Vec<Vec<String>>> = BTreeMap::new();
        for line in m.log() {
            let keys = line.as_object().unwrap().keys().cloned();
            let keys = keys.filter(|k| !TIMED.contains(&k.as_str())).collect();
            let of = line["label"].as_str().unwrap().to_owned();
            logged.entry(of).or_default().push(keys);
        }
        let text = std::fs::read_to_string(m.state("telemetry/events.jsonl"));
        let events: Vec<Value> = text.unwrap_or_default().lines().map(parsed).collect();
        (logged, m.names("telemetry"), events)
    };
    let [on, off] = std::thread::scope(|s| {
        let sides = [true, false].map(|on| s.spawn(move || play(on)));
        sides.map(|side| side.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
    });
    assert_eq!(off.1, [""; 0], "recorded with telemetry off");
    assert_eq!(on.0, off.0, "the run log with telemetry on, and off");
    on.2.iter().for_each(keyed);
    on.2
}

fn parsed(line: &str) -> Value {
    serde_json::from_str(line).unwrap()
}

/// Fails the test unless `event` has the keys every event has and those its own kind promises.
fn keyed(event: &Value) {
    let common = "v e time_ns up_ns awake_ns lost run attempt n label";
    let budget = "headroom_mib headroom_ok reserve_mib room_mib";
    let waited = "waited_s reason_s last_reason";
    let own = match event["e"].as_str().unwrap() {
        "enqueue" => {
            "ticket need_mib need_source real_memory typical_s oversized timeout_s on_timeout \
             version mem_mib mode reserve_mib watch_config"
        }
        "waiting" => &format!("reason reason_s evals max_gap_ms holders {budget}"),
        "admitted" => &format!("hold watch_gate {waited} {budget}"),
        "ended" => "record",
        "not_started" => "reason",
        "stopped" => "round observe level excess list_pos",
        "outside" => "kind reason need_mib",
        "interrupted" => &format!("signal {waited}"),
        "refused" => &format!("reason {waited}"),
        "timeout" => &format!("on_timeout {waited}"),
        "cancelled" => waited,
        other => panic!("no such event: {other}"),
    };
    let promised = common.split_whitespace().chain(own.split_whitespace());
    let lacks: Vec<&str> = promised.filter(|k| event.get(k).is_none()).collect();
    assert!(lacks.is_empty(), "{event} lacks {lacks:?}");
}

/// The events of `label`, in the order they were written.
fn of<'e>(events: &'e [Value], label: &str) -> Vec<&'e Value> {
    events.iter().filter(|e| e["label"] == label).collect()
}

/// The kinds of the events of `label` in that order, with one `waiting` for several in a row.
fn order(events: &[Value], label: &str) -> String {
    let kinds = of(events, label).into_iter().map(|e| e["e"].as_str());
    let mut kinds: Vec<&str> = kinds.map(Option::unwrap).collect();
    kinds.dedup_by(|a, b| a == b && *a == "waiting");
    kinds.join(" ")
}

/// [`order`] without the waiting: a restart waits for a moment or not at all.
fn order_but_waits(events: &[Value], label: &str) -> String {
    order(events, label).replace("waiting ", "")
}

/// The `key` of each event `kind` of `label`.
fn each(events: &[Value], label: &str, kind: &str, key: &str) -> Vec<Value> {
    let of_kind = of(events, label).into_iter().filter(|e| e["e"] == kind);
    of_kind.map(|e| e[key].clone()).collect()
}

/// A, started, which fills the room.
fn full(m: &Machine) -> Job {
    let a = m.run("A", &["--mem", "1000M"]);
    a.running();
    a
}

/// The run `name` of 500 MiB with `flags`, once it has said that it waits.
fn waiter(m: &Machine, name: &str, flags: &[&str]) -> Job {
    let job = m.run(name, &[&["--mem", "500M"], flags].concat());
    until(&format!("waiting line of {name}"), || {
        job.stderr().contains("waiting for")
    });
    job
}

/// The run `name` of 100 MiB with `flags`, which starts `script` through a shell; `"$@"` in it is a
/// run `inner` whose command is the usual one.
fn around(m: &Machine, name: &str, flags: &[&str], script: &str) -> Job {
    let inner = [BIN, "run", "--label", "inner", "--mem", "64M", "--"];
    let wrapper = [&["/bin/sh", "-c", script, "sh"], &inner[..]].concat();
    let wrapper: Vec<&OsStr> = wrapper.iter().map(OsStr::new).collect();
    let flags = [&["--mem", "100M"], flags].concat();
    m.client().run_under(name, &flags, &wrapper)
}

/// A is admitted at once and B waits for the room it leaves. Mutations: record no `waiting`;
/// record the `enqueue` as the run is admitted, after it waited; an extra key on the run-log line of
/// a run that records.
#[test]
fn a_run_is_recorded_from_its_ticket_to_its_end() {
    let events = events("a run", |m| {
        let a = full(m);
        let b = waiter(m, "B", &[]);
        assert_eq!(m.labels("holds"), ["A"]);
        assert_eq!(m.labels("queue"), ["B"]);
        a.finish();
        b.running();
        b.finish();
    });
    assert_eq!(order(&events, "A"), "enqueue admitted ended");
    assert_eq!(order(&events, "B"), "enqueue waiting admitted ended");
    let why = each(&events, "B", "waiting", "reason");
    assert_eq!(why[0], "room_short", "{why:?}");
}

/// Behind A a run is cancelled, a signal ends one, two run out of time, of which one starts its
/// command outside the budget, and one does not wait at all. Mutations: record no `cancelled`; a
/// `timeout` that names the flag's default whatever the flag says.
#[test]
fn each_end_of_a_wait_is_recorded() {
    let events = events("waits", |m| {
        let a = full(m);
        let cancelled = waiter(m, "cancelled", &[]);
        let (code, err) = m.evenkeel(&["cancel", "--label", "cancelled"]);
        assert_eq!(code, 0, "{err}");
        cancelled.exits(REFUSED);
        let interrupted = waiter(m, "interrupted", &[]);
        interrupted.signal(SIGTERM);
        interrupted.exits(128 + SIGTERM);
        let late = waiter(m, "late", &["--timeout", "1s"]);
        late.exits(REFUSED);
        let outside = waiter(m, "outside", &["--timeout", "1s", "--on-timeout", "run"]);
        outside.running();
        assert_eq!(m.labels("holds"), ["A", "outside"]);
        outside.finish();
        let refused = m.run("refused", &["--mem", "500M", "--no-wait"]);
        refused.exits(REFUSED);
        a.finish();
    });
    let ends = |label: &str, end: &str| {
        assert_eq!(order(&events, label), format!("enqueue {end}"), "{label}");
    };
    ends("cancelled", "waiting cancelled");
    ends("interrupted", "waiting interrupted");
    ends("late", "waiting timeout");
    ends("outside", "waiting timeout outside ended");
    ends("refused", "refused");
    for (label, kind, key, value) in [
        ("interrupted", "interrupted", "signal", "SIGTERM"),
        ("late", "timeout", "on_timeout", "fail"),
        ("outside", "timeout", "on_timeout", "run"),
        ("outside", "outside", "kind", "timeout_run"),
        ("refused", "refused", "reason", "no_wait"),
    ] {
        assert_eq!(each(&events, label, kind, key), [value], "{label}: {key}");
    }
}

/// With the machine at the floor and A's hold live, B waits for the memory level until its time is
/// up. Mutation: record the reason of a wait on the level as one on the room.
#[test]
fn a_wait_for_the_memory_level_is_recorded() {
    let events = events("level", |m| {
        let a = m.run("A", &["--mem", "100M"]);
        m.ticked("A");
        m.floor(2000);
        until("machine at the floor", || {
            m.json("watch.json").unwrap()["detector"]["level"] == 4
        });
        let b = m.run("B", &["--mem", "100M", "--timeout", "2s"]);
        b.exits(REFUSED);
        a.finish();
    });
    assert_eq!(order(&events, "B"), "enqueue waiting timeout");
    let why = each(&events, "B", "waiting", "reason");
    assert_eq!(why[0], "watch_level", "{why:?}");
}

/// Each attempt of a run whose command stop rounds stop has its own events, numbered. `once` comes
/// back and ends; its second `enqueue` says that its need is the peak it was stopped at. Mutations:
/// leave the attempt at 1; let the second `enqueue` name the source of the first.
#[test]
fn a_stopped_run_is_recorded_attempt_by_attempt() {
    let events = events("stopped once", |m| {
        let once = m.run("once", &["--mem", "100M"]);
        once.running();
        m.order_stop("once");
        until("second start of once", || once.starts().len() == 2);
        once.finish();
    });
    assert_eq!(
        order_but_waits(&events, "once"),
        "enqueue admitted stopped ended enqueue admitted ended"
    );
    let all: Vec<_> = of(&events, "once")
        .iter()
        .map(|e| e["attempt"].as_u64())
        .collect();
    assert!(all.is_sorted(), "{all:?}");
    for (kind, key, want) in [
        ("enqueue", "attempt", [Value::from(1), 2.into()]),
        (
            "enqueue",
            "need_source",
            ["flag".into(), "restart_peak".into()],
        ),
        ("ended", "attempt", [1.into(), 2.into()]),
        (
            "ended",
            "stopped_by",
            ["watchdog_floor".into(), Value::Null],
        ),
    ] {
        assert_eq!(each(&events, "once", kind, key), want, "{kind}: {key}");
    }
    assert_eq!(each(&events, "once", "stopped", "round"), ["floor"]);
}

/// A run that gives up after its third stop has recorded three whole attempts. Mutation: record no
/// `ended` for an attempt after which the run gives up.
#[test]
fn a_run_that_gives_up_is_recorded_three_times() {
    let events = events("gives up", |m| {
        let job = m.run("thrice", &["--mem", "100M"]);
        for n in 1..=3 {
            until(&format!("start {n}"), || job.starts().len() == n);
            m.order_stop("thrice");
        }
        job.exits(REFUSED);
    });
    let attempt = "enqueue admitted stopped ended";
    assert_eq!(order_but_waits(&events, "thrice"), [attempt; 3].join(" "));
}

/// A stopped run that may not come back: under `--no-wait` it ends with its one attempt, and the run
/// inside its command, which is killed with it, has recorded only that it started; with a `--timeout`
/// that runs out as it waits to come back it ends with the `timeout` of its second attempt, and no
/// `outside` though `--on-timeout run` asks for one. Mutation: `--on-timeout run` at a restart.
#[test]
fn a_stopped_run_that_does_not_come_back_is_recorded() {
    let events = events("stopped for good", |m| {
        let b = around(m, "B", &["--no-wait"], "\"$@\"");
        b.running();
        m.order_stop("B");
        b.exits(REFUSED);
        let flags = ["--mem", "100M", "--timeout", "4s", "--on-timeout", "run"];
        let late = m.run("late", &flags);
        late.running();
        let _a = m.publish_hold("A", ROOM);
        m.order_stop("late");
        late.exits(REFUSED);
        assert_eq!(late.starts().len(), 1);
    });
    assert_eq!(order(&events, "B"), "enqueue admitted stopped ended");
    assert_eq!(order(&events, "inner"), "outside");
    assert_eq!(
        order_but_waits(&events, "late"),
        "enqueue admitted stopped ended enqueue timeout"
    );
}

/// A run that fails open, here for a queue it may not write into, records that it ran outside the
/// budget and why, with no path of the machine. Skipped as root, who writes into it anyway.
/// Mutation: a run outside the budget records nothing.
#[test]
fn a_run_that_fails_open_is_recorded() {
    if evenkeel_sys::fs::real_uid() == 0 {
        return skipped("root may write into any directory");
    }
    let events = events("fail open", |m| {
        m.run("setup", &["--no-wait"]).finish();
        let mode = |mode| std::fs::set_permissions(m.state("queue"), Permissions::from_mode(mode));
        mode(0o500).unwrap();
        // The test's directory is removed with the mode it had.
        let _back = Back(|| mode(0o700).unwrap());
        let r = m.run("R", &["--mem", "100M"]);
        r.running();
        assert_eq!(m.labels("holds"), ["R"]);
        r.finish();
    });
    assert_eq!(order(&events, "R"), "outside ended");
    for (kind, key, value) in [
        ("outside", "kind", Value::from("fail_open")),
        ("outside", "reason", "state_error".into()),
        ("outside", "need_mib", 100.into()),
        ("ended", "fail_open", "state_error".into()),
    ] {
        assert_eq!(each(&events, "R", kind, key), [value], "{kind}: {key}");
    }
    for event in of(&events, "R") {
        assert!(!event.to_string().contains('/'), "a path: {event}");
    }
}

/// Undoes what a test did to its machine, whatever became of the test.
struct Back<F: Fn()>(F);

impl<F: Fn()> Drop for Back<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// A run inside another's command records as its parent's run does, though it reads no
/// configuration: that it started inside the reservation of its parent, and its end. Mutation: read
/// the switch of its own, not its parent's, and it records nothing.
#[test]
fn a_run_inside_another_is_recorded_with_it() {
    let events = events("nested", |m| {
        let outer = around(m, "outer", &[], "\"$@\"");
        outer.running();
        assert_eq!(m.labels("holds"), ["outer"]);
        assert_eq!(m.names("queue"), [""; 0]);
        outer.finish();
    });
    assert_eq!(order(&events, "outer"), "enqueue admitted ended");
    assert_eq!(order(&events, "inner"), "outside ended");
    assert_eq!(each(&events, "inner", "outside", "kind"), ["pass_through"]);
}

/// Under another format, one that does not parse, and a configuration that does not, a run records
/// nothing at all, the switch in that configuration notwithstanding. Mutation: take a configuration
/// that cannot be read for one that turns telemetry on.
#[test]
fn a_run_that_cannot_read_its_directory_records_nothing() {
    for (name, file, text) in [
        ("another format", "FORMAT", "evenkeel-protocol 9\n"),
        ("no format", "FORMAT", "evenkeel-protocol x\n"),
        (
            "no configuration",
            "config.toml",
            "this is not toml\n[telemetry]\nenabled = true\n",
        ),
    ] {
        let events = events(name, |m| {
            m.replace(file, text);
            let r = m.run("R", &["--mem", "100M"]);
            assert_ne!(r.running().unbudgeted, "", "{name}");
            r.finish();
        });
        assert!(events.is_empty(), "{name}: {events:?}");
    }
}

/// `FORMAT` turns into another while a run's command is under way, before it starts a second run:
/// the first records no end and logs none, the second nothing at all, and both go on to their ends.
/// Mutation: read `FORMAT` once, as the recorder is made, and `outer` records its `ended`.
#[test]
fn a_run_records_nothing_more_once_the_format_changed() {
    let script = "printf 'evenkeel-protocol 9\\n' > \"$EVENKEEL_STATE_DIR/FORMAT\"; \"$@\"";
    let events = events("format changes", |m| {
        let outer = around(m, "outer", &[], script);
        outer.running();
        outer.finish();
        assert!(m.log().is_empty(), "{:?}", m.log());
    });
    assert_eq!(order(&events, "outer"), "enqueue admitted");
    assert_eq!(order(&events, "inner"), "");
}

/// A run whose command does not exist records that it was admitted and did not start. Mutation:
/// record an `ended` for it.
#[test]
fn a_command_that_does_not_start_is_recorded() {
    let events = events("no command", |m| {
        let missing = m.path("no-such-command");
        let args = ["run", "--label", "R", "--mem", "100M", "--"].map(OsStr::new);
        let args = args.into_iter().chain([missing.as_os_str()]);
        let r = m.client().start("R", args.map(OsStr::to_owned).collect());
        r.exits(127);
    });
    assert_eq!(order(&events, "R"), "enqueue admitted not_started");
    assert_eq!(each(&events, "R", "not_started", "reason"), ["exec"]);
}
