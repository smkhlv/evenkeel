//! What another rule of the queue would have made of the recorded runs (docs/queue.md): each run comes
//! when it came, the queue's own decision (`engine::decide`) starts it, and runs that go on
//! together slow each other as the recorded ones did. It is pure: it reads no file and no clock.
//!
//! It leaves out what the log does not say: a need given by hand, a run stopped for memory, and
//! going out of turn, which takes watching the queue from second to second.
#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::time::Duration;

use crate::config::{Rule, Slots};
use crate::engine::confirm::Confirm;
use crate::engine::decide::{Clock, Decision, History, Observer, decide};
use crate::engine::gate::{Gate, GateReason};
use crate::engine::report::{MemView, Snapshot, TicketView};
use crate::engine::reserve::room;
use crate::runstats::{self, LabelStats, SHORT_S};
use crate::spec::{
    HoldName, HostNs, Label, Mib, MonoNs, Pid, Request, TicketId, Untrusted, WallNs, cold_start_mib,
};
use crate::state::room_of;
use crate::store::format::FormatState;
use crate::store::holds::LiveHold;
use crate::store::runlog::RunRecord;
use crate::wire::bodies::Hold;
use crate::wire::names::TicketName;

/// A run of so many seconds or more is long: someone waits for its result.
pub const LONG_S: f64 = 120.0;
/// How many runs of one command say how its neighbours changed its time.
const MIN_SAME: usize = 3;
/// Shorter runs say nothing of it: starting takes most of their time.
const MIN_TIMED_S: f64 = 10.0;
/// The most tickets of a queue that are asked whether they may start, from its front.
const ASKED: usize = 64;

/// The machine the runs are replayed on.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub cpus: f64,
    pub total: Mib,
    /// What admission keeps free.
    pub reserve: Mib,
}

/// What runs ask of the machine: the cores they keep busy and the memory they hold.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Load {
    cores: f64,
    mib: f64,
}

/// How far a load is over what the machine has: the logarithm of the cores it asks for per core
/// there is, and the memory it takes beyond half of the machine's, as a part of the whole; the
/// system and the programs a person keeps open need the other half. Each is 0 when the load fits.
type Strain = [f64; 2];

impl Machine {
    fn strain(&self, runs: impl Iterator<Item = Load>) -> Strain {
        let sum = runs.fold(Load::default(), |a, b| Load {
            cores: a.cores + b.cores,
            mib: a.mib + b.mib,
        });
        let part = sum.mib / self.total.0.max(1) as f64;
        [(sum.cores / self.cpus).max(1.0).ln(), (part - 0.5).max(0.0)]
    }
}

/// How strain slows runs: each takes `exp(by · strain)` times as long as on a machine it fits.
#[derive(Clone, Copy, Debug)]
struct Slowdown {
    by: [f64; 2],
    /// How uncertain `by` is.
    cov: [[f64; 2]; 2],
}

/// What is assumed before the records say otherwise, and how far off it may well be (a standard
/// deviation). Measured on a Mac of 10 cores and 16 GB: builds that keep 7.5 cores busy and hold
/// 4 GB took 6 min one at a time, 9 two at a time and 20 three at a time.
const ASSUMED: [f64; 2] = [1.0, 1.6];
const ASSUMED_SD: [f64; 2] = [0.5, 0.8];

impl Slowdown {
    /// Nine times in ten the truth is between the gentlest and the steepest slowdown the records
    /// leave possible: `by`, moved so far that a load of strain `s` feels it the most.
    fn bounds(&self, s: Strain) -> [[f64; 2]; 3] {
        let c = [dot(self.cov[0], s), dot(self.cov[1], s)];
        let sd = dot(s, c).sqrt().max(1e-9);
        let at = |z: f64| [0, 1].map(|i| (self.by[i] + z * c[i] / sd).max(0.0));
        [at(-1.64), self.by, at(1.64)]
    }
}

