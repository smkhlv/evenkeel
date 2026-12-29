//! Why a run took far longer than runs like it, told from the run log alone: it had more to do, other
//! work went on beside it, or the machine was short of memory.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation
)]

use std::collections::HashMap;

use serde::Serialize;

use crate::runstats::{SHORT_S, counted, median_of};
use crate::spec::Label;
use crate::store::runlog::RunRecord;

/// A run is slow when it took so many times its usual time, and so many seconds more.
pub const TIMES: f64 = 3.0;
pub const MORE_S: f64 = 120.0;
/// How many of the latest runs of its command say what is usual, and how few will do.
const LATEST: usize = 10;
const LEAST: usize = 3;
/// How few runs of its label in its worktree will do when its command is new.
const LEAST_OF_LABEL: usize = 5;

// What counts as a cause. These bounds are chosen, not measured.
/// So many times the usual CPU time, and so many seconds more.
const WORK_TIMES: f64 = 2.0;
const WORK_MORE_S: f64 = 60.0;
/// So many more heavy runs beside it than usual, on average.
const BESIDE_MORE: f64 = 0.5;
/// This share of the machine's cores more than usual busy with other work.
const OTHER_MORE: f64 = 0.2;
/// So many times the usual MiB a second brought back from compressed memory and swap, and at least so
/// many.
const MEMORY_TIMES: f64 = 2.0;
const MEMORY_LEAST: f64 = 200.0;

/// What the figures of a record are to be read with.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub cpus: f64,
    /// The size of a page of memory.
    pub page_kib: f64,
}

/// One figure of a run beside the usual one, the middle of the runs like it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Beside {
    pub now: f64,
    pub usual: f64,
}

/// What made a run slow.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// It had more to do: its CPU seconds.
    MoreWork(Beside),
    /// The heavy runs beside it, on average.
    HeavyRuns(Beside),
    /// The cores that other work kept busy, on average, with no more heavy runs beside it than usual.
    OtherWork(Beside),
    /// The machine was short of memory: the MiB a second it had to decompress or read from swap.
    MemoryShort(Beside),
}

/// A run that took far longer than usual.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Slow {
    pub ran_s: f64,
    /// The middle of the run times of `like` earlier runs.
    pub usual_s: f64,
    pub like: usize,
    /// What the records show; empty when nothing in them explains it.
    pub causes: Vec<Cause>,
    /// Its CPU seconds were recorded, and so were those of the runs like it.
    pub cpu_known: bool,
}

/// The runs of a log, for questions about single ones.
pub struct Runs<'a> {
    /// In the order they started.
    all: Vec<&'a RunRecord>,
    of_label: HashMap<&'a Label, Vec<&'a RunRecord>>,
    longest_s: f64,
    /// When the runs that still go on started; they go on past every moment asked about.
    live: Vec<f64>,
    machine: Machine,
}

fn start(r: &RunRecord) -> f64 {
    r.time_ns.0 as f64 / 1e9 + r.waited_s
}

/// Whether `r` is what a run beside it notices: no light one, and none that was over at once.
fn heavy(r: &RunRecord) -> bool {
    !r.ctx.light && r.ran_s >= SHORT_S
}

impl<'a> Runs<'a> {
    /// The runs of `log`, with `live` the starts, in seconds, of the heavy ones that still go on.
    pub fn new(log: &'a [RunRecord], live: Vec<f64>, machine: Machine) -> Runs<'a> {
        let mut all: Vec<&RunRecord> = log.iter().collect();
        all.sort_by(|a, b| start(a).total_cmp(&start(b)));
        let mut of_label: HashMap<&Label, Vec<&RunRecord>> = HashMap::new();
        for r in all.iter().filter(|r| counted(r)) {
            of_label.entry(&r.label).or_default().push(r);
        }
        let longest_s = all.iter().map(|r| r.ran_s).fold(0.0, f64::max);
        Runs {
            all,
            of_label,
            longest_s,
            live,
            machine,
        }
    }

    /// The latest successful runs like `r` that had ended when it started: those of its command, else
    /// those of its label in its worktree; none when too few of either say what is usual.
    fn like(&self, r: &RunRecord) -> Vec<&'a RunRecord> {
        let of = self.of_label.get(&r.label);
        let latest = |same: &dyn Fn(&RunRecord) -> bool, least: usize| {
            let ended = |o: &&RunRecord| o.exit == 0 && start(o) + o.ran_s <= start(r);
            let runs = of.into_iter().flatten().rev().copied();
            let runs: Vec<_> = runs
                .filter(ended)
                .filter(|o| same(o))
                .take(LATEST)
                .collect();
            (runs.len() >= least).then_some(runs)
        };
        let (words, tree) = (&r.ctx.words, r.ctx.tree);
        latest(&|o| !words.is_empty() && o.ctx.words == *words, LEAST)
            .or_else(|| latest(&|o| o.ctx.tree == tree, LEAST_OF_LABEL))
            .unwrap_or_default()
    }

