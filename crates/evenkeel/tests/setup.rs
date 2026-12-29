//! `evenkeel setup` and the top-level help as the binary prints them, with `PATH` a temporary
//! directory of fake agents that append their arguments to the file `calls` beside them.

#[path = "support/script.rs"]
mod script;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A directory of its own for one test, with the fake programs in `bin`; removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("evenkeel-setup-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        Scratch(dir)
    }

    /// The fake agent `bin/<name>`: it appends `<name> <args>` to `calls`, then runs `more`.
    fn agent(&self, name: &str, more: &str) {
        let p = self.0.join("bin").join(name);
        let body = format!(
            "#!/bin/sh\nprintf '%s %s\\n' \"${{0##*/}}\" \"$*\" >> \"${{0%/*}}/../calls\"\n{more}\n"
        );
        script::script(&p, &body);
    }

    /// `evenkeel <args>` with only `PATH`, `HOME` and a state directory of this test's, its stdin
    /// `stdin`.
    fn start(&self, args: &[&str], stdin: Stdio) -> Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_evenkeel"));
        cmd.args(args).env_clear().env("PATH", self.0.join("bin"));
        cmd.env("HOME", &self.0)
            .env("EVENKEEL_STATE_DIR", self.0.join("state"));
        cmd.stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.spawn().unwrap()
    }

    /// `evenkeel <args>` to its end, within 30 s: its exit code, stdout and stderr.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        ended(self.start(args, Stdio::null()), Duration::from_secs(30))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `child`'s exit code, stdout and stderr; killed, and the test fails, past `within`.
fn ended(mut child: Child, within: Duration) -> (i32, String, String) {
    let deadline = Instant::now() + within;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running after {within:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    let code = out.status.code().unwrap_or(-1);
    (code, text(out.stdout), text(out.stderr))
}

const SNIPPET: &str = "`evenkeel run -- <command>`";
const EXE: &str = env!("CARGO_BIN_EXE_evenkeel");

impl Scratch {
    /// The folder the plugin goes to.
    fn plugin(&self) -> PathBuf {
        self.0.join("state.plugin")
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.0.join("calls")).unwrap_or_default()
    }

    /// The two commands that install the plugin, as the fake writes them down.
    fn installs(&self) -> String {
        let at = self.plugin();
        format!(
            "claude plugin marketplace add {}\nclaude plugin install evenkeel@evenkeel\n",
            at.display()
        )
    }
}

/// Without `--apply` it says where the plugin would go, which commands would install it and how to undo
/// them, gives the paragraph and the server's command for other agents, and does nothing. Without
/// `claude` on `PATH` it names no command of it. Mutations: write or run without `--apply`; leave
/// out how to undo it.
#[test]
fn says_what_it_would_do() {
    let s = Scratch::new("says");
    let (code, out, _) = s.run(&["setup"]);
    assert!(code == 0 && out.contains(SNIPPET), "{out}");
    assert!(!out.contains("claude plugin"), "{out}");
    s.agent("claude", "");
    let (code, out, _) = s.run(&["setup"]);
    let commands = s.installs().replace("claude plugin", "  claude plugin");
    let undo = "To undo: claude plugin uninstall evenkeel@evenkeel; claude plugin marketplace \
                remove evenkeel\n";
    let server = format!("\n  codex mcp add evenkeel -- {EXE} mcp\n");
    for want in [&commands, undo, SNIPPET, &server] {
        assert!(code == 0 && out.contains(want), "{out}\nwant {want}");
    }
    assert!(!s.plugin().exists() && s.calls().is_empty());
}