/// How many times as long a run takes under the strain `s`.
fn times(by: [f64; 2], s: Strain) -> f64 {
    dot(by, s).exp()
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

/// The slowdown that `runs` show, each command's in a list of its own as the logarithm of a run's
/// time and its mean strain: the least squares of how the runs of one command differ, pulled
/// towards what is assumed as far as they leave it open. With it, how many runs it rests on and the
/// part of their difference it explains, `None` when no strain differs.
fn fit(commands: &[Vec<(f64, Strain)>]) -> (Slowdown, usize, Option<f64>) {
    let (mut rows, mut means) = (Vec::new(), 0);
    for runs in commands.iter().filter(|runs| runs.len() >= MIN_SAME) {
        let mean = |f: &dyn Fn(&(f64, Strain)) -> f64| mean(runs.iter().map(f));
        let (y, s0, s1) = (mean(&|r| r.0), mean(&|r| r.1[0]), mean(&|r| r.1[1]));
        rows.extend(runs.iter().map(|r| (r.0 - y, [r.1[0] - s0, r.1[1] - s1])));
        means += 1;
    }
    let off = |by: [f64; 2]| {
        rows.iter()
            .map(|r| (r.0 - dot(by, r.1)).powi(2))
            .sum::<f64>()
    };
    let noise = (off(ASSUMED) / (rows.len() - means).max(1) as f64).max(0.01);
    // The normal equations, the assumption being two rows of its own.
    let mut a = [[0.0; 2]; 2];
    let mut b = [0.0; 2];
    for i in 0..2 {
        let sure = ASSUMED_SD[i].powi(-2);
        for j in 0..2 {
            a[i][j] = rows.iter().map(|r| r.1[i] * r.1[j]).sum::<f64>() / noise;
        }
        a[i][i] += sure;
        b[i] = rows.iter().map(|r| r.1[i] * r.0).sum::<f64>() / noise + ASSUMED[i] * sure;
    }
    let det = a[0][0] * a[1][1] - a[0][1] * a[1][0];
    let cov = [
        [a[1][1] / det, -a[0][1] / det],
        [-a[1][0] / det, a[0][0] / det],
    ];
    // A neighbour never makes a run faster.
    let by = [dot(cov[0], b).max(0.0), dot(cov[1], b).max(0.0)];
    let differ = rows.iter().any(|r| r.1[0].abs() + r.1[1].abs() > 1e-9);
    let all = off([0.0; 2]);
    let explained = (differ && all > 0.0).then(|| (1.0 - off(by) / all).max(0.0));
    (Slowdown { by, cov }, rows.len(), explained)
}

/// A recorded run, its times in seconds from the first arrival.
struct Job {
    came: f64,
    started: f64,
    ended: f64,
    load: Load,
    /// What it asked, as far as the runs of its label that had ended by then say.
    asks: Request,
    /// It would be light if a small run were.
    small: bool,
}

/// One way to run the queue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Way {
    pub rule: Rule,
    /// The shortest waiting run goes first, by its true length, which nobody knows beforehand: the
    /// most that any order can gain.
    pub shortest: bool,
}

impl Way {
    pub fn name(&self) -> String {
        let order = if self.shortest {
            ", shortest first"
        } else {
            ""
        };
        match self.rule {
            Rule::Memory => format!("memory{order}"),
            Rule::Slots(s) => {
                let guard = if s.guard { ", guard" } else { "" };
                let small = if s.small { ", small" } else { "" };
                format!("slots {}{guard}{small}{order}", s.heavy)
            }
        }
    }
}

/// How the runs went.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    /// From the arrival of a long run to its end, in seconds: the mean, and what one in ten takes
    /// longer than.
    pub result_s: f64,
    pub result_p90_s: f64,
    /// The mean wait of a short run, in seconds; 0 with none.
    pub short_wait_s: f64,
    /// How long the runs held more than half of the machine's memory, in seconds.
    pub over_s: f64,
}

/// A figure for the gentlest slowdown the records leave possible, the likely one and the steepest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range<T> {
    pub low: T,
    pub likely: T,
    pub high: T,
}

impl<T> Range<T> {
    fn of([low, likely, high]: [T; 3]) -> Range<T> {
        Range { low, likely, high }
    }
}

pub struct Replay {
    /// The runs replayed, and how many of them were long and short.
    pub runs: usize,
    pub long: usize,
    pub short: usize,
    /// The runs left out, whose memory or CPU time the log does not say.
    pub left_out: usize,
    /// From the first arrival to the last end, in seconds.
    pub span_s: f64,
    /// How many times as long the median long run takes beside one like it, and beside two.
    pub pair: Range<f64>,
    pub three: Range<f64>,
    /// How many runs say so, and the part of the difference between runs of one command that their
    /// neighbours explain.
    pub fitted: usize,
    pub explained: Option<f64>,
    pub recorded: Outcome,
    /// The rule in force first, and the most an order can gain last.
    pub ways: Vec<(Way, Range<Outcome>)>,
}

