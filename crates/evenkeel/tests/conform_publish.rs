//! A publication interrupted at each of its points (PROTOCOL.md section 11), through the built
//! binary on temporary state directories: a ticket, a hold and a cancel request, each paused after
//! its temporary file is created, locked and written, and before the rename. A client killed there
//! leaves its temporary file and dead entries, which the next reconciliation removes, so that the
//! state is the one from before it came; one that goes on loses nothing to a reconciliation.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use conform::{Job, Machine, REFUSED};

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// Runs `case` at each point of a publication, all at once, each on a machine of its own with 256
/// MiB of room. A run came and went there, so `FORMAT` and `gen` are written, and the last
/// reconciliation is just past: none comes before the test asks for one.
fn at_each_point(name: &str, case: impl Fn(&Machine, &str) + Sync) {
    let points = ["after-create", "after-lock", "after-write", "before-rename"];
    let at = |point: &str| {
        let m = Machine::new(&format!("{name} {point}"), 256);
        m.run("first", &["--no-wait"]).finish();
        case(&m, &format!("publish.{point}"));
    };
    std::thread::scope(|all| {
        for point in points {
            all.spawn(move || at(point));
        }
    });
}

/// Fails the test unless the state directory holds these live tickets and holds and these cancel
/// requests, and nothing else: no temporary file, nothing dead, no stray.
fn has_only(m: &Machine, tickets: &[&str], holds: &[&str], cancels: &[&str]) {
    assert_eq!(m.temporaries(None), [""; 0], "a temporary file is left");
    assert_eq!(m.labels("queue"), tickets, "the live tickets");
    assert_eq!(m.labels("holds"), holds, "the live holds");
    assert_eq!(m.names("queue").len(), tickets.len(), "a dead ticket");
    assert_eq!(m.names("holds").len(), holds.len(), "a dead hold");
    assert_eq!(m.names("cancel"), cancels, "the cancel requests");
}

/// X, which holds the room, and W, paused at `point` in the publication of its ticket, which is
/// not to be seen yet.
fn publishing_a_ticket(m: &Machine, point: &str) -> (Job, Job) {
    let x = m.run("X", &["--mem", "256M"]);
    m.held("X");
    let w = m.client().pausing(point).run("W", &["--mem", "128M"]);
    w.publishing(point, "queue");
    assert_eq!(m.names("queue"), w.left_in("queue"), "{point}: seen");
    (x, w)
}

/// A run killed at any point of its ticket's publication leaves one temporary file and no ticket.
/// The next reconciliation removes it, X keeps its hold, and the next request queues and is
/// admitted. Mutation: reconciliation passes over the temporaries of `queue/`, and one is left.
#[test]
fn a_ticket_of_a_killed_client_leaves_nothing() {
    at_each_point("ticket killed", |m, point| {
        let (x, w) = publishing_a_ticket(m, point);
        w.kill_group();
        assert_eq!(w.left_in("queue").len(), 1, "{point}");
        m.reconcile();
        has_only(m, &[], &["X"], &[]);
        let z = m.run("Z", &["--mem", "128M"]);
        m.queued("Z");
        x.finish();
        z.finish();
        assert!(w.starts().is_empty(), "{point}: W's command ran");
    });
}

/// A run that goes on from any point of its ticket's publication has a live ticket. The next
/// reconciliation leaves it in place, and X's hold too, and W is admitted once X ends. Mutation:
/// lock the descriptor the body is written through, which is closed after it: the ticket is dead.
#[test]
fn a_ticket_of_a_client_that_goes_on_stays() {
    at_each_point("ticket kept", |m, point| {
        let (x, w) = publishing_a_ticket(m, point);
        let _past = w.past(point);
        m.queued("W");
        m.reconcile();
        has_only(m, &["W"], &["X"], &[]);
        x.finish();
        m.held("W");
        w.finish();
    });
}

/// W, paused at `point` in the publication of its hold: inside the section that admits it, its
/// place decided. The hold is not to be seen yet.
fn publishing_a_hold(m: &Machine, point: &str) -> Job {
    let w = m.client().pausing(point).run("W", &["--mem", "128M"]);
    w.publishing(point, "holds");
    assert_eq!(m.names("holds"), w.left_in("holds"), "{point}: seen");
    w
}

