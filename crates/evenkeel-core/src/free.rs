//! What holds memory on this machine and could give it back: build daemons that nobody works with,
//! booted simulators, and the largest programs evenkeel did not start. It lists them and stops
//! nothing: evenkeel cannot know what a person still needs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use evenkeel_sys::proc::{self, ProcEntry, ProcTable};
use serde::Serialize;

use crate::daemons::{self, Kind};
use crate::memsample::{Kernel, children, descendants, name};
use crate::spec::Mib;

/// How long a daemon is watched, and the share of a core it may use meanwhile and still be idle.
const WATCHED: Duration = Duration::from_millis(300);
const IDLE_CORES: f64 = 0.05;
/// What a program holds to be a large one.
pub const LARGE: Mib = Mib(512);
/// The program every booted simulator's processes run below.
const SIMULATOR: &[u8] = b"launchd_sim";
/// What the program of an Android emulator starts with.
const EMULATOR: &[u8] = b"qemu-system-";

/// Something that holds memory, with every process below it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Holder {
    #[serde(flatten)]
    pub what: What,
    /// Its footprint: memory that is compressed or swapped out counts as well.
    #[serde(rename = "memory_mib")]
    pub memory: Mib,
    /// Its first process, and how long that has run.
    pub pid: i32,
    pub up_s: u64,
    pub processes: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "what", content = "name")]
pub enum What {
    /// A build daemon that nobody works with.
    IdleDaemon(Kind),
    /// A booted simulator of Apple's, by its device's id.
    Simulator(String),
    /// A running Android emulator.
    Emulator,
    /// Another program, an app with all of its processes.
    Program(String),
}

/// What holds memory now: the idle daemons, then the simulators, then the emulators, then the other
/// programs that hold `least` or more, each kind's largest first. The processes of evenkeel's own
/// runs, `runs` with all below them, are left out. `devices` is the folder of the simulators'
/// devices. With a daemon to watch it takes a third of a second.
pub fn list(runs: &[i32], devices: Option<&Path>, least: Mib) -> io::Result<Vec<Holder>> {
    let mut table = ProcTable::new();
    let procs = table.refresh()?;
    let children = children(procs);
    let mut taken: HashSet<i32> = HashSet::new();
    for run in runs {
        taken.extend(descendants(*run, &children));
    }
    let mut found = Found {
        procs,
        now_ns: evenkeel_sys::host::wall_ns(),
        out: Vec::new(),
    };
    let mut kinds = HashMap::new();
    let mut ask = Kernel { kinds: &mut kinds };
    let idle = daemons::idle(procs, evenkeel_sys::fs::real_uid(), &mut ask);
    let used = |pids: &[i32]| pids.iter().filter_map(|&p| cpu_ns(p)).sum::<u64>();
    let before: Vec<u64> = idle.iter().map(|d| used(&d.pids)).collect();
    if !idle.is_empty() {
        std::thread::sleep(WATCHED);
    }
    let most = WATCHED.as_nanos() as f64 * IDLE_CORES;
    for (d, before) in idle.iter().zip(before) {
        let spent = used(&d.pids).saturating_sub(before);
        if !taken.contains(&d.pid) && spent as f64 <= most {
            taken.extend(&d.pids);
            found.add(What::IdleDaemon(d.kind), d.pid, &d.pids);
        }
    }
    let ids = devices.map(simulators).unwrap_or_default();
    let boots: Vec<&str> = ids.iter().map(|(_, boot)| boot.as_str()).collect();
    for p in procs.iter().filter(|p| !taken.contains(&p.pid)) {
        let what = match name(p) {
            SIMULATOR => {
                let at = proc::proc_arg_among(p.pid, &boots).ok().flatten();
                let id = at.and_then(|i| ids.get(i)).map(|(id, _)| id.clone());
                What::Simulator(id.unwrap_or_default())
            }
            n if n.starts_with(EMULATOR) => What::Emulator,
            _ => continue,
        };
        let pids = descendants(p.pid, &children);
        found.add(what, p.pid, &pids);
    }
    for h in &found.out {
        taken.extend(descendants(h.pid, &children));
    }
    // The rest by the app each belongs to, else one by one.
    let mut apps: BTreeMap<(String, i32), Vec<i32>> = BTreeMap::new();
    let mut path = vec![0; 4096];
    for p in procs.iter().filter(|p| !taken.contains(&p.pid)) {
        let Ok(Some(n)) = proc::proc_path(p.pid, &mut path) else {
            continue;
        };
        let file = Path::new(OsStr::from_bytes(path.get(..n).unwrap_or_default()));
        let key = match app(file) {
            Some(app) => (app, 0),
            None => (file_name(file), p.pid),
        };
        apps.entry(key).or_default().push(p.pid);
    }
    for ((name, _), pids) in apps {
        let first = pids.iter().min().copied().unwrap_or_default();
        found.add(What::Program(name), first, &pids);
    }
    let mut out = found.out;
    out.retain(|h| rank(&h.what) < 3 || h.memory >= least);
    out.sort_by_key(|h| (rank(&h.what), std::cmp::Reverse(h.memory)));
    Ok(out)
}

