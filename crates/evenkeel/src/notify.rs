//! A notification of the system, for the one thing nobody may be reading the output for: the queue
//! is out of order.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use evenkeel_core::config::paths::STATE_DIR_ENV;
use evenkeel_core::hooks;
use evenkeel_sys::spawn::{Input, Output, capture};

/// The script takes the text as an argument, so nothing in it is read as a script.
const SCRIPT: &str =
    "on run argv\ndisplay notification (item 1 of argv) with title \"evenkeel\"\nend run";
const BOUND: Duration = Duration::from_secs(10);

/// Shows `text` on macOS, and nothing elsewhere or under a state directory of the caller's own,
/// which is a test or a trial. It does not wait: a notification that fails is nobody's problem.
pub fn show(text: &str) {
    let Some(program) = program() else { return };
    let args: Vec<OsString> = ["-e", SCRIPT, text].map(Into::into).into();
    let env: Vec<_> = std::env::vars_os().collect();
    std::thread::spawn(move || {
        let _ = capture(
            program.as_os_str(),
            &args,
            &env,
            Input::Null,
            Output::Captured,
            BOUND,
            1 << 10,
        );
    });
}

fn program() -> Option<PathBuf> {
    let own = std::env::var_os(STATE_DIR_ENV).is_none_or(|v| v.is_empty());
    let system = cfg!(target_os = "macos") && own;
    hooks::notifier().or_else(|| system.then(|| "/usr/bin/osascript".into()))
}
