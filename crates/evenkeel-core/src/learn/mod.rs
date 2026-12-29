//! What evenkeel foretells of a run before it starts, learned from the run log: how long its command
//! will take, how large it will grow, and whether it is light, so that it need not queue. A linear
//! model does it from the first few hundred runs on. Boosted trees and a small neural network are
//! compared with it now and then on the machine's own runs, and one of them takes over when it has
//! been better several times in a row.
//!
//! A model says nothing that the log does not show: every figure by which one is judged, and the
//! bound under which a run counts as light, come from runs it had not seen.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod linear;
mod net;
mod rows;
mod trees;

use std::ffi::OsStr;

use serde::{Deserialize, Serialize};

use crate::errors::StateError;
use crate::runstats::{self, SHORT_PEAK, SHORT_S, counted};
use crate::spec::{Kib, Label, WallNs};
use crate::store::Store;
use crate::store::layout::Entry;
use crate::store::runlog::RunRecord;
use linear::Linear;
use net::Net;
use rows::{History, Row, Seen, rows, short};
use trees::Trees;

/// A heavy run: one that takes a slot for so many seconds or longer.
pub const HEAVY_S: f64 = 120.0;
/// The share of the heavy runs that may be taken for light ones.
const SLIP: f64 = 0.02;
/// The latest runs a model learns from.
pub const LATEST: usize = 5000;
/// The fewest runs a model learns from, and the fewest heavy ones that say which run is light.
pub const LEAST_RUNS: usize = 300;
pub const LEAST_HEAVY: usize = 50;
/// In how many steps a model is tried on later runs, learning anew before each.
const STEPS: usize = 5;
/// How long until the models are compared again, and how many comparisons in a row one has to win.
const COMPARE_EVERY_S: f64 = 7.0 * 86_400.0;
const WINS: u32 = 3;
/// The model's file in `log/`, the most of it that is read, and by how many bytes the run log grows
/// before the model learns again: some twenty runs.
const FILE: &str = "model.json";
const MAX_FILE: usize = 4 << 20;
const LEARN_EVERY: u64 = 12 << 10;
/// A shorter run log cannot hold [`LEAST_RUNS`] runs.
const LEAST_BYTES: u64 = 100 * LEAST_RUNS as u64;
const SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Linear,
    Trees,
    Net,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Linear, Kind::Trees, Kind::Net];
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Fit {
    Linear(Linear),
    Trees(Trees),
    Net(Net),
}

impl Fit {
    fn new(kind: Kind, rows: &[Row], y: &[f64]) -> Option<Fit> {
        Some(match kind {
            Kind::Linear => Fit::Linear(Linear::fit(rows, y)?),
            Kind::Trees => Fit::Trees(Trees::fit(rows, y)?),
            Kind::Net => Fit::Net(Net::fit(rows, y)?),
        })
    }

    fn foretell(&self, row: &Row) -> f64 {
        match self {
            Fit::Linear(m) => m.foretell(row),
            Fit::Trees(m) => m.foretell(row),
            Fit::Net(m) => m.foretell(row),
        }
    }
}

/// How a way of telling what a run will take did on runs it had not seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Score {
    /// By how many times it was off, one time in two at most.
    pub miss: f64,
    /// Of the pairs of a short and a heavy run, the share it put in the right order.
    pub order: f64,
    /// The share of the short runs it lets past the queue, and of the heavy ones.
    pub past: f64,
    pub slipped: f64,
}

/// The ways compared on the latest runs: history alone, then the models.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    /// How many runs were foretold, and how many the last fits learned from.
    pub told: usize,
    pub learned: usize,
    pub history: Score,
    pub models: Vec<(Kind, Score)>,
}

/// What was learned of the largest memory a run reaches: the fit, and by how much, as a logarithm, one
/// run in ten was over what it said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Peak {
    fit: Linear,
    unknown: f64,
    above: f64,
}

/// A fitted model, as `log/model.json` holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    schema: u32,
    pub kind: Kind,
    /// How many runs it learned from, and how many of them were heavy.
    pub runs: usize,
    pub heavy: usize,
    /// When, and how long the run log was then.
    pub at_s: f64,
    log_bytes: u64,
    /// How it did on the later half of those runs, each foretold from earlier ones.
    pub score: Score,
    /// The run time under which a run is light, in seconds; `None` until enough heavy runs say it.
    pub light_s: Option<f64>,
    unknown: f64,
    fit: Fit,
    peak: Option<Peak>,
    pub turn: Turn,
}

