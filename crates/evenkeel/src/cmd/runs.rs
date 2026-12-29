//! `evenkeel runs [--label L] [--last N] [--json]`: the latest recorded runs, the newest first, and
//! why the slow ones were slow.

use std::cmp::Reverse;
use std::time::Duration;

use evenkeel_core::config::{self, Paths};
use evenkeel_core::slow::{Runs, Slow};
use evenkeel_core::spec::{Mib, WallNs, format_mib};
use evenkeel_core::store::Store;
use evenkeel_core::store::runlog::RunRecord;
use serde::Serialize;

use super::stats::{json, read_run_log};
use crate::cli::RunsOpts;
use crate::exit::{ExitStatus, Io};
use crate::slow::{live, machine, times, why};
use crate::support::{RealClock, problem, said, since};
use crate::text::{count, duration_text, label_text};

/// The version of the `runs --json` document.
const RUNS_SCHEMA: u32 = 1;

/// Exits 1 when the state directory or the run log cannot be read.
pub fn run(opts: &RunsOpts, io: &mut Io) -> ExitStatus {
    let paths = match config::paths() {
        Ok(paths) => paths,
        Err(e) => return problem(io, "runs", &format!("state directory: {}", e.text())),
    };
    run_in(&paths, opts, RealClock.now().wall, io)
}

fn run_in(paths: &Paths, opts: &RunsOpts, now: WallNs, io: &mut Io) -> ExitStatus {
    let log = match read_run_log(paths) {
        Ok((log, _)) => log,
        Err(e) => return problem(io, "runs", &e.text()),
    };
    let store = Store::open_read_only(&paths.state_dir).ok().flatten();
    let past = Runs::new(
        &log,
        store.as_ref().map(live).unwrap_or_default(),
        machine(),
    );
    let of = |r: &&RunRecord| opts.label.as_ref().is_none_or(|l| r.label == *l);
    let mut latest: Vec<&RunRecord> = log.iter().filter(of).collect();
    latest.sort_by_key(|r| Reverse(ended(r)));
    latest.truncate(usize::try_from(opts.last).unwrap_or(usize::MAX));
    let shown = latest.into_iter().map(|r| Shown {
        time_ns: r.time_ns.0,
        label: label_text(r.label.as_bytes()),
        waited_s: r.waited_in_all_s(),
        ran_s: r.ran_s,
        exit: r.exit,
        peak_mib: r.mem_peak_kib.map(|k| k.0.div_ceil(1024)),
        light: r.ctx.light,
        would: r.ctx.would.clone(),
        stopped: r.stops > 0,
        slow: past.why(r).filter(|_| r.stops == 0),
        ended: ended(r),
    });
    let shown: Vec<Shown> = shown.collect();
    match opts.json {
        true => said(
            io,
            &json(&Doc {
                schema: RUNS_SCHEMA,
                runs: &shown,
            }),
        ),
        false => said(io, &human(&shown, now)),
    }
}

/// When the run of `r` ended.
fn ended(r: &RunRecord) -> WallNs {
    let took = Duration::try_from_secs_f64(r.waited_s + r.ran_s).unwrap_or_default();
    let took = i64::try_from(took.as_nanos()).unwrap_or(i64::MAX);
    WallNs(r.time_ns.0.saturating_add(took))
}

#[derive(Serialize)]
struct Doc<'a> {
    schema: u32,
    runs: &'a [Shown],
}

/// One attempt as it is shown.
#[derive(Serialize)]
struct Shown {
    /// When it was asked for.
    time_ns: i64,
    label: String,
    /// Here and in the queue it came from.
    waited_s: f64,
    ran_s: f64,
    exit: i32,
    peak_mib: Option<u64>,
    /// It took no slot.
    light: bool,
    /// In shadow, what the queue would have done with it at its start.
    #[serde(skip_serializing_if = "Option::is_none")]
    would: Option<String>,
    /// It was stopped for its memory.
    stopped: bool,
    /// Why it was slow; null when it was not, or when nothing says what is usual.
    slow: Option<Slow>,
    #[serde(skip)]
    ended: WallNs,
}

