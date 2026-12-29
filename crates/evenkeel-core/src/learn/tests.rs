//! Every test names the change of the code that turns it red.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use super::*;
use crate::context::Context;
use crate::store::policy::tests::{Scratch, ok, open};

/// Numbers that look random and are the same each time.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % n
    }

    /// About `s`, by a fifth more or less.
    fn about(&mut self, s: f64) -> f64 {
        s * (0.8 + 0.4 * self.below(1000) as f64 / 1000.0)
    }
}

const QUICK: u32 = 71;
const FULL: u32 = 72;

/// `n` runs of one label, one a minute: with the word [`FULL`] a run takes ten minutes and 4 GiB,
/// with [`QUICK`] five seconds and 200 MiB. The history of the label cannot tell them apart.
fn log(n: usize) -> Vec<RunRecord> {
    let mut dice = Dice(0x2545_f491_4f6c_dd1d);
    let one = |i: usize| {
        let full = dice.below(3) == 0;
        let (ran, peak) = match full {
            true => (600.0, 4096.0),
            false => (5.0, 200.0),
        };
        run(i, full, dice.about(ran), dice.about(peak))
    };
    (0..n).map(one).collect()
}

fn run(i: usize, full: bool, ran_s: f64, peak_mib: f64) -> RunRecord {
    RunRecord {
        time_ns: WallNs(1_790_000_000_000_000_000 + i as i64 * 60_000_000_000),
        label: label("cargo test"),
        ran_s,
        mem_peak_kib: Some(Kib((peak_mib * 1024.0) as u64)),
        ctx: Context {
            words: vec![5, if full { FULL } else { QUICK }],
            form: Some(if full { FULL } else { QUICK }),
            tree: Some(9),
            ..Context::default()
        },
        ..RunRecord::default()
    }
}

fn label(name: &str) -> Label {
    Label::new(name.as_bytes().to_vec()).unwrap()
}

fn ask<'a>(label: &'a Label, words: &'a [u32], n: usize) -> Ask<'a> {
    Ask {
        label,
        words,
        form: words.last().copied(),
        tree: Some(9),
        now: WallNs(1_790_000_000_000_000_000 + n as i64 * 60_000_000_000),
        live: 0,
    }
}

/// The model tells two commands of one label apart by their words, in time, in memory and in
/// whether they are light, where the history of the label has them all as one. Mutation: a row
/// without the words of its command.
#[test]
fn the_words_tell_a_quick_run_from_a_full_one() {
    let runs = log(400);
    let m = Model::learn(&runs, 1, WallNs(0), None, false).unwrap();
    let l = label("cargo test");
    let [quick, full] = [QUICK, FULL].map(|w| m.foretell(&ask(&l, &[5, w], 400), &runs).unwrap());
    assert!((3.0..8.0).contains(&quick.ran_s), "{quick:?}");
    assert!((400.0..900.0).contains(&full.ran_s), "{full:?}");
    assert!(quick.peak.unwrap() < Kib(1 << 20), "{quick:?}");
    assert!(full.peak.unwrap() > Kib(3 << 20), "{full:?}");
    assert_eq!((quick.light, full.light), (Some(true), Some(false)));
    let c = compare(&log(900)).unwrap();
    assert!(c.history.order < 0.6, "{c:?}");
    for (kind, s) in &c.models {
        assert!(s.order > 0.99 && s.miss < 1.4, "{kind:?} {s:?}");
        assert!(s.past > 0.3 && s.slipped < 0.1, "{kind:?} {s:?}");
    }
    // A short run that takes much memory queues like any other.
    let big: Vec<RunRecord> = log(400)
        .into_iter()
        .map(|mut r| {
            r.mem_peak_kib = Some(Kib(3 << 20));
            r
        })
        .collect();
    let m = Model::learn(&big, 1, WallNs(0), None, false).unwrap();
    let quick = m.foretell(&ask(&l, &[5, QUICK], 400), &big).unwrap();
    assert_eq!((quick.ran_s < 8.0, quick.light), (true, Some(false)));
}

/// A command unlike any before it is not light, whatever its label's runs were like: a suite after many
/// quick tests of one crate. Nor is one that ran twice, one that failed each time, or one of a form that is
/// more often long; what ran three times and was short is. Mutations: leave the form out of `light`; take
/// two runs, or a failed one, for enough; ask for one short run only.
#[test]
fn what_nothing_like_it_ran_is_not_light() {
    let mut runs = log(400);
    let l = label("cargo test");
    // What the model says for the words of a quick run, with another form.
    let light = |runs: &[RunRecord], form| {
        let m = Model::learn(runs, 1, WallNs(0), None, false).unwrap();
        let ask = Ask {
            form,
            ..ask(&l, &[5, QUICK], runs.len())
        };
        let said = m.foretell(&ask, runs).unwrap();
        assert!(said.ran_s < m.light_s.unwrap(), "{said:?}");
        said.light.unwrap()
    };
    assert!(light(&runs, Some(QUICK)));
    assert!(!light(&runs, Some(1)) && !light(&runs, None));
    let another = |runs: &mut Vec<RunRecord>, exit, ran_s| {
        let mut r = run(runs.len(), false, ran_s, 200.0);
        (r.exit, r.ctx.form) = (exit, Some(1));
        runs.push(r);
    };
    another(&mut runs, 0, 5.0);
    another(&mut runs, 0, 5.0);
    (0..5).for_each(|_| another(&mut runs, 101, 5.0));
    assert!(!light(&runs, Some(1)));
    another(&mut runs, 0, 5.0);
    assert!(light(&runs, Some(1)));
    (0..4).for_each(|_| another(&mut runs, 0, 60.0));
    assert!(!light(&runs, Some(1)));
}

