//! What a run's ticks write and what a stop round does with it, through the built binary on
//! temporary state directories (PROTOCOL.md sections 7.18, 12 and 23): a run that follows what its
//! command uses, which of several runs a round stops, container work, and the times and shares a
//! hold carries. What a stopped, a kept and an observed run say, and what else makes a run a victim,
//! is proven in `run_tick.rs`.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::ffi::OsString;

use conform::{Entry, Job, Machine, REFUSED, command_line, config, shown, until};
use serde_json::Value;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// Waits until the last sample of `m` found it at the floor.
fn at_the_floor(m: &Machine) {
    until("machine at the floor", || {
        m.json("watch.json").unwrap()["detector"]["level"] == 4
    });
}

/// `big` needs the 2 GiB its label's runs peaked at, and `waiter` does not fit beside them. Its
/// command uses a few MiB, and once a window of such readings is full, 2 s here, `big` reserves
/// what the command uses and `waiter` starts. Mutation: no run follows what its command uses, and
/// `waiter` never starts.
#[test]
fn a_run_that_follows_its_use_makes_room_for_the_waiter() {
    let m = Machine::new("follow", 3000);
    m.calm(1000, "TailFloorS 1\nTailDefaultS 2\n");
    m.learn("big", 3, r#""mem_peak_kib":2097152,"mem_window_s":1"#);
    let big = m.run("big", &[]);
    big.running();
    let waiter = m.run("waiter", &["--mem", "1536M"]);
    waiter.running();
    let status = m.status();
    let b = shown(&status, "holds", "big");
    let need = b["need_mib"].as_u64().unwrap();
    assert!(need < 2048 && b["trimmed"] == false, "{b}");
    assert_eq!(b["asked_mib"], 2048, "{b}");
    assert_eq!(status["mem"]["reserved_mib"], need + 1536, "{status}");
    waiter.finish();
    big.finish();
}

/// A, B and C, of 100 MiB each, started in this order, and their holds, once a stop round may take
/// any of them but A, the oldest.
fn three_victims(m: &Machine) -> ([Job; 3], [Entry; 3]) {
    let jobs = ["A", "B", "C"].map(|name| {
        let job = m.run(name, &["--mem", "100M"]);
        job.running();
        job
    });
    let holds = ["A", "B", "C"].map(|name| m.ticked(name));
    assert!(holds.iter().all(|h| h.body["victim"] == true), "{holds:?}");
    (jobs, holds)
}

/// The machine is at the floor and next to nothing is missing: the round lists the hold of `victim`
/// alone, its command alone is stopped, and the holds of the runs `others` stay, whose commands go
/// on to their own ends.
fn one_is_stopped(m: &Machine, victim: (&Job, &Entry), others: [Job; 2]) {
    m.floor(2000);
    assert_eq!(m.round()["stop"], Value::from(vec![victim.1.file.clone()]));
    until(&format!("stop of {}", victim.0.name), || {
        victim.0.stderr().contains("memory stop 1 of 3: ")
    });
    assert_eq!(m.labels("holds"), others.each_ref().map(|job| &*job.name));
    for job in others {
        job.finish();
        assert_eq!(job.starts().len(), 1, "{}", job.name);
    }
}

/// A floor round stops the newest run, and no more than what is missing takes: of A, B and C it
/// lists C, and C's command alone is stopped. Mutations: list the victims oldest first, and it
/// takes B; have a run act on a round that lists any hold, not its own, and A and B are stopped too.
#[test]
fn a_round_stops_the_newest_alone() {
    let m = Machine::new("newest", 1024);
    let ([a, b, c], holds) = three_victims(&m);
    one_is_stopped(&m, (&c, &holds[2]), [a, b]);
}

/// C, the newest, is marked do-not-stop: the floor round lists B in its place. Mutation: write
/// `victim` from the run's flags alone, and the mark never reaches C's hold.
#[test]
fn a_round_passes_over_a_run_marked_do_not_stop() {
    let m = Machine::new("no-stop", 1024);
    let ([a, b, c], holds) = three_victims(&m);
    let (code, err) = m.evenkeel(&["no-stop", &holds[2].id]);
    assert_eq!(code, 0, "{err}");
    until("mark in the hold of C", || {
        m.held("C").body["victim"] == false
    });
    one_is_stopped(&m, (&b, &holds[1]), [a, c]);
}

/// Container work is no victim, though its need is its caller's and it is declared restartable: with
/// only it beside A, the oldest, the floor round lists nobody. Mutation: treat it as any command
/// where the run is asked for and in its ticks, and the round lists D.
#[test]
fn a_container_command_is_never_stopped() {
    let m = Machine::new("container victim", 1024);
    never_stopped(&m, || m.docker("D", &["--mem", "100M", "--restart=yes"]));
}

/// A label the needs file marks `no_restart` is no victim, whatever its caller says: the option
/// `--restart=yes` does not win over the mark. Mutation: let it win, and the round lists B.
#[test]
fn a_label_marked_no_restart_is_never_stopped() {
    let m = Machine::new("no restart", 1024);
    m.replace("needs.toml", "[needs.B]\nno_restart = true\n");
    never_stopped(&m, || m.run("B", &["--mem", "100M"]));
}

/// Fails the test when a floor round over A, the oldest, and the run `other` starts beside it lists
/// anybody, or when either of the two does not go on to its own end.
fn never_stopped(m: &Machine, other: impl FnOnce() -> Job) {
    let a = m.run("A", &["--mem", "100M"]);
    a.running();
    let other = other();
    m.ticked("A");
    m.ticked(&other.name);
    m.floor(2000);
    let round = m.round();
    let stop = round["stop"].as_array().map_or(0, Vec::len);
    assert_eq!((stop, &round["level"]), (0, &4.into()), "{round}");
    for job in [other, a] {
        job.finish();
        assert_eq!(job.starts().len(), 1, "{}", job.name);
    }
}

/// A container command waits for no reservation, but for memory that is really there: not while the
/// headroom is no more than the reserve, when `--no-wait` refuses it and names no holder, as it waits
/// for none; and not at the floor. It starts once both are over. Mutations: take the reserve for 0
/// in its room; ask it for no memory level; name the holders in its refusal.
#[test]
fn a_container_command_waits_for_memory_that_is_there() {
    let m = Machine::new("container short", 1024);
    let a = m.run("A", &["--mem", "100M"]);
    m.ticked("A");
    m.configure(&config(0, ""));
    let d = m.docker("D", &[]);
    m.queued("D");
    m.elected("D");
    m.no_hold("D", "it was admitted with the headroom at the reserve");
    let n = m.docker("N", &["--no-wait"]);
    n.exits(REFUSED);
    let err = n.stderr();
    assert!(err.contains("not admitted at once"), "{err}");
    assert!(!err.contains("holders:"), "{err}");
    m.floor(2000);
    at_the_floor(&m);
    m.configure(&config(1024, ""));
    m.elected("D");
    m.no_hold("D", "it was admitted at the floor");
    m.calm(2000, "");
    d.running();
    a.finish();
    d.finish();
}

/// A hold carries what a red round weighs: the CPU time of its command so far, a second here soon,
/// the share of its time it spends in the system, smoothed, and the CPU time the label's runs
/// typically take, from ten of them, with their normal share. The command opens a file in a loop,
/// for 20 s of CPU time at most.
/// Mutations: leave the time of a tick out of `cpu_ns`; leave `stall_ewma` at 0; do not write
/// `typical_cpu_s` at the command's start.
#[test]
fn a_hold_carries_the_times_of_its_command() {
    let m = Machine::new("busy", 1024);
    m.learn("busy", 10, r#""user_s":3,"sys_s":1,"tick_share":0.1"#);
    let run = "run --label busy --mem 100M -- /bin/sh -c".split(' ');
    let script = "ulimit -t 20; while [ ! -e \"$0.release\" ]; do : > /dev/null; done";
    let args = run.chain([script]).map(OsString::from);
    let args = args.chain([m.path("busy").into()]).collect();
    let busy = m.client().start("busy", args);
    let mut hold = m.held("busy");
    until("second of CPU time", || {
        hold = m.held("busy");
        hold.number("cpu_ns") >= 1_000_000_000
    });
    let of = |key: &str| {
        let value = hold.body[key].as_f64();
        value.unwrap_or_else(|| panic!("no {key}: {hold:?}"))
    };
    let [share, typical, normal] = ["stall_ewma", "typical_cpu_s", "normal_share"].map(of);
    assert!(share > 0.0 && share <= 1.0, "{hold:?}");
    assert_eq!((typical, normal), (4.0, 0.1), "{hold:?}");
    assert_eq!(hold.body["learned"], true);
    busy.finish();
}

/// A run logs which share of its command's time went to the system while the machine did not page,
/// and the label's next run starts with it as its normal share, where the first had none. Mutation:
/// leave `tick_share` out of the run-log line.
#[test]
fn a_run_learns_the_normal_share_of_the_one_before() {
    let m = Machine::new("normal share", 1024);
    let first = m.run("learner", &["--mem", "100M"]);
    // The last tick had time, and the sample it took or read was compared with one before it.
    until("tick that counts", || {
        let hold = m.held("learner");
        let watch = m.json("watch.json").unwrap_or_default();
        let detector = &watch["detector"];
        let window = detector["window"].as_array().map_or(0, Vec::len);
        let compared = detector["level"] == 0 && detector["gate"] != true && window > 0;
        let after = watch["sampled_ns"].as_i64() >= Some(hold.number("sampled_ns"));
        let time = hold.number("d_user_ns") + hold.number("d_sys_ns");
        let same = m.held("learner").number("sampled_ns") == hold.number("sampled_ns");
        assert_eq!(hold.body["learned"], false);
        time > 0 && compared && after && same
    });
    first.finish();
    let logged = m.logged("learner");
    let share = logged["tick_share"].as_f64();
    let share = share.unwrap_or_else(|| panic!("no share: {logged}"));
    let args = "run --label learner --mem 100M --"
        .split(' ')
        .map(OsString::from);
    let next = m
        .client()
        .start("next", args.chain(command_line()).collect());
    next.running();
    let mut hold = m.held("learner");
    until("normal share of the next run", || {
        hold = m.held("learner");
        hold.body["learned"] == true
    });
    let normal = hold.body["normal_share"].as_f64().unwrap();
    assert!((normal - share).abs() < 1e-9, "{normal}, not {share}");
    next.finish();
}
