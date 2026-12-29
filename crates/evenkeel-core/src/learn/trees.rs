//! Boosted trees: each small tree foretells what those before it still missed.

use serde::{Deserialize, Serialize};

use super::linear::Words;
use super::rows::{FIGURES, Row, median, short};

/// The most parts a figure's range is cut into.
const PARTS: usize = 24;
const DEPTH: u32 = 4;
/// How much of what a tree says counts.
const STEP: f64 = 0.08;
const MOST_TREES: usize = 300;
/// Fitting stops when so many trees in a row have not helped on the latest rows.
const PATIENCE: usize = 25;
/// The fewest rows a branch has, and how strongly a leaf is held at 0, in rows.
const LEAST: usize = 15;
const HOLD: f64 = 5.0;

/// A tree's node. The rows whose figure `at` lies in a part up to `part`, or that lack the word of that
/// place after the figures, go on to the node `low`, the others to `high`; a leaf has no nodes after it
/// and foretells `value`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Plain", into = "Plain")]
pub struct Node {
    pub at: usize,
    pub part: u8,
    pub low: usize,
    pub high: usize,
    pub value: f64,
}

/// A node as a model's file holds it: its fields in their order.
type Plain = (usize, u8, usize, usize, f64);

impl From<Plain> for Node {
    fn from((at, part, low, high, value): Plain) -> Node {
        Node {
            at,
            part,
            low,
            high,
            value,
        }
    }
}

impl From<Node> for Plain {
    fn from(n: Node) -> Plain {
        (n.at, n.part, n.low, n.high, n.value)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trees {
    pub start: f64,
    pub trees: Vec<Vec<Node>>,
    /// Where the parts of each figure begin, but for its first.
    pub cuts: Vec<Vec<f64>>,
    pub words: Words,
}

/// A row as the trees read it: the part each figure lies in, and the places of its words, in order.
struct Sorted {
    parts: [u8; FIGURES],
    words: Vec<usize>,
}

impl Sorted {
    fn new(row: &Row, cuts: &[Vec<f64>], words: &Words) -> Sorted {
        let mut parts = [0; FIGURES];
        for ((part, v), cuts) in parts.iter_mut().zip(&row.figures).zip(cuts) {
            *part = u8::try_from(cuts.iter().filter(|c| *c < v).count()).unwrap_or(u8::MAX);
        }
        Sorted {
            parts,
            words: words.of(row),
        }
    }

    /// Whether the row goes to the low side of `node`: by its figure, or for want of its word.
    fn low(&self, node: &Node) -> bool {
        match node.at.checked_sub(FIGURES) {
            None => self.parts.get(node.at).is_some_and(|p| *p <= node.part),
            Some(word) => self.words.binary_search(&word).is_err(),
        }
    }
}

/// What `tree` says of `row`. Each step goes on to a later node, whatever a model's file says.
fn walk(tree: &[Node], row: &Sorted) -> f64 {
    let mut at = 0;
    while let Some(n) = tree.get(at) {
        if n.low.min(n.high) <= at {
            return n.value;
        }
        at = if row.low(n) { n.low } else { n.high };
    }
    0.0
}

/// The rows a tree grows on: each with what is still missed of its value.
struct Ground<'a> {
    rows: &'a [Sorted],
    missed: &'a [f64],
    words: usize,
}

impl Ground<'_> {
    /// Grows the node of the rows `of`, and those below it.
    fn grow(&self, tree: &mut Vec<Node>, of: &[usize], depth: u32) {
        let here = || {
            of.iter()
                .filter_map(|i| Some((self.rows.get(*i)?, self.missed.get(*i)?)))
        };
        let (n, sum) = (of.len(), here().map(|(_, m)| m).sum::<f64>());
        let me = tree.len();
        tree.push(Node {
            value: sum / (n as f64 + HOLD),
            ..Node::default()
        });
        if depth == 0 || n < 2 * LEAST {
            return;
        }
        // The sum and the count of each figure's parts, and of the rows with each word.
        let mut figures = [[(0.0, 0usize); PARTS]; FIGURES];
        let mut words = vec![(0.0, 0usize); self.words];
        for (row, m) in here() {
            let of_figures = figures.iter_mut().zip(row.parts);
            let of_figures = of_figures.filter_map(|(f, p)| f.get_mut(usize::from(p)));
            for (s, c) in of_figures {
                (*s, *c) = (*s + m, *c + 1);
            }
            for w in &row.words {
                if let Some((s, c)) = words.get_mut(*w) {
                    (*s, *c) = (*s + m, *c + 1);
                }
            }
        }
        let part = |sum: f64, n: usize| sum * sum / (n as f64 + HOLD);
        let (mut best, mut split) = (1e-9, None);
        let mut judge = |low: f64, below: usize, node: Node| {
            let above = n - below;
            let won = part(low, below) + part(sum - low, above) - part(sum, n);
            if below >= LEAST && above >= LEAST && won > best {
                (best, split) = (won, Some(node));
            }
        };
        for (at, parts) in figures.iter().enumerate() {
            let (mut low, mut below) = (0.0, 0);
            for (part, (s, c)) in (0u8..).zip(parts) {
                (low, below) = (low + s, below + c);
                judge(
                    low,
                    below,
                    Node {
                        at,
                        part,
                        ..Node::default()
                    },
                );
            }
        }
        for (word, (s, c)) in words.iter().enumerate() {
            judge(
                sum - s,
                n - c,
                Node {
                    at: FIGURES + word,
                    ..Node::default()
                },
            );
        }
        let Some(split) = split else {
            return;
        };
        let low = |i: &usize| self.rows.get(*i).is_some_and(|r| r.low(&split));
        let (below, above): (Vec<usize>, Vec<usize>) = of.iter().partition(|i| low(i));
        let low = tree.len();
        self.grow(tree, &below, depth - 1);
        let high = tree.len();
        self.grow(tree, &above, depth - 1);
        if let Some(node) = tree.get_mut(me) {
            *node = Node { low, high, ..split };
        }
    }
}

