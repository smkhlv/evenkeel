//! Runs nested under a run that is outside the budget itself, through the built binary on
//! temporary state directories (PROTOCOL.md section 18, rule 1): a nested run starts at once with
//! the reason its parent was given, says so, and touches nothing of the state directory.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::ffi::OsStr;

use conform::{BIN, Job, Machine, Started};
use serde_json::Value;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// `parent`, a run of `flags` whose command is a shell that starts a second run, `inner`, which
/// needs more than the machine has room for, with a third inside it, and what the command of the
/// innermost found.
fn nested(m: &Machine, flags: &[&str]) -> (Job, Started) {
    let script =
        "\"$0\" run --label inner --mem 1G -- \"$0\" run --label innermost --mem 1G -- \"$@\"";
    let wrapper = ["/bin/sh", "-c", script, BIN].map(OsStr::new);
    let flags = [&["--mem", "128M"], flags].concat();
    let parent = m.client().run_under("parent", &flags, &wrapper);
    let found = parent.running();
    m.section_left();
    (parent, found)
}

/// Ends `parent`, and fails the test unless each of the two runs inside it said once that its
/// parent is unbudgeted and why.
fn ends_with_two_notices(parent: &Job, reason: &str) {
    parent.finish();
    let notice = format!("evenkeel: the parent run is unbudgeted ({reason}); running unbudgeted");
    let err = parent.stderr();
    assert_eq!(err.matches(&notice).count(), 2, "{err}");
}

/// The run log's only line, which must be `parent`'s.
fn only_line(m: &Machine) -> Value {
    let mut log = m.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0]["label"], "parent");
    log.remove(0)
}

/// The parent failed open over an invalid configuration, which the runs inside it would find too:
/// they never look. Only the parent's hold is there, which reserves nothing, one failure is
/// recorded, with the reason the innermost command was given, and `gen` moves once more, as the
/// parent removes its hold. Mutation: leave out rule 1, and each nested run fails open by itself:
/// it records a failure of its own and publishes a second hold.
#[test]
fn runs_inside_a_failed_open_run_pass_through() {
    let m = Machine::new("nested fail open", 256);
    m.configure("[memory]\nreserve = \"lots\"\n");
    let (parent, found) = nested(&m, &[]);
    let holds = m.holds();
    assert_eq!(holds.len(), 1, "{holds:?}");
    assert_eq!(holds[0].label(), "parent");
    assert_eq!(holds[0].number("need_mib"), 0);
    assert_eq!(m.names("queue"), [""; 0]);
    let degraded = m.json("degraded").unwrap();
    assert_eq!(degraded["count"], 1, "{degraded}");
    assert_eq!(degraded["reason"], found.unbudgeted.as_str());
    let changes = m.changes();
    ends_with_two_notices(&parent, &found.unbudgeted);
    assert_eq!(m.changes(), changes + 1, "a nested run changed something");
    assert_eq!(m.json("degraded").unwrap()["count"], 1);
    assert_eq!(m.names("holds"), [""; 0]);
    assert_ne!(only_line(&m)["fail_open"], "");
}

/// The parent waited out its `--timeout` and runs outside the budget: that is no failure, and the
/// runs inside it pass through with its reason beside the hold that kept it out. Mutation: leave
/// out rule 1, and `inner` queues for a room that never comes.
#[test]
fn runs_inside_a_timed_out_run_pass_through() {
    let m = Machine::new("nested timeout", 256);
    let _x = m.publish_hold("X", 256);
    let (parent, found) = nested(&m, &["--timeout", "1s", "--on-timeout", "run"]);
    assert_eq!(found.unbudgeted, "timeout");
    assert_eq!(m.labels("holds"), ["X", "parent"]);
    assert_eq!(m.reserved(), 256);
    assert_eq!(m.names("queue"), [""; 0]);
    ends_with_two_notices(&parent, "timeout");
    assert!(m.json("degraded").is_none(), "a timeout is no failure");
    assert_eq!(only_line(&m)["fail_open"], "timeout");
}

/// The parent found another format and wrote nothing, and so do the runs inside it. Mutation: leave
/// out rule 1, and `inner` reads the format itself: its notice names the format, not its parent.
#[test]
fn runs_inside_a_run_under_another_format_pass_through() {
    let m = Machine::new("nested format", 256);
    m.run("first", &["--no-wait"]).finish();
    m.replace("FORMAT", "evenkeel-protocol 1\n");
    let before = m.files();
    let (parent, found) = nested(&m, &[]);
    assert!(found.unbudgeted.contains("state format 1"), "{found:?}");
    ends_with_two_notices(&parent, &found.unbudgeted);
    m.untouched_since(&before);
}

/// A run inside an ordinary one is inside its reservation, and so is one inside that, whatever they
/// ask for: no ticket, no hold and no line of their own. Its command is told its parent's hold and
/// has it at descriptor 3. Mutation: leave out rule 2, and `inner` waits for a room that its own
/// parent holds.
#[test]
fn runs_inside_an_ordinary_run_share_its_hold() {
    let m = Machine::new("nested in budget", 128);
    let (parent, found) = nested(&m, &[]);
    let hold = m.held("parent");
    assert_eq!(found.hold, hold.file);
    assert_eq!(found.fd3, Some(hold.inode));
    assert_eq!(found.unbudgeted, "");
    assert_eq!((m.holds().len(), m.tickets().len()), (1, 0));
    parent.finish();
    assert_eq!(parent.stderr(), "");
    assert_eq!(only_line(&m)["fail_open"], "");
    assert_eq!(m.names("holds"), [""; 0]);
}
