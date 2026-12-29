//! Waiters that are stopped, and wall clocks that step, through the built binary on temporary
//! state directories (PROTOCOL.md sections 3 and 10.2). A stopped ticket blocks the queue for 10 s
//! after its last refresh and no longer; it takes its place again as soon as it goes on; no waiter
//! counts time in which it was stopped itself; and a step of the wall clock changes none of it.
//! The 10 s are the protocol's and nothing shortens them, so most tests here take 11 to 14 s.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::fs::File;
use std::time::Duration;

use conform::{Job, Machine, Past, until, within};
use evenkeel_sys::host::wall_ns;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

const SECOND: i64 = 1_000_000_000;
/// How long a ticket is watched without a refresh before it is STALLED, in nanoseconds.
const STALLED: i64 = 10 * SECOND;
/// Where the head is just before it enters the section that may admit it.
const ATTEMPT: &str = "admit.before-enter";
const REFRESHED: &str = "ticket.refreshed";

/// Fails the test unless `waited`, from a ticket's last refresh to the admission of the waiter
/// behind it, is the time a stall takes: at least 10 s, and with one poll more about 11 (I5),
/// which a loaded Mac may stretch.
fn is_a_stall(waited: i64) {
    let seconds = waited as f64 / 1e9;
    assert!(waited >= STALLED, "passed after {seconds} s, not yet 10");
    assert!(waited <= 2 * STALLED, "passed only after {seconds} s");
}

/// Stops `job`, the head, just before an attempt, where it holds no lock but its ticket's. Its
/// ticket is then live and is not refreshed again until it goes on.
fn stop_at_an_attempt(job: &Job) {
    job.paused(ATTEMPT);
    job.stop();
    job.let_go(ATTEMPT);
}

/// A run of `need` at the head of the queue, stopped before its first attempt.
fn stopped_head(m: &Machine, name: &str, need: &str) -> Job {
    let job = m.client().pausing(ATTEMPT).run(name, &["--mem", need]);
    stop_at_an_attempt(&job);
    job
}

/// A run of `need` behind a live ticket, stopped as soon as it waits: such a waiter does not
/// enter the section, so it holds no lock but its ticket's.
fn stopped_waiter(m: &Machine, name: &str, need: &str) -> Job {
    let job = m.run(name, &["--mem", need]);
    m.queued(name);
    m.section_left();
    job.stop();
    job
}

/// Waits until each of `waiters`, all stopped, is silent for longer than a stall takes.
fn sleep_past_a_stall(m: &Machine, waiters: &[&str]) {
    let silent = |w: &&str| wall_ns() - m.queued(w).mtime_ns > STALLED + SECOND / 2;
    until("long sleep", || waiters.iter().all(silent));
}

/// A head that B has seen refreshing, and that is then stopped, blocks B until 10 s after its last
/// refresh and not much longer, and nothing but B's admission changes the queue. Mutations: never
/// find a ticket STALLED, and B is not admitted within the bound; halve the stall time, and it is
/// admitted after 5 s.
#[test]
fn a_stopped_head_is_passed_after_10_s() {
    let m = Machine::new("stopped head", 256);
    let _x = m.publish_hold("X", 128);
    let a = m.client().pausing(ATTEMPT).run("A", &["--mem", "256M"]);
    let past = a.past(ATTEMPT);
    let first = m.queued("A").mtime_ns;
    let b = m.run("B", &["--mem", "128M"]);
    m.queued("B");
    until("refresh of A", || m.queued("A").mtime_ns != first);
    drop(past);
    stop_at_an_attempt(&a);
    m.section_left();
    m.no_hold("B", "it passed the live head");
    let (last, changes) = (m.queued("A").mtime_ns, m.changes());
    is_a_stall(m.held("B").key - last);
    m.section_left();
    assert_eq!(m.changes(), changes + 1, "more than B's admission");
    b.finish();
}

/// Four tickets stopped in a row stop blocking the queue together: each of C and D, which came
/// after they had stopped, passes all four once it has watched them for 10 s, C before D.
/// Mutation: watch only the nearest ticket ahead and not the front window, and each of the four
/// takes its own 10 s.
#[test]
fn four_stopped_tickets_are_passed_together() {
    let m = Machine::new("stopped row", 384);
    let _x = m.publish_hold("X", 128);
    let _first = stopped_head(&m, "S1", "384M");
    let _others = ["S2", "S3", "S4"].map(|name| stopped_waiter(&m, name, "384M"));
    let jobs = ["C", "D"].map(|name| {
        let job = m.run(name, &["--mem", "128M"]);
        m.queued(name);
        job
    });
    let holds = ["C", "D"].map(|name| m.held(name));
    for hold in &holds {
        is_a_stall(hold.key - hold.number("arrival_ns"));
    }
    assert!(holds[0].key < holds[1].key, "D went before C");
    for job in &jobs {
        job.finish();
    }
}

