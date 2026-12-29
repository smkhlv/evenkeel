//! `stop`: SIGTERM to the run of a live hold, and to what its command leaves behind.

use std::time::{Duration, Instant};

use crate::engine::Engine;
use crate::engine::classify::understood;
use crate::engine::errors::{Refusal, Verb};
use crate::engine::report::{owner_exited, stoppable};
use crate::memsample::{ListingFailed, Sampler};
use crate::spec::{HoldName, Pid, ProcRoot};
use crate::store::layout::Entry;
use crate::store::side::hold_id;

/// Why a hold is left alone.
const NO_RECORD: &str = "its record cannot be read";
const EXITED: &str = "its command has exited";
const MARKED: &str = "it is marked do-not-stop; `evenkeel no-stop <id> --off` takes the mark away";

/// How long a stopped command may take to end, and then what it left behind.
const ENDS: Duration = Duration::from_secs(2);
/// How long what is left without a parent may take to end by itself.
const FOLLOWS: Duration = Duration::from_millis(200);

/// The signal went to the run of `hold`.
pub struct Stopped {
    pub hold: HoldName,
    /// Its command, which the run passes the signal to.
    command: Vec<ProcRoot>,
    /// What the command had started by then, parents first, each with its parent.
    started: Vec<(ProcRoot, Pid)>,
}

/// What became of a stopped command.
#[derive(Debug, PartialEq)]
pub enum After {
    /// It has not ended within [`ENDS`]: it ends what it started, or takes no notice.
    Runs,
    /// It has ended. `told` had been started by it and were left behind, and got a SIGTERM too;
    /// `kept` says that something it left behind still has the hold.
    Ended { told: Vec<Pid>, kept: bool },
}