/// The last comparison of the models: when it was, the one that was better than the one in use, and how
/// many comparisons in a row it has won.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub at_s: f64,
    pub winner: Option<Kind>,
    pub wins: u32,
}

impl Turn {
    fn first(at_s: f64) -> Turn {
        Turn {
            at_s,
            winner: None,
            wins: 0,
        }
    }

    fn due(&self, now: f64) -> bool {
        now - self.at_s >= COMPARE_EVERY_S
    }

    /// Takes in a comparison at `now` in which `better` beat `kind`, the one in use, and returns the kind
    /// to use from now on.
    fn take(&mut self, now: f64, kind: Kind, better: Option<Kind>) -> Kind {
        let again = better.is_some() && better == self.winner;
        *self = Turn {
            at_s: now,
            winner: better,
            wins: if again {
                self.wins + 1
            } else {
                u32::from(better.is_some())
            },
        };
        match better {
            Some(better) if self.wins >= WINS => {
                *self = Turn::first(now);
                better
            }
            _ => kind,
        }
    }
}

/// A run about to start, as a model needs to know it.
pub struct Ask<'a> {
    pub label: &'a Label,
    /// The words of its command, their form and its worktree, hashed as its line in the log will have
    /// them.
    pub words: &'a [u32],
    pub form: Option<u32>,
    pub tree: Option<u32>,
    pub now: WallNs,
    /// How many runs go on beside it.
    pub live: usize,
}

/// What a model says of a run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Forecast {
    /// Its run time in seconds, as likely to be longer as shorter.
    pub ran_s: f64,
    /// The memory that nine of ten such runs stay under.
    pub peak: Option<Kib>,
    /// Whether it is expected to be short enough, and small enough, to go past the queue, which nothing
    /// is that is unlike whatever ran before; `None` when the model has not seen enough to say.
    pub light: Option<bool>,
}

/// A label as a word: not a secret, since the log holds it in clear.
fn word(label: &Label) -> u32 {
    let step = |h: u32, b: &u8| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193);
    label.as_bytes().iter().fold(0x811c_9dc5, step)
}

fn seconds(ns: WallNs) -> f64 {
    ns.0 as f64 / 1e9
}

/// `runs` as learning sees them, in the order they started, with the value `value` gives each;
/// without those that say nothing of their label, and those with no value.
fn seen(runs: &[RunRecord], value: impl Fn(&RunRecord) -> Option<f64>) -> Vec<Seen> {
    let one = |r: &RunRecord| {
        let start = seconds(r.time_ns) + r.waited_s;
        Some(Seen {
            start,
            end: start + r.ran_s,
            label: word(&r.label),
            tree: r.ctx.tree,
            words: r.ctx.words.clone(),
            form: r.ctx.form,
            tells: runstats::tells(r),
            value: value(r)?,
        })
    };
    let mut seen: Vec<Seen> = runs.iter().filter(|r| counted(r)).filter_map(one).collect();
    seen.sort_by(|a, b| a.start.total_cmp(&b.start));
    seen
}

/// A run time as the models foretell it: half a second at least, since below that all is noise.
fn time_of(r: &RunRecord) -> Option<f64> {
    Some(r.ran_s.max(0.5).ln())
}

fn peak_of(r: &RunRecord) -> Option<f64> {
    r.mem_peak_kib
        .filter(|k| k.0 > 0)
        .map(|k| (k.0 as f64).ln())
}

/// The rows of `seen` and their values, and the middle value, which stands for what is not known.
fn table(seen: &[Seen]) -> (Vec<Row>, Vec<f64>, f64) {
    let y: Vec<f64> = seen.iter().map(|s| s.value).collect();
    let unknown = rows::median(&y).unwrap_or(0.0);
    (rows(seen, unknown), y, unknown)
}

