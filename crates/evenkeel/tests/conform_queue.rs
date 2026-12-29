//! The queue's order and the room, through the built binary on temporary state directories
//! (PROTOCOL.md sections 7.18, 9, 10.3, 12 and 13.4): who is admitted when a ticket arrives ahead of
//! the head, when the configured room changes under live holds, when a job is larger than the room,
//! marked quiet, container work or told to start.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use conform::{Machine, REFUSED, config, shown, until};

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

const ATTEMPT: &str = "admit.before-enter";
const ENTERED: &str = "section.entered";

/// H is elected with the room free, and before it enters the section it was elected for, P is
/// published ahead of it (its clock is an hour behind). The section must not admit H: a ticket it
/// never saw counts as live. P is admitted, then H. Mutation: skip the re-election inside the
/// section, and H is admitted past P.
#[test]
fn a_ticket_published_ahead_after_the_election_goes_first() {
    let m = Machine::new("arrival ahead", 128);
    let h = m.client().pausing(&format!("{ATTEMPT},{ENTERED}"));
    let h = h.run("H", &["--mem", "128M"]);
    let entering = h.past(ENTERED);
    h.paused(ATTEMPT);
    drop(entering);
    let p = m.client().offset("-1h").pausing(ATTEMPT);
    let p = p.run("P", &["--mem", "128M"]);
    p.paused(ATTEMPT);
    assert_eq!(m.labels("queue"), ["P", "H"]);

    h.go(ATTEMPT);
    h.paused(ENTERED);
    h.go(ENTERED);
    let _past = [h.past(ATTEMPT), h.past(ENTERED), p.past(ATTEMPT)];
    p.running();
    m.no_hold("H", "it was admitted past P, or beside it");
    p.finish();
    h.running();
    h.finish();
}

/// The head H waits for room when P, which needs more, is published ahead of it: room that fits H
/// and not P comes free, and H, which had already tried as the head, must see P first and wait.
/// Mutation: hold no election after the first won one, inside the section or before it, and H is
/// admitted past P.
#[test]
fn the_head_gives_way_to_a_ticket_published_ahead() {
    let m = Machine::new("head gives way", 256);
    let [x, y] = ["X", "Y"].map(|name| m.publish_hold(name, 128));
    let h = m.run("H", &["--mem", "128M"]);
    m.queued("H");
    m.elected("H");
    let p = m.client().offset("-1h").run("P", &["--mem", "256M"]);
    m.queued("P");
    drop(x);
    m.elected("H");
    m.no_hold("H", "it was admitted past P");
    m.no_hold("P", "its need is not free");
    drop(y);
    p.running();
    m.no_hold("H", "it was admitted beside P");
    p.finish();
    h.running();
    h.finish();
}

/// The configured room shrinks under live holds: they count as before, requests take what is left
/// and no more, and the next one waits until a hold ends. It grows again, and the same request
/// gets the rest. Mutation: leave the holds that were there before the change out of the room, and
/// R is admitted into a full one.
#[test]
fn a_smaller_room_counts_the_holds_it_finds() {
    let m = Machine::new("shrink", 1792);
    let [_h1, h2] = ["H1", "H2"].map(|name| m.publish_hold(name, 256));
    m.configure(&config(1536, "# smaller\n"));
    let a = m.run("A", &["--no-wait", "--mem", "384M"]);
    let b = m.run("B", &["--mem", "640M"]);
    a.running();
    b.running();
    assert_eq!(m.reserved(), 1536, "the smaller room is full");
    let r = m.run("R", &["--mem", "128M"]);
    m.queued("R");
    m.elected("R");
    m.no_hold("R", "the room was full");
    drop(h2);
    r.running();
    assert_eq!(m.reserved(), 1408);

    let c = m.run("C", &["--no-wait", "--mem", "384M"]);
    c.exits(REFUSED);
    m.configure(&config(1792, ""));
    let d = m.run("D", &["--no-wait", "--mem", "384M"]);
    d.running();
    assert_eq!(m.reserved(), 1792, "the larger room is full");
    for job in [a, b, r, d] {
        job.finish();
    }
}

/// A request larger than the whole room waits until no job runs, then starts as it asked: its hold
/// reserves all of it, and nobody starts beside it. Mutations: cut the need to the room, and the
/// hold reserves less; count such a hold at the room at most, and no job waits for its end.
#[test]
fn a_run_larger_than_the_room_runs_alone() {
    let m = Machine::new("larger", 1024);
    let x = m.publish_hold("X", 128);
    let o = m.run("O", &["--mem", "2G"]);
    m.queued("O");
    m.elected("O");
    m.no_hold("O", "it was admitted beside X");
    drop(x);
    o.running();
    assert_eq!(m.held("O").number("need_mib"), 2048);
    assert_eq!(m.reserved(), 2048);
    let y = m.run("Y", &["--mem", "128M"]);
    m.queued("Y");
    m.elected("Y");
    m.no_hold("Y", "it was admitted beside O");
    o.finish();
    y.running();
    y.finish();
}

