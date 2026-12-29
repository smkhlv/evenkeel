//! One run from its admission to its end, through the built binary on temporary state directories
//! (PROTOCOL.md sections 4.1, 6, 12.3 and 12.5): what its hold takes of the room, who keeps the hold
//! while its command runs, what is left when the command never starts, how a reservation is lowered,
//! and that a first run on a machine and a directory with a space in its path are nothing special.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::OpenOptionsExt;

use conform::{Job, Machine, REFUSED, shown, until};
use evenkeel_sys::host::wall_ns;
use serde_json::Value;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// Fails the test unless nothing a run published is left in the state directory of `m`.
fn nothing_left(m: &Machine) {
    m.section_left();
    for sub in ["queue", "holds", "cancel"] {
        assert_eq!(m.names(sub), [""; 0], "left in {sub}/");
    }
}

/// Fails the test unless the command of `job` has its own hold at descriptor 3, named in its
/// environment, and no other descriptor beyond its input and output.
fn holds_its_grant(m: &Machine, job: &Job) {
    let (found, hold) = (job.running(), m.held(&job.name));
    assert_eq!(found.hold, hold.file, "{}", job.name);
    assert_eq!(found.fd3, Some(hold.inode), "{}", job.name);
    assert_eq!(found.fds, [0, 1, 2, 3], "{}", job.name);
}

/// A run of 128 MiB in a free room of 1024 takes 128 and leaves 896: a run of 896 is then admitted at
/// once, and a second one of 128 is not. Mutation: publish the hold with the room for its need, and
/// `seven` is refused.
#[test]
fn a_hold_takes_its_need_and_leaves_the_rest() {
    let m = Machine::new("one of eight", 1024);
    let one = m.run("one", &["--no-wait", "--mem", "128M"]);
    holds_its_grant(&m, &one);
    assert_eq!(m.held("one").number("need_mib"), 128);
    assert_eq!(m.reserved(), 128);
    let seven = m.run("seven", &["--no-wait", "--mem", "896M"]);
    holds_its_grant(&m, &seven);
    assert_eq!(m.reserved(), 1024);
    m.run("more", &["--no-wait", "--mem", "128M"])
        .exits(REFUSED);
    one.finish();
    seven.finish();
    nothing_left(&m);
}

/// A command that closes descriptor 3 as it starts does not give its reservation away: the run has a
/// descriptor of its own until the command has ended. Mutation: the run closes its copy once the
/// command has started, and no live hold of it is found.
#[test]
fn a_command_that_closes_its_descriptor_keeps_the_hold() {
    let m = Machine::new("closed descriptor", 256);
    let closing = [
        "/bin/sh",
        "-c",
        "eval \"exec ${EVENKEEL_HOLD_FD:-3}<&-\"; exec \"$@\"",
        "sh",
    ]
    .map(OsStr::new);
    let closer = m.client().run_under("closer", &["--mem", "256M"], &closing);
    let found = closer.running();
    assert_eq!((found.fd3, &found.fds[..]), (None, &[0, 1, 2][..]));
    m.ticked("closer");
    assert_eq!(m.reserved(), 256);
    m.run("next", &["--no-wait", "--mem", "128M"])
        .exits(REFUSED);
    closer.finish();
    nothing_left(&m);
}

/// A command that cannot be started, unknown, missing or not executable, ends its run with 127 or
/// 126 and one line in the run log, and nothing of the run is left: the next one gets the whole
/// room. Mutation: leave the grant to the end of the process when the start fails, and its hold stays
/// behind.
#[test]
fn a_command_that_does_not_start_frees_everything() {
    let m = Machine::new("no start", 512);
    let plain = m.path("plain");
    let mut to = std::fs::OpenOptions::new();
    to.write(true)
        .create_new(true)
        .mode(0o600)
        .open(&plain)
        .unwrap();
    for (label, command, code) in [
        ("unknown", "evenkeel-no-such-command".into(), 127),
        ("missing", m.path("missing").into_os_string(), 127),
        ("plain", plain.into_os_string(), 126),
    ] {
        let args = ["run", "--label", label, "--mem", "256M", "--"].map(OsString::from);
        let job = m
            .client()
            .start(label, args.into_iter().chain([command]).collect());
        job.exits(code);
        nothing_left(&m);
        assert_eq!(m.logged(label)["exit"], code, "{label}");
    }
    assert_eq!(m.log().len(), 3, "{:?}", m.log());
    m.run("next", &["--no-wait", "--mem", "512M"]).finish();
}

