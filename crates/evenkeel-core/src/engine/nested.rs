//! A run inside another run's command (PROTOCOL.md section 18): it runs inside its parent's
//! reservation, under its parent's unbudgeted run, or as an ordinary request.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

use evenkeel_sys::fs::OpenHow;

use crate::config::paths::env_value;
use crate::engine::env::{HOLD, UNBUDGETED};
use crate::memsample::Sampler;
use crate::spec::{HoldName, Pid};
use crate::store::Store;
use crate::store::holds::probe;
use crate::store::layout::Entry;

pub enum Nested {
    /// Inside the live hold of the run whose command this run is part of.
    PassThrough { parent: HoldName },
    /// Under a parent that runs outside the budget, for this reason.
    Unbudgeted { reason: OsString },
    /// An ordinary request; `miss` says why an inherited `EVENKEEL_HOLD` did not count.
    Own { miss: Option<NestedMiss> },
}

/// Why an inherited `EVENKEEL_HOLD` did not make the run a pass-through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NestedMiss {
    /// It is not a hold's name.
    Malformed,
    /// The state directory could not be opened.
    Unresolved,
    /// The hold is gone, or no process holds its lock.
    Dead,
    /// Its run has ended, and something its command left behind holds the lock.
    Ended,
}

impl NestedMiss {
    /// The name the run's telemetry gives it.
    pub fn name(self) -> &'static str {
        match self {
            NestedMiss::Malformed => "malformed",
            NestedMiss::Unresolved => "unresolved",
            NestedMiss::Dead => "dead",
            NestedMiss::Ended => "ended",
        }
    }
}

/// How a run decides its context from the environment `env` it inherited, a later duplicate
/// winning and an empty value counting as unset, and from the processes above it. With
/// `EVENKEEL_UNBUDGETED` set it runs unbudgeted under its parent. With `EVENKEEL_HOLD` naming a
/// hold of `store` whose fresh probe fails (some process holds it) and whose run still runs, it
/// passes through: only what that run's command started has the name, be it through a daemon that
/// took its client's environment. Without one, a live hold of the nearest run among its ancestors
/// makes it a pass-through all the same, since a command may clear its environment; a run that
/// queued behind the run that waits for it would wait for ever. Otherwise it is an ordinary
/// request, saying why the name did not count. Rule 1 needs no state directory (`store` is `None`
/// when it could not be opened). It writes nothing.
pub fn decide_nested(
    env: &[(OsString, OsString)],
    sampler: &mut Sampler,
    store: Option<&Store>,
) -> Nested {
    let me = Pid::new(std::process::id().into());
    let runs = |pid: Pid| Some(pid) != me && evenkeel_sys::proc::exists(pid.get());
    let above = || me.map_or(Vec::new(), |me| sampler.above(me));
    decide(env, runs, above, store)
}

fn decide(
    env: &[(OsString, OsString)],
    runs: impl Fn(Pid) -> bool,
    above: impl FnOnce() -> Vec<Pid>,
    store: Option<&Store>,
) -> Nested {
    let set = |key: &str| env_value(env, key);
    if let Some(reason) = set(UNBUDGETED) {
        return Nested::Unbudgeted { reason };
    }
    let miss = match set(HOLD).map(|raw| named(&raw, runs, store)) {
        Some(Ok(parent)) => return Nested::PassThrough { parent },
        Some(Err(miss)) => Some(miss),
        None => None,
    };
    match store.and_then(|s| of_a_run_above(s, above)) {
        Some(parent) => Nested::PassThrough { parent },
        None => Nested::Own { miss },
    }
}

/// The hold `raw` names, when it is live and its run still `runs`.
fn named(
    raw: &OsString,
    runs: impl Fn(Pid) -> bool,
    store: Option<&Store>,
) -> Result<HoldName, NestedMiss> {
    let hold = HoldName::parse(raw.as_bytes()).ok_or(NestedMiss::Malformed)?;
    let store = store.ok_or(NestedMiss::Unresolved)?;
    if !held(store, raw) {
        return Err(NestedMiss::Dead);
    }
    if !runs(hold.pid) {
        return Err(NestedMiss::Ended);
    }
    Ok(hold)
}

