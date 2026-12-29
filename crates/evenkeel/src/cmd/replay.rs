//! `evenkeel replay [--json]`: what other rules of the queue would have made of the recorded runs, and
//! whether one of them is worth a change.

use std::time::Duration;

use evenkeel_core::config::{self, Config, Paths, Rule};
use evenkeel_core::errors::StateError;
use evenkeel_core::replay::{LONG_S, Machine, Outcome, Range, Replay, Way, replay};
use evenkeel_core::store::runlog::RunRecord;
use serde::Serialize;

use super::report::table;
use super::stats::{json, read_run_log};
use crate::exit::{ExitStatus, Io};
use crate::support::{problem, said};
use crate::text::{count, duration_text};

/// The version of the `replay --json` document.
const REPLAY_SCHEMA: u32 = 1;
/// So many long runs are enough to choose a rule by.
const ENOUGH: usize = 200;
/// A rule is worth a change when it gives a long run's result sooner by this part.
const WORTH: f64 = 0.05;
/// Exits 1 when the state directory, the run log or the configuration cannot be read.
pub fn run(as_json: bool, io: &mut Io) -> ExitStatus {
    let paths = match config::paths() {
        Ok(paths) => paths,
        Err(e) => return problem(io, "replay", &format!("state directory: {}", e.text())),
    };
    match read(&paths) {
        Ok((runs, m, rule)) => match (replay(&runs, &m, rule), as_json) {
            (None, false) => said(io, "no run of 2 min or more is recorded yet"),
            (None, true) => said(io, &json(&Doc::empty())),
            (Some(r), false) => said(io, &human(&r)),
            (Some(r), true) => said(io, &json(&Doc::of(&r))),
        },
        Err(e) => problem(io, "replay", &e.text()),
    }
}

fn read(paths: &Paths) -> Result<(Vec<RunRecord>, Machine, Rule), StateError> {
    let (runs, _) = read_run_log(paths)?;
    let cfg: Config = config::read(paths)?;
    let total = config::machine()?.total;
    let cpus = std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64);
    let reserve = cfg.kept(total);
    let m = Machine {
        cpus,
        total,
        reserve,
    };
    Ok((runs, m, cfg.rule))
}

/// What the replay says to do, for a person.
fn verdict(r: &Replay) -> String {
    if r.long < ENOUGH {
        return format!(
            "too few long runs to choose a rule by: {} of {ENOUGH}",
            r.long
        );
    }
    let part = 100.0 * WORTH;
    match (best(r), r.ways.first()) {
        (Some((way, o)), Some((_, now))) => format!(
            "\"{}\" gives a long run's result {:.0}% sooner than the rule in force",
            way.name(),
            100.0 * sooner(&o.likely, &now.likely)
        ),
        _ => format!(
            "keep the rule in force: none gives a long run's result {part:.0}% sooner, however much \
             runs slow each other, without holding more memory"
        ),
    }
}

/// The rule worth a change: its results come sooner by [`WORTH`] at the likely slowdown and no later
/// at either bound, and it holds more than half of the memory for no longer. An order nobody can
/// know is none.
fn best(r: &Replay) -> Option<&(Way, Range<Outcome>)> {
    let now = &r.ways.first()?.1;
    let worth = |(way, o): &&(Way, Range<Outcome>)| {
        !way.shortest
            && sooner(&o.likely, &now.likely) >= WORTH
            && sooner(&o.low, &now.low) >= 0.0
            && sooner(&o.high, &now.high) >= 0.0
            && o.likely.over_s <= now.likely.over_s * (1.0 + WORTH) + 60.0
    };
    let by_result = |a: &&(Way, Range<Outcome>), b: &&(Way, Range<Outcome>)| {
        a.1.likely.result_s.total_cmp(&b.1.likely.result_s)
    };
    r.ways.iter().filter(worth).min_by(by_result)
}

/// How much later results come by `o` than by `now`: at the likely slowdown, then the least and the
/// most over the slowdowns the records leave possible.
fn change(o: &Range<Outcome>, now: &Range<Outcome>) -> String {
    let later = |a: &Outcome, b: &Outcome| -100.0 * sooner(a, b);
    let likely = later(&o.likely, &now.likely);
    let bounds = [later(&o.low, &now.low), later(&o.high, &now.high), likely];
    let least = bounds.into_iter().fold(f64::INFINITY, f64::min);
    let most = bounds.into_iter().fold(f64::NEG_INFINITY, f64::max);
    // A change that rounds to nothing has no sign.
    let text = |c: f64| match c.round() {
        0.0 => "0%".to_owned(),
        c => format!("{c:+.0}%"),
    };
    format!("{} ({} to {})", text(likely), text(least), text(most))
}

