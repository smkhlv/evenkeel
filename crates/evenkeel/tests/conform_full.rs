//! A state directory with no room left, through the built binary (PROTOCOL.md sections 4.1 and
//! 14): a directory of it that holds as many entries as a client reads, and a disk that takes not
//! one byte more. A run then starts its command outside the budget and says why, and once there is
//! room the next one is an ordinary run.
#![cfg(feature = "testhooks")]

#[path = "support/conform.rs"]
mod conform;

use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use conform::{Job, Machine, REFUSED, config, skipped, until};

/// Not a test: the command of the runs these tests start.
#[test]
fn command() {
    conform::play();
}

/// As many entries as evenkeel reads in one directory.
const ENTRIES: usize = 65_536;

/// The path of the `n`th of the files that fill `dir`, none of which is a client's.
fn junk(dir: &Path, n: usize) -> PathBuf {
    dir.join(format!("junk-{n:05}"))
}

/// Fails the test unless a run asking for the whole room is admitted at once, says nothing and
/// logs an ordinary end.
fn is_ordinary(m: &Machine, name: &str, room: i64) {
    let job = m.run(name, &["--no-wait", "--mem", &format!("{room}M")]);
    let found = job.running();
    assert_eq!(found.unbudgeted, "", "{}", job.stderr());
    let body = fs::read_to_string(m.state("holds").join(&found.hold)).unwrap();
    assert!(body.contains(&format!(r#""need_mib":{room},"#)), "{body}");
    job.finish();
    assert_eq!(job.stderr(), "");
    assert_eq!(m.logged(name)["fail_open"], "");
}

/// Fails the test unless a `--strict` run refuses and does not start its command.
fn strict_refuses(m: &Machine) {
    let strict = m.run("strict", &["--strict"]);
    strict.exits(REFUSED);
    assert!(strict.starts().is_empty(), "the strict run's command ran");
}

/// Fails the test unless `job` ends well and said that it failed open, and whether that it could
/// write nothing of it.
fn failed_open(job: &Job, unwritten: bool) {
    job.finish();
    let err = job.stderr();
    assert!(err.starts_with("evenkeel: state error: "), "{err}");
    assert!(err.contains("(fail-open)\n"), "{err}");
    assert_eq!(err.contains("were not written"), unwritten, "{err}");
}

/// `queue/` holds 65,536 files that are no tickets, as many entries as a client reads: a run
/// cannot publish its ticket. It starts its command at once with a hold that reserves nothing,
/// says why and records it, and `--strict` refuses. With `holds/` as full the hold cannot be
/// published either: the command starts all the same, told why and without one, and no ticket is
/// left. With one file fewer the next run is an ordinary one. Mutations: refuse on a full
/// directory, or fail open only once the unbudgeted hold is published, and a command never starts.
#[test]
fn a_full_directory_fails_open() {
    let m = Machine::new("full directory", 512);
    m.run("first", &["--no-wait"]).finish();
    let [queue, holds] = ["queue", "holds"].map(|sub| m.state(sub));
    std::thread::scope(|s| {
        let some = |first| {
            for n in (first..ENTRIES).step_by(4) {
                File::create(junk(&queue, n)).unwrap();
            }
        };
        (0..4).for_each(|first| _ = s.spawn(move || some(first)));
    });

    let f = m.run("F", &["--mem", "256M"]);
    let found = f.running();
    assert!(found.unbudgeted.contains("full"), "{found:?}");
    let hold = m.held("F");
    assert_eq!((&found.hold, found.fd3), (&hold.file, Some(hold.inode)));
    assert_eq!(hold.number("need_mib"), 0);
    let degraded = m.json("degraded").unwrap();
    assert_eq!(degraded["reason"], found.unbudgeted.as_str());
    strict_refuses(&m);
    failed_open(&f, false);
    assert_eq!(m.logged("F")["fail_open"], found.unbudgeted.as_str());

    fs::remove_dir(&holds).unwrap();
    fs::rename(&queue, &holds).unwrap();
    DirBuilder::new().mode(0o700).create(&queue).unwrap();
    let g = m.run("G", &["--mem", "256M"]);
    let found = g.running();
    assert!(found.unbudgeted.contains("full"), "{found:?}");
    assert_eq!((&*found.hold, &*found.fds), ("", &[0, 1, 2][..]));
    failed_open(&g, true);
    assert_eq!(m.labels("queue"), [""; 0]);
    fs::remove_file(junk(&holds, 0)).unwrap();
    is_ordinary(&m, "N", 512);
}

/// A disk of 4 MiB in the place of a machine's state directory. A shell of its own takes it away
/// once this is dropped, and also once the test process is gone without dropping it: its input
/// ends either way.
struct Disk(Child);

/// `$1` the file system, `$2` the image, `$3` where it is mounted.
const DISK: &str = r#"
trap '' HUP INT TERM
{ hdiutil create -size 4m -fs "$1" -volname conform "$2" &&
    hdiutil attach -nobrowse -mountpoint "$3" "$2"; } >"$2.log" 2>&1 || { echo no; exit; }
echo mounted
read -r _
hdiutil detach -quiet -force "$3"
"#;

impl Disk {
    /// The disk over `m`'s state directory, with a file system of `kind` and `m`'s configuration
    /// for `room` on it. `None` where this machine makes no disk images, once it has said so.
    fn over(m: &Machine, kind: &str, room: u64) -> Option<Disk> {
        let image = m.path("disk.dmg");
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", DISK, "sh", kind]).arg(&image);
        shell.arg(m.state("")).stdin(Stdio::piped());
        let mut disk = Disk(shell.stdout(Stdio::piped()).spawn().unwrap());
        let mut said = String::new();
        let mut out = BufReader::new(disk.0.stdout.take().unwrap());
        out.read_line(&mut said).unwrap();
        if said != "mounted\n" {
            let log = fs::read_to_string(m.path("disk.dmg.log")).unwrap_or_default();
            skipped(&format!("no {kind} disk image here: {}", log.trim_end()));
            return None;
        }
        let own = fs::Permissions::from_mode(0o700);
        fs::set_permissions(m.state(""), own).unwrap();
        fs::write(m.state("config.toml"), config(room, "")).unwrap();
        Some(disk)
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        // It closes the shell's input first.
        let _ = self.0.wait();
    }
}

/// Fills the disk of `m`'s state directory until it takes no other byte, and returns the file
/// that did.
fn fill(m: &Machine) -> PathBuf {
    let path = m.state("filler");
    let mut to = File::create(&path).unwrap();
    for size in [1 << 16, 1 << 12, 1] {
        while to.write_all(&vec![1; size]).is_ok() {}
    }
    path
}

/// The disk under the state directory, of the file system `kind`, fills while H holds and W
/// waits. F, which comes then, starts its command without a hold and says why and that nothing of
/// it was written; `--strict` refuses; H's reservation stands; no temporary file is left; and W is
/// not left waiting once H has ended. With room on the disk again the next run is an ordinary one:
/// the log still reads line by line, and nothing is reserved for the runs before.
fn a_full_disk_fails_open(kind: &str) {
    let m = Machine::new(&format!("full {kind} disk"), 512);
    let Some(_disk) = Disk::over(&m, kind, 512) else {
        return;
    };
    let h = m.run("H", &["--mem", "256M"]);
    h.running();
    let w = m.run("W", &["--mem", "512M"]);
    m.queued("W");
    let filler = fill(&m);

    let f = m.run("F", &["--mem", "128M"]);
    let found = f.running();
    let why = "no space left on device";
    assert!(found.unbudgeted.contains(why), "{found:?}");
    assert_eq!((&*found.hold, &*found.fds), ("", &[0, 1, 2][..]));
    strict_refuses(&m);
    failed_open(&f, true);
    assert_eq!(m.labels("holds"), ["H"]);
    assert_eq!(m.reserved(), 256);
    assert_eq!(m.temporaries(None), [""; 0]);
    h.finish();
    w.running();
    w.finish();

    fs::remove_file(filler).unwrap();
    let probe = m.state("probe");
    until("room on the disk", || {
        fs::write(&probe, [1; 1 << 16]).is_ok()
    });
    fs::remove_file(probe).unwrap();
    is_ordinary(&m, "N", 512);
    m.reconcile();
    for sub in ["queue", "holds"] {
        assert_eq!(m.names(sub), [""; 0], "left in {sub}/");
    }
}

/// APFS, which writes nothing in place: not even the section can be entered. Mutations: refuse on
/// such an error, and F's command never starts; keep the temporary file of a write that failed,
/// and it is left behind.
#[test]
fn a_full_apfs_disk_fails_open() {
    a_full_disk_fails_open("APFS");
}

/// HFS+, which rewrites a file in place and refuses new ones: a run enters the section and then
/// cannot publish. The same mutations.
#[test]
fn a_full_hfs_disk_fails_open() {
    a_full_disk_fails_open("HFS+");
}