fn human(shown: &[Shown], now: WallNs) -> String {
    let secs = |s: f64| duration_text(Duration::try_from_secs_f64(s).unwrap_or_default());
    let one = |r: &Shown| {
        let mut text = format!(
            "{}  ran {}, waited {}, exit {}",
            r.label,
            secs(r.ran_s),
            secs(r.waited_s),
            r.exit
        );
        if let Some(peak) = r.peak_mib {
            text += &format!(", peak {}", format_mib(Mib(peak)));
        }
        text += &format!(", ended {} ago", duration_text(since(now, r.ended)));
        if r.stopped {
            text += "; stopped for memory";
        }
        match &r.slow {
            Some(slow) => format!("{text}\n  slow: {}; {}", times(slow), why(slow)),
            None => text,
        }
    };
    if shown.is_empty() {
        return "no run recorded".into();
    }
    let slow = shown.iter().filter(|r| r.slow.is_some()).count();
    let each: Vec<String> = shown.iter().map(one).collect();
    let head = format!("the latest {}, {slow} slow", count(shown.len(), "run"));
    format!("{head}\n{}", each.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::stats::tests::Scratch;
    use crate::exit::tests::captured;

    /// The latest runs come newest first by their end, those of one label alone when one is given,
    /// and a slow one says why. The wait in the queue a run came from is part of its wait and moves
    /// nothing else. Mutations: sort by the start; drop the label's filter; leave the other queue out.
    #[test]
    fn the_latest_runs_and_why_they_were_slow() {
        let s = Scratch::new(None);
        let minute = |m: i64| 1_790_000_000_000_000_000 + m * 60_000_000_000;
        let line = |at: i64, label: &str, ran_s: u32, exit: i32| {
            format!(
                r#"{{"time_ns":{},"label":"{label}","waited_s":5,"ran_s":{ran_s},"mem_peak_kib":2097152,"exit":{exit},"fail_open":"","words":[7],"cpu_s":30}}"#,
                minute(at)
            )
        };
        let log = [
            line(0, "gate", 60, 0),
            line(2, "gate", 60, 0),
            line(4, "gate", 60, 0),
            line(6, "gate", 600, 1),
            line(7, "lint", 10, 0).replace("}", r#","queued_s":175}"#),
        ];
        s.write("log/runs.jsonl", (log.join("\n") + "\n").as_bytes());
        let said = |label: Option<&str>, last, json| {
            let (mut io, out, _) = captured();
            let label = label.map(|l| evenkeel_core::spec::Label::new(l.into()).unwrap());
            let opts = RunsOpts { label, last, json };
            let code = run_in(&s.paths(), &opts, WallNs(minute(20)), &mut io).code();
            assert_eq!(code, 0);
            out.text()
        };
        let want = "\
the latest 2 runs, 1 slow
gate  ran 10m00s, waited 5s, exit 1, peak 2 GiB, ended 3m55s ago
  slow: it took 10m00s, usually 1m00s (the middle of 3 runs like it); nothing recorded explains it: \
it used no more CPU time than usual, so it waited for something else, such as the disk, the network \
or another program's lock
lint  ran 10s, waited 3m00s, exit 0, peak 2 GiB, ended 12m45s ago
";
        assert_eq!(said(None, 2, false), want);
        assert!(said(Some("lint"), 9, false).starts_with("the latest 1 run, 0 slow\nlint"));
        assert_eq!(said(Some("none"), 9, false), "no run recorded\n");
        let doc: serde_json::Value = serde_json::from_str(&said(None, 1, true)).unwrap();
        assert_eq!(doc["runs"][0]["slow"]["usual_s"], 60);
        assert_eq!(doc["runs"][0]["slow"]["causes"], serde_json::json!([]));
    }
}
