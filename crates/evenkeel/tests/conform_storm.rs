//! The kill storm, through the built binary on temporary state directories: runs that queue for a
//! room too small for all of them are killed with SIGKILL, alone or with their commands, at random
//! moments and at each step of a publication, an admission and a release. Others are stopped for a
//! while, cancelled or give up, and the configured room shrinks and grows under them all. Whatever
//! dies, the rest are served: no one waits for ever, no reservation is lost while its command
//! runs, and no two runs own one place (PROTOCOL.md section 3, I1 to I5).
//!
//! A storm draws its plan from a seed and prints it when it fails; `EVENKEEL_STORM_SEED` draws the
//! same plan again, though the processes meet as the scheduler lets them.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst};
use std::thread::{scope, sleep};
use std::time::{Duration, Instant};

use conform::{BIN, Entry, Job, LAYOUT, Machine, REFUSED, command_line, config, until};
use evenkeel_sys::host::wall_ns;
use serde_json::json;

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// The room of a storm in MiB, and what it shrinks to for a while. Every need is one of `NEEDS`,
/// so what is admitted past the room is past it by a whole step.
const ROOM: u64 = 1024;
const SHRUNK: u64 = 512;
const NEEDS: [u64; 2] = [256, 512];
/// A step less one: more than the commands' own memory can give back to the room.
const SLACK: u64 = 255;

