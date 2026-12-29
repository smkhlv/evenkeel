//! A command for `evenkeel run` to start: the test executable that includes this file, started
//! again with `MODE` set and running only its test `helper`, which calls [`serve`]. It prints
//! what it inherited and exits.

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use evenkeel_sys::signal::inherited;

pub const MODE: &str = "EVENKEEL_TEST_HELPER";

#[cfg(target_os = "macos")]
const FDS: &str = "/dev/fd";
#[cfg(target_os = "linux")]
const FDS: &str = "/proc/self/fd";

/// The helper's command line; its environment needs `MODE` set.
pub fn argv() -> Vec<OsString> {
    let exe = std::env::current_exe().unwrap().into_os_string();
    let harness = [
        "--exact",
        "helper",
        "--nocapture",
        "--test-threads=1",
        "--quiet",
    ];
    std::iter::once(exe)
        .chain(harness.map(OsString::from))
        .collect()
}

/// The helper's lines in `out`, without their `helper: ` prefix.
pub fn said(out: &[u8]) -> Vec<String> {
    let out = String::from_utf8_lossy(out);
    let lines = out.lines().filter_map(|l| l.strip_prefix("helper: "));
    lines.map(str::to_owned).collect()
}

/// With `MODE` set, prints one `helper: ` line for each of: its open descriptors (`fds 0 1 2`);
/// when 3, or the number in `EVENKEEL_HOLD_FD`, is open, whether it is the file `EVENKEEL_HOLD`
/// names in the state directory's `holds` and whether it is open for reading only
/// (`fd3 hold true readonly true`); `EVENKEEL_HOLD` and
/// `EVENKEEL_UNBUDGETED` (`hold -` when unset); and whether SIGINT and SIGPIPE were ignored.
/// Without `MODE` it does nothing.
pub fn serve() {
    if std::env::var_os(MODE).is_none() {
        return;
    }
    // On a loaded Mac a stat of an open descriptor's path fails now and then with EBADF
    // (seen without Evenkeel too); asked again it answers.
    let is_open = |n: &i32| (0..3).any(|_| std::fs::metadata(format!("{FDS}/{n}")).is_ok());
    let open = (0..256).filter(is_open);
    let open: Vec<String> = open.map(|n: i32| n.to_string()).collect();
    println!("helper: fds {}", open.join(" "));
    let var = |name| std::env::var_os(name);
    let id = |m: std::fs::Metadata| (m.dev(), m.ino());
    let at = var("EVENKEEL_HOLD_FD").and_then(|n| n.into_string().ok());
    let at = at.unwrap_or_else(|| "3".to_owned());
    if open.contains(&at) {
        // Opened, not stat'ed: macOS gives `/dev/fd/3` itself the device of `/dev`.
        let fd = std::fs::File::open(format!("{FDS}/{at}")).and_then(|f| f.metadata());
        let fd = fd.map(id).ok();
        let hold = match (var("EVENKEEL_STATE_DIR"), var("EVENKEEL_HOLD")) {
            (Some(dir), Some(name)) => {
                let path = Path::new(&dir).join("holds").join(name);
                std::fs::metadata(path).map(id).ok()
            }
            _ => None,
        };
        let is_hold = hold.is_some() && fd == hold;
        println!("helper: fd{at} hold {is_hold} readonly {}", read_only(&at));
    }
    for (word, name) in [
        ("hold", "EVENKEEL_HOLD"),
        ("unbudgeted", "EVENKEEL_UNBUDGETED"),
    ] {
        let value = var(name).map(|v| v.to_string_lossy().into_owned());
        println!("helper: {word} {}", value.as_deref().unwrap_or("-"));
    }
    let i = inherited();
    println!(
        "helper: ignored sigint {} sigpipe {}",
        i.ignored.contains(2),
        i.sigpipe_ignored
    );
}

/// Whether the descriptor `at` is open for reading only: macOS refuses to open `/dev/fd/N` for
/// writing then.
#[cfg(target_os = "macos")]
fn read_only(at: &str) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open(format!("/dev/fd/{at}"))
        .is_err()
}

/// Whether the descriptor `at` is open for reading only, from the access mode `fdinfo` lists.
#[cfg(target_os = "linux")]
fn read_only(at: &str) -> bool {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{at}")).unwrap_or_default();
    let flags = info.lines().find_map(|l| l.strip_prefix("flags:"));
    let flags = flags.and_then(|f| u32::from_str_radix(f.trim(), 8).ok());
    flags.is_some_and(|f| f & 3 == 0)
}