impl Trees {
    /// The fit of `rows` to `y`, judged on the latest seventh of them, which no tree learns from.
    pub fn fit(rows: &[Row], y: &[f64]) -> Option<Trees> {
        let words = Words::common(rows);
        let known = rows.len() - rows.len() / 7;
        let cuts: Vec<Vec<f64>> = (0..FIGURES)
            .map(|f| {
                let mut v: Vec<f64> = rows
                    .iter()
                    .filter_map(|r| r.figures.get(f).copied())
                    .collect();
                v.sort_by(f64::total_cmp);
                let at = |k| v.get(k * v.len().saturating_sub(1) / PARTS).copied();
                let mut cuts: Vec<f64> = (1..PARTS).filter_map(at).collect();
                cuts.dedup();
                cuts
            })
            .collect();
        let rows: Vec<Sorted> = (rows.iter())
            .map(|r| Sorted::new(r, &cuts, &words))
            .collect();
        let start = median(y.get(..known)?)?;
        let mut said = vec![start; rows.len()];
        let of: Vec<usize> = (0..known).collect();
        let (mut trees, mut best) = (Vec::new(), (f64::INFINITY, 0));
        while trees.len() < MOST_TREES && trees.len() < best.1 + PATIENCE {
            // One run far off must not pull a whole tree.
            let missed: Vec<f64> = y
                .iter()
                .zip(&said)
                .map(|(y, s)| (y - s).clamp(-1.0, 1.0))
                .collect();
            let ground = Ground {
                rows: &rows,
                missed: &missed,
                words: words.list.len(),
            };
            let mut tree = Vec::new();
            ground.grow(&mut tree, &of, DEPTH);
            tree.iter_mut()
                .for_each(|n| n.value = short(n.value * STEP));
            said.iter_mut()
                .zip(&rows)
                .for_each(|(s, r)| *s += walk(&tree, r));
            trees.push(tree);
            let late = y
                .iter()
                .zip(&said)
                .skip(known)
                .map(|(y, s)| (y - s).abs())
                .sum::<f64>();
            if late < best.0 {
                best = (late, trees.len());
            }
        }
        trees.truncate(best.1);
        Some(Trees {
            start,
            trees,
            cuts,
            words,
        })
    }

    pub fn foretell(&self, row: &Row) -> f64 {
        let row = Sorted::new(row, &self.cuts, &self.words);
        self.start + self.trees.iter().map(|t| walk(t, &row)).sum::<f64>()
    }
}