/// A step of a run: the pause point there, and what is so when a run is paused at that point for
/// that step and not for another.
type Step = (&'static str, fn(&Machine, &Job) -> bool);

const ANY: fn(&Machine, &Job) -> bool = |_, _| true;
/// It publishes its ticket, or its hold.
const TICKET: fn(&Machine, &Job) -> bool = |_, job| !job.left_in("queue").is_empty();
const HOLD: fn(&Machine, &Job) -> bool = |_, job| !job.left_in("holds").is_empty();
/// It has published its hold.
const HELD: fn(&Machine, &Job) -> bool = |m, job| m.hold(&job.name).is_some();
/// Its command has ended.
const REAPED: &str = "reap.after-wait";

/// What becomes of a run.
#[derive(Clone, Copy, Debug)]
enum Fate {
    /// Nothing: its command runs its time and it ends.
    Lives,
    /// It is killed this long after its start, wherever it then is.
    KilledAfter(Duration),
    /// It is killed as soon as its ticket is seen.
    KilledWaiting,
    /// It is killed while its command runs, which runs its time all the same.
    KilledHolding,
    /// It is killed together with its command.
    KilledWithCommand,
    /// It is killed at this step.
    KilledAt(Step),
    /// It is stopped after the first of these and goes on after the second.
    Stopped(Duration, Duration),
    /// It is cancelled while it waits.
    Cancelled,
    /// It waits for a second at most.
    GivesUp,
}

/// A run of a storm.
#[derive(Debug)]
struct Run {
    name: String,
    /// One of the two that fill the room before the others come.
    first: bool,
    need: u64,
    /// When it starts, and how long its command runs.
    after: Duration,
    lasts: Duration,
    /// Its command is a run itself.
    nested: bool,
    fate: Fate,
    /// The wall clock just before its command was killed; 0 when nobody killed it.
    died: AtomicI64,
}

/// Numbers drawn from a seed (SplitMix64).
struct Drawn(u64);

impl Drawn {
    /// A number from `from` up to `to`, `to` left out.
    fn number(&mut self, from: u64, to: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        from + (z ^ (z >> 31)) % (to - from)
    }

    /// A time from `from` up to `to` milliseconds.
    fn ms(&mut self, from: u64, to: u64) -> Duration {
        Duration::from_millis(self.number(from, to))
    }
}

/// The runs of a storm in the order of their names: the two that fill the room, one of which is
/// killed; one cancelled and one killed while they wait for these; and then runs of every fate,
/// those killed at `steps` among them.
fn plan(steps: [Step; 4], drawn: &mut Drawn) -> Vec<Run> {
    use Fate::*;
    let mut fates = vec![
        (Lives, false),
        (KilledHolding, false),
        (Cancelled, false),
        (KilledWaiting, false),
        (Lives, false),
        (Lives, true),
        (KilledAfter(drawn.ms(0, 40)), false),
        (KilledAfter(drawn.ms(0, 40)), false),
        (KilledAfter(drawn.ms(40, 3000)), false),
        (KilledAfter(drawn.ms(40, 3000)), false),
        (KilledHolding, true),
        (KilledWithCommand, false),
        (Stopped(drawn.ms(0, 1500), drawn.ms(100, 1500)), false),
        (GivesUp, false),
    ];
    fates.extend(steps.map(|step| (KilledAt(step), false)));
    let mut runs = Vec::new();
    for (n, (fate, nested)) in fates.into_iter().enumerate() {
        let (first, waits) = (n < 2, n < 4);
        let need = NEEDS[usize::from(drawn.number(0, 2) > 0)];
        runs.push(Run {
            name: format!("run{n:02}"),
            first,
            need: if first { ROOM / 2 } else { need },
            after: drawn.ms(0, if waits { 200 } else { 2000 }),
            lasts: drawn.ms(200, 1000),
            nested,
            fate,
            died: AtomicI64::new(0),
        });
    }
    runs
}

impl Run {
    /// Its client on `m`, started.
    fn start(&self, m: &Machine) -> Job {
        let mut client = m.client();
        if let Fate::KilledAt((point, _)) = self.fate {
            client = client.pausing(point);
        }
        // A command that a stop round may kill is in a group of its own, which a kill of its
        // run's does not reach.
        let restart = match self.fate {
            Fate::KilledWithCommand => "--restart=no",
            _ => "--restart=yes",
        };
        let need = format!("{}M", self.need);
        let mut args = vec!["run", restart, "--label", &self.name, "--mem", &need];
        if let Fate::GivesUp = self.fate {
            args.extend(["--timeout", "1s"]);
        }
        args.push("--");
        if self.nested {
            args.extend([BIN, "run", "--label", "inner", "--mem", "1G", "--"]);
        }
        let args = args.into_iter().map(OsString::from);
        client.start(&self.name, args.chain(command_line()).collect())
    }

    /// Whether its command runs, as far as the files show.
    fn runs(&self, m: &Machine) -> bool {
        let command = m.journal(&self.name);
        !command.starts().is_empty() && command.ended().is_none() && self.died.load(SeqCst) == 0
    }

    /// Starts it and has its fate come over it. Its command runs its time, the first two runs'
    /// from when the `gate` opens. Whether it ran its command and ended by itself.
    fn live(&self, m: &Machine, gate: &AtomicBool) -> bool {
        let lasts = || {
            if self.first {
                until("opened gate", || gate.load(SeqCst));
            }
            sleep(self.lasts);
        };
        sleep(self.after);
        let job = self.start(m);
        match self.fate {
            Fate::Lives => {}
            Fate::KilledAfter(time) => {
                sleep(time);
                job.kill();
                lasts();
                return false;
            }
            Fate::KilledWaiting => {
                self.waits(m, &job);
                job.kill();
                return false;
            }
            Fate::KilledHolding => {
                job.running();
                job.kill();
                self.reserves(m);
                lasts();
                self.reserves(m);
                return false;
            }
            Fate::KilledWithCommand => {
                job.running();
                lasts();
                self.died.store(wall_ns(), SeqCst);
                job.kill_group();
                return false;
            }
            Fate::KilledAt((point, there)) => {
                if point == REAPED {
                    job.running();
                    job.release();
                }
                job.paused_where(point, || there(m, &job));
                job.kill();
                lasts();
                return false;
            }
            Fate::Stopped(after, time) => {
                sleep(after);
                job.stop();
                sleep(time);
                job.cont();
            }
            Fate::Cancelled => {
                self.waits(m, &job);
                let (code, err) = m.evenkeel(&["cancel", "--label", &self.name]);
                assert_eq!(code, 0, "{err}");
                job.exits(REFUSED);
                let err = job.stderr();
                assert!(err.contains("the request was cancelled"), "{err}");
                return false;
            }
            Fate::GivesUp => {
                until("start or end", || {
                    job.ended().is_some() || job.has_started()
                });
                if !job.has_started() {
                    job.exits(REFUSED);
                    return false;
                }
            }
        }
        job.running();
        lasts();
        job.finish();
        let err = job.stderr();
        for bad in ["state error", "fail-open", "unbudgeted", "panicked"] {
            assert!(!err.contains(bad), "{}: {err}", self.name);
        }
        true
    }

    /// Waits until its ticket is seen, and fails the test when its command starts: the room is full.
    fn waits(&self, m: &Machine, job: &Job) {
        until("ticket", || {
            assert!(!job.has_started(), "{} came into a full room", self.name);
            m.ticket(&self.name).is_some()
        });
    }

    /// Fails the test unless its hold is live and reserves its need.
    fn reserves(&self, m: &Machine) {
        let need = m.hold(&self.name).map(|h| h.number("need_mib"));
        assert_eq!(need, Some(self.need.cast_signed()), "{}", self.name);
    }
}

/// An admission.
#[derive(Clone)]
struct Grant {
    run: String,
    hold: String,
    need: u64,
    arrived: i64,
    /// The wall clock the hold's name begins with, which the run read inside the section once it had
    /// read the holds there.
    at: i64,
    /// A later time at which the hold was still live.
    live: i64,
}

impl std::fmt::Display for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} MiB)", self.run, self.need)
    }
}