/// A run killed at any point of its hold's publication leaves one temporary file and a dead
/// ticket, its command never started. The next reconciliation removes both, nothing is reserved,
/// and a request for the whole room is admitted at once. Mutation: remove the ticket before the
/// hold is published, and the ticket is gone.
#[test]
fn a_hold_of_a_killed_client_leaves_nothing() {
    at_each_point("hold killed", |m, point| {
        let w = publishing_a_hold(m, point);
        w.kill_group();
        assert_eq!(w.left_in("holds").len(), 1, "{point}");
        let tickets = m.tickets();
        assert_eq!(tickets.len(), 1, "{point}: {tickets:?}");
        assert!(!tickets[0].live, "{point}: {tickets:?}");
        m.reconcile();
        has_only(m, &[], &[], &[]);
        m.run("Z", &["--no-wait", "--mem", "256M"]).finish();
        assert!(w.starts().is_empty(), "{point}: W's command ran");
    });
}

/// A run that goes on from any point of its hold's publication holds what it asked for, under the
/// name its command is told, and the next reconciliation leaves the hold in place. Mutation:
/// reconciliation removes every hold it finds, and W's is gone while its command runs.
#[test]
fn a_hold_of_a_client_that_goes_on_stays() {
    at_each_point("hold kept", |m, point| {
        let w = publishing_a_hold(m, point);
        let _past = w.past(point);
        let started = w.running();
        m.reconcile();
        has_only(m, &[], &["W"], &[]);
        let hold = m.held("W");
        assert_eq!(hold.file, started.hold, "{point}");
        assert_eq!(hold.number("need_mib"), 128, "{point}");
        w.finish();
    });
}

/// X, which holds the room; V and W, which wait behind it in that order, W stopped, so that it
/// cannot act on a request; W's ticket id; and a cancel of W paused at `point` in the publication
/// of its request, which is not to be seen yet.
fn publishing_a_cancel(m: &Machine, point: &str) -> ([Job; 3], String, Job) {
    let x = m.run("X", &["--mem", "256M"]);
    m.held("X");
    let v = m.run("V", &["--mem", "128M"]);
    m.queued("V");
    let w = m.run("W", &["--mem", "128M"]);
    let id = m.queued("W").id;
    // Behind the live V, W never enters the section again: stopped here, it holds no lock but its
    // ticket's.
    m.section_left();
    w.stop();
    let args = ["cancel".into(), id.clone().into()].into();
    let cancel = m.client().pausing(point).start("cancel", args);
    cancel.publishing(point, "cancel");
    assert_eq!(m.names("cancel"), cancel.left_in("cancel"), "{point}: seen");
    ([x, v, w], id, cancel)
}

/// A cancel killed at any point of its request's publication leaves one temporary file. The next
/// reconciliation removes it and leaves both tickets and the hold; W, which goes on, still waits,
/// and the next cancel ends it. Mutation: write the request under its own name, not a temporary's,
/// and no temporary file is ever found at the point.
#[test]
fn a_cancel_of_a_killed_client_leaves_nothing() {
    at_each_point("cancel killed", |m, point| {
        let ([x, v, w], id, cancel) = publishing_a_cancel(m, point);
        cancel.kill_group();
        assert_eq!(cancel.left_in("cancel").len(), 1, "{point}");
        m.reconcile();
        has_only(m, &["V", "W"], &["X"], &[]);
        w.cont();
        let (code, err) = m.evenkeel(&["cancel", &id]);
        assert_eq!(code, 0, "{point}: {err}");
        w.exits(REFUSED);
        x.finish();
        v.finish();
        assert!(w.starts().is_empty(), "{point}: W's command ran");
    });
}

/// A cancel that goes on from any point of its request's publication exits 0. The next
/// reconciliation leaves the request, whose ticket lives, and W ends by it once it goes on.
/// Mutation: reconciliation removes the requests of live tickets too, and W waits on.
#[test]
fn a_cancel_of_a_client_that_goes_on_stays() {
    at_each_point("cancel kept", |m, point| {
        let ([x, v, w], id, cancel) = publishing_a_cancel(m, point);
        let _past = cancel.past(point);
        cancel.exits(0);
        m.reconcile();
        has_only(m, &["V", "W"], &["X"], &[&id]);
        w.cont();
        w.exits(REFUSED);
        x.finish();
        v.finish();
        assert!(w.starts().is_empty(), "{point}: W's command ran");
    });
}