/// Two stopped tickets that go on take their places again, in their order, although C had found
/// both STALLED: they refresh after the election C won and before the section it won it for, which
/// must not admit C, whose need is free there. Mutations: skip the re-election inside the section,
/// or keep a verdict of STALLED once it is reached, and C is admitted there.
#[test]
fn stopped_tickets_that_go_on_take_their_places_again() {
    const ENTERED: &str = "section.entered";
    let m = Machine::new("resumed row", 256);
    let [x, y] = ["X", "Y"].map(|name| m.publish_hold(name, 128));
    let a = stopped_head(&m, "A", "256M");
    let b = stopped_waiter(&m, "B", "256M");
    let c = m.client().pausing(&format!("{ATTEMPT},{ENTERED}"));
    let c = c.run("C", &["--mem", "128M"]);
    let entering = c.past(ENTERED);
    c.paused(ATTEMPT);
    drop(entering);
    let last = ["A", "B"].map(|name| m.queued(name).mtime_ns);
    b.cont();
    a.cont();
    let _past = a.past(ATTEMPT);
    until("refreshes of A and B", || {
        let now = ["A", "B"].map(|name| m.queued(name).mtime_ns);
        now[0] != last[0] && now[1] != last[1]
    });
    drop(y);
    c.go(ATTEMPT);
    c.paused(ENTERED);
    c.go(ENTERED);
    let _past = [c.past(ATTEMPT), c.past(ENTERED)];
    m.section_left();
    m.no_hold("C", "it passed two live tickets");
    drop(x);
    m.held("A");
    a.finish();
    m.held("B");
    b.finish();
    c.finish();
}

/// A, which waits at the head for the whole room, caught right after a refresh; B behind it, whose
/// need is free; and what keeps the two so: X's hold, and A let past its attempts.
fn refreshed_head(m: &Machine) -> (Job, Job, (File, Past)) {
    let x = m.publish_hold("X", 128);
    let a = m.client().pausing(&format!("{ATTEMPT},{REFRESHED}"));
    let a = a.run("A", &["--mem", "256M"]);
    let past = a.past(ATTEMPT);
    m.queued("A");
    let b = m.run("B", &["--mem", "128M"]);
    m.queued("B");
    a.paused(REFRESHED);
    m.section_left();
    m.no_hold("B", "it passed the live head");
    (a, b, (x, past))
}

/// The wall clock steps an hour ahead while the head's last refresh is on the old one: B does not
/// pass it, neither before the head's next refresh nor after it. The step is a gap in both
/// waiters' refreshes, and each bumps `gen` once for it. Mutations: call a ticket STALLED when its
/// mtime is 10 s behind the observer's wall clock, and B passes at once; look at the monotonic
/// clock alone for a gap, and nobody bumps `gen`.
#[test]
fn a_clock_an_hour_ahead_passes_no_live_head() {
    let m = Machine::new("clock ahead", 256);
    let (a, _b, _kept) = refreshed_head(&m);
    let changes = m.changes();
    m.step_clock("1h");
    m.elected("B");
    m.no_hold("B", "it passed the head as the clock stepped");
    let _refreshing = a.past(REFRESHED);
    m.elected("A");
    m.elected("B");
    m.no_hold("B", "it passed the head that refreshes on the new clock");
    m.section_left();
    assert_eq!(m.changes(), changes + 2, "the bumps of A and B");
}

/// The wall clock steps an hour back: the head's refreshes then carry mtimes older than those B
/// has seen, and B still takes each as a refresh, for longer than a stall. Mutation: take only a
/// later mtime for a refresh, and B passes the live head after 10 s.
#[test]
fn a_clock_an_hour_back_passes_no_live_head() {
    let m = Machine::new("clock back", 256);
    let (a, _b, _kept) = refreshed_head(&m);
    let changes = m.changes();
    m.step_clock("-1h");
    let _refreshing = a.past(REFRESHED);
    let (end, mut last, mut elections) = (wall_ns() + STALLED + 2 * SECOND, 0, 0);
    until("ten elections in 12 s", || {
        m.no_hold("B", "it passed the head that refreshes on the new clock");
        let now = m.queued("B").mtime_ns;
        elections += i32::from(now != last);
        last = now;
        elections >= 10 && wall_ns() > end
    });
    m.section_left();
    assert_eq!(m.changes(), changes, "a step back is no gap");
}

