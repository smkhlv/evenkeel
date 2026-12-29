//! A small neural network, one hidden layer wide, in several copies whose mean is the answer.

use serde::{Deserialize, Serialize};

use super::linear::Words;
use super::rows::{FIGURES, Row, short};

const HIDDEN: usize = 24;
const COPIES: u64 = 4;
const BATCH: usize = 64;
const MOST_ROUNDS: usize = 40;
/// Fitting stops when so many rounds in a row have not helped on the latest rows.
const PATIENCE: usize = 6;
const RATE: f64 = 2e-3;
const DECAY: f64 = 2e-3;

/// One copy's weights: those into each hidden unit, its own constant first, then the units' into the
/// answer, its constant first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Copy {
    pub into: Vec<Vec<f64>>,
    pub out: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Net {
    /// The mean of each figure and one over its spread, and the mean of the values.
    pub scale: Vec<(f64, f64)>,
    pub mean: f64,
    pub copies: Vec<Copy>,
    pub words: Words,
}

/// Numbers that look random and are the same each time (xorshift64).
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A normal deviate, by Box and Muller.
    fn normal(&mut self) -> f64 {
        let r = (-2.0 * self.next().max(1e-12).ln()).sqrt();
        r * (std::f64::consts::TAU * self.next()).cos()
    }
}

/// A row's inputs that are not 0: the constant, the figures to one scale, then the words.
fn inputs(row: &Row, scale: &[(f64, f64)], words: &Words) -> Vec<(usize, f64)> {
    let figures = row.figures.iter().zip(scale).enumerate();
    let figures = figures.map(|(i, (v, (mean, per)))| (i + 1, ((v - mean) * per).clamp(-5.0, 5.0)));
    let words = words.of(row).into_iter().map(|i| (1 + FIGURES + i, 1.0));
    std::iter::once((0, 1.0))
        .chain(figures)
        .chain(words)
        .collect()
}

impl Copy {
    /// What each hidden unit says of the inputs `x`, and the answer.
    fn say(&self, x: &[(usize, f64)]) -> (Vec<f64>, f64) {
        let unit = |w: &Vec<f64>| {
            let sum: f64 = x.iter().filter_map(|(i, v)| Some(w.get(*i)? * v)).sum();
            sum.max(0.0)
        };
        let hidden: Vec<f64> = self.into.iter().map(unit).collect();
        let out = self
            .out
            .iter()
            .skip(1)
            .zip(&hidden)
            .map(|(w, h)| w * h)
            .sum::<f64>();
        let start = self.out.first().copied().unwrap_or(0.0);
        (hidden, start + out)
    }
}

/// The running means Adam keeps of a weight's slope and of its square.
#[derive(Clone, Copy, Default)]
struct Pace(f64, f64);

/// Moves the weights `w` against their slopes `g`, which it clears, at the step `t`.
fn step(w: &mut [f64], g: &mut [f64], pace: &mut [Pace], t: i32, decay: f64) {
    let (a, b) = (1.0 - 0.9f64.powi(t), 1.0 - 0.999f64.powi(t));
    for ((w, g), p) in w.iter_mut().zip(g).zip(pace) {
        let slope = *g + decay * *w;
        *p = Pace(0.9 * p.0 + 0.1 * slope, 0.999 * p.1 + 0.001 * slope * slope);
        *w -= RATE * (p.0 / a) / ((p.1 / b).sqrt() + 1e-8);
        *g = 0.0;
    }
}

