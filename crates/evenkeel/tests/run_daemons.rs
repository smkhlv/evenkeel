//! Build daemons through the built binary on a temporary state directory: two runs whose commands
//! talk to daemons outside their trees, stood in for by this test executable under the name `java`.
//! Every process ends by itself within 30 s and is stopped when its test lets go of it.
#![cfg(all(feature = "testhooks", target_os = "macos"))]

#[path = "support/run.rs"]
mod support;

use std::cell::RefCell;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use evenkeel_core::daemons::MAIN_CLASSES;
use support::{Run, Scratch, until};

const PART: &str = "EVENKEEL_TEST_JAVA";
/// What each daemon holds, in MiB.
const HELD: u64 = 48;

/// The part of a Java process, which this program plays under that name: it connects to the ports
/// `PART` names, listens on one of its own, which it says on stdout, holds [`HELD`] MiB and waits
/// for its stdin to end, or for the file `PART` names after them.
#[test]
fn plays_java() {
    let Ok(part) = std::env::var(PART) else {
        return;
    };
    let mut words = part.split(' ');
    let ports = words.next().unwrap().split(',').filter(|p| !p.is_empty());
    let connect = |p: &str| TcpStream::connect(("127.0.0.1", p.parse().unwrap())).unwrap();
    let links: Vec<TcpStream> = ports.map(connect).collect();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let held = vec![1u8; usize::try_from(HELD << 20).unwrap()];
    println!("\nport {}", listener.local_addr().unwrap().port());
    let taken = std::thread::spawn(move || listener.incoming().collect::<Vec<_>>());
    match words.next() {
        Some(release) => {
            let end = Instant::now() + Duration::from_secs(30);
            while !Path::new(release).exists() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        None => drop(std::io::stdin().read_to_end(&mut Vec::new())),
    }
    assert!(!taken.is_finished() && links.len() < 9 && held.iter().all(|b| *b == 1));
}

/// A stand-in for a daemon, stopped when let go of.
struct Daemon {
    child: Child,
    port: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

fn java(s: &Scratch) -> PathBuf {
    let java = s.0.join("java");
    if !java.exists() {
        std::fs::copy(std::env::current_exe().unwrap(), &java).unwrap();
    }
    java
}

const ONLY: [&str; 3] = ["--exact", "plays_java", "--nocapture"];

/// A daemon of the main class `class` connected to the daemons `to`.
fn daemon(s: &Scratch, class: &str, to: &[&Daemon]) -> Daemon {
    let ports: Vec<&str> = to.iter().map(|d| d.port.as_str()).collect();
    let mut cmd = Command::new(java(s));
    cmd.args(ONLY).arg(class).env(PART, ports.join(","));
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = cmd.stderr(Stdio::null()).spawn().unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut lines = lines.map_while(Result::ok);
    let port = lines.find_map(|l| l.strip_prefix("port ").map(str::to_owned));
    let port = port.unwrap();
    Daemon { child, port }
}

/// A run of `label` whose command is a client of `of`.
fn run(s: &Scratch, label: &str, of: &Daemon) -> Run {
    let (release, err) = (s.0.join(format!("{label}.release")), s.0.join(label));
    let mut cmd = s.command();
    cmd.env(PART, format!("{} {}", of.port, release.display()));
    cmd.args(["run", "--restart=no", "--mem", "1M", "--label", label, "--"]);
    cmd.arg(java(s)).args(ONLY).stdin(Stdio::null());
    cmd.stdout(Stdio::null())
        .stderr(File::create(&err).unwrap());
    let child = RefCell::new(cmd.spawn().unwrap());
    Run {
        child,
        err,
        release,
    }
}

/// Two builds that share a Kotlin daemon: each hold names its own Gradle daemon and counts it, and
/// the older one alone the Kotlin daemon as well; once that run is over the other counts it. Each
/// record says how much of its peak was the daemons'. Mutations: let every run count a shared
/// daemon; let the younger one; keep it with the older one's hold gone.
#[test]
fn a_shared_daemon_counts_for_one_run() {
    let s = Scratch::new("daemons");
    let kotlin = daemon(&s, MAIN_CLASSES[1], &[]);
    let gradle = [0, 1].map(|_| daemon(&s, MAIN_CLASSES[0], &[&kotlin]));
    let (k, g) = (
        kotlin.child.id(),
        [&gradle[0], &gradle[1]].map(|d| d.child.id()),
    );
    let counted = |label: &str| {
        let (_, h) = s.hold_of(label)?;
        let mut pids: Vec<u32> = h.daemons.iter().map(|p| p.get().unsigned_abs()).collect();
        pids.sort_unstable();
        Some((pids, h.footprint.0 / HELD))
    };
    let want = |mut pids: Vec<u32>, parts: u64| {
        pids.sort_unstable();
        Some((pids, parts))
    };
    let a = run(&s, "a", &gradle[0]);
    until("a's daemons", || counted("a") == want(vec![k, g[0]], 3));
    let b = run(&s, "b", &gradle[1]);
    until("b's daemon", || counted("b") == want(vec![g[1]], 2));
    assert_eq!(counted("a"), want(vec![k, g[0]], 3));
    assert_eq!(a.finish(), 0, "{}", a.stderr());
    until("b's daemons", || counted("b") == want(vec![k, g[1]], 3));
    assert_eq!(b.finish(), 0, "{}", b.stderr());
}