/// The wall clock steps by `step`, `by` nanoseconds, right after a refresh of the head, which is
/// then stopped: B passes it 10 s after that refresh, as on a clock that never stepped.
fn a_stopped_head_is_passed_across(step: &str, by: i64) {
    let m = Machine::new(&format!("stopped across {step}"), 256);
    let (a, b, _kept) = refreshed_head(&m);
    let last = m.queued("A").mtime_ns;
    m.step_clock(step);
    a.stop();
    a.let_go(REFRESHED);
    // B read its start on the clock that stepped, A its refresh on the one before.
    is_a_stall(m.held("B").key - by - last);
    b.finish();
}

/// Mutation: call a ticket STALLED when its mtime is 10 s behind the observer's wall clock, and B
/// passes at once.
#[test]
fn a_stopped_head_is_passed_after_10_s_on_a_clock_an_hour_ahead() {
    a_stopped_head_is_passed_across("1h", 3600 * SECOND);
}

/// Mutation: call a ticket STALLED when its mtime is 10 s behind the observer's wall clock, and B
/// never passes: the head's mtime lies an hour ahead of it.
#[test]
fn a_stopped_head_is_passed_after_10_s_on_a_clock_an_hour_back() {
    a_stopped_head_is_passed_across("-1h", -3600 * SECOND);
}

/// Every waiter is stopped for longer than a stall, as a closed lid stops them, and goes on: the
/// room freed meanwhile fits B but not the head A, and B waits behind A as before; A is admitted
/// once its need is free, then B. Mutation: compare a ticket's mtime with the clock, and B, which
/// goes on first, finds A silent for 10 s and takes the room.
#[test]
fn waiters_that_all_slept_go_on_in_their_order() {
    let m = Machine::new("all slept", 256);
    let [x, y] = ["X", "Y"].map(|name| m.publish_hold(name, 128));
    let a = stopped_head(&m, "A", "256M");
    let b = stopped_waiter(&m, "B", "128M");
    drop(y);
    sleep_past_a_stall(&m, &["A", "B"]);
    b.cont();
    a.cont();
    let _past = a.past(ATTEMPT);
    m.elected("B");
    m.no_hold("B", "it passed the head that went on with it");
    drop(x);
    m.held("A");
    a.finish();
    m.held("B");
    b.finish();
}

/// B sleeps with the head A and goes on alone: the time it slept is not time it watched A, so A is
/// not STALLED for it, though A's ticket has not changed for longer than a stall and B's need is
/// free. A goes on and is admitted first. Mutation: count the observer's own absence as watched,
/// and B passes A at its first election.
#[test]
fn a_waiter_does_not_count_the_time_it_slept() {
    let m = Machine::new("own sleep", 256);
    let [x, y] = ["X", "Y"].map(|name| m.publish_hold(name, 128));
    let a = stopped_head(&m, "A", "256M");
    let b = stopped_waiter(&m, "B", "128M");
    drop(y);
    sleep_past_a_stall(&m, &["A", "B"]);
    b.cont();
    m.elected("B");
    m.no_hold("B", "it passed the head it did not watch for 10 s");
    a.cont();
    let _past = a.past(ATTEMPT);
    drop(x);
    m.held("A");
    m.no_hold("B", "it was admitted beside A");
    a.finish();
    b.finish();
}

/// Room freed while every waiter slept, enough for both, is taken as soon as they go on: neither
/// waits out a stall or a timer of its own. Mutation: put a waiter's next election off by 25 s
/// when its refresh came late, and nobody is admitted within the bound.
#[test]
fn room_freed_while_all_slept_is_taken_at_once() {
    let m = Machine::new("room after sleep", 256);
    let x = m.publish_hold("X", 256);
    let a = stopped_head(&m, "A", "128M");
    let b = stopped_waiter(&m, "B", "128M");
    drop(x);
    sleep_past_a_stall(&m, &["A", "B"]);
    b.cont();
    a.cont();
    let _past = a.past(ATTEMPT);
    within(Duration::from_secs(8), "holds of A and B", || {
        m.hold("A").is_some() && m.hold("B").is_some()
    });
    a.finish();
    b.finish();
}