/// The first run on a machine, with no state directory and no configuration, is an ordinary one: it
/// has its grant, says nothing, creates no configuration and records no failure. Mutations: take a
/// missing `config.toml` for one that cannot be read; print the summary of a run that did not wait.
#[test]
fn a_first_run_says_nothing() {
    let m = Machine::new("fresh", 1024);
    std::fs::remove_dir_all(m.state("")).unwrap();
    let first = m.run("first", &[]);
    holds_its_grant(&m, &first);
    assert_eq!(first.running().unbudgeted, "");
    first.finish();
    assert_eq!(first.stderr(), "");
    assert!(!first.stdout().contains("evenkeel"), "{}", first.stdout());
    nothing_left(&m);
    let made = m.names("");
    for name in ["config.toml", "degraded"] {
        assert!(!made.iter().any(|n| n == name), "{name} was made: {made:?}");
    }
    let line = m.logged("first");
    assert_eq!((&line["exit"], &line["fail_open"]), (&0.into(), &"".into()));
}

/// The usual state directory of a Mac has a space in its path, and so has that of every machine of
/// these tests: beside the runs, `status` shows the holder and the waiter there, `cancel` finds a
/// ticket by its id and by its label, and `doctor` has nothing to say against it. Mutation: cut the
/// path of `EVENKEEL_STATE_DIR` at its first space, and the holder's hold is not there.
#[test]
fn every_command_takes_a_directory_with_a_space() {
    let m = Machine::new("with a space", 256);
    let dir = m.dir();
    assert!(dir.contains(' '), "{dir}");
    let holder = m.run("holder", &["--mem", "256M"]);
    holds_its_grant(&m, &holder);
    let first = m.run("first", &["--mem", "128M"]);
    let ticket = m.queued("first").id;
    let text = m.prints(&["status"]);
    for want in ["holder", "first", &ticket] {
        assert!(text.contains(want), "no {want}: {text}");
    }
    let doc = m.status();
    assert_eq!(doc["state_dir"], dir);
    assert_eq!(shown(&doc, "holds", "holder")["need_mib"], 256);
    assert_eq!(shown(&doc, "tickets", "first")["id"], *ticket);
    let second = m.run("second", &["--mem", "128M"]);
    m.queued("second");
    for (args, job) in [([&ticket, ""], &first), (["--label", "second"], &second)] {
        let args: Vec<&str> = args.into_iter().filter(|a| !a.is_empty()).collect();
        let (code, err) = m.evenkeel(&[&["cancel"], &args[..]].concat());
        assert_eq!(code, 0, "{err}");
        job.exits(REFUSED);
    }
    holder.finish();
    nothing_left(&m);
    let line = m.logged("holder");
    assert_eq!((&line["exit"], &line["fail_open"]), (&0.into(), &"".into()));
    // With no program on its path, `doctor` finds none of this Mac's agents.
    let doctor = m.client().set("PATH", "/nonexistent");
    let doctor = doctor.start("doctor", vec!["doctor".into()]);
    assert_eq!(doctor.code(), 0, "{}{}", doctor.stdout(), doctor.stderr());
}

/// `evenkeel trim` with the id `status` shows makes the run of `big` lower its reservation to what
/// its command uses, and `waiter`, which the whole of it kept out, starts in the room it gave back.
/// `big` still shows what it asked for. The run's window for a trim is 2 s here. Mutation: the run
/// never reads `trim.json`: `trim` says that it has not answered, and `waiter` never starts.
#[test]
fn a_trimmed_run_makes_room_for_the_waiter() {
    let m = Machine::new("trim", 3000);
    m.calm(1000, "TrimWindowS 2\n");
    let big = m.run("big", &["--mem", "2048M"]);
    let hold = m.ticked("big");
    let waiter = m.run("waiter", &["--mem", "1536M"]);
    m.queued("waiter");
    let before = m.status();
    let was = shown(&before, "holds", "big");
    let reserves = |hold: &Value| {
        let mib = |key: &str| hold[key].as_u64().unwrap();
        (mib("need_mib"), mib("asked_mib"), hold["trimmed"] == true)
    };
    assert_eq!(reserves(was), (2048, 2048, false), "{was}");
    until("third second of big", || {
        wall_ns() - hold.key > 3_000_000_000
    });
    m.elected("waiter");
    m.no_hold("waiter", "it was admitted beside the whole of big");
    let said = m.prints(&["trim", was["id"].as_str().unwrap()]);
    let ends = " now (asked 2 GiB) and follows what it uses\n";
    let lowered = said.starts_with("evenkeel: big reserves ") && said.ends_with(ends);
    assert!(lowered, "{said}");
    waiter.running();
    let after = m.status();
    let [is, waits] = ["big", "waiter"].map(|label| shown(&after, "holds", label));
    let (need, asked, trimmed) = reserves(is);
    assert!(need < 2048 && asked == 2048 && trimmed, "{is}");
    assert_eq!(reserves(waits), (1536, 1536, false), "{waits}");
    assert_eq!(after["mem"]["reserved_mib"], need + 1536, "{after}");
    let text = m.prints(&["status"]);
    let line = format!("  trimmed  id {}\n", hold.id);
    assert!(text.contains(&line), "{text}");
    waiter.finish();
    big.finish();
}