/// What fits of `kind` say of the rows from `from` on, in [`STEPS`] steps, each fit from the
/// [`LATEST`] rows before its step alone.
fn ahead(kind: Kind, rows: &[Row], y: &[f64], from: usize) -> Option<Vec<f64>> {
    let step = (rows.len() - from).div_ceil(STEPS).max(1);
    let one = |at: usize| {
        let first = at.saturating_sub(LATEST);
        let fit = Fit::new(kind, rows.get(first..at)?, y.get(first..at)?)?;
        let next = rows.get(at..(at + step).min(rows.len()))?;
        Some(next.iter().map(|r| fit.foretell(r)).collect::<Vec<f64>>())
    };
    let said: Vec<Option<Vec<f64>>> = std::thread::scope(|s| {
        let one = &one;
        let steps = (from..rows.len()).step_by(step);
        let all: Vec<_> = steps.map(|at| s.spawn(move || one(at))).collect();
        all.into_iter().map(|t| t.join().ok().flatten()).collect()
    });
    let said: Option<Vec<Vec<f64>>> = said.into_iter().collect();
    said.map(|s| s.concat())
        .filter(|s| s.iter().all(|v| v.is_finite()))
}

/// Whether the runs of the row's form are short ones as a rule. A forecast of a command unlike any that
/// ran is that of its label: after many a quick test of one crate, that of the whole suite is quick too.
fn known_short(row: &Row) -> bool {
    row.usual.is_some_and(|v| v <= SHORT_S.ln())
}

/// The value under which a run counts as light: that of a short one, or a lower one when more than
/// [`SLIP`] of the heavy runs among `y` would have got past, foretold less and `known` to be short.
/// `None` with too few of them to say.
fn light_under(said: &[f64], y: &[f64], known: &[bool]) -> Option<f64> {
    let heavy = said.iter().zip(y).zip(known);
    let heavy = heavy.filter(|((_, y), _)| **y >= HEAVY_S.ln());
    let all = heavy.clone().count();
    let mut may_pass: Vec<f64> = heavy
        .filter(|(_, known)| **known)
        .map(|((s, _), _)| *s)
        .collect();
    may_pass.sort_by(f64::total_cmp);
    let under = may_pass.get((all as f64 * SLIP) as usize);
    let short = SHORT_S.ln();
    (all >= LEAST_HEAVY).then(|| under.map_or(short, |v| v.min(short)))
}

/// Tries `kind` on the rows from `from` on: what it said of each from the rows before it, and how
/// it did from the second step on, since no forecast comes before the first to take the bound of a
/// light run from. With it the bound that all of them give.
fn tried(kind: Kind, rows: &[Row], y: &[f64], from: usize) -> Option<(Option<f64>, Score)> {
    let (said, y) = (ahead(kind, rows, y, from)?, y.get(from..)?);
    let known: Vec<bool> = rows.iter().skip(from).map(known_short).collect();
    let past = let_past(&said, y, &known);
    let first = said.len().div_ceil(STEPS);
    let score = score(said.get(first..)?, y.get(first..)?, past.get(first..)?);
    let light = light_under(&said, y, &known);
    Some((light, score))
}

/// How the forecasts `said` of the values `y` did, a run with `past` being let past the queue.
fn score(said: &[f64], y: &[f64], past: &[bool]) -> Score {
    let off: Vec<f64> = said.iter().zip(y).map(|(s, y)| (s - y).abs()).collect();
    let of = |which: &dyn Fn(f64) -> bool| -> (Vec<f64>, f64) {
        let of = || (said.iter().zip(y).zip(past)).filter(|((_, y), _)| which(**y));
        let let_past = of().filter(|(_, past)| **past).count() as f64;
        let mut said: Vec<f64> = of().map(|((s, _), _)| *s).collect();
        said.sort_by(f64::total_cmp);
        let share = let_past / said.len().max(1) as f64;
        (said, share)
    };
    let (short, let_past) = of(&|y| y < SHORT_S.ln());
    let (heavy, slipped) = of(&|y| y >= HEAVY_S.ln());
    let above = |s: &f64| heavy.len() - heavy.partition_point(|h| h <= s);
    let right: usize = short.iter().map(above).sum();
    let round = |v: f64| (v * 1e4).round() / 1e4;
    Score {
        miss: round(rows::median(&off).unwrap_or(0.0).exp()),
        order: round(right as f64 / (short.len() * heavy.len()).max(1) as f64),
        past: round(let_past),
        slipped: round(slipped),
    }
}