    /// How many heavy runs went on beside `r`, on average over its time.
    fn beside(&self, r: &RunRecord) -> f64 {
        let (from, to) = (start(r), start(r) + r.ran_s);
        let before = self.all.partition_point(|o| start(o) < to);
        let started = self.all.get(..before).unwrap_or_default().iter().rev();
        let near = started.take_while(|o| start(o) + self.longest_s > from);
        let own = |o: &RunRecord| o.time_ns == r.time_ns && o.label == r.label;
        let others = near.filter(|o| heavy(o) && !own(o));
        let ended: f64 = others
            .map(|o| (to.min(start(o) + o.ran_s) - from.max(start(o))).max(0.0))
            .sum();
        let live: f64 = self.live.iter().map(|s| (to - from.max(*s)).max(0.0)).sum();
        // A sum of nothing is -0.0, which a line would show.
        (0.0 + ended + live) / r.ran_s.max(1e-3)
    }

    /// Why `r` was slow; `None` when it was not, or when nothing says what is usual.
    pub fn why(&self, r: &RunRecord) -> Option<Slow> {
        if r.ran_s < MORE_S {
            return None;
        }
        let like = self.like(r);
        // The figure `of` a run gives, beside the middle of the same of the runs like it.
        let figure = |of: &dyn Fn(&RunRecord) -> Option<f64>| {
            let known: Vec<f64> = like.iter().filter_map(|o| of(o)).collect();
            let usual = median_of(known.iter().copied()).filter(|_| known.len() >= LEAST)?;
            Some(Beside { now: of(r)?, usual })
        };
        let ran = figure(&|o| Some(o.ran_s))?;
        if ran.now < TIMES * ran.usual || ran.now - ran.usual < MORE_S {
            return None;
        }
        let m = self.machine;
        let per_s = |o: &RunRecord, v: f64| v / o.ran_s.max(1e-3);
        let cpu = figure(&|o| o.ctx.cpu_s);
        let more_work =
            cpu.filter(|f| f.now >= WORK_TIMES * f.usual && f.now - f.usual >= WORK_MORE_S);
        let runs = figure(&|o| Some(self.beside(o)));
        let runs = runs.filter(|f| f.now >= f.usual + BESIDE_MORE);
        let other = figure(&|o| Some((o.ctx.busy? * m.cpus - per_s(o, o.ctx.cpu_s?)).max(0.0)));
        let other = other.filter(|f| runs.is_none() && f.now >= f.usual + OTHER_MORE * m.cpus);
        let memory = figure(&|o| {
            let pages = o.ctx.decomp?.saturating_add(o.ctx.swapins?);
            Some(per_s(o, pages as f64 * m.page_kib / 1024.0))
        });
        let memory = memory.filter(|f| f.now >= MEMORY_LEAST.max(MEMORY_TIMES * f.usual));
        let causes = [
            more_work.map(Cause::MoreWork),
            runs.map(Cause::HeavyRuns),
            other.map(Cause::OtherWork),
            memory.map(Cause::MemoryShort),
        ];
        Some(Slow {
            ran_s: ran.now,
            usual_s: ran.usual,
            like: like.len(),
            causes: causes.into_iter().flatten().collect(),
            cpu_known: cpu.is_some(),
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation
)]
mod tests {
    use super::*;
    use crate::context::Context;
    use crate::spec::WallNs;

    const MAC: Machine = Machine {
        cpus: 10.0,
        page_kib: 16.0,
    };

    /// A run of the command `word` that starts at the minute `at` and takes `ran_s`.
    fn run(word: u32, at: i64, ran_s: f64) -> RunRecord {
        RunRecord {
            time_ns: WallNs(1_790_000_000_000_000_000 + at * 60_000_000_000),
            label: Label::new(b"build".to_vec()).unwrap(),
            ran_s,
            ctx: Context {
                words: vec![word],
                tree: Some(1),
                cpu_s: Some(300.0),
                // Nothing else is at work: 10 cores, and its own share of them.
                busy: Some(300.0 / ran_s / 10.0),
                decomp: Some(ran_s as u64 * 1000),
                swapins: Some(0),
                ..Context::default()
            },
            ..RunRecord::default()
        }
    }

    /// Five usual runs of a minute, and `r` after them.
    fn after_usual(r: RunRecord) -> Vec<RunRecord> {
        let mut log: Vec<RunRecord> = (0..5).map(|i| run(1, 10 * i, 60.0)).collect();
        log.push(r);
        log
    }

    fn why(log: &[RunRecord], live: Vec<f64>) -> Option<Slow> {
        Runs::new(log, live, MAC).why(log.last().unwrap())
    }

    /// Each cause shows by its own figure, and none without one. Mutations: any figure compared
    /// with a fixed bound alone.
    #[test]
    fn each_cause_shows_by_its_figure() {
        type Change = fn(&mut RunRecord);
        let of = |now, usual| Beside { now, usual };
        let rows: [(&str, Change, Vec<Cause>); 6] = [
            ("nothing", |_| {}, vec![]),
            (
                "more work",
                |r| r.ctx.cpu_s = Some(1500.0),
                vec![Cause::MoreWork(of(1500.0, 300.0))],
            ),
            (
                "other work",
                |r| (r.ctx.busy, r.ctx.cpu_s) = (Some(0.95), Some(300.0)),
                vec![Cause::OtherWork(of(9.0, 0.0))],
            ),
            (
                "short of memory",
                |r| r.ctx.swapins = Some(600 * 40_000),
                vec![Cause::MemoryShort(of(41_000.0 * 16.0 / 1024.0, 15.625))],
            ),
            ("no CPU time", |r| r.ctx.cpu_s = None, vec![]),
            (
                "some decompression",
                |r| r.ctx.decomp = Some(600 * 6_000),
                vec![],
            ),
        ];
        for (name, change, want) in rows {
            let mut r = run(1, 100, 600.0);
            change(&mut r);
            let slow = why(&after_usual(r), vec![]).unwrap();
            assert_eq!(
                (slow.ran_s, slow.usual_s, slow.like),
                (600.0, 60.0, 5),
                "{name}"
            );
            assert_eq!(slow.causes, want, "{name}");
            assert_eq!(slow.cpu_known, name != "no CPU time");
        }
    }

    /// The heavy runs beside a slow one are counted over its time, those that still go on too; a
    /// light one and a short one are none, nor is the run itself. Then the busy cores are theirs.
    /// Mutations: count the run itself; leave out the live ones.
    #[test]
    fn the_runs_beside_it() {
        let mut r = run(1, 100, 600.0);
        r.ctx.busy = Some(0.95);
        let mut log = after_usual(r);
        let mut others = vec![run(2, 95, 600.0), run(3, 101, 20.0), run(4, 101, 300.0)];
        others[2].ctx.light = true;
        log.splice(0..0, others);
        let minute_105 = 1_790_000_000.0 + 105.0 * 60.0;
        let slow = why(&log, vec![minute_105]).unwrap();
        // Half of its time beside the first, half beside the one that still goes on.
        let of = Beside {
            now: 1.0,
            usual: 0.0,
        };
        assert_eq!(slow.causes, [Cause::HeavyRuns(of)]);
        let alone = why(&log[3..], vec![]).unwrap();
        assert!(matches!(alone.causes[..], [Cause::OtherWork(_)]));
        // Nothing beside the usual ones is 0, which a line shows without a sign.
        let mut log: Vec<RunRecord> = (0..5).map(|i| run(1, 100 * i, 60.0)).collect();
        log.extend([run(2, 999, 660.0), run(1, 1000, 600.0)]);
        let slow = why(&log, vec![]).unwrap();
        assert!(matches!(slow.causes[..], [Cause::HeavyRuns(f)] if f.usual.is_sign_positive()));
    }

    /// Usual is what earlier successful runs of the same command took, else those of its label in its
    /// worktree; without enough of them nobody can say, and a run is slow by both the ratio and the
    /// time. Mutations: failed runs that count; a bound dropped.
    #[test]
    fn what_is_usual() {
        assert_eq!(why(&after_usual(run(1, 100, 175.0)), vec![]), None);
        assert_eq!(
            why(&after_usual(run(1, 100, 185.0)), vec![]).map(|s| s.like),
            Some(5)
        );
        let quick: Vec<RunRecord> = (0..5).map(|i| run(1, i, 5.0)).collect();
        let with = |mut log: Vec<RunRecord>, r| {
            log.push(r);
            why(&log, vec![])
        };
        assert_eq!(with(quick.clone(), run(1, 100, 124.0)), None);
        assert!(with(quick.clone(), run(1, 100, 126.0)).is_some());
        // Its command is new: its label's runs in this worktree say it, in another they do not.
        assert!(with(quick.clone(), run(7, 100, 600.0)).is_some());
        let mut elsewhere = run(7, 100, 600.0);
        elsewhere.ctx.tree = Some(2);
        assert_eq!(with(quick.clone(), elsewhere), None);
        assert_eq!(with(quick[..2].to_vec(), run(1, 100, 600.0)), None);
        let mut failed = quick;
        failed.iter_mut().for_each(|r| r.exit = 101);
        assert_eq!(with(failed, run(1, 100, 600.0)), None);
    }
}