/// Replays `runs` on `m` by the rule `in_force` and those it could be; `None` without a long run.
pub fn replay(runs: &[RunRecord], m: &Machine, in_force: Rule) -> Option<Replay> {
    let (jobs, commands, free) = jobs(runs, m);
    let spans: Vec<Span> = jobs.iter().map(|j| (j.started, j.ended, j.load)).collect();
    let (strains, over_s) = strains(&spans, m);
    let mut timed = vec![Vec::new(); commands.iter().map(|c| c + 1).max().unwrap_or(0)];
    for ((j, &c), &s) in jobs.iter().zip(&commands).zip(&strains) {
        let ran = j.ended - j.started;
        if ran >= MIN_TIMED_S {
            timed[c].push((ran.ln(), s));
        }
    }
    let (slow, fitted, explained) = fit(&timed);
    let long = |j: &&Job| j.ended - j.started >= LONG_S;
    let typical = Load {
        cores: runstats::median_of(jobs.iter().filter(long).map(|j| j.load.cores))?,
        mib: runstats::median_of(jobs.iter().filter(long).map(|j| j.load.mib))?,
    };
    let beside = |n| m.strain(std::iter::repeat_n(typical, n));
    let bounds = slow.bounds(beside(3));
    let factor = |n| Range::of(bounds.map(|by| times(by, beside(n))));
    // What a run takes on a machine it fits follows from the slowdown, so each has its own.
    let work = bounds.map(|by| {
        let runs = jobs.iter().zip(&strains);
        runs.map(|(j, &s)| (j.ended - j.started) / times(by, s))
            .collect::<Vec<f64>>()
    });
    let ways = ways(in_force).into_iter().map(|way| {
        let played = [0, 1, 2].map(|i| {
            let (spans, over_s) = play(&jobs, &work[i], (m, free), bounds[i], way);
            outcome(&jobs, &spans, over_s)
        });
        (way, Range::of(played))
    });
    let recorded: Vec<(f64, f64)> = jobs.iter().map(|j| (j.started, j.ended)).collect();
    Some(Replay {
        runs: jobs.len(),
        long: jobs.iter().filter(long).count(),
        short: jobs
            .iter()
            .filter(|j| j.ended - j.started < SHORT_S)
            .count(),
        left_out: runs.len() - jobs.len(),
        span_s: jobs.iter().map(|j| j.ended).fold(0.0, f64::max),
        pair: factor(2),
        three: factor(3),
        fitted,
        explained,
        recorded: outcome(&jobs, &recorded, over_s),
        ways: ways.collect(),
    })
}