/// The rows of `said` that would go past the queue, each judged by the bound that the steps
/// before its own give.
fn let_past(said: &[f64], y: &[f64], known: &[bool]) -> Vec<bool> {
    let step = said.len().div_ceil(STEPS).max(1);
    let one = |(i, chunk): (usize, &[f64])| {
        let at = i * step;
        let before = said.get(..at).zip(y.get(..at)).zip(known.get(..at));
        let under = before.and_then(|((s, y), k)| light_under(s, y, k));
        let past = |(s, known): (&f64, &bool)| *known && under.is_some_and(|u| *s < u);
        let known = known.iter().skip(at);
        chunk.iter().zip(known).map(past).collect::<Vec<bool>>()
    };
    said.chunks(step).enumerate().flat_map(one).collect()
}

/// Compares the models and history alone on the latest third of `runs`, foretold by
/// fits from the runs before them. `None` when there are too few runs.
pub fn compare(runs: &[RunRecord]) -> Option<Comparison> {
    let seen = seen(runs, time_of);
    let most = LATEST + LATEST / 2;
    let seen = seen.get(seen.len().saturating_sub(most)..)?;
    if seen.len() < LEAST_RUNS {
        return None;
    }
    let (rows, y, _) = table(seen);
    let from = seen.len() - seen.len() / 3;
    let model = |kind| Some((kind, tried(kind, &rows, &y, from)?.1));
    let models: Option<Vec<(Kind, Score)>> = Kind::ALL.into_iter().map(model).collect();
    // The same runs: those from the second step on.
    let first = from + (seen.len() - from).div_ceil(STEPS);
    let (said, past) = by_history(seen, first);
    Some(Comparison {
        told: said.len(),
        learned: from.min(LATEST),
        history: score(&said, y.get(first..)?, &past),
        models: models?,
    })
}

/// What history alone says of each of `seen` from `from` on: the middle of its label's latest runs,
/// and that it is light when nine of ten of those with its very words were short.
fn by_history(seen: &[Seen], from: usize) -> (Vec<f64>, Vec<bool>) {
    let of = |(i, r): (usize, &Seen)| {
        let latest = |which: &dyn Fn(&&Seen) -> bool| -> Vec<f64> {
            let before = seen.get(..i).unwrap_or_default().iter().rev();
            let ended = before.filter(|b| b.label == r.label && b.end <= r.start);
            let which = ended.filter(which).take(runstats::WINDOW_RUNS);
            which.map(|b| b.value).collect()
        };
        let same = latest(&|b| b.tells && b.words == r.words);
        let known = same.len() >= runstats::MIN_LIGHT_RUNS;
        let high = runstats::p90_of(same.iter().copied());
        (
            rows::median(&latest(&|_| true)).unwrap_or(SHORT_S.ln()),
            known && high.is_some_and(|h| h <= SHORT_S.ln()),
        )
    };
    seen.iter().enumerate().skip(from).map(of).unzip()
}

impl Model {
    /// The model that `runs`, read when the log was `log_bytes` long, teach at `now`, of the kind
    /// `before` has; when a comparison is due and `may_compare`, of the kind that has won enough of
    /// them. `None` with too few runs.
    pub fn learn(
        runs: &[RunRecord],
        log_bytes: u64,
        now: WallNs,
        before: Option<&Model>,
        may_compare: bool,
    ) -> Option<Model> {
        let now = seconds(now);
        let mut kind = before.map_or(Kind::Linear, |m| m.kind);
        let mut turn = before.map_or(Turn::first(now), |m| m.turn);
        if may_compare && turn.due(now) {
            let better = compare(runs).and_then(|c| c.better_than(kind));
            kind = turn.take(now, kind, better);
        }
        let seen_all = seen(runs, time_of);
        let latest = seen_all.get(seen_all.len().saturating_sub(LATEST)..)?;
        if latest.len() < LEAST_RUNS {
            return None;
        }
        let (rows, y, unknown) = table(latest);
        let half = latest.len() / 2;
        let (light, score) = tried(kind, &rows, &y, half)?;
        Some(Model {
            schema: SCHEMA,
            kind,
            runs: latest.len(),
            heavy: y.iter().filter(|y| **y >= HEAVY_S.ln()).count(),
            at_s: now,
            log_bytes,
            score,
            light_s: light.map(|v| short(v.exp())),
            unknown,
            fit: Fit::new(kind, &rows, &y)?,
            peak: Peak::learn(runs),
            turn,
        })
    }

