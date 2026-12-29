//! `evenkeel free [--json]`: what holds memory on this machine and could give it back. It stops
//! nothing.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use evenkeel_core::free::{Holder, LARGE, What, list};
use evenkeel_core::spec::{Mib, format_mib};
use evenkeel_sys::spawn::{Exit, Input, Output, capture};
use serde::Serialize;

use super::report::table;
use super::stats::json;
use crate::exit::{ExitStatus, Io};
use crate::support::{open_engine, problem, said};
use crate::text::{duration_text, escaped};

/// The version of the `free --json` document.
const FREE_SCHEMA: u32 = 1;
/// How many programs are listed.
const MOST: usize = 6;
/// The longest a device's name may take to read.
const NAMED_WITHIN: Duration = Duration::from_secs(2);

/// Exits 1 when the process table cannot be read.
pub fn run(as_json: bool, io: &mut Io) -> ExitStatus {
    let engine = match open_engine(io, "free", false) {
        Ok(engine) => engine,
        Err(status) => return status,
    };
    let holds = engine.and_then(|e| e.store().live_holds_unlocked().ok());
    let runs: Vec<i32> = (holds.iter().flatten()).map(|h| h.name.pid.get()).collect();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let devices = home.map(|h| h.join("Library/Developer/CoreSimulator/Devices"));
    let mut found = match list(&runs, devices.as_deref(), LARGE) {
        Ok(found) => found,
        Err(e) => return problem(io, "free", &format!("the process table: {e}")),
    };
    let programs = found.iter().filter(|h| !is_program(h)).count();
    found.truncate(programs + MOST);
    match as_json {
        true => said(
            io,
            &json(&Doc {
                schema: FREE_SCHEMA,
                holders: &found,
            }),
        ),
        false => said(
            io,
            &human(&found, &|id| device_name(devices.as_deref()?, id)),
        ),
    }
}

#[derive(Serialize)]
struct Doc<'a> {
    schema: u32,
    holders: &'a [Holder],
}

fn is_program(h: &Holder) -> bool {
    matches!(h.what, What::Program(_))
}

/// The name of the simulated device `id` in the folder `devices`.
fn device_name(devices: &Path, id: &str) -> Option<String> {
    let file = devices.join(id).join("device.plist");
    let args = ["-extract", "name", "raw", "-o", "-"].map(OsString::from);
    let args: Vec<OsString> = args.into_iter().chain([file.into_os_string()]).collect();
    let (input, output) = (Input::Null, Output::Captured);
    let plutil = OsStr::new("/usr/bin/plutil");
    let got = capture(plutil, &args, &[], input, output, NAMED_WITHIN, 4096).ok()?;
    let name = String::from_utf8_lossy(&got.stdout).trim().to_owned();
    (matches!(got.exit, Exit::Code(0)) && !name.is_empty()).then_some(name)
}

/// The list for a person, or that nothing is on it. `named` gives a simulated device's name.
fn human(found: &[Holder], named: &dyn Fn(&str) -> Option<String>) -> String {
    let line = |h: &Holder| {
        let (what, stop) = match &h.what {
            What::IdleDaemon(kind) => {
                (format!("{} daemon", kind.name()), format!("kill {}", h.pid))
            }
            What::Simulator(id) if id.is_empty() => ("iOS simulator".into(), String::new()),
            What::Simulator(id) => (
                named(id).map_or_else(|| "iOS simulator".into(), escaped),
                format!("xcrun simctl shutdown {id}"),
            ),
            What::Emulator => ("Android emulator".into(), format!("kill {}", h.pid)),
            What::Program(name) => {
                let of = match h.processes {
                    1 => format!("pid {}", h.pid),
                    n => format!("{n} processes"),
                };
                (escaped(name), of)
            }
        };
        let up = duration_text(Duration::from_secs(h.up_s));
        vec![
            format!("  {what}"),
            format_mib(h.memory),
            format!("up {up}"),
            stop,
        ]
    };
    let part = |title: &str, of: &dyn Fn(&Holder) -> bool| {
        let rows: Vec<&Holder> = found.iter().filter(|h| of(h)).collect();
        let total = Mib(rows.iter().map(|h| h.memory.0).sum());
        let rows: Vec<Vec<String>> = rows.into_iter().map(line).collect();
        let title = title.replace("{}", &format_mib(total));
        (!rows.is_empty()).then(|| format!("{title}\n{}", table(&rows)))
    };
    let parts = [
        part(
            "idle build daemons, {}: nobody works with them, and the next build starts its own",
            &|h| matches!(h.what, What::IdleDaemon(_)),
        ),
        part(
            "booted simulators and emulators, {}: shut one down only when nobody uses it",
            &|h| matches!(h.what, What::Simulator(_) | What::Emulator),
        ),
        part("the largest other programs", &is_program),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    if parts.is_empty() {
        return "nothing large: no idle build daemon, no simulator and no large program".into();
    }
    let gradle = |h: &Holder| h.what == What::IdleDaemon(evenkeel_core::daemons::Kind::Gradle);
    let mut text = parts.concat();
    if found.iter().any(gradle) {
        text += "Gradle stops an idle daemon by itself after 3 hours; \
                 org.gradle.daemon.idletimeout=900000 in ~/.gradle/gradle.properties makes that 15 \
                 minutes\n";
    }
    text + "evenkeel stops none of these: memory is a footprint, of which the compressed and \
            swapped out part gives back less"
}

#[cfg(test)]
mod tests {
    use evenkeel_core::daemons::Kind;

    use super::*;

    /// Each kind has its heading and how to stop one; an app says of how many processes its memory
    /// is, and an empty list says so. Mutation: offer to kill a program.
    #[test]
    fn what_the_list_says() {
        let h = |what, memory, pid, processes| Holder {
            what,
            memory: Mib(memory),
            pid,
            up_s: 3725,
            processes,
        };
        let found = [
            h(What::IdleDaemon(Kind::Gradle), 3072, 41, 1),
            h(What::Simulator("AB-1".into()), 1024, 42, 90),
            h(What::Emulator, 2048, 43, 2),
            h(What::Program("Fire\x1bFox".into()), 4096, 44, 12),
            h(What::Program("tool".into()), 600, 45, 1),
        ];
        let text = human(&found, &|id| (id == "AB-1").then(|| "iPhone 17".into()));
        let want = "\
idle build daemons, 3 GiB: nobody works with them, and the next build starts its own
  Gradle daemon  3 GiB  up 1h02m05s  kill 41
booted simulators and emulators, 3 GiB: shut one down only when nobody uses it
  iPhone 17         1 GiB  up 1h02m05s  xcrun simctl shutdown AB-1
  Android emulator  2 GiB  up 1h02m05s  kill 43
the largest other programs
  Fire\\x1bFox  4 GiB    up 1h02m05s  12 processes
  tool         600 MiB  up 1h02m05s  pid 45
Gradle stops";
        assert_eq!(text.get(..want.len()), Some(want), "{text}");
        assert!(human(&[], &|_| None).starts_with("nothing large"));
    }
}
