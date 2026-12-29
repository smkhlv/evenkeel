//! What is known of a run before it starts, as the figures a model weighs. The same code reads the
//! past for a fit and for a forecast, and a run knows only of runs that had ended when it started.

use std::collections::HashMap;

/// A run as learning sees it, its label and its words as hashes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// When its command started and ended, in seconds.
    pub start: f64,
    pub end: f64,
    pub label: u32,
    pub tree: Option<u32>,
    pub words: Vec<u32>,
    pub form: Option<u32>,
    /// Whether it says how long the same command will take another time.
    pub tells: bool,
    /// What is to be foretold of it, as a logarithm; a run that is about to start has none.
    pub value: f64,
}

/// How many figures a row has.
pub const FIGURES: usize = 14;
/// How many of the latest runs of one kind a figure rests on.
const LATEST: usize = 10;
/// How many runs of a form say what is usual for it.
const FEW: usize = 3;
/// How long ago counts as never, in the logarithm of minutes.
const NEVER: f64 = 9.0;

/// One run's figures, and the words it is recognised by: its label's and its command's.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub figures: [f64; FIGURES],
    pub words: Vec<u32>,
    /// The middle of the latest runs of its command's form; `None` with fewer than [`FEW`]. No model is
    /// told of it: it says whether the model has seen anything like the command.
    pub usual: Option<f64>,
}

/// The ended runs of one label, in the order they ended.
#[derive(Default)]
struct Ended {
    runs: Vec<Past>,
}

struct Past {
    start: f64,
    value: f64,
    tree: Option<u32>,
    command: u64,
    /// Of a run that tells of its command.
    form: Option<u32>,
}

/// The runs that a run at some moment knows of, and the value of a run nothing is known of.
pub struct History {
    labels: HashMap<u32, Ended>,
    unknown: f64,
}

/// A command's words as one number, whatever their order says.
fn command(words: &[u32]) -> u64 {
    let step = |h: u64, w: &u32| (h ^ u64::from(*w)).wrapping_mul(0x0100_0000_01b3);
    words.iter().fold(0xcbf2_9ce4_8422_2325, step)
}

impl History {
    pub fn new(unknown: f64) -> History {
        History {
            labels: HashMap::new(),
            unknown,
        }
    }

    /// Takes in a run that has ended.
    pub fn push(&mut self, r: &Seen) {
        self.labels.entry(r.label).or_default().runs.push(Past {
            start: r.start,
            value: r.value,
            tree: r.tree,
            command: command(&r.words),
            form: r.form.filter(|_| r.tells),
        });
    }

    /// The row of the run `r`, which starts at its `start` beside `live` others.
    pub fn row(&self, r: &Seen, live: usize) -> Row {
        let none = Vec::new();
        let runs = self.labels.get(&r.label).map_or(&none, |e| &e.runs);
        let this = command(&r.words);
        // Each kind's latest runs, the latest first.
        let latest = |n: usize, of: &dyn Fn(&&Past) -> bool| -> Vec<f64> {
            runs.iter()
                .rev()
                .filter(of)
                .take(n)
                .map(|p| p.value)
                .collect()
        };
        let here = |p: &&Past| p.tree == r.tree;
        let all = latest(3 * LATEST, &|_| true);
        let tree = latest(LATEST, &here);
        let same = latest(LATEST, &|p| p.command == this);
        let both = latest(LATEST, &|p| here(p) && p.command == this);
        let form = latest(LATEST, &|p| p.form.is_some() && p.form == r.form);
        // A mean of few runs leans on what is known of the wider kind.
        let toward = |of: &[f64], wider: f64, weight: f64| {
            (of.iter().sum::<f64>() + weight * wider) / (of.len() as f64 + weight)
        };
        let label = median(&all).unwrap_or(self.unknown);
        let of_tree = toward(&tree, label, 2.0);
        let of_same = toward(&same, label, 2.0);
        let of_both = toward(&both, (of_tree + of_same) / 2.0, 2.0);
        let last = runs.iter().rev().find(here);
        let ago = last.map_or(NEVER, |p| ((r.start - p.start).max(0.0) / 60.0).ln_1p());
        let count = |v: &[f64]| (v.len() as f64).ln_1p();
        let last_of = |v: &[f64], or: f64| v.first().copied().unwrap_or(or);
        Row {
            figures: [
                label,
                of_tree,
                of_same,
                of_both,
                last_of(&tree, label),
                last_of(&both, of_both),
                high(&tree).unwrap_or(label),
                high(&same).unwrap_or(label),
                count(&tree),
                count(&same),
                count(&both),
                ago.min(NEVER),
                live as f64,
                (r.words.len() as f64).ln_1p(),
            ],
            words: std::iter::once(r.label)
                .chain(r.words.iter().copied())
                .collect(),
            usual: median(&form).filter(|_| form.len() >= FEW),
        }
    }
}

/// `v` with the places a model's file keeps.
pub fn short(v: f64) -> f64 {
    (v * 1e5).round() / 1e5
}

fn sorted(v: &[f64]) -> Vec<f64> {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v
}

pub fn median(v: &[f64]) -> Option<f64> {
    let v = sorted(v);
    let n = v.len();
    Some((v.get(n.checked_sub(1)? / 2)? + v.get(n / 2)?) / 2.0)
}

/// The value four of five are not above.
fn high(v: &[f64]) -> Option<f64> {
    let v = sorted(v);
    v.get(v.len().checked_sub(1)? * 4 / 5).copied()
}

/// The row of each of `runs`, which are in the order of their starts; `unknown` as [`History`] has it.
pub fn rows(runs: &[Seen], unknown: f64) -> Vec<Row> {
    let mut history = History::new(unknown);
    let mut live: Vec<&Seen> = Vec::new();
    let mut out = Vec::with_capacity(runs.len());
    for r in runs {
        let (mut over, on): (Vec<&Seen>, Vec<&Seen>) =
            live.into_iter().partition(|o| o.end <= r.start);
        over.sort_by(|a, b| a.end.total_cmp(&b.end));
        over.into_iter().for_each(|o| history.push(o));
        out.push(history.row(r, on.len()));
        live = on;
        live.push(r);
    }
    out
}