/// Without enough runs there is no model, without enough heavy ones no bound for a light run,
/// and without a measured memory no word on it: then history alone decides. Mutation:
/// any of the three floors dropped.
#[test]
fn it_says_nothing_it_has_not_seen_enough_of() {
    let few = log(LEAST_RUNS - 1);
    assert!(Model::learn(&few, 1, WallNs(0), None, false).is_none());
    assert!(compare(&few).is_none());
    let l = label("cargo test");
    let said = |runs: &[RunRecord]| {
        let m = Model::learn(runs, 1, WallNs(0), None, false).unwrap();
        m.foretell(&ask(&l, &[5, QUICK], runs.len()), runs).unwrap()
    };
    let short: Vec<RunRecord> = (0..400).map(|i| run(i, false, 5.0, 200.0)).collect();
    assert_eq!(said(&short).light, None);
    let mut unmeasured = log(400);
    unmeasured.iter_mut().for_each(|r| r.mem_peak_kib = None);
    let f = said(&unmeasured);
    assert_eq!((f.peak, f.light), (None, None));
    // A run that says nothing of its label teaches nothing.
    let mut stopped = log(400);
    stopped.iter_mut().for_each(|r| r.stops = 1);
    assert!(Model::learn(&stopped, 1, WallNs(0), None, false).is_none());
}

/// A run learns only from runs that had ended when it started, and a forecast of the past only
/// from earlier runs: what comes later changes neither. Mutation: `rows` that pushes a run when it
/// starts, or `ahead` that fits all rows.
#[test]
fn nothing_is_learned_from_the_future() {
    let mut runs = seen(&log(400), time_of);
    runs[10].end = runs[12].start + 1.0;
    let before = rows(&runs, 0.0);
    let mut later = runs.clone();
    later[10].value += 5.0;
    let after = rows(&later, 0.0);
    // Its value shows first in the first run that starts after its end.
    let first = before.iter().zip(&after).position(|(a, b)| a != b);
    assert_eq!(first, Some(13));
    let y: Vec<f64> = runs.iter().map(|r| r.value).collect();
    let (rows, half) = (before, 200);
    let mut other = y.clone();
    other[240..].iter_mut().for_each(|v| *v = 0.0);
    for kind in Kind::ALL {
        let [a, b] = [&y, &other].map(|y| ahead(kind, &rows, y, half).unwrap());
        assert_eq!(a[..40], b[..40], "{kind:?}");
        assert_ne!(a[80..], b[80..], "{kind:?}");
    }
}

/// At most two of a hundred heavy runs lie under the bound, and a tie with it is not under it; far
/// above every short run there is no bound but the length of one. Mutations: `SLIP` doubled, or the next
/// larger value; a bound that heavy runs alone set.
#[test]
fn the_bound_of_a_light_run() {
    let heavy = HEAVY_S.ln() + 1.0;
    let said: Vec<f64> = (0..100).map(f64::from).collect();
    let (y, known) = (vec![heavy; 500], vec![true; 500]);
    let under = |n: std::ops::Range<usize>| light_under(&said[n.clone()], &y[n.clone()], &known[n]);
    let bound = under(0..100).unwrap();
    assert_eq!(said.iter().filter(|s| **s < bound).count(), 2);
    assert_eq!(under(0..49), None);
    assert!(under(0..50).is_some());
    assert_eq!(under(20..100), Some(SHORT_S.ln()));
    // Those that could not pass anyway lower no bound, but they are heavy runs like the others.
    let odd: Vec<bool> = (0..100).map(|i| i % 2 == 1).collect();
    assert_eq!(light_under(&said, &y[..100], &odd), Some(SHORT_S.ln()));
    let first: Vec<bool> = (0..100).map(|i| i < 3).collect();
    assert_eq!(light_under(&said, &y[..100], &first), Some(2.0));
    // Each step is judged by the bound of the steps before it: the first by none.
    let past = let_past(&vec![-1.0; 500], &y, &known);
    assert_eq!(past.iter().filter(|p| **p).count(), 0);
    let mut said = vec![9.0; 500];
    said[300..].iter_mut().for_each(|s| *s = 1.0);
    assert!(!let_past(&said, &y, &vec![false; 500]).contains(&true));
    let past = let_past(&said, &y, &known);
    let first = past.iter().position(|p| *p);
    assert_eq!((first, past[399], past[400]), (Some(300), true, false));
}

