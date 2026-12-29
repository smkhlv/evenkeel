//! `evenkeel hook` through the built binary, and what its answer does in real shells: a command line with
//! `evenkeel run --` put into it prints, writes and returns what it did without, and each heavy program
//! in it goes through the queue once.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_evenkeel");

/// A directory with a `cargo` that prints its arguments and its input, and a `evenkeel` that notes each
/// call in `calls` and runs the command.
struct Tools(PathBuf);

impl Tools {
    fn new(tag: &str) -> Tools {
        let dir =
            std::env::temp_dir().join(format!("evenkeel-hooked-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let t = Tools(dir.canonicalize().unwrap());
        let tool = |name: &str, script: &str| {
            let path = t.0.join("bin").join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        tool(
            "cargo",
            "echo \"cargo $* A=$A\"; echo err >&2; [ -t 0 ] || cat; case \"$*\" in *fail*) exit 3;; esac",
        );
        let calls = t.0.join("calls");
        tool(
            "evenkeel",
            &format!("echo \"$*\" >> '{}'; shift 2; exec \"$@\"", calls.display()),
        );
        t
    }

    fn path(&self) -> String {
        format!("{}/bin:/usr/bin:/bin", self.0.display())
    }

    /// What `line` does in `shell`, in a new directory of its own: its result and the files it left.
    fn run(&self, shell: &str, line: &str) -> (Output, Vec<(String, String)>) {
        let cwd = self.0.join("cwd");
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(cwd.join("sub")).unwrap();
        let mut cmd = Command::new(shell);
        cmd.args(["-c", line]).current_dir(&cwd).env_clear();
        cmd.env("PATH", self.path()).env("HOME", &self.0);
        let out = cmd.stdin(Stdio::null()).output().unwrap();
        let files = std::fs::read_dir(&cwd).unwrap().map(|e| e.unwrap().path());
        let files = files.filter(|p| p.is_file()).map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(p).unwrap())
        });
        let mut files: Vec<_> = files.collect();
        files.sort();
        (out, files)
    }

    /// How `evenkeel hook --try` would run `line`.
    fn hooked(&self, line: &str) -> String {
        let mut cmd = Command::new(BIN);
        cmd.args(["hook", "--try", line]).env_clear();
        cmd.env("PATH", self.path()).env("HOME", &self.0);
        let out = cmd.current_dir(&self.0).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        // The line calls the program under test by its path, since `PATH` finds the stand-in.
        text.strip_suffix('\n').unwrap().replace(BIN, "evenkeel")
    }
}

impl Drop for Tools {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Lines as agents write them, each with how often it runs `cargo test`.
const LINES: &[(&str, usize)] = &[
    ("cargo test a 'b c' \"d  e\" f\\ g", 1),
    ("cd sub && cargo test 2>&1 | tail -1", 1),
    (
        "(cd sub && A=1 cargo test x) 2>/dev/null | sed s/x/y/; echo $?",
        1,
    ),
    (
        "A=1 cargo test $((1 + 2)) ${A:-z} > out.txt 2>&1; cat out.txt",
        1,
    ),
    ("for i in 1 2; do cargo test $i || break; done", 2),
    ("if cargo test fail; then echo yes; else echo no; fi", 1),
    ("cargo test fail; echo \"exit $?\"", 1),
    ("! cargo test fail && echo turned", 1),
    ("x=$(cargo test in 2>/dev/null | head -1); echo \"[$x]\"", 1),
    ("echo \"now: $(cargo test \"q r\" 2>&1)\" done", 1),
    (
        "cat > f.sh <<'EOF'\ncargo test\n$(cargo test)\nEOF\ncargo test after; cat f.sh",
        1,
    ),
    ("cargo test <<EOF\nin $((2 * 3))\nEOF", 1),
    ("cargo test <<<'text; cargo test' && echo ok", 1),
    ("cargo test a \\\n  b # cargo test\necho c", 1),
    (
        "{ cargo test one; cargo test two; } > both.txt 2>&1; cat both.txt",
        2,
    ),
    ("nice -n 1 env A=2 cargo test; echo cargo test", 1),
    ("cargo test bg > bg.txt 2>&1 & wait; cat bg.txt", 1),
    ("diff <(cargo test l 2>/dev/null) <(echo other); true", 1),
    ("echo 'cargo test' \"cargo test\" `echo cargo test`", 0),
];

/// Each line does the same with the words in it as without, in every shell there is, and runs its heavy
/// programs through the queue. Mutation: put the words into a here-document's text or an argument.
#[test]
fn a_line_does_the_same_through_the_queue() {
    let t = Tools::new("same");
    let calls = t.0.join("calls");
    let shells = ["/bin/bash", "/bin/zsh"];
    let shells = shells
        .into_iter()
        .filter(|s| std::path::Path::new(s).exists());
    for shell in shells {
        for (line, heavy) in LINES {
            let hooked = t.hooked(line);
            assert_eq!(*heavy > 0, hooked != *line, "{line}");
            let _ = std::fs::remove_file(&calls);
            let plain = t.run(shell, line);
            assert!(!calls.exists(), "{line}");
            let queued = t.run(shell, &hooked);
            assert_eq!(queued, plain, "{shell}: {line}\n{hooked}");
            let made = std::fs::read_to_string(&calls).unwrap_or_default();
            assert_eq!(
                made.lines()
                    .filter(|l| l.starts_with("run -- cargo test"))
                    .count(),
                *heavy,
                "{shell}: {line}\n{made}"
            );
        }
    }
}

/// The hook's own answer on stdin's JSON, and silence with 0 for what is none of its business.
#[test]
fn the_hook_answers_on_stdout() {
    let t = Tools::new("json");
    // `HOME` does not lead to the state directory, so without one of its own the test would read, and
    // set, the mode of the machine it runs on.
    let evenkeel = |args: &[&str]| {
        let mut cmd = Command::new(BIN);
        cmd.args(args).env_clear().stdin(Stdio::piped());
        cmd.env("PATH", t.path()).env("HOME", &t.0);
        cmd.env("EVENKEEL_STATE_DIR", t.0.join("state"));
        cmd
    };
    let ask = |input: &str| {
        let mut child = evenkeel(&["hook"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout)
            .unwrap()
            .replace(BIN, "evenkeel")
    };
    let input = r#"{"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"cargo test 'é\n'","description":"d"}}"#;
    let want = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"command":"evenkeel run -- cargo test 'é\n'","description":"d","timeout":600000}}}"#;
    let got: serde_json::Value = serde_json::from_str(&ask(input)).unwrap();
    assert_eq!(
        got,
        serde_json::from_str::<serde_json::Value>(want).unwrap()
    );
    // Where evenkeel only records, nothing waits for a turn, and the agent's own time limit stays.
    let mode = |to: &str| {
        let out = evenkeel(&["mode", to]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let decides = ask(input);
    mode("shadow");
    assert_eq!(ask(input), decides.replace(r#","timeout":600000"#, ""));
    mode("decide");
    assert_eq!(ask(input), decides);
    for other in [
        "",
        "{",
        "[]",
        r#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#,
        r#"{"tool_name":"Edit"}"#,
    ] {
        assert_eq!(ask(other), "", "{other}");
    }
    // The user's settings refuse it: the line stays as the rule knows it.
    std::fs::create_dir(t.0.join(".claude")).unwrap();
    let settings = t.0.join(".claude/settings.json");
    std::fs::write(
        settings,
        r#"{"permissions":{"deny":["Bash(cargo test *)"]}}"#,
    )
    .unwrap();
    assert_eq!(ask(input), "");
}