fn sooner(o: &Outcome, than: &Outcome) -> f64 {
    1.0 - o.result_s / than.result_s.max(1e-9)
}

fn human(r: &Replay) -> String {
    let secs = |s: f64| duration_text(Duration::try_from_secs_f64(s).unwrap_or_default());
    let days = (r.span_s / 86400.0).ceil().max(1.0);
    let left_out = match r.left_out {
        0 => String::new(),
        n => format!("; {n} left out, which say no memory or CPU time"),
    };
    let times = |r: &Range<f64>| format!("{:.1}x ({:.1}x to {:.1}x)", r.likely, r.low, r.high);
    let why = match r.explained {
        Some(e) => format!(
            "neighbours explain {:.0}% of the difference between runs of one command ({})",
            100.0 * e,
            count(r.fitted, "run")
        ),
        None => "no record says so yet: these are the figures assumed".into(),
    };
    let mut b = format!(
        "{} over {days:.0} d: {} took {} or more, {} under 30s{left_out}\n\
         a long run beside one like it takes {} as long, beside two {}\n{why}\n\n",
        count(r.runs, "run"),
        r.long,
        secs(LONG_S),
        r.short,
        times(&r.pair),
        times(&r.three),
    );
    let row = |name: String, o: &Outcome, against: String| {
        let rest = [o.result_p90_s, o.short_wait_s, o.over_s].map(secs);
        [vec![name, secs(o.result_s), against], rest.to_vec()].concat()
    };
    let head = [
        "rule",
        "a long run's result",
        "against the rule in force",
        "one in ten over",
        "a short run's wait",
        "memory over half",
    ];
    let mut rows = vec![
        head.map(String::from).to_vec(),
        row("as recorded".into(), &r.recorded, String::new()),
    ];
    for (i, (way, o)) in r.ways.iter().enumerate() {
        let mark = match (i, way.shortest) {
            (0, _) => " (in force)",
            (_, true) => " *",
            _ => "",
        };
        let against = r.ways.first().filter(|_| i > 0);
        let against = against.map_or(String::new(), |(_, now)| change(o, now));
        rows.push(row(format!("{}{mark}", way.name()), &o.likely, against));
    }
    b += &table(&rows);
    b += "* if every length were known in advance: the most an order can gain\n\n";
    b + &verdict(r)
}

/// The replay as `--json` writes it.
#[derive(Serialize)]
struct Doc {
    schema: u32,
    runs: usize,
    long: usize,
    short: usize,
    left_out: usize,
    span_s: f64,
    /// How many times as long a long run takes beside one like it and beside two: the least the
    /// records leave possible, the likely figure and the most.
    slowdown: [[f64; 3]; 2],
    fitted_runs: usize,
    explained: Option<f64>,
    enough: bool,
    recorded: Option<Row>,
    rules: Vec<Row>,
    /// The rule worth a change, if one is.
    better: Option<String>,
}

#[derive(Serialize)]
struct Row {
    name: String,
    in_force: bool,
    /// It needs what nobody knows beforehand.
    ideal: bool,
    result_s: f64,
    /// The same if runs slow each other as little, or as much, as the records leave possible.
    result_bounds_s: Option<[f64; 2]>,
    result_p90_s: f64,
    short_wait_s: f64,
    memory_over_s: f64,
}

impl Row {
    fn of(name: String, in_force: bool, ideal: bool, o: &Outcome) -> Row {
        Row {
            name,
            in_force,
            ideal,
            result_s: o.result_s,
            result_bounds_s: None,
            result_p90_s: o.result_p90_s,
            short_wait_s: o.short_wait_s,
            memory_over_s: o.over_s,
        }
    }
}

impl Doc {
    fn empty() -> Doc {
        Doc {
            schema: REPLAY_SCHEMA,
            runs: 0,
            long: 0,
            short: 0,
            left_out: 0,
            span_s: 0.0,
            slowdown: [[1.0; 3]; 2],
            fitted_runs: 0,
            explained: None,
            enough: false,
            recorded: None,
            rules: Vec::new(),
            better: None,
        }
    }