/// One copy fitted to the rows `x` with the values `y`, judged on those from `known` on.
fn copy(x: &[Vec<(usize, f64)>], y: &[f64], known: usize, width: usize, seed: u64) -> Copy {
    let mut dice = Dice(0x4d59_5df4_d0f3_3173 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let spread = (1.0 / FIGURES as f64).sqrt();
    let mut unit = || {
        (0..width)
            .map(|_| dice.normal() * spread)
            .collect::<Vec<f64>>()
    };
    let into: Vec<Vec<f64>> = (0..HIDDEN).map(|_| unit()).collect();
    let mut w = Copy {
        into,
        out: (0..=HIDDEN).map(|_| dice.normal() * 0.1).collect(),
    };
    let mut slopes = Copy {
        into: vec![vec![0.0; width]; HIDDEN],
        out: vec![0.0; HIDDEN + 1],
    };
    let mut paces = vec![vec![Pace::default(); width]; HIDDEN];
    let mut pace_out = vec![Pace::default(); HIDDEN + 1];
    let mut order: Vec<usize> = (0..known).collect();
    let (mut best, mut t, mut since) = ((f64::INFINITY, w.clone()), 0, 0);
    for _ in 0..MOST_ROUNDS {
        for i in (1..order.len()).rev() {
            let j = (dice.next() * (i + 1) as f64) as usize;
            order.swap(i, j.min(i));
        }
        for batch in order.chunks(BATCH) {
            for (x, y) in batch.iter().filter_map(|i| Some((x.get(*i)?, y.get(*i)?))) {
                let (hidden, said) = w.say(x);
                let off = (said - y).clamp(-1.0, 1.0) / batch.len() as f64;
                if let Some(g) = slopes.out.first_mut() {
                    *g += off;
                }
                let outs = slopes.out.iter_mut().skip(1).zip(w.out.iter().skip(1));
                for (((g, out), h), into) in outs.zip(&hidden).zip(&mut slopes.into) {
                    if *h > 0.0 {
                        *g += off * h;
                        for (i, v) in x {
                            if let Some(g) = into.get_mut(*i) {
                                *g += off * out * v;
                            }
                        }
                    }
                }
            }
            t += 1;
            for ((w, g), p) in w.into.iter_mut().zip(&mut slopes.into).zip(&mut paces) {
                step(w, g, p, t, DECAY);
            }
            step(&mut w.out, &mut slopes.out, &mut pace_out, t, 0.0);
        }
        let late = x
            .iter()
            .zip(y)
            .skip(known)
            .map(|(x, y)| (w.say(x).1 - y).abs())
            .sum::<f64>();
        since += 1;
        if late < best.0 {
            (best, since) = ((late, w.clone()), 0);
        }
        if since > PATIENCE {
            break;
        }
    }
    let mut copy = best.1;
    let weights = copy.into.iter_mut().flatten().chain(&mut copy.out);
    weights.for_each(|w| *w = short(*w));
    copy
}

impl Net {
    /// The fit of `rows` to `y`, judged on the latest seventh of them, which it does not learn from.
    pub fn fit(rows: &[Row], y: &[f64]) -> Option<Net> {
        let words = Words::common(rows);
        let (n, known) = (rows.len() as f64, rows.len() - rows.len() / 7);
        let mean = y
            .get(..known)
            .filter(|y| !y.is_empty())?
            .iter()
            .sum::<f64>()
            / known as f64;
        let scale: Vec<(f64, f64)> = (0..FIGURES)
            .map(|f| {
                let v = || rows.iter().filter_map(|r| r.figures.get(f));
                let mean = v().sum::<f64>() / n;
                let spread = (v().map(|v| (v - mean).powi(2)).sum::<f64>() / n).sqrt();
                (mean, 1.0 / spread.max(1e-3))
            })
            .collect();
        let x: Vec<Vec<(usize, f64)>> = rows.iter().map(|r| inputs(r, &scale, &words)).collect();
        let y: Vec<f64> = y.iter().map(|y| y - mean).collect();
        let width = 1 + FIGURES + words.list.len();
        let copies = std::thread::scope(|s| {
            let one = |seed| {
                let (x, y) = (&x, &y);
                s.spawn(move || copy(x, y, known, width, seed))
            };
            let all: Vec<_> = (1..=COPIES).map(one).collect();
            all.into_iter().filter_map(|t| t.join().ok()).collect()
        });
        Some(Net {
            scale,
            mean,
            copies,
            words,
        })
    }

    pub fn foretell(&self, row: &Row) -> f64 {
        let x = inputs(row, &self.scale, &self.words);
        let said: f64 = self.copies.iter().map(|c| c.say(&x).1).sum();
        self.mean + said / self.copies.len().max(1) as f64
    }
}
