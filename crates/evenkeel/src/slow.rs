//! What evenkeel says of a slow run: at its end, in `report` and to whoever asks for the latest runs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use evenkeel_core::slow::{Cause, MORE_S, Machine, Runs, Slow};
use evenkeel_core::store::Store;
use evenkeel_core::store::runlog::RunRecord;

use crate::exit::Io;
use crate::text::{count, duration_text, escaped, label_text};

/// A `deps` folder of Cargo's with so many files makes every start of a new program in it slow: one
/// with 510,000 took 30 to 130 s each time.
const BLOATED: u64 = 100_000;

/// The machine the run log's figures were taken on, this one.
pub fn machine() -> Machine {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    Machine {
        cpus: cpus as f64,
        // Without the size of a page no figure of memory explains anything.
        page_kib: evenkeel_sys::host::page_kib().map_or(0.0, |k| k as f64),
    }
}

/// When the heavy runs that still go on in `store` started, in seconds.
pub fn live(store: &Store) -> Vec<f64> {
    let holds = store.live_holds_unlocked().unwrap_or_default();
    let bodies = holds.iter().filter_map(|h| h.body.as_ref());
    let heavy = bodies.filter(|b| !b.light);
    heavy.map(|b| b.start_ns.0 as f64 / 1e9).collect()
}

/// Says on `io` why the run of `r`, just recorded in `store`, was slow, when it was, and after any long
/// run that its build folder is overfull: that comes about so slowly that no run stands out by it. A
/// run stopped for its memory has lines of its own.
pub fn tell(io: &mut Io, store: &Store, r: &RunRecord) {
    let dir = std::env::current_dir().ok();
    tell_in(io, store, r, (dir.as_deref(), BLOATED));
}

fn tell_in(io: &mut Io, store: &Store, r: &RunRecord, (dir, bloated): (Option<&Path>, u64)) {
    if r.ran_s < MORE_S || r.stops > 0 {
        return;
    }
    let slow = || {
        let (log, _) = store.read_runs().ok()?;
        let slow = Runs::new(&log, live(store), machine()).why(r)?;
        let label = label_text(r.label.as_bytes());
        Some(format!(
            "{label} was slow: {}; {}",
            times(&slow),
            why(&slow)
        ))
    };
    let full = dir.and_then(|d| overfull(d, bloated)).map(|(deps, files)| {
        let deps = escaped(deps.as_os_str().as_encoded_bytes());
        format!(
            "{deps} holds {files} files, which slows every start of a new program in it: cargo clean \
             empties it"
        )
    });
    let said: Vec<String> = slow().into_iter().chain(full).collect();
    if !said.is_empty() {
        let _ = io.err(&format!("evenkeel: {}", said.join("; ")));
    }
}

fn secs(s: f64) -> String {
    duration_text(Duration::from_secs_f64(s.max(0.0)))
}

/// `it took 12m40s, usually 3m05s (the middle of 10 runs like it)`.
pub fn times(s: &Slow) -> String {
    let (ran, usual, like) = (secs(s.ran_s), secs(s.usual_s), count(s.like, "run"));
    format!("it took {ran}, usually {usual} (the middle of {like} like it)")
}

/// Every cause of `s` in words, or what its record says when it shows none.
pub fn why(s: &Slow) -> String {
    let each: Vec<String> = s.causes.iter().map(cause).collect();
    match (each.is_empty(), s.cpu_known) {
        (false, _) => each.join("; "),
        (true, true) => "nothing recorded explains it: it used no more CPU time than usual, so it \
                         waited for something else, such as the disk, the network or another \
                         program's lock"
            .into(),
        (true, false) => "its record does not say why".into(),
    }
}

fn cause(c: &Cause) -> String {
    match c {
        Cause::MoreWork(f) => {
            let (now, usual) = (secs(f.now), secs(f.usual));
            format!("it had more to do: {now} of CPU time, usually {usual}")
        }
        Cause::HeavyRuns(f) => format!(
            "{:.1} heavy runs went on beside it on average, usually {:.1}",
            f.now, f.usual
        ),
        Cause::OtherWork(f) => format!(
            "other programs kept {:.1} cores busy, usually {:.1}",
            f.now, f.usual
        ),
        Cause::MemoryShort(f) => format!(
            "the machine was short of memory: {:.0} MiB a second came back from compressed memory \
             and swap, usually {:.0}",
            f.now, f.usual
        ),
    }
}

/// The fullest `deps` folder of the build folder that a command in `dir` uses, and about how many
/// files it holds, when these are `from` or more. The build folder is Cargo's `target` in `dir` or
/// above it, no higher than the repository.
fn overfull(dir: &Path, from: u64) -> Option<(PathBuf, u64)> {
    let above = dir.ancestors().map(|d| (d.join("target"), d.join(".git")));
    for (target, git) in above {
        if target.is_dir() {
            let deps = ["debug", "release"].map(|p| target.join(p).join("deps"));
            let full = deps.into_iter().filter_map(|d| Some((entries(&d)?, d)));
            return full.max().filter(|f| f.0 >= from).map(|(n, d)| (d, n));
        }
        if git.exists() {
            break;
        }
    }
    None
}

/// How many entries the folder `dir` has, read off its size: APFS gives 32 bytes to each. Listing
/// half a million would take seconds. Other systems' sizes say nothing of the kind.
fn entries(dir: &Path) -> Option<u64> {
    let size = std::fs::metadata(dir).ok()?.len();
    cfg!(target_os = "macos").then_some(size / 32)
}

#[cfg(test)]
mod tests {
    use evenkeel_core::slow::Beside;