/// The admissions that share their hold with another one, came before a run that had arrived
/// earlier, or went past the room. `rooms` has each configured room after the time since when it
/// was in force. A hold counts at each later admission up to the last time it was surely live; an
/// admission with none beside it may be larger than the room.
fn wrong(grants: &[Grant], rooms: &[(i64, u64)]) -> Vec<String> {
    let mut found = Vec::new();
    for g in grants {
        let same = grants.iter().filter(|h| h.hold == g.hold).count();
        if same > 1 {
            found.push(format!("{} has {same} owners", g.hold));
        }
        for h in grants
            .iter()
            .filter(|h| g.at < h.at && h.arrived < g.arrived)
        {
            found.push(format!("{g} came in before {h}, which had arrived earlier"));
        }
        let beside = grants.iter().filter(|h| h.at < g.at && g.at < h.live);
        let beside: Vec<_> = beside.collect();
        let taken: u64 = beside.iter().map(|h| h.need).sum();
        let room = rooms.iter().rev().find(|(since, _)| *since < g.at);
        let room = room.map_or(0, |(_, room)| *room);
        if !beside.is_empty() && taken + g.need > room + SLACK {
            let beside: Vec<_> = beside.iter().map(|h| h.to_string()).collect();
            let beside = beside.join(", ");
            found.push(format!("{g} came into {room} MiB beside {beside}"));
        }
    }
    found
}

/// What one look at `holds` from inside the section found wrong: a live hold that is another file
/// than the one in `files`, first seen under its name, or that does not say what it reserves; and
/// among `running`, the holds and needs of the commands that ran all the while, one that has no
/// such reservation.
fn faults(
    holds: &[Entry],
    running: &[(String, u64)],
    files: &mut BTreeMap<String, (u64, u64)>,
) -> Vec<String> {
    let mut found = Vec::new();
    for h in holds.iter().filter(|h| h.live) {
        if *files.entry(h.file.clone()).or_insert(h.inode) != h.inode {
            found.push(format!("{} is another file now", h.file));
        }
        if h.number("need_mib") < 1 {
            found.push(format!(
                "{} does not say what it reserves: {}",
                h.file, h.body
            ));
        }
    }
    for (hold, need) in running {
        let mut own = holds.iter().filter(|h| h.live && h.file == *hold);
        let reserves = own.next().map(|h| h.number("need_mib"));
        if reserves != Some(need.cast_signed()) {
            found.push(format!(
                "{hold} of a running command reserves {reserves:?}, not {need}"
            ));
        }
    }
    found
}

/// Enters the section and fails the test when anything is wrong there.
fn look(m: &Machine, runs: &[Run], files: &mut BTreeMap<String, (u64, u64)>) {
    let ran: Vec<&Run> = runs.iter().filter(|r| r.runs(m)).collect();
    let section = m.enter();
    let holds = m.holds();
    drop(section);
    let running = ran.iter().filter(|r| r.runs(m));
    let running = running.map(|r| (m.journal(&r.name).starts()[0].hold.clone(), r.need));
    let found = faults(&holds, &running.collect::<Vec<_>>(), files);
    assert!(found.is_empty(), "{found:#?}");
}

/// Gives the machine another room between two admissions; since when it is in force, and the room.
fn change_room(m: &Machine, room: u64) -> (i64, u64) {
    let section = m.enter();
    m.configure(&config(room, ""));
    let since = wall_ns();
    drop(section);
    (since, room)
}