struct Found<'a> {
    procs: &'a [ProcEntry],
    now_ns: i64,
    out: Vec<Holder>,
}

impl Found<'_> {
    /// Adds the processes `pids`, `pid` first; none of which can be read is nothing.
    fn add(&mut self, what: What, pid: i32, pids: &[i32]) {
        let read = pids.iter().filter_map(|&p| proc::proc_usage(p).ok());
        let each: Vec<u64> = read.map(|u| u.footprint_kib).collect();
        if each.is_empty() {
            return;
        }
        let start = self.procs.iter().find(|p| p.pid == pid).map(|p| p.start_ns);
        let up_ns = self.now_ns.saturating_sub(start.unwrap_or(self.now_ns));
        self.out.push(Holder {
            what,
            memory: Mib(each.iter().sum::<u64>() >> 10),
            pid,
            up_s: u64::try_from(up_ns / 1_000_000_000).unwrap_or(0),
            processes: each.len(),
        });
    }
}

fn rank(what: &What) -> u8 {
    match what {
        What::IdleDaemon(_) => 0,
        What::Simulator(_) => 1,
        What::Emulator => 2,
        What::Program(_) => 3,
    }
}

fn cpu_ns(pid: i32) -> Option<u64> {
    let u = proc::proc_usage(pid).ok()?;
    Some(u.user_ns.saturating_add(u.sys_ns))
}

/// The devices in the folder `dir`: each one's id, and the file its simulator is started with, an
/// argument of that simulator's first process.
fn simulators(dir: &Path) -> Vec<(String, String)> {
    let read = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let id = |e: std::fs::DirEntry| e.file_name().into_string().ok();
    let of = |id: String| {
        let boot: PathBuf = dir.join(&id).join("data/var/run/launchd_bootstrap.plist");
        Some((id, boot.to_str()?.to_owned()))
    };
    read.filter_map(id).filter_map(of).collect()
}

/// The name of the outermost app that `file` lies in.
fn app(file: &Path) -> Option<String> {
    let mut parts = file.iter().filter_map(OsStr::to_str);
    parts.find_map(|p| Some(p.strip_suffix(".app")?.to_owned()))
}

fn file_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or(file.as_os_str());
    name.to_string_lossy().into_owned()
}

#[cfg(all(test, target_os = "macos"))]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    /// An app is the outermost bundle a program lies in, and a program outside of one goes by its
    /// file's name. Mutation: take the innermost bundle.
    #[test]
    fn whose_a_program_is() {
        let helper = "/Applications/Fire Fox.app/Contents/MacOS/helper.app/Contents/MacOS/helper";
        assert_eq!(app(Path::new(helper)).as_deref(), Some("Fire Fox"));
        let tool = Path::new("/usr/local/bin/tool");
        assert_eq!((app(tool), file_name(tool)), (None, "tool".to_owned()));
    }

    /// A program that holds much memory is listed with its size, and not when it is one of
    /// evenkeel's own runs, or below one. Mutation: leave out the runs' own processes alone.
    #[test]
    fn a_large_program_is_listed_unless_it_is_a_run() {
        // 64 MiB of memory it wrote to, and a sign that it has.
        let script = "$n = 64 << 20; $b = 'x' x $n; $| = 1; print qq(on\\n); <STDIN>";
        let mut child = Command::new("/usr/bin/perl")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        std::io::BufRead::read_line(&mut out, &mut line).unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let listed = |runs: &[i32]| {
            let all = list(runs, None, Mib(40)).unwrap();
            all.into_iter().find(|h| h.pid == pid)
        };
        let (free, run) = (
            listed(&[]),
            listed(&[i32::try_from(std::process::id()).unwrap()]),
        );
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(line, "on\n");
        assert_eq!(run, None);
        let free = free.unwrap();
        assert!((Mib(64)..Mib(200)).contains(&free.memory), "{free:?}");
        assert!(matches!(&free.what, What::Program(n) if n.starts_with("perl")));
    }

    /// The simulators' folder gives each device's id and the file its simulator starts with.
    #[test]
    fn the_devices_of_a_folder() {
        let dir = std::env::temp_dir().join(format!("evenkeel-devices-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("AB-12")).unwrap();
        let got = simulators(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let boot = dir.join("AB-12/data/var/run/launchd_bootstrap.plist");
        assert_eq!(
            got,
            [("AB-12".to_owned(), boot.to_str().unwrap().to_owned())]
        );
    }
}