    /// What this model says of the run `ask`, whose label's past `runs` are.
    pub fn foretell(&self, ask: &Ask<'_>, runs: &[RunRecord]) -> Option<Forecast> {
        let row = |value: &dyn Fn(&RunRecord) -> Option<f64>, unknown| {
            let mut history = History::new(unknown);
            let mut past = seen(runs, value);
            past.sort_by(|a, b| a.end.total_cmp(&b.end));
            past.iter().for_each(|r| history.push(r));
            let start = seconds(ask.now);
            let run = Seen {
                start,
                end: start,
                label: word(ask.label),
                tree: ask.tree,
                words: ask.words.to_vec(),
                form: ask.form,
                tells: false,
                value: unknown,
            };
            history.row(&run, ask.live)
        };
        let finite = |ln: f64| Some(ln).filter(|v| v.is_finite());
        let time = row(&time_of, self.unknown);
        let ran_s = finite(self.fit.foretell(&time))?.exp();
        let peak = self.peak.as_ref().and_then(|p| {
            let ln = finite(p.fit.foretell(&row(&peak_of, p.unknown)))? + p.above;
            Some(Kib(ln.exp().min((1u64 << 40) as f64) as u64))
        });
        let small = peak.map(|p| p.0 <= SHORT_PEAK.0 * 1024);
        let light = small.zip(self.light_s);
        Some(Forecast {
            ran_s,
            peak,
            light: light.map(|(small, s)| small && ran_s < s && known_short(&time)),
        })
    }

    /// Whether the run log, now `log_bytes` long, has grown enough since for the model to learn again.
    fn outdated(&self, log_bytes: u64) -> bool {
        log_bytes < self.log_bytes || log_bytes - self.log_bytes >= LEARN_EVERY
    }
}

impl Peak {
    fn learn(runs: &[RunRecord]) -> Option<Peak> {
        let seen = seen(runs, peak_of);
        let seen = seen.get(seen.len().saturating_sub(LATEST)..)?;
        if seen.len() < LEAST_RUNS {
            return None;
        }
        let (rows, y, unknown) = table(seen);
        let half = seen.len() / 2;
        let said = ahead(Kind::Linear, &rows, &y, half)?;
        let over = y.iter().skip(half).zip(&said).map(|(y, s)| y - s);
        Some(Peak {
            fit: Linear::fit(&rows, &y)?,
            unknown,
            above: runstats::p90_of(over)?.max(0.0),
        })
    }
}

impl Comparison {
    /// The model that was better than `kind` at both the time and the order, the best at the order if
    /// two were.
    fn better_than(&self, kind: Kind) -> Option<Kind> {
        let used = self.models.iter().find(|(k, _)| *k == kind)?.1;
        let better = |s: &Score| s.miss < used.miss && s.order > used.order;
        let better = self.models.iter().filter(|(_, s)| better(s));
        better
            .max_by(|a, b| a.1.order.total_cmp(&b.1.order))
            .map(|(k, _)| *k)
    }
}

impl Store {
    /// The model in `log/model.json`; `None` when there is none, or none that can be used: then
    /// history decides alone.
    pub fn read_model(&self) -> Option<Model> {
        let read = self.read_entry(Entry::Log, OsStr::new(FILE), MAX_FILE);
        let body = read.ok()?.1;
        let model: Model = serde_json::from_slice(&body).ok()?;
        (body.len() <= MAX_FILE && model.schema == SCHEMA).then_some(model)
    }

    /// Learns from the run log when it has grown enough since the last time, and keeps the model for the
    /// next runs; `may_compare` when there is time for the models to be compared, which takes some
    /// seconds.
    pub fn learn(&self, now: WallNs, may_compare: bool) -> Result<(), StateError> {
        let before = self.read_model();
        let log_bytes = self.run_log_bytes();
        let due = match &before {
            Some(m) => m.outdated(log_bytes),
            None => log_bytes >= LEAST_BYTES,
        };
        if !due {
            return Ok(());
        }
        let runs = self.read_runs()?.0;
        let model = Model::learn(&runs, log_bytes, now, before.as_ref(), may_compare);
        model.map_or(Ok(()), |m| self.keep_model(&m))
    }

    /// Writes `model` where the next runs find it.
    pub fn keep_model(&self, model: &Model) -> Result<(), StateError> {
        let body = serde_json::to_vec(&model).unwrap_or_default();
        self.replace(Entry::Log, OsStr::new(FILE), &body)
    }
}

#[cfg(test)]
mod tests;