/// The live hold of the nearest run among the processes `above` this one. Without a hold no process
/// is listed, and no hold but one of theirs is probed.
fn of_a_run_above(store: &Store, above: impl FnOnce() -> Vec<Pid>) -> Option<HoldName> {
    let names = store.names(Entry::Holds).ok()?;
    let holds = names
        .iter()
        .filter_map(|raw| Some((raw, HoldName::parse(raw.as_bytes())?)));
    let holds: Vec<(&OsString, HoldName)> = holds.collect();
    if holds.is_empty() {
        return None;
    }
    let mut theirs = above()
        .into_iter()
        .flat_map(|pid| holds.iter().filter(move |h| h.1.pid == pid));
    let live = theirs.find(|(raw, _)| held(store, raw));
    live.map(|(_, hold)| hold.clone())
}

/// Whether the hold `name` of `store` is live: some process holds the lock its fresh probe
/// fails to take. One that cannot be opened or probed is not.
fn held(store: &Store, name: &OsString) -> bool {
    let Ok(opened) = store.open_entry(Entry::Holds, name, OpenHow::READ) else {
        return false;
    };
    let path = store.path().join(Entry::Holds.row().name).join(name);
    matches!(probe(&opened.file, &path), Ok(false))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::store::policy::tests::{Scratch, open};
    use crate::store::publish::HoldLock;
    use crate::store::section::tests::{entered, hold};

    /// In a macOS sandbox that denies the process table and every signal, the live hold the
    /// environment names still counts, while no ancestor can be found. Rerun under `sandbox-exec`.
    /// Mutation: take a process that may not be signalled for one that is gone.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sandbox_that_hides_processes_trusts_the_name() {
        const DENIED: &str = "EVENKEEL_TEST_DENIED_LISTING";
        let name = "engine::nested::tests::a_sandbox_that_hides_processes_trusts_the_name";
        if std::env::var_os(DENIED).is_none() {
            let profile = "(version 1)(allow default)(deny signal)\
                (deny sysctl-read (sysctl-name-prefix \"kern.proc.\"))";
            let mut sandbox = std::process::Command::new("/usr/bin/sandbox-exec");
            sandbox
                .args(["-p", profile])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(DENIED, "1");
            let status = crate::store::spawn(&mut sandbox).wait().unwrap();
            assert!(status.success(), "{name} failed in a sandbox");
            return;
        }
        let s = Scratch::new();
        let store = open(&s);
        let (live, _lock) = parents_hold(&store);
        let mut sampler = Sampler::new();
        let named = decide_nested(&env(&[(HOLD, &live)]), &mut sampler, Some(&store));
        let unnamed = decide_nested(&[], &mut sampler, Some(&store));
        assert_eq!(
            [named, unnamed].map(|n| kind(n, parent())),
            ["pass", "own "]
        );
    }

    fn parent() -> Pid {
        Pid::new(std::os::unix::process::parent_id().into()).unwrap()
    }

    /// A live hold in the name of this process's parent, and what keeps it live.
    fn parents_hold(store: &Store) -> (String, HoldLock) {
        let mut body = hold(0, 128);
        body.pid = parent();
        let section = entered(store.enter(Duration::from_secs(5)));
        let published = section.publish_hold(&body);
        let (name, lock) = published.unwrap_or_else(|e| panic!("{}", e.text()));
        (name.format().unwrap(), lock)
    }

    fn kind(n: Nested, parent: Pid) -> String {
        match n {
            Nested::PassThrough { parent: p } if p.pid == parent => "pass".into(),
            Nested::Unbudgeted { reason } => format!("unbudgeted {}", reason.to_string_lossy()),
            Nested::Own { miss } => format!("own {}", miss.map_or("", NestedMiss::name)),
            Nested::PassThrough { .. } => "another".into(),
        }
    }

    fn env(vars: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        let kv = vars.iter().map(|(k, v)| ((*k).into(), (*v).into()));
        kv.collect()
    }

    /// Rule 1 needs no state directory, and a hold that cannot be probed there says why. Mutation:
    /// return `Unresolved` before rule 1 when there is no store, and the first line reddens.
    #[test]
    fn rule_1_without_a_state_directory() {
        let name = "01791720000000000000-0000004321-000001-x";
        let decide = |vars| kind(decide(&env(vars), |_| true, Vec::new, None), parent());
        let got = [
            decide(&[(UNBUDGETED, "gone"), (HOLD, name)]),
            decide(&[(HOLD, name)]),
        ];
        assert_eq!(got, ["unbudgeted gone", "own unresolved"]);
    }

    /// Rules 1 and 2 of section 18, with stale holds: a run passes through the live hold its
    /// environment names while that hold's run runs, or the one of a run above it, says why the
    /// name did not count, and an unbudgeted parent wins over any hold. Mutations: skip the probe,
    /// and "dead" passes through; do not ask whether the run runs, and "ended" does; do not look
    /// above, and a cleared environment makes an ordinary run.
    #[test]
    fn rules_1_and_2_with_a_stale_hold() {
        let s = Scratch::new();
        let store = open(&s);
        let (live, _lock) = parents_hold(&store);
        let live = live.as_str();
        let dead = "01791720000000000000-0000004321-000001-dead";
        std::fs::write(s.state().join("holds").join(dead), "{}").unwrap();
        let gone = "01791720000000000000-0000004321-000009-gone";
        let why = "state dir gone";
        type Vars<'a> = &'a [(&'a str, &'a str)];
        // Whether the named hold's run runs, and whether a live hold's run is above this process.
        let rows: [(&str, Vars, bool, bool, &str); 13] = [
            ("live", &[(HOLD, live)], true, false, "pass"),
            (
                "a later duplicate wins",
                &[(HOLD, "x"), (HOLD, live)],
                true,
                false,
                "pass",
            ),
            (
                "an empty value is unset",
                &[(HOLD, live), (HOLD, "")],
                true,
                false,
                "own ",
            ),
            ("its run ended", &[(HOLD, live)], false, false, "own ended"),
            ("dead", &[(HOLD, dead)], true, false, "own dead"),
            ("gone", &[(HOLD, gone)], true, false, "own dead"),
            (
                "not a hold name",
                &[(HOLD, "../holds")],
                true,
                false,
                "own malformed",
            ),
            (
                "unset",
                &[("EVENKEEL_STATE_DIR", "/s")],
                true,
                false,
                "own ",
            ),
            ("cleared under a run", &[], false, true, "pass"),
            ("stale under a run", &[(HOLD, dead)], false, true, "pass"),
            (
                "unbudgeted over a dead hold",
                &[(UNBUDGETED, why), (HOLD, dead)],
                false,
                true,
                "unbudgeted state dir gone",
            ),
            (
                "unbudgeted over a live one",
                &[(HOLD, live), (UNBUDGETED, why)],
                true,
                true,
                "unbudgeted state dir gone",
            ),
            (
                "an empty reason is unset",
                &[(UNBUDGETED, ""), (HOLD, live)],
                true,
                false,
                "pass",
            ),
        ];
        for (name, vars, runs, above, want) in rows {
            let me = Pid::new(std::process::id().into()).unwrap();
            let above = || if above { vec![me, parent()] } else { vec![me] };
            let runs = |pid| runs && pid == parent();
            let got = decide(&env(vars), runs, above, Some(&store));
            assert_eq!(kind(got, parent()), want, "{name}");
        }
        for vars in [&[(HOLD, live)][..], &[]] {
            let got = decide_nested(&env(vars), &mut Sampler::new(), Some(&store));
            assert_eq!(
                kind(got, parent()),
                "pass",
                "{vars:?}: through the process table"
            );
        }
    }

    /// Without a live hold no process is listed. Mutation: ask for the ancestors all the same.
    #[test]
    fn an_empty_queue_lists_no_process() {
        let s = Scratch::new();
        let asked = || panic!("asked for the processes above");
        let got = decide(&[], |_| true, asked, Some(&open(&s)));
        assert_eq!(kind(got, parent()), "own ");
    }
}