/// One storm, some of whose runs are killed at `steps`. Two runs fill the room, which then shrinks
/// to half of what they hold; the others come; once the two that only wait are gone the first two
/// let go, and a while later the room grows again. Every run is seen to its end.
fn storm(name: &str, steps: [Step; 4]) {
    let seed = match std::env::var("EVENKEEL_STORM_SEED") {
        Ok(seed) => seed.parse().expect("EVENKEEL_STORM_SEED is no number"),
        Err(_) => wall_ns().cast_unsigned(),
    };
    let mut drawn = Drawn(seed);
    let runs = plan(steps, &mut drawn);
    println!("EVENKEEL_STORM_SEED={seed}: {runs:#?}");
    let small = drawn.ms(500, 2000);
    let m = Machine::new(&format!("storm {name}"), ROOM);
    let (mut rooms, mut files) = (vec![(0, ROOM)], BTreeMap::new());
    let gate = AtomicBool::new(false);
    let ended: Vec<Option<bool>> = scope(|s| {
        let live = |run| {
            let (m, gate) = (&m, &gate);
            s.spawn(move || Run::live(run, m, gate))
        };
        let (first, others) = runs.split_at(2);
        let mut threads: Vec<_> = first.iter().map(live).collect();
        until("two runs that fill the room", || {
            first.iter().all(|r| r.runs(&m))
        });
        rooms.push(change_room(&m, SHRUNK));
        threads.extend(others.iter().map(live));
        let mut opened: Option<Instant> = None;
        while !threads.iter().all(|t| t.is_finished()) {
            look(&m, &runs, &mut files);
            let wait = |r: &Run| matches!(r.fate, Fate::Cancelled | Fate::KilledWaiting);
            let mut waited = runs.iter().zip(&threads).filter(|(r, _)| wait(r));
            if opened.is_none() && waited.all(|(_, thread)| thread.is_finished()) {
                gate.store(true, SeqCst);
                opened = Some(Instant::now());
            }
            if rooms.len() == 2 && opened.is_some_and(|at| at.elapsed() > small) {
                rooms.push(change_room(&m, ROOM));
            }
            sleep(Duration::from_millis(100));
        }
        threads.into_iter().map(|t| t.join().ok()).collect()
    });

    // The commands of the killed runs end too, now that their jobs were let go.
    until("end of every hold", || m.holds().iter().all(|h| !h.live));
    let mut grants = Vec::new();
    for r in &runs {
        let command = m.journal(&r.name);
        let starts = command.starts();
        assert!(starts.len() < 2, "{} started twice: {starts:?}", r.name);
        let Some(start) = starts.into_iter().next() else {
            continue;
        };
        let died = r.died.load(SeqCst);
        grants.push(Grant {
            run: r.name.clone(),
            need: r.need,
            arrived: start.arrived.unwrap(),
            at: start.hold[..20].parse().unwrap(),
            live: if died > 0 {
                died
            } else {
                command.ended().unwrap()
            },
            hold: start.hold,
        });
    }
    let found = wrong(&grants, &rooms);
    assert!(found.is_empty(), "{found:#?}");
    assert!(!ended.contains(&None), "a run failed, as it said above");

    // The queue serves on at once, and a reconciliation leaves nothing of the dead.
    let after = m.run("after", &["--mem", &format!("{ROOM}M"), "--no-wait"]);
    after.finish();
    m.reconcile();
    for sub in &LAYOUT[1..] {
        assert_eq!(m.names(sub), [""; 0], "left in {sub}/");
    }
    assert_eq!(m.temporaries(None), [""; 0]);
    assert!(m.json("degraded").is_none(), "a run failed open");
    let logged = m.log().into_iter().filter(|l| l["exit"] == 0);
    let logged = logged.map(|l| l["label"].as_str().unwrap().to_owned());
    let mut logged: Vec<_> = logged.collect();
    logged.sort();
    let ended = runs.iter().zip(ended).filter(|(_, e)| *e == Some(true));
    let ended = ["after"].into_iter().chain(ended.map(|(r, _)| &*r.name));
    assert_eq!(logged, ended.collect::<Vec<_>>(), "who logged an end");
}

/// Runs killed at each step of the publication of their tickets. Mutations: leave the holds out of
/// the room, and a run is admitted beside the two that fill it; take a ticket nobody holds for a
/// live one, and those behind a dead run wait for ever.
#[test]
fn runs_killed_as_they_queue() {
    storm(
        "queue",
        [
            ("publish.after-create", TICKET),
            ("publish.after-lock", TICKET),
            ("publish.after-write", TICKET),
            ("publish.before-rename", TICKET),
        ],
    );
}

/// Runs killed inside the section at each step of the publication of their holds. Mutation: do not
/// give a command its hold, and the reservation of a killed run is gone while its command runs.
#[test]
fn runs_killed_as_they_are_admitted() {
    storm(
        "holds",
        [
            ("publish.after-create", HOLD),
            ("publish.after-lock", HOLD),
            ("publish.after-write", HOLD),
            ("publish.before-rename", HOLD),
        ],
    );
}