/// The ways compared: the rule in force, then one, two and three slots, the slots in force with
/// each option, the memory rule, and the best order.
fn ways(in_force: Rule) -> Vec<Way> {
    let own = match in_force {
        Rule::Slots(s) => s,
        Rule::Memory => Slots::default(),
    };
    let plain = |heavy| {
        Rule::Slots(Slots {
            heavy,
            guard: false,
            small: false,
        })
    };
    let (guard, small) = (Slots { guard: true, ..own }, Slots { small: true, ..own });
    let others = [
        plain(1),
        plain(2),
        plain(3),
        Rule::Slots(guard),
        Rule::Slots(small),
    ];
    let mut rules = vec![in_force];
    for rule in others.into_iter().chain([Rule::Memory]) {
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    let way = |rule| Way {
        rule,
        shortest: false,
    };
    let mut ways: Vec<Way> = rules.into_iter().map(way).collect();
    ways.push(Way {
        rule: Rule::Slots(own),
        shortest: true,
    });
    ways
}

/// The runs that say their memory and CPU time, in the order they came; for each which command it
/// is, as a number; and the memory admission finds with no run going on.
fn jobs(runs: &[RunRecord], m: &Machine) -> (Vec<Job>, Vec<usize>, Mib) {
    let secs = |r: &RunRecord| r.time_ns.0 as f64 / 1e9;
    let came = |r: &RunRecord| secs(r) - r.ctx.queued_s.unwrap_or(0.0);
    let cpu = |r: &RunRecord| (r.ctx.cpu_s).or_else(|| Some(r.user_s? + r.sys_s?));
    let known = runs.iter().filter_map(|r| {
        let mib = r.mem_sustained_kib.or(r.mem_peak_kib)?.0 as f64 / 1024.0;
        let cores = cpu(r)? / r.ran_s.max(1.0);
        (r.ran_s > 0.0).then_some((r, Load { cores, mib }))
    });
    let mut known: Vec<(&RunRecord, Load)> = known.collect();
    known.sort_by(|a, b| came(a.0).total_cmp(&came(b.0)));
    let zero = known.first().map_or(0.0, |k| came(k.0));

    // The runs of one command: its label and its words.
    let mut ids: HashMap<(&[u8], &[u32]), usize> = HashMap::new();
    let mut cores: Vec<Vec<f64>> = Vec::new();
    let mut commands = Vec::new();
    for (r, load) in &known {
        let next = ids.len();
        let id = *ids
            .entry((r.label.as_bytes(), &r.ctx.words))
            .or_insert(next);
        if id == next {
            cores.push(Vec::new());
        }
        cores[id].push(load.cores);
        commands.push(id);
    }
    // What a command keeps busy when nothing holds it back, which its least disturbed run shows.
    let asks: Vec<Option<f64>> = (cores.into_iter())
        .map(|c| (c.len() >= MIN_SAME).then(|| c.into_iter().fold(0.0, f64::max)))
        .collect();

    let free = |r: &RunRecord| r.ctx.room_mib.map(|room| room as f64 + m.reserve.0 as f64);
    let free = runstats::median_of(known.iter().filter_map(|(r, _)| free(r)));
    let free = free
        .unwrap_or(m.total.0 as f64 / 2.0)
        .max(m.reserve.0 as f64);

    let mut jobs: Vec<Job> = Vec::with_capacity(known.len());
    let mut ends: Vec<(f64, usize)> = (known.iter().enumerate())
        .map(|(i, (r, _))| (secs(r) + r.waited_s + r.ran_s, i))
        .collect();
    ends.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut ended = ends.into_iter().peekable();
    let mut history: HashMap<&[u8], LabelStats> = HashMap::new();
    let mut same: HashMap<usize, LabelStats> = HashMap::new();
    for ((r, load), &command) in known.iter().zip(&commands) {
        while let Some((_, i)) = ended.next_if(|e| e.0 <= came(r)) {
            let r = known[i].0;
            let none = || runstats::of(&r.label, &[]);
            history
                .entry(r.label.as_bytes())
                .or_insert_with(none)
                .push(r);
            if runstats::tells(r) {
                same.entry(commands[i]).or_insert_with(none).push(r);
            }
        }
        let of = history.get(r.label.as_bytes());
        let light = |small| {
            let known = of.zip(same.get(&command));
            known.is_some_and(|(label, same)| runstats::light(label, same, None, small))
        };
        let started = secs(r) + r.waited_s - zero;
        let cores = asks[command].unwrap_or(load.cores).min(m.cpus);
        jobs.push(Job {
            came: came(r) - zero,
            started,
            ended: started + r.ran_s,
            load: Load { cores, ..*load },
            asks: Request {
                need: of
                    .and_then(runstats::need_of)
                    .unwrap_or_else(|| cold_start_mib(m.total)),
                label: Label::default(),
                restart: false,
                real_memory: false,
                typical_s: of.and_then(runstats::typical_s).unwrap_or(0),
                light: light(false),
                locks: r
                    .ctx
                    .locks
                    .as_deref()
                    .and_then(crate::spec::Locks::parse)
                    .unwrap_or_default(),
                arrival: None,
            },
            small: light(true),
        });
    }
    (jobs, commands, Mib(whole(free)))
}

/// From when to when a run went on, and what it asked of the machine.
type Span = (f64, f64, Load);

/// The mean strain on the machine over each of `spans`, and how long the memory was over in all.
fn strains(spans: &[Span], m: &Machine) -> (Vec<Strain>, f64) {
    let edges = |(i, s): (usize, &Span)| [(s.0, true, i), (s.1, false, i)];
    let mut edges: Vec<(f64, bool, usize)> = spans.iter().enumerate().flat_map(edges).collect();
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut going: Vec<usize> = Vec::new();
    // The strain over time so far, and what it was when each run started.
    let (mut sum, mut over_s, mut last) = ([0.0; 2], 0.0, 0.0);
    let mut of = vec![[0.0; 2]; spans.len()];
    for (at, starts, i) in edges {
        let s = m.strain(going.iter().map(|&g| spans[g].2));
        let time = at - last;
        sum = [sum[0] + s[0] * time, sum[1] + s[1] * time];
        over_s += if s[1] > 0.0 { time } else { 0.0 };
        last = at;
        if starts {
            going.push(i);
            of[i] = sum;
        } else {
            going.retain(|&g| g != i);
            let ran = (spans[i].1 - spans[i].0).max(1e-9);
            of[i] = [(sum[0] - of[i][0]) / ran, (sum[1] - of[i][1]) / ran];
        }
    }
    (of, over_s)
}

/// Plays the queue by `way`, each run taking its `work` on a machine it fits: when each started and
/// ended, and how long the memory was over.
fn play(
    jobs: &[Job],
    work: &[f64],
    (m, free): (&Machine, Mib),
    slow: [f64; 2],
    way: Way,
) -> (Vec<(f64, f64)>, f64) {
    let mut spans = vec![(0.0, 0.0); jobs.len()];
    let mut coming = (0..jobs.len()).peekable();
    let mut waiting: Vec<usize> = Vec::new();
    // The runs that go on, each with the work left.
    let mut going: Vec<(usize, f64)> = Vec::new();
    let (mut now, mut over_s) = (0.0, 0.0);
    loop {
        while let Some(at) = starts(jobs, &waiting, &going, now, (m, free, way)) {
            let i = waiting.remove(at);
            spans[i].0 = now;
            going.push((i, work[i]));
        }
        let strain = m.strain(going.iter().map(|g| jobs[g.0].load));
        let times = times(slow, strain);
        let first = going.iter().map(|g| g.1).min_by(f64::total_cmp);
        let ends = first.map(|left| now + left * times);
        let comes = coming.peek().map(|&i| jobs[i].came);
        let Some(next) = ends.into_iter().chain(comes).min_by(f64::total_cmp) else {
            return (spans, over_s);
        };
        let next = next.max(now);
        over_s += if strain[1] > 0.0 { next - now } else { 0.0 };
        for g in &mut going {
            g.1 -= (next - now) / times;
        }
        now = next;
        going.retain(|&(i, left)| {
            if left <= 1e-6 {
                spans[i].1 = now;
            }
            left > 1e-6
        });
        while let Some(i) = coming.next_if(|&i| jobs[i].came <= now) {
            waiting.push(i);
        }
        if way.shortest {
            waiting.sort_by(|&a, &b| work[a].total_cmp(&work[b]));
        }
    }
}

/// Which of `waiting`, in the order of the queue, the queue starts at `now` beside `going`.
fn starts(
    jobs: &[Job],
    waiting: &[usize],
    going: &[(usize, f64)],
    now: f64,
    (m, free, way): (&Machine, Mib, Way),
) -> Option<usize> {
    if waiting.is_empty() {
        return None;
    }
    let pid = Pid::new(2)?;
    let at = |s: f64| WallNs(i64::try_from(whole(s * 1e9)).unwrap_or(i64::MAX).max(1));
    let light = |j: &Job| match way.rule {
        Rule::Slots(s) if s.small => j.small,
        _ => j.asks.light,
    };
    let clock = Clock {
        wall: at(now),
        mono: MonoNs(whole(now * 1e9)),
        host: HostNs(0),
    };
    let live = going.iter().map(|&(i, _)| {
        let (j, start_ns) = (&jobs[i], at(now));
        LiveHold {
            name: HoldName {
                start_ns,
                pid,
                seq: 0,
                display: Vec::new(),
            },
            body: Some(Hold {
                footprint: Mib(whole(j.load.mib)),
                sampled_ns: clock.wall,
                light: light(j),
                ..Hold::fresh(&j.asks, pid, start_ns, at(j.came), j.asks.need)
            }),
        }
    });
    let live: Vec<LiveHold> = live.collect();
    let id = |k: usize| TicketId {
        order_key: k as u64 + 1,
        pid,
        seq: 0,
    };
    let ticket = |(k, &i): (usize, &usize)| TicketView {
        name: TicketName {
            id: id(k),
            display: Vec::new(),
        },
        label: Untrusted::new(Vec::new()),
        need: jobs[i].asks.need,
        created_ns: at(jobs[i].came),
        order_key: id(k).order_key,
        refreshed_ns: clock.wall.0,
        position: u32::try_from(k + 1).unwrap_or(u32::MAX),
        restart: false,
        quiet: false,
        no_stop: false,
        typical_s: Some(jobs[i].asks.typical_s).filter(|&s| s > 0),
        light: light(&jobs[i]),
        locks: jobs[i].asks.locks.clone(),
        expected_wait: None,
    };
    let used: f64 = going.iter().map(|g| jobs[g.0].load.mib).sum();
    let headroom = free.saturating_sub(Mib(whole(used)));
    let mem = MemView {
        reserved: Mib(0),
        reserve: m.reserve,
        reserve_pct: 0,
        total: m.total,
        headroom: Some(headroom),
        room: Some(room(headroom, m.reserve, &live, clock.wall, m.total)),
        real_room: Some(room_of(headroom, m.reserve, std::iter::empty())),
        outside: None,
    };
    let snap = Snapshot {
        rule: way.rule,
        mem: Some(mem),
        live,
        tickets: waiting.iter().take(ASKED).enumerate().map(ticket).collect(),
        ..Snapshot::empty(FormatState::Ours, clock)
    };
    // Over half of its memory the machine is taken to stall.
    let stalls = m.strain(going.iter().map(|g| jobs[g.0].load))[1] > 0.0;
    let admits = |(k, &i): (usize, &usize)| {
        let me = Observer {
            me: id(k),
            request: Request {
                light: light(&jobs[i]),
                ..jobs[i].asks.clone()
            },
            forced: false,
            confirm: Confirm::NotChecked,
            gate: match stalls {
                true => Gate::Hold(GateReason::WatchLevel),
                false => Gate::Go { record_admit: None },
            },
            pressure: Some(if stalls { 2 } else { 1 }),
            calm_left: Duration::ZERO,
            in_section: true,
        };
        matches!(
            decide(&snap, &me, History::default()).0,
            Decision::Admit(..)
        )
    };
    waiting.iter().take(ASKED).enumerate().position(admits)
}

/// How `jobs` went when each started and ended as `spans` say. A run is long or short as recorded,
/// so that every way is judged by the same runs.
fn outcome(jobs: &[Job], spans: &[(f64, f64)], over_s: f64) -> Outcome {
    let all = || jobs.iter().zip(spans);
    let ran = |j: &Job| j.ended - j.started;
    let long = || {
        all()
            .filter(|(j, _)| ran(j) >= LONG_S)
            .map(|(j, s)| s.1 - j.came)
    };
    let short = all()
        .filter(|(j, _)| ran(j) < SHORT_S)
        .map(|(j, s)| s.0 - j.came);
    Outcome {
        result_s: mean(long()),
        result_p90_s: runstats::p90_of(long()).unwrap_or(0.0),
        short_wait_s: mean(short),
        over_s,
    }
}

/// The mean, 0 of nothing.
fn mean(v: impl Iterator<Item = f64>) -> f64 {
    let (n, sum) = v.fold((0.0, 0.0), |(n, sum), v| (n + 1.0, sum + v));
    if n > 0.0 { sum / n } else { 0.0 }
}

/// `x` as a whole number; below 0 it is 0.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(x: f64) -> u64 {
    x as u64
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::context::Context;
    use crate::spec::{Kib, Locks};

    /// 10 cores and 16 GiB, as the machine the assumption was measured on.
    const M: Machine = Machine {
        cpus: 10.0,
        total: Mib(16384),
        reserve: Mib(0),
    };
    const HALF: Mib = Mib(8192);

    fn slots(heavy: u32) -> Slots {
        Slots {
            heavy,
            guard: false,
            small: false,
        }
    }

    fn way(s: Slots) -> Way {
        Way {
            rule: Rule::Slots(s),
            shortest: false,
        }
    }

    /// A heavy run that comes at `came`, of 7.5 cores and 4 GiB.
    fn job(came: f64) -> Job {
        Job {
            came,
            started: 0.0,
            ended: LONG_S,
            load: Load {
                cores: 7.5,
                mib: 4096.0,
            },
            asks: Request {
                need: Mib(4096),
                label: Label::default(),
                restart: false,
                real_memory: false,
                typical_s: 0,
                light: false,
                locks: Locks::default(),
                arrival: None,
            },
            small: false,
        }
    }

    /// When each of `jobs`, of `work` seconds alone, starts and ends by `way`.
    fn played(jobs: &[Job], work: &[f64], way: Way) -> Vec<(f64, f64)> {
        let (spans, _) = play(jobs, work, (&M, HALF), ASSUMED, way);
        let round = |s: f64| (s * 10.0).round() / 10.0;
        spans.iter().map(|s| (round(s.0), round(s.1))).collect()
    }

    /// The live rule decides: a third heavy run waits for a slot, a light one starts beside two, a
    /// held lock keeps its own run back and no other, with `guard` a run waits while one alone
    /// takes more than half of the memory, and the shortest goes first where that is asked.
    /// Mutations: start in the order of arrival whatever the rule; leave the light flag out.
    #[test]
    fn the_live_rule_decides() {
        let work = [300.0, 300.0, 300.0, 5.0];
        let mut jobs = [job(0.0), job(0.0), job(1.0), job(2.0)];
        jobs[3].asks.light = true;
        jobs[3].load = Load::default();
        // Two at once take 1.5 times as long.
        let two = played(&jobs, &work, way(slots(2)));
        assert_eq!(
            two,
            [(0.0, 450.0), (0.0, 450.0), (450.0, 750.0), (2.0, 9.5)]
        );
        let one = played(&jobs[..3], &work, way(slots(1)));
        assert_eq!(one, [(0.0, 300.0), (300.0, 600.0), (600.0, 900.0)]);

        let phone = Locks::parse("phone").unwrap();
        (jobs[0].asks.locks, jobs[1].asks.locks) = (phone.clone(), phone);
        let locked = played(&jobs[..3], &work, way(slots(2)));
        assert_eq!((locked[1].0, locked[2].0), (locked[0].1, 1.0));

        let mut big = [job(0.0), job(1.0)];
        big[0].load.mib = 9000.0;
        let guard = Slots {
            guard: true,
            ..slots(2)
        };
        let starts = |s| played(&big, &work, way(s))[1].0;
        assert_eq!(starts(slots(2)), 1.0);
        assert!(starts(guard) > 300.0);

        let shortest = Way {
            shortest: true,
            ..way(slots(1))
        };
        let order = played(
            &[job(0.0), job(1.0), job(2.0)],
            &[100.0, 300.0, 200.0],
            shortest,
        );
        assert_eq!(order, [(0.0, 100.0), (300.0, 600.0), (100.0, 300.0)]);
    }

    /// The log of `jobs` that went by `way` on a machine where strain slows runs as `by` says.
    fn log(jobs: &[Job], work: &[f64], by: [f64; 2], way: Way) -> Vec<RunRecord> {
        let (spans, _) = play(jobs, work, (&M, HALF), by, way);
        let label = Label::new(b"build".to_vec()).unwrap();
        let line = |((j, s), &w): ((&Job, &(f64, f64)), &f64)| RunRecord {
            time_ns: WallNs(i64::try_from(whole(j.came * 1e9)).unwrap()),
            label: label.clone(),
            waited_s: s.0 - j.came,
            ran_s: s.1 - s.0,
            mem_peak_kib: Some(Kib(whole(j.load.mib) * 1024)),
            ctx: Context {
                cpu_s: Some(j.load.cores * w),
                words: vec![1],
                ..Context::default()
            },
            ..RunRecord::default()
        };
        jobs.iter().zip(&spans).zip(work).map(line).collect()
    }

    /// Fifty builds that come in bursts of one to four, far apart.
    fn bursts() -> (Vec<Job>, Vec<f64>) {
        let burst = |b: i32| (0..=b % 4).map(move |i| job(f64::from(b * 6000 + i * 10)));
        let jobs: Vec<Job> = (0..20).flat_map(burst).collect();
        let work = vec![300.0; jobs.len()];
        (jobs, work)
    }

    /// The records say how much runs slow each other, however far from the assumption that is, and
    /// the rule they went by replays to what they say. Mutations: fit the runs' times without the
    /// strain; play the recorded times as if each run had been alone.
    #[test]
    fn the_rule_in_force_replays_as_recorded() {
        let (jobs, work) = bursts();
        for by in [ASSUMED, [0.4, 3.0], [1.6, 0.2]] {
            let now = way(slots(3));
            let runs = log(&jobs, &work, by, now);
            let r = replay(&runs, &M, now.rule).unwrap();
            let truth = |n: usize| times(by, M.strain((0..n).map(|_| jobs[0].load)));
            let near = |got: f64, want: f64| {
                assert!((got / want - 1.0).abs() < 0.06, "{by:?}: {got} {want}")
            };
            near(r.pair.likely, truth(2));
            near(r.three.likely, truth(3));
            assert!(r.three.low < r.three.likely && r.three.likely < r.three.high);
            assert!(r.explained.unwrap() > 0.9);
            let (as_now, o) = &r.ways[0];
            assert_eq!(*as_now, now);
            near(o.likely.result_s, r.recorded.result_s);
            near(o.likely.over_s, r.recorded.over_s);
            assert_eq!((r.runs, r.long, r.short, r.left_out), (50, 50, 0, 0));
        }
    }

    /// Without neighbours in the records the assumption stands, with its own bounds, and says so;
    /// a run without its memory or CPU time is left out, and without a long run there is nothing
    /// to judge by. Mutation: count an unknown memory as 0.
    #[test]
    fn what_the_records_do_not_say() {
        let jobs: Vec<Job> = (0..5).map(|i| job(f64::from(i) * 1000.0)).collect();
        let mut runs = log(&jobs, &[300.0; 5], ASSUMED, way(slots(2)));
        (runs[0].mem_peak_kib, runs[1].ctx.cpu_s) = (None, None);
        let r = replay(&runs, &M, Rule::default()).unwrap();
        assert_eq!((r.runs, r.left_out, r.explained), (3, 2, None));
        let near = |got: f64, want: f64| (got / want - 1.0).abs() < 0.02;
        assert!(
            near(r.pair.likely, 1.5) && near(r.three.likely, 3.36),
            "{:?}",
            r.three
        );
        assert!(r.three.high > 2.0 * r.three.low);
        runs.iter_mut().for_each(|r| r.ran_s = 100.0);
        assert!(replay(&runs, &M, Rule::default()).is_none());
    }

    /// Lightness, the need and the typical time come from the runs that had ended when a run came,
    /// never from its own or a later one, and lightness from those of the same command. Mutations:
    /// learn from the whole log; judge by the label.
    #[test]
    fn a_request_knows_only_what_came_before() {
        let jobs: Vec<Job> = (0..8).map(|i| job(f64::from(i) * 100.0)).collect();
        let mut runs = log(&jobs, &[5.0; 8], ASSUMED, way(slots(2)));
        // It runs on past the next two arrivals.
        runs[4].ran_s = 250.0;
        let (jobs, ..) = super::jobs(&runs, &M);
        let light: Vec<bool> = jobs.iter().map(|j| j.asks.light).collect();
        assert_eq!(
            light,
            [false, false, false, false, false, false, false, false]
        );
        runs[4].ran_s = 5.0;
        let (jobs, ..) = super::jobs(&runs, &M);
        let light: Vec<bool> = jobs.iter().map(|j| j.asks.light).collect();
        assert_eq!(
            light,
            [false, false, false, false, false, false, false, false]
        );
        runs.iter_mut()
            .for_each(|r| r.mem_peak_kib = Some(Kib(1 << 20)));
        let (jobs, ..) = super::jobs(&runs, &M);
        let light: Vec<bool> = jobs.iter().map(|j| j.asks.light).collect();
        assert_eq!(light, [false, false, false, false, false, true, true, true]);
        assert_eq!(
            (jobs[0].asks.need, jobs[1].asks.need),
            (Mib(4096), Mib(1024))
        );
        runs[6..].iter_mut().for_each(|r| r.ctx.words = vec![99]);
        let (jobs, ..) = super::jobs(&runs, &M);
        let light: Vec<bool> = jobs.iter().map(|j| j.asks.light).collect();
        assert_eq!(light[5..], [true, false, false]);
    }
}