/// Whether `over` comes true within `within`.
fn soon(within: Duration, mut over: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + within;
    loop {
        if over() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn gone(p: &ProcRoot) -> bool {
    !evenkeel_sys::proc::exists(p.pid.get())
}

impl Engine {
    /// The signal goes only to the process the listing just confirmed. It stops a stale hold,
    /// whose run ended and whose pid another process took, from aiming the signal at that process;
    /// its anchor is the kernel's own process listing read here immediately before the signal,
    /// which a reused pid cannot move because a process that started later than the hold fails the
    /// start-time test. It does not stop a forged hold, whose writer writes the start time too. Both
    /// starts are wall-clock times: after a step back of that clock, a process that took the pid
    /// within the step passes. So does one that took it within the 1 s allowed below, while a
    /// descendant of the ended run still keeps the hold live. A run in another pid namespace is
    /// outside this check.
    ///
    /// Outside the section, for the live hold with the id of `hold` (its display is not read), whether
    /// the watchdog may stop it or not: who names a run decides for that run. Refused when its command
    /// has exited and when it is marked do-not-stop; then, on one fresh listing of `sampler`, refused
    /// unless its pid is at least 2 and is the process that started no later than the hold's start plus
    /// 1 s; then it sends SIGTERM to that pid at once. A listing that fails refuses, and so does a
    /// signal that fails (`ESRCH`, `EPERM`). It writes nothing.
    pub fn stop(&self, hold: &HoldName, sampler: &mut Sampler) -> Result<Stopped, Refusal> {
        let mut below = Default::default();
        // Before the signal: a process that has ended has no group any more.
        let hold = self.stop_listed(hold, |root| {
            let alive = sampler.alive(root);
            below = sampler.started(root);
            alive
        })?;
        let (command, mut started) = below;
        // Who asks for this may be a part of what the command had started.
        started.retain(|(p, _)| i64::from(p.pid.get()) != i64::from(std::process::id()));
        Ok(Stopped {
            hold,
            command,
            started,
        })
    }

    /// Sees what [`Engine::stop`] signalled to its end. A shell that gets a SIGTERM dies, and the
    /// build that it had started goes on without a slot. So what the command had started gets a
    /// SIGTERM too, but only once the process that started it has ended and it is still there
    /// [`FOLLOWS`] later: while its parent lives, ending it is the parent's affair, and a second
    /// signal can cut a clean-up short. All that may take [`ENDS`] from the command's end on.
    pub fn see_out(&self, stopped: &Stopped, sampler: &mut Sampler) -> After {
        if !soon(ENDS, || stopped.command.iter().all(gone)) {
            return After::Runs;
        }
        let held = || {
            let live = self.store().live_holds_unlocked();
            live.is_ok_and(|live| live.iter().any(|h| h.name == stopped.hold))
        };
        let roots: Vec<ProcRoot> = stopped.started.iter().map(|(p, _)| *p).collect();
        let over = || roots.iter().all(gone) && !held();
        let (mut told, end) = (Vec::new(), Instant::now() + ENDS);
        while !soon(FOLLOWS, over) && Instant::now() < end {
            let Ok(alive) = sampler.alive_each(&roots) else {
                break;
            };
            let there = stopped.started.iter().zip(alive).filter(|(_, a)| *a);
            let there: Vec<(Pid, Pid)> = there.map(|((p, of), _)| (p.pid, *of)).collect();
            let lives = |pid: Pid| there.iter().any(|(p, _)| *p == pid);
            let left = there
                .iter()
                .filter(|(p, of)| !lives(*of) && !told.contains(p));
            let sent = left.filter(|(p, _)| evenkeel_sys::proc::terminate(p.get()).is_ok());
            let sent: Vec<Pid> = sent.map(|(p, _)| *p).collect();
            told.extend(sent);
        }
        let run = ProcRoot {
            pid: stopped.hold.pid,
            start: stopped.hold.start_ns,
        };
        // While the run itself lives, the hold is still its own.
        let kept = held() && sampler.alive(run).is_ok_and(|alive| !alive);
        After::Ended { told, kept }
    }

    /// `stop`, with the one listing as `alive`; the hold by its whole name.
    fn stop_listed(
        &self,
        hold: &HoldName,
        alive: impl FnOnce(ProcRoot) -> Result<bool, ListingFailed>,
    ) -> Result<HoldName, Refusal> {
        understood(self.store().read_format())?;
        let live = self.store().live_holds_unlocked()?;
        let none = || Refusal::NoSuchHold {
            verb: Verb::Stop,
            hold: hold.clone(),
        };
        let id = hold_id(hold).ok_or_else(none)?;
        let h = live.iter().find(|h| hold_id(&h.name) == Some(id));
        let h = h.ok_or_else(none)?;
        let name = || h.name.clone();
        let kept = |why| Refusal::NotStoppable(name(), why);
        let b = h.body.as_ref().ok_or_else(|| kept(NO_RECORD))?;
        if b.child_exited {
            return Err(kept(EXITED));
        }
        if self.store().marks(Entry::NoStop)?.contains(&id) {
            return Err(kept(MARKED));
        }
        let root = ProcRoot {
            pid: b.pid,
            start: b.start_ns,
        };
        let listed = alive(root).map_err(|ListingFailed| Refusal::ListingFailed(name()))?;
        if !stoppable(b, owner_exited(b.pid, Some(listed))) {
            return Err(Refusal::PidReused(name(), b.pid));
        }
        let sent = evenkeel_sys::proc::terminate(b.pid.get());
        sent.map_err(|e| Refusal::SignalFailed(name(), e.raw_os_error().unwrap_or(0)))?;
        Ok(name())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::ffi::OsStr;
    use std::time::{Duration, Instant};

    use evenkeel_sys::signal::SIGTERM;
    use evenkeel_sys::spawn::{Child, Exit, Group, Search, SpawnSpec};

    use super::*;
    use crate::engine::ticket::tests::engine;
    use crate::engine::trim::tests::{held, with};
    use crate::spec::WallNs;
    use crate::store::policy::tests::{Scratch, ok};
    use crate::store::section::tests::{WAIT, entered};
    use crate::wire::files::Format;

    /// A `/bin/sleep 60` of this test's own, the only process it signals; dropped, it is killed
    /// and reaped within 10 s.
    struct Sleeper(Child);

    impl Sleeper {
        fn start() -> Sleeper {
            let _spawning = crate::store::spawning();
            let child = Child::spawn(&SpawnSpec {
                program: OsStr::new("/bin/sleep"),
                args: &["60".into()],
                env: &[],
                pass: &[],
                group: Group::Own,
                close_others: true,
                search: Search::NoRelativeEntries,
            });
            Sleeper(child.unwrap())
        }

        /// How it ended, within 10 s; `None` while it still runs.
        fn ended(&self) -> Option<Exit> {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Some((exit, _)) = self.0.try_reap().unwrap() {
                    return Some(exit);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            None
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.signal(9);
            let _ = self.ended();
        }
    }

    /// Each refusal sends nothing, and the test's own sleep, the pid of every hold here but pid 1's,
    /// still runs: no live hold of the id, a hold marked do-not-stop, whatever its run last wrote, or
    /// whose command has exited, a pid that started after the hold, pid 1, a listing that fails.
    /// Then the hold of an ordinary run, no victim, gets SIGTERM through the kernel, and the sleep is
    /// reaped as killed by it; after that, another format refuses. Mutations: skip the start-time test,
    /// and the reused pid's sleep is signalled; signal when the listing failed, and so is it; do not
    /// read the marks, and the marked one's is.
    #[test]
    fn a_stop_signals_only_the_process_the_listing_confirms() {
        let s = Scratch::new();
        let e = engine(&s, "");
        let sleep = Sleeper::start();
        let pid = Pid::new(i64::from(sleep.0.pid())).unwrap();
        let now = evenkeel_sys::host::wall_ns();
        let run = |offset: i64, f: fn(&mut crate::wire::bodies::Hold)| {
            with(0, |b| {
                (b.pid, b.start_ns, b.victim) = (pid, WallNs(now + offset), false);
                f(b);
            })
        };
        let (ok_, _a) = held(&e, &run(0, |_| {}));
        let (no_stop, _b) = held(&e, &run(1, |b| b.victim = true));
        let (exited, _c) = held(&e, &run(2, |b| b.child_exited = true));
        let (reused, _d) = held(&e, &run(-3_600_000_000_000, |_| {}));
        let (init, _f) = held(&e, &run(3, |b| b.pid = Pid::new(1).unwrap()));
        ok(entered(e.store().enter(WAIT)).mark(Entry::NoStop, &hold_id(&no_stop).unwrap()));
        // The seq counter is the test process's, so a fixed seq could be the one `ok_` drew.
        let gone = HoldName {
            seq: crate::wire::names::next_seq(ok_.seq),
            ..ok_.clone()
        };
        let stop = |h: &HoldName| {
            let r = e.stop(h, &mut Sampler::new());
            r.map(|s| s.hold.pid).map_err(|r| (r.exit(), r.text()))
        };
        let said = |r: Refusal| Err((r.exit(), r.text()));
        let (one, verb, hold) = (Pid::new(1).unwrap(), Verb::Stop, gone.clone());
        let rows = [
            (&gone, said(Refusal::NoSuchHold { verb, hold })),
            (
                &no_stop,
                said(Refusal::NotStoppable(no_stop.clone(), MARKED)),
            ),
            (&exited, said(Refusal::NotStoppable(exited.clone(), EXITED))),
            (&reused, said(Refusal::PidReused(reused.clone(), pid))),
            (&init, said(Refusal::PidReused(init.clone(), one))),
        ];
        for (n, (h, want)) in rows.into_iter().enumerate() {
            assert_eq!(stop(h), want, "row {n}");
        }
        let unlisted = e.stop_listed(&ok_, |_| Err(ListingFailed));
        let unlisted = unlisted.map(|h| h.pid).map_err(|r| (r.exit(), r.text()));
        assert_eq!(unlisted, said(Refusal::ListingFailed(ok_.clone())));
        assert!(
            sleep.0.try_reap().unwrap().is_none(),
            "a refused stop ended the sleep"
        );
        assert_eq!(stop(&ok_), Ok(pid));
        assert_eq!(sleep.ended(), Some(Exit::Signal(SIGTERM)));
        std::fs::write(s.state().join("FORMAT"), Format { n: 9 }.encode()).unwrap();
        assert_eq!(stop(&ok_), said(Refusal::OtherFormat(9)));
    }
}