    fn of(r: &Replay) -> Doc {
        let range = |r: &Range<f64>| [r.low, r.likely, r.high];
        let enough = r.long >= ENOUGH;
        let row = |(i, (way, o)): (usize, &(Way, Range<Outcome>))| Row {
            result_bounds_s: Some([o.low.result_s, o.high.result_s]),
            ..Row::of(way.name(), i == 0, way.shortest, &o.likely)
        };
        Doc {
            schema: REPLAY_SCHEMA,
            runs: r.runs,
            long: r.long,
            short: r.short,
            left_out: r.left_out,
            span_s: r.span_s,
            slowdown: [range(&r.pair), range(&r.three)],
            fitted_runs: r.fitted,
            explained: r.explained,
            enough,
            recorded: Some(Row::of("as recorded".into(), false, false, &r.recorded)),
            rules: r.ways.iter().enumerate().map(row).collect(),
            better: best(r).filter(|_| enough).map(|w| w.0.name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evenkeel_core::config::Slots;

    fn outcome(result_s: f64, over_s: f64) -> Outcome {
        Outcome {
            result_s,
            result_p90_s: 2.0 * result_s,
            short_wait_s: 1.0,
            over_s,
        }
    }

    fn way(heavy: u32, guard: bool, shortest: bool) -> Way {
        let small = false;
        let rule = Rule::Slots(Slots {
            heavy,
            guard,
            small,
        });
        Way { rule, shortest }
    }

    /// A replay of 300 long runs where the rule in force gives a result in 600 s and holds the memory
    /// over half for 1000 s, and one with `guard` gives `results` at the gentlest, the likely and the
    /// steepest slowdown and holds it for `over_s`.
    fn replayed(results: [f64; 3], over_s: f64) -> Replay {
        let at = |[low, likely, high]: [f64; 3], over_s| Range {
            low: outcome(low, over_s),
            likely: outcome(likely, over_s),
            high: outcome(high, over_s),
        };
        let times = Range {
            low: 1.2,
            likely: 1.5,
            high: 1.8,
        };
        Replay {
            runs: 1000,
            long: 300,
            short: 500,
            left_out: 2,
            span_s: 3.5 * 86400.0,
            pair: times,
            three: times,
            fitted: 120,
            explained: Some(0.31),
            recorded: outcome(610.0, 990.0),
            ways: vec![
                (way(2, false, false), at([600.0; 3], 1000.0)),
                (way(2, true, false), at(results, over_s)),
                (way(2, false, true), at([300.0; 3], 0.0)),
            ],
        }
    }

    /// A rule is worth a change when it is 5% sooner at the likely slowdown, no later at either
    /// bound, and holds no more memory; an order nobody can know never is, and too few runs decide
    /// nothing. Mutations: judge by the likely slowdown alone; leave the memory out.
    #[test]
    fn what_is_worth_a_change() {
        let better = |r: &Replay| best(r).map(|w| w.0.name());
        let guard = || Some("slots 2, guard".to_owned());
        for (results, over_s, want) in [
            ([590.0, 560.0, 500.0], 1000.0, guard()),
            ([590.0, 575.0, 500.0], 1000.0, None),
            ([610.0, 560.0, 500.0], 1000.0, None),
            ([590.0, 560.0, 601.0], 1000.0, None),
            ([590.0, 560.0, 500.0], 1200.0, None),
        ] {
            assert_eq!(
                better(&replayed(results, over_s)),
                want,
                "{results:?} {over_s}"
            );
        }
        let mut few = replayed([500.0; 3], 0.0);
        few.long = 199;
        assert_eq!(
            verdict(&few),
            "too few long runs to choose a rule by: 199 of 200"
        );
        assert!(Doc::of(&few).better.is_none());
    }

    /// Mutation: leave the sign off a change, or print the bounds in the order of the slowdowns.
    #[test]
    fn what_a_person_reads() {
        let want = "\
1000 runs over 4 d: 300 took 2m00s or more, 500 under 30s; 2 left out, which say no memory or CPU time
a long run beside one like it takes 1.5x (1.2x to 1.8x) as long, beside two 1.5x (1.2x to 1.8x)
neighbours explain 31% of the difference between runs of one command (120 runs)

rule                       a long run's result  against the rule in force  one in ten over  a short run's wait  memory over half
as recorded                10m10s                                          20m20s           1s                  16m30s
slots 2 (in force)         10m00s                                          20m00s           1s                  16m40s
slots 2, guard             9m00s                -10% (-20% to 0%)          18m00s           1s                  8m20s
slots 2, shortest first *  5m00s                -50% (-50% to -50%)        10m00s           1s                  0s
* if every length were known in advance: the most an order can gain

\"slots 2, guard\" gives a long run's result 10% sooner than the rule in force";
        assert_eq!(human(&replayed([600.0, 540.0, 480.0], 500.0)), want);
    }
}
