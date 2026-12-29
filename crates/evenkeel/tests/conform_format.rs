//! A state directory whose `FORMAT` turns into one this build does not know while runs hold and
//! wait in it, or stops parsing, through the built binary (PROTOCOL.md sections 14 and 15). Every
//! run then starts its command outside the budget, and none writes another byte there.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use conform::{Job, Machine, REFUSED, until_or};

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

const ENTERED: &str = "section.entered";
const TICK: &str = "tick.before-write";
/// What every command says of format 1.
const NOTICE: &str = "state format 1 is not supported; run evenkeel doctor --reset";

/// Fails the test unless `job`'s command runs outside the budget: told why, without a hold and with
/// nothing at descriptor 3.
fn runs_outside(job: &Job, why: &str) {
    let found = job.running();
    assert!(found.unbudgeted.contains(why), "{}: {found:?}", job.name);
    assert_eq!(found.hold, "", "{}: {found:?}", job.name);
    assert_eq!(found.fds, [0, 1, 2], "{}: {found:?}", job.name);
}

/// `FORMAT` turns into format 1 while H holds and V and W wait, and N comes after. The change is
/// made while H is about to write its tick and a client inside the section has not read `FORMAT`
/// yet, so nobody is under way with the old one. The client in the section refuses; V, W and N
/// start their commands outside the budget, side by side or in turn, with one notice each, and all
/// end with their commands' status. From then on not a file comes, goes or changes: N queues no
/// ticket, `gen` stays, H's tick writes neither its hold nor the shared sample, its hold stays behind
/// as it ends, and it logs no run. Mutations: append the run-log line without reading `FORMAT` again,
/// and the log comes to exist; tick without reading it, and H's hold changes.
#[test]
fn a_format_that_changes_sends_every_run_outside_the_budget() {
    let m = Machine::new("format changes", 384);
    let h = m.client().pausing(TICK).run("H", &["--mem", "256M"]);
    h.running();
    let v = m.run("V", &["--mem", "256M"]);
    m.queued("V");
    let w = m.run("W", &["--mem", "128M"]);
    m.queued("W");
    h.paused(TICK);
    let nobody = "00000000000000000000-0000000001-000000";
    let args = ["cancel".into(), nobody.into()].into();
    let inside = m.client().pausing(ENTERED).start("cancel", args);
    inside.paused(ENTERED);
    m.replace("FORMAT", "evenkeel-protocol 1\n");
    let before = m.files();
    inside.go(ENTERED);
    inside.exits(REFUSED);

    h.go(TICK);
    let n = m.run("N", &["--mem", "128M"]);
    let mut others = vec![&v, &w, &n];
    while !others.is_empty() {
        let mut started = None;
        let said = || {
            let each = |job: &&Job| format!("{}: {}", job.name, job.stderr());
            others.iter().map(each).collect()
        };
        until_or("start of another run", said, || {
            started = others.iter().position(|job| job.has_started());
            started.is_some()
        });
        let job = others.remove(started.unwrap());
        runs_outside(job, NOTICE);
        assert_eq!(m.labels("holds"), ["H"], "who holds");
        job.finish();
    }
    h.paused(TICK);
    let _past = h.past(TICK);
    h.finish();
    for job in [&inside, &v, &w, &n] {
        let err = job.stderr();
        // One that waits for its turn outside the budget may say there why it does.
        let said = err.lines().filter(|line| !line.contains("waiting for"));
        let notices = said.filter(|line| line.contains(NOTICE)).count();
        assert_eq!(notices, 1, "{}: {err}", job.name);
    }
    m.untouched_since(&before);
    assert!(!m.state("log/runs.jsonl").exists());
}

/// A `FORMAT` that does not parse is a state error: the run fails open and leaves the directory as
/// it is, without the unbudgeted hold or the record of an understood one, and `--strict` refuses.
/// Mutation: read it as no `FORMAT` and write a new one, and the run is admitted.
#[test]
fn a_format_that_does_not_parse_fails_open_and_stays() {
    let m = Machine::new("format malformed", 384);
    m.run("first", &["--no-wait"]).finish();
    m.replace("FORMAT", "evenkeel-protocol 8 \n");
    let before = m.files();
    let job = m.run("open", &["--mem", "128M"]);
    runs_outside(&job, "FORMAT");
    job.finish();
    let err = job.stderr();
    assert!(err.starts_with("evenkeel: state error: "), "{err}");
    assert!(err.contains("(fail-open)\n"), "{err}");
    let strict = m.run("strict", &["--strict", "--mem", "128M"]);
    strict.exits(REFUSED);
    assert!(strict.starts().is_empty(), "the strict run's command ran");
    m.untouched_since(&before);
}
