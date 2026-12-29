//! `evenkeel learn [--compare] [--json]`: learns from the run log now and says how well it can tell
//! what a run will take, or compares the models with each other and with a label's own history.

use std::time::Duration;

use evenkeel_core::config;
use evenkeel_core::errors::StateError;
use evenkeel_core::learn::{
    Comparison, HEAVY_S, Kind, LEAST_HEAVY, LEAST_RUNS, Model, Score, compare,
};
use evenkeel_core::runstats::SHORT_S;
use evenkeel_core::store::Store;
use serde::Serialize;

use super::report::table;
use super::stats::json;
use crate::exit::{ExitStatus, Io};
use crate::support::{RealClock, problem, said};
use crate::text::{count, duration_text};

/// The version of the `learn --json` document.
const LEARN_SCHEMA: u32 = 1;

/// Exits 1 when the state directory or the run log cannot be read, or the model not be written.
pub fn run(comparing: bool, as_json: bool, io: &mut Io) -> ExitStatus {
    let doc = match config::paths().and_then(|p| learn(&p.state_dir, comparing)) {
        Ok(doc) => doc,
        Err(e) => return problem(io, "learn", &e.text()),
    };
    match as_json {
        true => said(io, &json(&doc)),
        false => said(io, &doc.human()),
    }
}

fn learn(state_dir: &std::path::Path, comparing: bool) -> Result<Doc, StateError> {
    let store = Store::open_read_only(state_dir)?;
    let mut doc = Doc {
        schema: LEARN_SCHEMA,
        ..Doc::default()
    };
    let Some(store) = store else {
        return Ok(doc);
    };
    let before = store.read_model();
    let log_bytes = store.run_log_bytes();
    let runs = store.read_runs()?.0;
    doc.recorded = runs.len();
    if comparing {
        doc.comparison =
            compare(&runs).map(|c| Compared::of(&c, before.map_or(Kind::Linear, |m| m.kind)));
        return Ok(doc);
    }
    let now = RealClock.now().wall;
    if let Some(m) = Model::learn(&runs, log_bytes, now, before.as_ref(), false) {
        store.keep_model(&m)?;
        doc.model = Some(Learned::of(&m));
    }
    Ok(doc)
}

/// What the command found, as `--json` writes it.
#[derive(Default, Serialize)]
struct Doc {
    schema: u32,
    /// The runs in the log.
    recorded: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<Learned>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<Compared>,
}

#[derive(Serialize)]
struct Learned {
    kind: Kind,
    runs: usize,
    heavy: usize,
    score: Score,
    light_s: Option<f64>,
}

#[derive(Serialize)]
struct Compared {
    told: usize,
    learned: usize,
    in_use: Kind,
    history: Score,
    models: Vec<Way>,
}

#[derive(Serialize)]
struct Way {
    kind: Kind,
    score: Score,
}

impl Learned {
    fn of(m: &Model) -> Learned {
        Learned {
            kind: m.kind,
            runs: m.runs,
            heavy: m.heavy,
            score: m.score,
            light_s: m.light_s,
        }
    }
}

impl Compared {
    fn of(c: &Comparison, in_use: Kind) -> Compared {
        let way = |(kind, score): &(Kind, Score)| Way {
            kind: *kind,
            score: *score,
        };
        Compared {
            told: c.told,
            learned: c.learned,
            in_use,
            history: c.history,
            models: c.models.iter().map(way).collect(),
        }
    }
}

fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Linear => "linear model",
        Kind::Trees => "boosted trees",
        Kind::Net => "neural network",
    }
}

fn secs(s: f64) -> String {
    duration_text(Duration::try_from_secs_f64(s).unwrap_or_default())
}

fn percent(share: f64) -> String {
    format!("{:.0} %", 100.0 * share)
}

impl Doc {
    fn human(&self) -> String {
        if let Some(m) = &self.model {
            return m.human();
        }
        if let Some(c) = &self.comparison {
            return c.human();
        }
        format!(
            "nothing learned yet: {} of the {LEAST_RUNS} it takes; until then a label's own history says \
             which run is light",
            count(self.recorded, "run")
        )
    }
}

impl Learned {
    fn human(&self) -> String {
        let (short, heavy) = (secs(SHORT_S), secs(HEAVY_S));
        let light = match self.light_s {
            Some(s) => format!(
                "a run told to take under {} goes past the queue: {} of those that then take under {short} \
                 do, and {} of those that take {heavy} or more",
                secs(s),
                percent(self.score.past),
                percent(self.score.slipped)
            ),
            None => format!(
                "too few runs of {heavy} or more to say which run is light: {LEAST_HEAVY} foretold ones \
                 are needed; until then a label's own history says it"
            ),
        };
        format!(
            "{} from the latest {}, {} of them of {heavy} or more\n\
             half of its forecasts of a run's time are within {:.1}x\n{light}",
            name(self.kind),
            count(self.runs, "run"),
            self.heavy,
            self.score.miss
        )
    }
}

impl Compared {
    fn human(&self) -> String {
        let (short, heavy) = (secs(SHORT_S), secs(HEAVY_S));
        let head = [
            String::new(),
            "half within".into(),
            "right order".into(),
            format!("past the queue: under {short}"),
            format!("{heavy} or more"),
        ];
        let row = |name: String, s: &Score| {
            let shares = [s.order, s.past, s.slipped].map(percent);
            [vec![name, format!("{:.2}x", s.miss)], shares.to_vec()].concat()
        };
        let mut rows = vec![
            head.to_vec(),
            row("a label's own history".into(), &self.history),
        ];
        for w in &self.models {
            let mark = if w.kind == self.in_use {
                " (in use)"
            } else {
                ""
            };
            rows.push(row(format!("{}{mark}", name(w.kind)), &w.score));
        }
        format!(
            "{} foretold from the {} before them\n\n{}\n\
             right order: of a run under {short} and one of {heavy} or more, how often it tells which is which",
            count(self.told, "run"),
            self.learned,
            table(&rows)
        )
    }
}