/// A model written and read again says the same, whichever kind it is; a file cut short, of another
/// schema or with nodes that lead back is no model or says a number. Mutation: `walk` that follows
/// any node.
#[test]
fn a_model_survives_its_file() {
    let runs = log(400);
    let s = Scratch::new();
    let store = open(&s);
    let l = label("cargo test");
    let mut m = Model::learn(&runs, 1, WallNs(0), None, false).unwrap();
    let seen = seen(&runs, time_of);
    let (rows_of, y, _) = table(&seen);
    let row = &rows_of[0];
    for kind in Kind::ALL {
        (m.kind, m.fit) = (kind, Fit::new(kind, &rows_of, &y).unwrap());
        ok(store.keep_model(&m));
        let back = store.read_model().unwrap();
        assert_eq!(back, m, "{kind:?}");
        let said = |m: &Model| m.foretell(&ask(&l, &[5, FULL], 400), &runs).unwrap();
        assert_eq!(said(&back), said(&m), "{kind:?}");
    }
    let file = s.state().join("log/model.json");
    let body = std::fs::read(&file).unwrap();
    std::fs::write(&file, &body[..body.len() / 2]).unwrap();
    assert_eq!(store.read_model(), None);
    m.schema += 1;
    ok(store.keep_model(&m));
    assert_eq!(store.read_model(), None);
    // The row goes to `low` by its figures and to `high` by the one word the model weighs.
    let node = |at, low, high| trees::Node {
        at,
        low,
        high,
        value: 1.0,
        ..trees::Node::default()
    };
    for back in [node(0, 0, 2), node(rows::FIGURES, 2, 0)] {
        let round = Trees {
            start: 0.0,
            trees: vec![vec![node(0, 1, 1), back, node(0, 0, 0)]],
            cuts: Vec::new(),
            words: vec![row.words[0]].into(),
        };
        assert_eq!(round.foretell(row), 1.0);
    }
}

/// The log teaches again once it has grown by some twenty runs or was rotated, not before.
/// Mutation: `outdated` that compares the other way.
#[test]
fn it_learns_when_there_is_something_new() {
    let s = Scratch::new();
    let store = open(&s);
    ok(store.learn(WallNs(0), true));
    assert_eq!(store.read_model(), None);
    let runs = log(330);
    runs[..310].iter().for_each(|r| ok(store.append_run(r)));
    ok(store.learn(WallNs(1_000_000_000), false));
    let first = store.read_model().unwrap();
    assert_eq!((first.runs, first.at_s), (310, 1.0));
    ok(store.append_run(&runs[310]));
    ok(store.learn(WallNs(2_000_000_000), false));
    assert_eq!(store.read_model().unwrap().at_s, 1.0);
    let bytes = |at: u64| Model {
        log_bytes: at,
        ..first.clone()
    };
    let now = store.run_log_bytes();
    ok(store.keep_model(&bytes(now - LEARN_EVERY)));
    ok(store.learn(WallNs(3_000_000_000), false));
    assert_eq!(store.read_model().unwrap().runs, 311);
    ok(store.keep_model(&bytes(now + 1)));
    ok(store.learn(WallNs(4_000_000_000), false));
    assert_eq!(store.read_model().unwrap().at_s, 4.0);
}

/// Another model takes over once it has won three comparisons in a row, a week apart, at both the
/// time and the order; one that wins at one of them, or not every time, does not. Mutation: `WINS`
/// of 2, or wins that a loss leaves.
#[test]
fn a_better_model_takes_over() {
    let score = |miss, order| Score {
        miss,
        order,
        ..Score::default()
    };
    let c = |trees, net| Comparison {
        told: 1,
        learned: 1,
        history: score(9.0, 0.1),
        models: vec![
            (Kind::Linear, score(2.0, 0.90)),
            (Kind::Trees, trees),
            (Kind::Net, net),
        ],
    };
    let rows = [
        (score(1.9, 0.89), score(2.1, 0.95), None),
        (score(1.9, 0.91), score(2.1, 0.95), Some(Kind::Trees)),
        (score(1.9, 0.91), score(1.95, 0.92), Some(Kind::Net)),
        (score(2.0, 0.90), score(2.0, 0.90), None),
    ];
    for (trees, net, want) in rows {
        assert_eq!(c(trees, net).better_than(Kind::Linear), want);
    }
    let (t, week) = (Kind::Trees, COMPARE_EVERY_S);
    let mut turn = Turn::first(0.0);
    assert!(!turn.due(week - 1.0) && turn.due(week));
    let mut kind = Kind::Linear;
    for (i, better) in [
        Some(t),
        Some(t),
        None,
        Some(t),
        Some(Kind::Net),
        Some(t),
        Some(t),
    ]
    .into_iter()
    .enumerate()
    {
        kind = turn.take(i as f64 * week, kind, better);
        assert_eq!(kind, Kind::Linear, "{i}");
    }
    kind = turn.take(7.0 * week, kind, Some(t));
    assert_eq!((kind, turn.wins, turn.winner), (t, 0, None));
}
