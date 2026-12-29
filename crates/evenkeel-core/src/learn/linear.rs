//! The linear model: least squares with a ridge, over a row's figures and the words that are common
//! enough to have shown what they mean.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::rows::{FIGURES, Row, short};

/// How strongly a weight is held at 0: as much as so many runs would hold it.
const RIDGE: f64 = 5.0;

/// The words a model weighs, each with its place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Vec<u32>", into = "Vec<u32>")]
pub struct Words {
    pub list: Vec<u32>,
    place: HashMap<u32, usize>,
}

impl From<Vec<u32>> for Words {
    fn from(list: Vec<u32>) -> Words {
        let place = list.iter().enumerate().map(|(i, w)| (*w, i)).collect();
        Words { list, place }
    }
}

impl From<Words> for Vec<u32> {
    fn from(words: Words) -> Vec<u32> {
        words.list
    }
}

/// How many words a model weighs at most, and how many runs must have one.
const MOST_WORDS: usize = 300;
const LEAST_RUNS: usize = 8;

impl Words {
    /// The words that most of `rows` have, leaving out those that few have or nearly all.
    pub fn common(rows: &[Row]) -> Words {
        let mut count: HashMap<u32, usize> = HashMap::new();
        for r in rows {
            let mut words = r.words.clone();
            words.sort_unstable();
            words.dedup();
            words
                .into_iter()
                .for_each(|w| *count.entry(w).or_default() += 1);
        }
        let nearly_all = rows.len() * 19 / 20;
        let mut by: Vec<(usize, u32)> = (count.into_iter())
            .filter(|(_, n)| (LEAST_RUNS..=nearly_all).contains(n))
            .map(|(w, n)| (n, w))
            .collect();
        by.sort_unstable_by(|a, b| b.cmp(a));
        let list: Vec<u32> = by.into_iter().take(MOST_WORDS).map(|(_, w)| w).collect();
        list.into()
    }

    /// The places of the row's words, each once.
    pub fn of(&self, row: &Row) -> Vec<usize> {
        let mut at: Vec<usize> = row
            .words
            .iter()
            .filter_map(|w| self.place.get(w).copied())
            .collect();
        at.sort_unstable();
        at.dedup();
        at
    }
}

/// The weights: the constant's, the figures', then the words'.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Linear {
    pub weights: Vec<f64>,
    pub words: Words,
}

/// A row's inputs that are not 0, each with its place among the weights.
fn inputs(row: &Row, words: &Words) -> Vec<(usize, f64)> {
    let figures = row.figures.iter().enumerate().map(|(i, v)| (i + 1, *v));
    let words = words.of(row).into_iter().map(|i| (1 + FIGURES + i, 1.0));
    std::iter::once((0, 1.0))
        .chain(figures.filter(|(_, v)| *v != 0.0))
        .chain(words)
        .collect()
}

impl Linear {
    /// The fit of `rows` to the values `y`; `None` when there are none.
    pub fn fit(rows: &[Row], y: &[f64]) -> Option<Linear> {
        let words = Words::common(rows);
        let n = 1 + FIGURES + words.list.len();
        // The normal equations, a lower triangle by rows, and their right side.
        let mut a = vec![0.0; n * n];
        let mut b = vec![0.0; n];
        for (row, y) in rows.iter().zip(y) {
            let x = inputs(row, &words);
            for (k, (i, v)) in x.iter().enumerate() {
                if let Some(b) = b.get_mut(*i) {
                    *b += v * y;
                }
                let line = a.get_mut(i * n..(i + 1) * n)?;
                for (j, w) in x.iter().take(k + 1) {
                    if let Some(a) = line.get_mut(*j) {
                        *a += v * w;
                    }
                }
            }
        }
        for i in 1..n {
            *a.get_mut(i * n + i)? += RIDGE;
        }
        *a.first_mut()? += 1e-6;
        let weights = solve(a, b, n).filter(|_| !rows.is_empty())?;
        let weights = weights.into_iter().map(short).collect();
        Some(Linear { weights, words })
    }

    pub fn foretell(&self, row: &Row) -> f64 {
        let x = inputs(row, &self.words);
        x.iter()
            .map(|(i, v)| self.weights.get(*i).unwrap_or(&0.0) * v)
            .sum()
    }
}

/// The solution of `a·x = b` for the symmetric `a` of `n` rows, given by its lower triangle, by
/// Cholesky's method; `None` when it has none.
fn solve(mut a: Vec<f64>, mut b: Vec<f64>, n: usize) -> Option<Vec<f64>> {
    for i in 0..n {
        let (above, line) = a.split_at_mut(i * n);
        let line = line.get_mut(..=i)?;
        for j in 0..i {
            let other = above.get(j * n..=j * n + j)?;
            let (known, at) = line.split_at_mut(j);
            let dot: f64 = known.iter().zip(other).map(|(x, y)| x * y).sum();
            let at = at.first_mut()?;
            *at = (*at - dot) / other.get(j)?;
        }
        let (known, at) = line.split_at_mut(i);
        let left = *at.first()? - known.iter().map(|x| x * x).sum::<f64>();
        *at.first_mut()? = if left > 0.0 { left.sqrt() } else { return None };
        let dot: f64 = known.iter().zip(&b).map(|(x, y)| x * y).sum();
        *b.get_mut(i)? = (*b.get(i)? - dot) / a.get(i * n + i)?;
    }
    for i in (0..n).rev() {
        let below: f64 = (i + 1..n)
            .filter_map(|k| Some(a.get(k * n + i)? * b.get(k)?))
            .sum();
        *b.get_mut(i)? = (*b.get(i)? - below) / a.get(i * n + i)?;
    }
    b.iter().all(|x| x.is_finite()).then_some(b)
}