/// `--apply` writes the plugin, with this very program in its hook and its server, runs the two
/// commands in order and ends with doctor's report and status. Done again it does the same, over an
/// older plugin's files. Mutations: run the commands before the files are there; exit 0 without doctor.
#[test]
fn apply_installs_the_plugin() {
    let s = Scratch::new("applies");
    let at = s.plugin();
    let there = "[ \"$2\" = list ] && { echo '[]'; exit 0; }
                 [ -e \"${0%/*}/../state.plugin/plugin/.mcp.json\" ] || exit 9";
    s.agent("claude", there);
    for round in ["", "again"] {
        let _ = std::fs::remove_file(s.0.join("calls"));
        let (code, out, err) = s.run(&["setup", "--apply"]);
        assert!(
            code == 0 && out.ends_with("no problems found\n"),
            "{round} {out}{err}"
        );
        assert_eq!(
            s.calls(),
            s.installs() + "claude plugin list --json\n",
            "{round}"
        );
        let hooks = std::fs::read_to_string(at.join("plugin/hooks/hooks.json")).unwrap();
        assert!(
            hooks.contains(&format!("\"command\": \"{EXE}\"")),
            "{hooks}"
        );
        let skill = std::fs::read_to_string(at.join("plugin/skills/heavy-commands/SKILL.md"));
        assert!(skill.unwrap().starts_with("---\nname: heavy-commands\n"));
        let left = std::fs::read_dir(at.join("plugin/hooks")).unwrap().count();
        assert_eq!(left, 1, "{round}");
        std::fs::write(at.join("plugin/skills/heavy-commands/SKILL.md"), "old").unwrap();
    }
}

/// A command that fails ends it, with which and how, and 1. Mutation: go on after a failure.
#[test]
fn apply_stops_at_a_failure() {
    let s = Scratch::new("fails");
    s.agent("claude", "[ \"$2\" = marketplace ] && exit 3; exit 0");
    let (code, _, err) = s.run(&["setup", "--apply"]);
    let first = s.installs().lines().next().unwrap().to_owned();
    assert_eq!((code, s.calls()), (1, format!("{first}\n")), "{err}");
    assert_eq!(err, format!("evenkeel: setup: {first} exited 3\n"));
}

/// A folder that is a link leads to files that are not setup's to replace, such as a clone's: it says so
/// and touches none. Without `claude` the files are there for another agent, and 1 says that nothing
/// was installed. Mutation: write through the link.
#[test]
fn apply_writes_through_no_link() {
    let s = Scratch::new("link");
    let clone = s.0.join("clone");
    std::fs::create_dir_all(clone.join("skills")).unwrap();
    std::fs::create_dir(s.plugin()).unwrap();
    std::os::unix::fs::symlink(&clone, s.plugin().join("plugin")).unwrap();
    s.agent("claude", "");
    let (code, _, err) = s.run(&["setup", "--apply"]);
    let said = format!("{} is a link\n", s.plugin().join("plugin").display());
    assert!(code == 1 && err.ends_with(&said), "{err}");
    let left: Vec<_> = std::fs::read_dir(&clone).unwrap().collect();
    assert_eq!((left.len(), s.calls().as_str()), (1, ""));

    let s = Scratch::new("alone");
    let (code, out, err) = s.run(&["setup", "--apply"]);
    assert!(
        code == 1 && out.starts_with("wrote the plugin to "),
        "{out}"
    );
    let said = "evenkeel: setup: claude is not on PATH, so nothing was installed\n";
    assert_eq!(err, said);
    assert!(s.plugin().join("plugin/.mcp.json").exists());
}

/// A command that reads its stdin gets end of file, not setup's own stdin, which a test holds open
/// as an agent's tool would: setup stops with 1 within 5 s. Mutation: let the commands inherit
/// setup's stdin (the fake waits on the open pipe).
#[test]
fn apply_with_closed_stdin_stops() {
    let s = Scratch::new("stdin");
    s.agent("claude", "read line || exit 1");
    let mut child = s.start(&["setup", "--apply"], Stdio::piped());
    let _held = child.stdin.take();
    let (code, _, err) = ended(child, Duration::from_secs(5));
    assert!(code == 1 && err.contains(" exited 1\n"), "{err}");
}

/// `evenkeel` alone opens its usage with what evenkeel is, and lists `setup`.
#[test]
fn usage_opens_with_definition() {
    let (code, _, err) = Scratch::new("usage").run(&[]);
    let first = "evenkeel: a memory-aware queue for the heavy commands coding agents run in \
                 parallel\n";
    let ok = code == 64 && err.starts_with(first) && err.contains("\n  setup ");
    assert!(ok, "{err}");
}

/// `doctor --help` gives `--clear` and `--reset` a line each.
#[test]
fn doctor_help_explains_clear_and_reset() {
    let (code, out, _) = Scratch::new("help").run(&["doctor", "--help"]);
    let ok = code == 0 && out.contains("\n  --clear  ");
    assert!(ok && out.contains("\n  --reset  "), "{out}");
}
