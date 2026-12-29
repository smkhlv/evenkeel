//! A run whose command was stopped for memory and that may wait only so long, through the built
//! binary on a temporary state directory (PROTOCOL.md section 24): what its `--timeout` bounds and
//! how it ends. How a stopped run comes back, gives up and is refused under `--no-wait` is proven in
//! `run_restart.rs`.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::time::{Duration, Instant};

use conform::{Machine, REFUSED, until};

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// `--timeout` is one deadline from the run's start, over its command's time and every wait of it:
/// B, stopped 4 s into its 6 s, waits for the machine to be calm for the rest of them alone and then
/// refuses with the stop's reason. It does not run outside the budget, though `--on-timeout run`
/// asks for that: its command started once. Mutations: a fresh timeout at each wait, and B refuses
/// 6 s after its stop; `--on-timeout run` at a restart, and B's command starts again.
#[test]
fn a_restart_ends_with_the_runs_timeout() {
    let m = Machine::new("restart timeout", 1024);
    let a = m.run("A", &["--mem", "100M"]);
    m.ticked("A");
    let from = Instant::now();
    let flags = ["--mem", "100M", "--timeout", "6s", "--on-timeout", "run"];
    let b = m.run("B", &flags);
    let hold = m.ticked("B").file;
    until("the fourth second of B", || from.elapsed().as_secs() >= 4);
    m.floor(2000);
    until("stop of B", || !m.names("holds").contains(&hold));
    let stopped = Instant::now();
    b.exits(REFUSED);
    let (ran, waited) = (from.elapsed(), stopped.elapsed());
    assert!(ran >= Duration::from_secs(6), "refused after {ran:?}");
    assert!(waited < Duration::from_secs(5), "waited {waited:?} more");
    assert_eq!(b.starts().len(), 1, "{}", b.stderr());
    let err = b.stderr();
    let last = err.lines().last().unwrap_or_default();
    let why = " was stopped for memory (swap room under the floor, at ";
    let end = ") and not restarted: the run's --timeout of 6s ran out; the whole machine ran out of \
               memory (swap nearly full); free memory outside evenkeel (close something)";
    assert!(last.contains(why) && last.ends_with(end), "{err}");
    a.finish();
}