/// Q, marked quiet while it waits, starts in its turn and takes the mark with it: the two behind
/// it wait until it ends, though their needs are free, and the job that already runs goes on.
/// Mutation: drop step 1c of the admission, and X and Y start beside Q.
#[test]
fn a_job_marked_quiet_starts_in_its_turn_and_keeps_the_rest_waiting() {
    let m = Machine::new("quiet", 1024);
    let a = m.publish_hold("A", 512);
    let b = m.run("B", &["--mem", "256M"]);
    b.running();
    let q = m.run("Q", &["--mem", "512M"]);
    let (code, err) = m.evenkeel(&["quiet", &m.queued("Q").id]);
    assert_eq!(code, 0, "{err}");
    let behind = ["X", "Y"].map(|name| {
        let job = m.run(name, &["--mem", "64M"]);
        m.queued(name);
        job
    });
    drop(a);
    q.running();
    assert_eq!(m.names("quiet"), [m.held("Q").id], "the mark follows Q");
    for name in ["X", "Y"] {
        m.elected(name);
        m.no_hold(name, "it was admitted beside the quiet job");
    }
    assert!(m.hold("B").is_some(), "the running job did not go on");
    q.finish();
    for job in &behind {
        job.running();
        job.finish();
    }
    assert_eq!(m.names("quiet"), [""; 0]);
    b.finish();
}

/// A container command starts past the queue and beside a hold that leaves nothing of the room,
/// and reserves 1 MiB; the ticket behind which it came keeps its place. One whose need its caller
/// gave is ordinary work and queues behind it. Mutations: count the live holds in a container
/// request's room, and D waits; take one with `--mem` for a container request too, and P starts.
#[test]
fn a_container_command_waits_for_no_place_unless_its_need_is_given() {
    let m = Machine::new("container", 1024);
    let a = m.publish_hold("A", 1024);
    let b = m.run("B", &["--mem", "600M"]);
    let place = m.queued("B").file;
    let d = m.docker("D", &[]);
    d.running();
    assert_eq!(m.held("D").number("need_mib"), 1);
    let p = m.docker("P", &["--mem", "1M"]);
    m.queued("P");
    m.elected("P");
    m.no_hold("P", "it was admitted past B");
    assert_eq!(m.queued("B").file, place);
    drop(a);
    b.running();
    until("start of P behind B", || !p.starts().is_empty());
    for job in [b, d, p] {
        job.finish();
    }
}

/// `evenkeel start` has a run that waits behind the head start its command now: with its whole need,
/// which leaves less than nothing of the room, and with a hold and an `admitted` event that say it
/// was told to. The head keeps its place and waits on until there is room for it. Mutation: a waiter
/// that never looks for its start request: `start` says that the run has not answered.
#[test]
fn a_run_told_to_start_passes_the_head() {
    let m = Machine::new("start", 1000);
    m.configure(&config(1000, "[telemetry]\nenabled = true\n"));
    let big = m.run("big", &["--mem", "700M"]);
    big.running();
    let head = m.run("head", &["--mem", "500M"]);
    let place = m.queued("head").file;
    let behind = m.run("behind", &["--mem", "400M"]);
    let ticket = m.queued("behind").id;
    let said = m.prints(&["start", &ticket]);
    let want = "evenkeel: behind started now, out of turn; its full need (400 MiB) still counts\n";
    assert_eq!(said, want);
    behind.running();
    let status = m.status();
    let hold = shown(&status, "holds", "behind");
    assert_eq!(
        (&hold["forced"], &hold["need_mib"]),
        (&true.into(), &400.into())
    );
    assert!(status["mem"]["room_mib"].as_i64() < Some(0), "{status}");
    m.elected("head");
    m.no_hold("head", "it was admitted beside the two");
    assert_eq!(m.queued("head").file, place);
    let events = std::fs::read_to_string(m.state("telemetry/events.jsonl")).unwrap();
    let events = events
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
    let mut admitted = events.filter(|e| e["e"] == "admitted" && e["label"] == "behind");
    assert_eq!(admitted.next().unwrap()["pass"], "forced");
    behind.finish();
    big.finish();
    head.running();
    head.finish();
}

/// What these tests read as reserved is what a client counts (section 12.1): the hold's need while
/// its run measures it, by a sample at most 6 s old and not from the future, with its command alive,
/// and else the larger of its need and the one it asked. Its mutations are of [`conform::Entry`]:
/// drop the lower bound of a sample's age, and the one ahead of now counts; leave out the command's
/// end, and the hold of the ended one counts as measured.
#[test]
fn a_hold_counts_as_measured_while_its_sample_is_fresh() {
    const S: i64 = 1_000_000_000;
    let now = 3600 * S;
    let m = Machine::new("reserves", 1024);
    let _x = m.publish_hold("X", 600);
    let mut hold = m.held("X");
    hold.body["asked_mib"] = 4000.into();
    for (what, sampled, exited, want) in [
        ("now", now, false, 600),
        ("6 s ago", now - 6 * S, false, 600),
        ("over 6 s ago", now - 6 * S - 1, false, 4000),
        ("ahead of now", now + 1, false, 4000),
        ("never", 0, false, 4000),
        ("now, of an ended command", now, true, 4000),
    ] {
        hold.body["sampled_ns"] = sampled.into();
        hold.body["child_exited"] = exited.into();
        assert_eq!(hold.reserves(now), want, "sampled {what}");
    }
}
