//! The admission section held by a client that does not leave it, through the built binary on
//! temporary state directories (PROTOCOL.md sections 8, 12.1 and 13.1). A client stopped inside
//! it blocks every admission, the one exception to I5, but hangs nobody who gave a bound; and what
//! comes while a client is inside the section that admits it changes nothing about that.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::time::{Duration, Instant};

use conform::{Job, Machine, REFUSED, until};
use evenkeel_sys::host::wall_ns;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// A pause inside the section: a temporary file was just created there.
const CREATED: &str = "publish.after-create";
/// Where a client is once it has found the section held, before it tries again.
const BUSY: &str = "section.busy";
/// Where a waiter is once elected, before it enters the section that may admit it.
const ATTEMPT: &str = "admit.before-enter";

/// S is stopped with SIGSTOP inside the section of its enqueue, which leaves the held section the
/// only thing that keeps a waiter out. `--no-wait` refuses within 3 s and names S; the waiter
/// refuses within 2 s of its `--timeout`; neither starts its command, and the waiter leaves its
/// ticket dead, since removing it takes the section. S goes on and runs. Mutation: enter the
/// section without a bound, for `--no-wait` or for a waiter's step, and that one hangs.
#[test]
fn a_client_stopped_inside_the_section_hangs_nobody() {
    let m = Machine::new("stopped inside", 128);
    let x = m.publish_hold("X", 128);
    let (timeout, asked) = (Duration::from_secs(6), Instant::now());
    let waiter = m.run("waiter", &["--mem", "128M", "--timeout", "6s"]);
    let ticket = m.queued("waiter");
    let s = m.client().pausing(CREATED).run("S", &["--mem", "128M"]);
    s.publishing(CREATED, "queue");
    s.stop();
    assert_eq!(m.inside(), Some(s.pid().into()));
    drop(x);
    assert!(asked.elapsed() < timeout, "too slow to show anything");

    let asked_now = Instant::now();
    let now = m.run("now", &["--mem", "128M", "--no-wait"]);
    now.exits(REFUSED);
    let took = asked_now.elapsed();
    assert!(took < Duration::from_secs(3), "--no-wait took {took:?}");
    let holder = format!("held by pid {}", s.pid());
    assert!(now.stderr().contains(&holder), "{}", now.stderr());

    waiter.exits(REFUSED);
    let late = asked.elapsed().saturating_sub(timeout);
    assert!(late < Duration::from_secs(2), "{late:?} past its timeout");
    let mut tickets = m.tickets().into_iter();
    let left = tickets.find(|t| t.id == ticket.id);
    assert!(left.is_some_and(|t| !t.live), "the waiter's ticket");
    for job in [&now, &waiter] {
        assert!(job.starts().is_empty(), "{}'s command ran", job.name);
    }

    s.cont();
    let _past = s.past(CREATED);
    s.running();
    s.finish();
}

/// A cancel that comes once V has won its election, with the room free for it, but before V enters
/// the section that would admit it: V finds the request there and refuses, its command never
/// started and nothing of it left. Mutation: look for a request outside the section alone, and V is
/// admitted.
#[test]
fn a_cancel_before_the_admission_wins() {
    let m = Machine::new("cancel before", 128);
    let v = m.client().pausing(ATTEMPT).run("V", &["--mem", "128M"]);
    v.paused(ATTEMPT);
    let (code, err) = m.evenkeel(&["cancel", &m.queued("V").id]);
    assert_eq!(code, 0, "{err}");
    let _past = v.past(ATTEMPT);
    until("end or start of V", || {
        v.ended().is_some() || v.has_started()
    });
    assert!(!v.has_started(), "V was admitted");
    v.exits(REFUSED);
    let err = v.stderr();
    assert!(err.contains("the request was cancelled"), "{err}");
    for sub in ["queue", "holds", "cancel"] {
        assert_eq!(m.names(sub), [""; 0], "left in {sub}/");
    }
}

/// V inside the section that admits it, paused as it publishes its hold, and the id of its ticket.
fn being_admitted(m: &Machine, need: &str) -> (Job, String) {
    let v = m.client().pausing(CREATED).run("V", &["--mem", need]);
    v.publishing(CREATED, "holds");
    let id = m.queued("V").id;
    (v, id)
}

/// A cancel that finds V's admitting section held waits for it, and then finds no ticket: it
/// refuses, leaves no request, and V runs on, for a grant is never taken back. Mutation: publish a
/// request without looking for its ticket, and it exits 0 and leaves one.
#[test]
fn a_cancel_during_the_admission_changes_nothing() {
    let m = Machine::new("cancel during", 128);
    let (v, id) = being_admitted(&m, "128M");
    let args = ["cancel".into(), id.into()].into();
    let cancel = m.client().pausing(BUSY).start("cancel", args);
    cancel.paused(BUSY);
    let _past = v.past(CREATED);
    v.running();
    m.section_left();
    cancel.go(BUSY);
    cancel.exits(REFUSED);
    let err = cancel.stderr();
    assert!(err.contains("no waiting ticket"), "{err}");
    assert_eq!(m.names("cancel"), [""; 0]);
    m.held("V");
    v.finish();
}

/// A ticket that would sort ahead of V (its clock is an hour behind) and comes while V is inside
/// the section that admits it is published only once V has left: V's admission stands, and the
/// late one waits for V to end. Mutation: publish the ticket outside the section, and it is seen
/// while V is still inside.
#[test]
fn an_arrival_during_the_admission_comes_after_it() {
    const HOUR: i64 = 3_600_000_000_000;
    let m = Machine::new("arrival during", 256);
    let (v, _) = being_admitted(&m, "128M");
    let late = m.client().offset("-1h").pausing(BUSY);
    let late = late.run("late", &["--mem", "256M"]);
    late.paused(BUSY);
    assert_eq!(m.inside(), Some(v.pid().into()));
    assert!(m.ticket("late").is_none(), "published while V was inside");
    let _past = v.past(CREATED);
    let admitted = m.held("V").key;
    m.section_left();
    late.go(BUSY);
    let arrived = m.queued("late").key + HOUR;
    assert!(admitted < arrived && arrived < wall_ns(), "V came first");
    m.elected("late");
    m.no_hold("late", "it was admitted beside V");
    v.finish();
    until("start of late", || !late.starts().is_empty());
    late.finish();
}