/// Runs killed inside the section as they come in, between their ticket and the new generation,
/// and once they have both a hold and a ticket, or a hold and no new generation. Mutation: let a
/// reconciliation keep what nobody holds, and tickets and holds of the dead are left.
#[test]
fn runs_killed_between_the_steps_of_an_admission() {
    storm(
        "admission",
        [
            ("section.entered", ANY),
            ("gen.before-bump", ANY),
            ("remove.before-unlink", HELD),
            ("gen.before-bump", HELD),
        ],
    );
}

/// Runs killed outside the section once elected, with a hold and no command yet, inside the section
/// of a tick, and with a command that has ended before its hold is removed. Mutation: take a hold
/// nobody holds for a live one, and the place of each run killed there stays taken.
#[test]
fn runs_killed_around_their_commands() {
    storm(
        "command",
        [
            ("admit.before-enter", ANY),
            ("run.before-start", ANY),
            ("tick.before-listing", ANY),
            (REAPED, ANY),
        ],
    );
}

/// The storm's reading of its admissions finds one past the room, one out of turn and a hold given
/// twice, and nothing in what is allowed: a full room, a need larger than the room with nothing
/// beside it, and more held than a room that shrank meanwhile. It proves what the storms' verdicts
/// are worth, so its mutations are of [`wrong`]: judge by the first room all along; count a hold at
/// each later admission though it has ended.
#[test]
fn a_wrong_admission_is_found() {
    type Admitted = (u64, i64, i64, i64);
    let rooms = [(0, 1024), (50, 512)];
    let grant = |(need, arrived, at, live): Admitted| Grant {
        run: arrived.to_string(),
        hold: at.to_string(),
        need,
        arrived,
        at,
        live,
    };
    let [a, b] = [(512, 1, 10, 40), (512, 2, 20, 40)];
    let table: [(&str, &[Admitted], usize); 10] = [
        ("a full room", &[a, b], 0),
        ("a third beside them", &[a, b, (256, 3, 30, 40)], 1),
        ("a third once they ended", &[a, b, (1024, 3, 45, 60)], 0),
        ("one too large, alone", &[(2048, 1, 10, 40)], 0),
        (
            "another beside it",
            &[(2048, 1, 10, 40), (256, 2, 20, 40)],
            1,
        ),
        (
            "a room that shrank",
            &[(512, 1, 10, 90), (512, 2, 20, 90)],
            0,
        ),
        ("the room it had", &[(512, 1, 10, 90), (256, 2, 60, 90)], 1),
        ("the room it has", &[(256, 1, 10, 90), (256, 2, 60, 90)], 0),
        (
            "the later one first",
            &[(256, 2, 10, 40), (256, 1, 20, 40)],
            1,
        ),
        ("one hold for two", &[a, (256, 2, 10, 40)], 2),
    ];
    for (what, grants, want) in table {
        let grants: Vec<_> = grants.iter().copied().map(grant).collect();
        let found = wrong(&grants, &rooms);
        assert_eq!(found.len(), want, "{what}: {found:?}");
    }
}

/// The storm's look into the section finds a live hold whose file was replaced, one whose body does
/// not parse, one that reserves nothing, and a running command whose hold is dead, gone or lower
/// than its need, and nothing in a hold that is as it should be or dead. Its mutations are of
/// [`faults`]: take a dead hold for a running command's; compare no file with the one seen first.
#[test]
fn a_reservation_that_is_not_true_is_found() {
    let hold = |live, inode, body| Entry {
        file: "hold".into(),
        id: "hold".into(),
        pid: 1,
        key: 1,
        body,
        live,
        mtime_ns: 0,
        inode: (1, inode),
    };
    let good = json!({"label": "a", "need_mib": 256});
    let table = [
        ("a true one", Some(hold(true, 7, good.clone())), 256, 0),
        ("another file", Some(hold(true, 8, good.clone())), 256, 1),
        ("no body", Some(hold(true, 7, json!(null))), 256, 2),
        (
            "nothing reserved",
            Some(hold(true, 7, json!({"need_mib": 0}))),
            0,
            1,
        ),
        ("too little", Some(hold(true, 7, good.clone())), 512, 1),
        ("a dead one", Some(hold(false, 7, good)), 256, 1),
        ("none", None, 256, 1),
    ];
    for (what, hold, need, want) in table {
        let mut files = BTreeMap::from([("hold".to_owned(), (1, 7))]);
        let holds: Vec<_> = hold.into_iter().collect();
        let found = faults(&holds, &[("hold".into(), need)], &mut files);
        assert_eq!(found.len(), want, "{what}: {found:?}");
    }
}
