//! `evenkeel estimate [--label L] [--lock NAME]... [--mem SIZE] [--json] -- CMD [ARG...]`: what the
//! queue expects of a command before anyone runs it: how long it takes, how much memory it reaches,
//! and when it would start.

use std::time::Duration;

use evenkeel_core::config::{self, Rule};
use evenkeel_core::engine::report::Snapshot;
use evenkeel_core::errors::StateError;
use evenkeel_core::memsample::Sampler;
use evenkeel_core::runstats;
use evenkeel_core::spec::{Mib, Request, format_mib};
use serde::Serialize;

use super::run::request::{Asked, request};
use super::stats::json;
use super::status::unread;
use crate::cli::RunOpts;
use crate::exit::{ExitStatus, Io};
use crate::support::{
    RealClock, holders_text, holding, open_engine, problem, quiet_labels, said, since, slots_text,
};
use crate::text::{about_text, count, duration_text, label_text};

/// The version of the `estimate --json` document.
const ESTIMATE_SCHEMA: u32 = 1;

/// Exits 1 when the state directory cannot be read.
pub fn run(opts: &RunOpts, as_json: bool, io: &mut Io) -> ExitStatus {
    let engine = match open_engine(io, "estimate", false) {
        Ok(engine) => engine,
        Err(status) => return status,
    };
    let paths = match config::paths() {
        Ok(paths) => paths,
        Err(e) => return problem(io, "estimate", &format!("state directory: {}", e.text())),
    };
    let store = engine.as_ref().map(|e| e.store());
    let asked = request(opts, Some(&paths), store, io);
    let clock = || RealClock.now();
    let snap = match &engine {
        Some(e) => e.snapshot(Some(&mut Sampler::new()), clock),
        None => Ok::<_, StateError>(unread(&paths, clock())),
    };
    let snap = match snap {
        Ok(snap) => snap,
        Err(e) => return problem(io, "estimate", &e.text()),
    };
    let doc = Doc::of(&asked, &snap);
    match as_json {
        true => said(io, &json(&doc)),
        false => said(io, &doc.human(&snap)),
    }
}

/// What is expected, as `--json` writes it.
#[derive(Serialize)]
struct Doc {
    schema: u32,
    label: String,
    /// The label's recorded runs that count.
    runs: usize,
    /// How long the queue expects it to take; null when nothing says.
    ran_s: Option<u64>,
    /// That is the model's forecast; else nine of ten of the label's runs took no longer.
    by_model: bool,
    /// How long the label's runs usually took; null when there is none.
    usual_s: Option<u64>,
    /// The memory nine of ten of its runs stayed under; null when none was measured.
    peak_mib: Option<u64>,
    /// It takes no slot and waits for none.
    light: bool,
    /// Runs start at once on this machine, and evenkeel only records.
    shadow: bool,
    /// When it would start, 0 at once; null when nothing says.
    starts_in_s: Option<u64>,
    /// What it would wait for.
    #[serde(skip_serializing_if = "Option::is_none")]
    waits_for: Option<String>,
}

impl Doc {
    fn of(asked: &Asked, snap: &Snapshot) -> Doc {
        let (req, stats) = (&asked.request, &asked.stats);
        let starts = match snap.shadow {
            true => Some(Duration::ZERO),
            false => snap.starts_in(req),
        };
        Doc {
            schema: ESTIMATE_SCHEMA,
            label: label_text(req.label.as_bytes()),
            runs: stats.runs,
            ran_s: Some(req.typical_s).filter(|&s| s > 0),
            by_model: asked.by_model,
            usual_s: runstats::median_of(stats.window.iter().map(|r| r.ran_s))
                .map(|s| s.ceil() as u64),
            peak_mib: runstats::peak_need_of(stats).map(|m| m.0),
            light: req.light,
            shadow: snap.shadow,
            starts_in_s: starts.map(|d| d.as_secs()),
            waits_for: (starts != Some(Duration::ZERO)).then(|| waits_for(req, snap)),
        }
    }

    fn human(&self, snap: &Snapshot) -> String {
        let time = |s: u64| match s {
            0..=90 => duration_text(Duration::from_secs(s)),
            _ => about_text(Duration::from_secs(s)),
        };
        let ran = match (self.ran_s.map(time), self.usual_s.map(time)) {
            (None, _) => "not known yet".into(),
            (Some(most), Some(usual)) if !self.by_model && usual != most => {
                format!("usually {usual}; 9 of 10 runs take no longer than {most}")
            }
            (Some(ran), _) => format!("about {ran}"),
        };
        let peak = match self.peak_mib {
            Some(m) => format!("{}, which 9 of 10 runs stay under", format_mib(Mib(m))),
            None => "not measured yet".into(),
        };
        let mut lines = vec![
            (
                "label",
                format!("{}, {} recorded", self.label, count(self.runs, "run")),
            ),
            ("run time", ran),
            ("memory", peak),
        ];
        if matches!(snap.rule, Rule::Slots(_)) {
            let slot = match self.light {
                true => "light: it takes none and waits for none",
                false => "it takes one",
            };
            lines.push(("slot", slot.into()));
        }
        let start = match (self.shadow, self.starts_in_s) {
            (true, _) => "at once: this machine only records (evenkeel mode shadow)".into(),
            (_, Some(0)) => "at once".into(),
            (_, Some(s)) => format!("in about {}", about_text(Duration::from_secs(s))),
            (_, None) => "nobody can say when".into(),
        };
        let start = match &self.waits_for {
            Some(why) => format!("{start}: {why}"),
            None => start,
        };
        lines.push(("start", start));
        let lines = lines.iter().map(|(key, text)| format!("{key:<8}  {text}"));
        lines.collect::<Vec<_>>().join("\n")
    }
}

/// What the run of `req` would wait for on `snap`, and who holds it.
fn waits_for(req: &Request, snap: &Snapshot) -> String {
    let quiet = quiet_labels(snap);
    if !quiet.is_empty() {
        return format!("a quiet window is open until {quiet}");
    }
    let now = snap.now.wall;
    if let Some((lock, h)) = snap.lock_holder(&req.locks) {
        let (label, pid) = (label_text(h.label.as_bytes()), h.pid.get());
        let held = duration_text(since(now, h.start_ns));
        return format!("{label} pid {pid} has the lock {lock} ({held})");
    }
    let waiting = snap.tickets.iter().filter(|t| t.position != 0).count();
    let ahead = match waiting {
        0 => String::new(),
        n => format!("; {} in the queue already", count(n, "run")),
    };
    let what = slots_text(snap).unwrap_or_else(|| "not enough memory is free".into());
    format!("{what}{ahead}{}", holders_text(&holding(snap), now))
}
