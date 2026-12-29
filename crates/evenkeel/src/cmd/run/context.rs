//! What a run writes down for a model to learn from (`evenkeel_core::context`): the words of its
//! command and its worktree when it asks, the machine just before its command starts, and what the
//! machine did until the command ended.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use evenkeel_core::context::{Context, Key};
use evenkeel_core::memsample;
use evenkeel_core::spec::Request;
use evenkeel_core::store::Store;
use evenkeel_sys::host::{self, CpuTicks};

use super::tick::Measured;
use crate::launchers;

/// The context of one run, and the machine's counters as its command started.
#[derive(Default)]
pub struct Seen {
    ctx: Context,
    before: Option<Counters>,
}

/// The machine's cumulative counters.
struct Counters {
    decomp: u64,
    swapins: u64,
    cpu: Option<CpuTicks>,
}

impl Seen {
    /// The context of the run asking `req` for `argv` in the working directory, that waited
    /// `queued` elsewhere.
    pub fn new(store: &Store, req: &Request, argv: &[OsString], queued: Option<Duration>) -> Seen {
        let dir = std::env::current_dir().ok();
        let known = dir.zip(store.words_key());
        let command = known.map(|(dir, key)| command(&key, &dir, argv));
        let ctx = Context {
            queued_s: queued.map(|q| q.as_secs_f64()),
            light: req.light,
            locks: Some(req.locks.to_string()).filter(|l| !l.is_empty()),
            ..command.unwrap_or_default()
        };
        Seen { ctx, before: None }
    }

    /// What the queue would have done with a run in shadow.
    pub fn would(&mut self, what: &str) {
        self.ctx.would = Some(what.to_owned());
    }

    /// The command starts now, with `room` MiB by admission's count.
    pub fn started(&mut self, room: Option<i64>) {
        let host = memsample::read_host();
        self.ctx.room_mib = room;
        self.ctx.swap_mib = host.map(|h| h.swap_used.0);
        self.ctx.pressure = host::pressure_level().ok();
        self.ctx.load = host::load1_milli().ok().map(|l| f64::from(l) / 1000.0);
        self.before = counters();
    }

    /// The context once the command has ended, having used `cpu` by its reap, with what its ticks
    /// `measured`.
    pub fn ended(&self, cpu: Option<Duration>, measured: Option<&Measured>) -> Context {
        let mut ctx = self.ctx.clone();
        let ticks = measured.and_then(|m| m.cpu_ns).map(Duration::from_nanos);
        ctx.cpu_s = cpu.max(ticks).map(|d| d.as_secs_f64());
        let daemons = measured.map(|m| m.peak.daemons.0);
        ctx.daemon_peak_kib = daemons.filter(|k| *k > 0);
        if let Some((from, to)) = self.before.as_ref().zip(counters()) {
            ctx.decomp = Some(to.decomp.saturating_sub(from.decomp));
            ctx.swapins = Some(to.swapins.saturating_sub(from.swapins));
            ctx.busy = from.cpu.zip(to.cpu).and_then(|(a, b)| busy(a, b));
        }
        ctx
    }
}

/// What tells the command `argv` run in `dir` from others: its words, those of its launchers left out,
/// its form, and its worktree's path, all hashed. Outside a repository the directory is the last element
/// of its path, and there is no worktree.
pub fn command(key: &Key, dir: &Path, argv: &[OsString]) -> Context {
    let root = dir.ancestors().find(|d| d.join(".git").exists());
    let below = match root {
        Some(root) => dir.strip_prefix(root).ok().map(Path::as_os_str),
        None => dir.file_name(),
    };
    let argv = launchers::command(argv);
    Context {
        words: key.words(below.unwrap_or(OsStr::new("")), argv),
        form: Some(key.form(argv)),
        tree: root.map(|r| key.hash(r.as_os_str().as_bytes())),
        ..Context::default()
    }
}

fn counters() -> Option<Counters> {
    let host = memsample::read_host()?;
    Some(Counters {
        decomp: host.decomp,
        swapins: host.swap_ins,
        cpu: host::telemetry_readings().cpu_ticks,
    })
}

/// The share of the CPU time from `a` to `b` that was busy; `None` over no time.
fn busy(a: CpuTicks, b: CpuTicks) -> Option<f64> {
    let total = b.total.checked_sub(a.total).filter(|t| *t > 0)?;
    let busy = b.busy.saturating_sub(a.busy).min(total);
    Some((busy as f64 / total as f64 * 1e3).round() / 1e3)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two worktrees of one repository give one command the same words and tell the trees apart;
    /// the directory below the worktree is one of the words, and a time limit for the command is none.
    /// Mutations: hash the whole directory; hash the launchers.
    #[test]
    fn the_words_of_two_worktrees() {
        let dir = std::env::temp_dir().join(format!("evenkeel-words-{}", std::process::id()));
        for (tree, below) in [("one", "core/src"), ("two", "core/src"), ("two", "app")] {
            std::fs::create_dir_all(dir.join(tree).join(below)).unwrap();
            std::fs::write(dir.join(tree).join(".git"), "gitdir: elsewhere").unwrap();
        }
        let paths = evenkeel_core::store::Store::open(&dir.join("state"));
        let key = paths.ok().unwrap().words_key().unwrap();
        let argv = ["cargo", "test"].map(OsString::from);
        let of = |at: &str| command(&key, &dir.join(at), &argv);
        let (one, two, app) = (of("one/core/src"), of("two/core/src"), of("two/app"));
        let out = command(&key, Path::new("/"), &argv);
        let timed = ["timeout", "-k", "5", "600", "cargo", "test"].map(OsString::from);
        let timed = command(&key, &dir.join("one/core/src"), &timed);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((one.words.len(), &one.words), (3, &two.words));
        assert_eq!(timed, one);
        assert!(one.tree.is_some() && one.tree != two.tree);
        let below = |c: &Context| c.words[1..].to_vec();
        assert!(app.words[0] != two.words[0] && below(&app) == below(&two));
        assert_eq!(
            (app.tree, app.form, out.form),
            (two.tree, two.form, two.form)
        );
        assert!(two.form.is_some() && out.tree.is_none());
    }

    /// Mutation: divide by the ticks since boot.
    #[test]
    fn the_busy_share_is_of_the_time_between() {
        let t = |busy, total| CpuTicks { busy, total };
        assert_eq!(busy(t(100, 1000), t(400, 1400)), Some(0.75));
        assert_eq!(busy(t(100, 1000), t(100, 1000)), None);
        assert_eq!(busy(t(100, 1000), t(90, 1100)), Some(0.0));
    }
}