    use super::*;
    use crate::cmd::stats::tests::Scratch;
    use crate::exit::tests::captured;

    /// A slow run's line names its times and every cause, or says that its record shows none.
    /// Mutation: leave the usual figure out.
    #[test]
    fn what_a_slow_run_is_told() {
        let of = |now, usual| Beside { now, usual };
        let mut s = Slow {
            ran_s: 760.4,
            usual_s: 185.0,
            like: 10,
            causes: vec![
                Cause::MoreWork(of(1500.0, 300.0)),
                Cause::HeavyRuns(of(2.14, 0.4)),
                Cause::OtherWork(of(8.96, 0.25)),
                Cause::MemoryShort(of(640.6, 15.2)),
            ],
            cpu_known: true,
        };
        assert_eq!(
            times(&s),
            "it took 12m40s, usually 3m05s (the middle of 10 runs like it)"
        );
        assert_eq!(
            why(&s),
            "it had more to do: 25m00s of CPU time, usually 5m00s; 2.1 heavy runs went on beside it \
             on average, usually 0.4; other programs kept 9.0 cores busy, usually 0.2; the machine \
             was short of memory: 641 MiB a second came back from compressed memory and swap, \
             usually 15"
        );
        s.causes.clear();
        assert!(why(&s).starts_with("nothing recorded explains it: it used no more CPU time"));
        s.cpu_known = false;
        assert_eq!(why(&s), "its record does not say why");
    }

    /// The line at a slow run's end; one of about its usual length and one stopped for its memory end
    /// without. Mutation: tell of a stopped run.
    #[test]
    fn the_line_at_the_end_of_a_slow_run() {
        let s = Scratch::new(None);
        let line = |minute: i64, ran_s: u32| {
            let time_ns = 1_790_000_000_000_000_000 + minute * 60_000_000_000;
            format!(
                r#"{{"time_ns":{time_ns},"label":"gate","waited_s":0,"ran_s":{ran_s},"exit":0,"fail_open":"","words":[7],"cpu_s":30}}"#
            )
        };
        let log = [
            line(0, 60),
            line(2, 60),
            line(4, 61),
            line(6, 400),
            line(20, 90),
        ];
        s.write("log/runs.jsonl", (log.join("\n") + "\n").as_bytes());
        s.write("FORMAT", b"evenkeel-protocol 8\n");
        let store = Store::open_read_only(&s.0).ok().flatten().unwrap();
        let (log, skipped) = store.read_runs().ok().unwrap();
        assert_eq!((log.len(), skipped), (5, 0));
        let said = |r: &RunRecord| {
            let (mut io, _, err) = captured();
            tell(&mut io, &store, r);
            err.text()
        };
        let want = "evenkeel: gate was slow: it took 6m40s, usually 1m00s (the middle of 3 runs like \
                    it); nothing recorded explains it: ";
        let got = said(&log[3]);
        assert!(got.starts_with(want), "{got}");
        assert_eq!(said(&log[4]), "");
        let stopped = RunRecord {
            stops: 1,
            ..log[3].clone()
        };
        assert_eq!(said(&stopped), "");
    }

    /// An overfull build folder is told after every long run, in the line of a slow one or in one of its
    /// own, and after no short one. Mutation: only after a slow run.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_overfull_build_folder_is_told() {
        let s = Scratch::new(None);
        s.write("FORMAT", b"evenkeel-protocol 8\n");
        let line = |minute: i64, ran_s: u32| {
            let time_ns = 1_790_000_000_000_000_000 + minute * 60_000_000_000;
            format!(
                r#"{{"time_ns":{time_ns},"label":"gate","waited_s":0,"ran_s":{ran_s},"exit":0,"fail_open":"","words":[7]}}"#
            ) + "\n"
        };
        let log = line(0, 130) + &line(3, 130) + &line(6, 130) + &line(9, 131) + &line(20, 600);
        s.write("log/runs.jsonl", log.as_bytes());
        for i in 0..40 {
            s.write(&format!("app/target/debug/deps/lib{i}.o"), b"");
        }
        let store = Store::open_read_only(&s.0).ok().flatten().unwrap();
        let (log, _) = store.read_runs().ok().unwrap();
        let said = |r: &RunRecord| {
            let (mut io, _, err) = captured();
            tell_in(&mut io, &store, r, (Some(&s.0.join("app")), 40));
            err.text()
        };
        let deps = s.0.join("app/target/debug/deps");
        let holds = format!("{} holds ", deps.display());
        assert!(said(&log[3]).starts_with(&format!("evenkeel: {holds}")));
        let slow = said(&log[4]);
        assert!(slow.starts_with("evenkeel: gate was slow: ") && slow.contains(&holds));
        let short = RunRecord {
            ran_s: 119.0,
            ..log[3].clone()
        };
        assert_eq!(said(&short), "");
    }

    /// The build folder is looked for from the command's folder up to its repository and no
    /// further, and a folder's entries are read off its size. Mutations: look above the
    /// repository; count 64 bytes to an entry.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_overfull_build_folder() {
        let root = Scratch::new(None);
        for i in 0..300 {
            root.write(&format!("target/debug/deps/lib{i}.rlib"), b"");
        }
        let n = entries(&root.0.join("target/debug/deps")).unwrap_or(0);
        assert!((300..=304).contains(&n), "{n} entries");
        root.write("repo/crates/a/x", b"");
        let inner = root.0.join("repo/crates/a");
        assert_eq!(overfull(&inner, 300).map(|f| f.1), Some(n));
        assert_eq!(overfull(&inner, 400), None);
        root.write("repo/.git/HEAD", b"");
        assert_eq!(overfull(&inner, 300), None);
    }
}
