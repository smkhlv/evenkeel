//! `evenkeel hook`: a coding agent's hook hands over the shell command it is about to run, and gets it
//! back with `evenkeel run --` before each heavy program in it, so that the agent need not know of the
//! queue. It decides nothing about permission: the agent's own rules judge the command as it then is,
//! and one that a rule to refuse or to ask speaks of is left as it was, so that the rule still finds it. A
//! command it does not understand, and everything that goes wrong here, leaves the command alone.

mod rules;
mod shapes;
mod shell;

use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use evenkeel_core::config;
use evenkeel_core::engine::Engine;
use serde_json::{Value, json};

use crate::exit::{ExitStatus, Io};
use crate::launchers;
use crate::support::said;
use rules::Rules;
use shapes::{Own, heavy};
use shell::Word;

/// The most of a hook's input that is read; a longer one is no command a person wrote.
const MAX_INPUT: u64 = 8 << 20;
/// How long the agent may let a queued command take, waiting included, when it says no limit of its own:
/// the most Claude Code allows by default.
const MOST_MS: u64 = 600_000;
/// An assignment before a command that keeps it out of the queue.
const OFF: &str = "EVENKEEL_HOOK=off";

pub fn run(line: Option<&str>, io: &mut Io) -> ExitStatus {
    let mut input = Vec::new();
    if line.is_none() {
        let read = std::io::stdin()
            .lock()
            .take(MAX_INPUT)
            .read_to_end(&mut input);
        if read.is_err() {
            return ExitStatus::Ok;
        }
    }
    let input: Value = serde_json::from_slice(&input).unwrap_or_default();
    let project = || {
        let set = std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from);
        let told = || Some(PathBuf::from(input.get("cwd")?.as_str()?));
        set.or_else(told).or_else(|| std::env::current_dir().ok())
    };
    let hook = Hook {
        own: config::paths().map(|p| Own::read(&p)).unwrap_or_default(),
        path: path(),
        me: std::env::current_exe().unwrap_or_default(),
        rules: &|| Rules::of(project().as_deref()),
    };
    if let Some(line) = line {
        return said(io, hook.rewrite(line).as_deref().unwrap_or(line));
    }
    let most = || {
        let most = std::env::var("BASH_MAX_TIMEOUT_MS").ok();
        let most = most.and_then(|ms| ms.parse().ok()).unwrap_or(MOST_MS);
        (!only_records()).then_some(most)
    };
    match hook.answer(&input, &most) {
        Some(answer) => said(io, &answer.to_string()),
        None => ExitStatus::Ok,
    }
}

/// Whether evenkeel only records on this machine, so that no command waits for its turn.
fn only_records() -> bool {
    let engine = Engine::open_read_only().ok().flatten();
    engine
        .and_then(|e| e.config().ok())
        .is_some_and(|c| c.shadow)
}

/// The folders programs are found in.
fn path() -> Vec<PathBuf> {
    std::env::var_os("PATH").map_or(Vec::new(), |p| std::env::split_paths(&p).collect())
}

/// Commands of the shell itself that come before the one a line is for.
const BEFORE: [&str; 8] = [
    "cd", "pushd", "export", "set", "source", ".", "echo", "true",
];

/// Commands of the shell itself that may give it another `PATH`.
const SETS_PATH: [&str; 4] = ["source", ".", "eval", "unset"];

/// The words of the command that a question about the command line `line` is about, as they are
/// written but for the quotes: its first heavy one, else its first that does more than prepare for
/// another.
pub fn command_of(line: &str, paths: Option<&config::Paths>) -> Option<Vec<String>> {
    let hook = Hook {
        own: paths.map(Own::read).unwrap_or_default(),
        path: path(),
        me: PathBuf::new(),
        rules: &|| Rules::of(None),
    };
    let texts = |words: &[Word]| words.iter().map(|w| w.text.clone()).collect::<Vec<_>>();
    // What the shell reader does not follow is still a command to ask about.
    let Some(commands) = shell::commands(line) else {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        return Some(words).filter(|w| !w.is_empty());
    };
    let heavy = commands.iter().find_map(|c| {
        let place = hook.place(line, c)?;
        c.get(place.program..).map(texts)
    });
    let prepares = |c: &[Word]| c.first().is_some_and(|w| BEFORE.contains(&w.text.as_str()));
    let own = || commands.iter().find(|c| !prepares(c)).or(commands.first());
    heavy.or_else(|| own().map(|c| texts(c)))
}

/// What the answer to one command rests on.
struct Hook<'a> {
    own: Own,
    /// Where programs are found, and where this one is.
    path: Vec<PathBuf>,
    me: PathBuf,
    /// The agent's rules, read when a command is heavy.
    rules: &'a dyn Fn() -> Rules,
}

/// Whether `file` is a program.
fn runs(file: &Path) -> bool {
    let meta = file.metadata();
    meta.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

impl Hook<'_> {
    /// What to tell the agent about `input`, which its hook read before a tool's use; `None` says
    /// nothing, and the command runs as it is. The changed input is the whole of it, since it
    /// replaces the agent's. A command that the agent waits for gets the time limit `most`, in
    /// milliseconds, so that there is room for its turn to come; `None` where nothing waits, and
    /// the limit stays the agent's.
    fn answer(&self, input: &Value, most: &dyn Fn() -> Option<u64>) -> Option<Value> {
        if input.get("tool_name")?.as_str()? != "Bash" {
            return None;
        }
        let mut tool = input.get("tool_input")?.as_object()?.clone();
        let line = self.rewrite(tool.get("command")?.as_str()?)?;
        tool.insert("command".into(), line.into());
        let waits = tool.get("run_in_background") != Some(&Value::Bool(true));
        let limit = tool.get("timeout").and_then(Value::as_u64);
        if let Some(most) = waits.then(most).flatten().filter(|m| limit < Some(*m)) {
            tool.insert("timeout".into(), most.into());
        }
        Some(json!({
            "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": tool }
        }))
    }

    /// `line` with `evenkeel run --` before each of its heavy programs; `None` when it has none, or
    /// a rule speaks of one.
    fn rewrite(&self, line: &str) -> Option<String> {
        let commands = shell::commands(line)?;
        let heavy = commands
            .iter()
            .filter_map(|c| Some((c, self.place(line, c)?)));
        let heavy: Vec<(&Vec<Word>, Place)> = heavy.collect();
        let me = (!heavy.is_empty()).then(|| self.evenkeel(line, &commands))??;
        let rules = (self.rules)();
        // A rule may be written for the command with its launchers, or without them.
        let spoken_of = |words: &[Word]| {
            let plain: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
            let as_it_is = words.first().and_then(|w| line.get(w.at..));
            as_it_is.is_none_or(|t| rules.speak_of(t)) || rules.speak_of(&plain.join(" "))
        };
        let ruled = |(words, place): &(&Vec<Word>, Place)| {
            (0..=place.program).any(|from| words.get(from..).is_none_or(spoken_of))
        };
        // One may be for the whole line, such as `cd * && cargo test`.
        if rules.speak_of(line) || heavy.iter().any(ruled) {
            return None;
        }
        let mut at: Vec<usize> = heavy.iter().map(|(_, place)| place.at).collect();
        at.sort_unstable();
        let mut out = line.to_owned();
        for at in at.into_iter().rev() {
            out.insert_str(at, &format!("{me} run -- "));
        }
        Some(out)
    }

    /// Whether `program` can be started: named by its path, or found on `PATH`. One that is not
    /// is a function or an alias of the shell, which only the shell can run.
    fn starts(&self, program: &str) -> bool {
        let mut fixed = self.path.iter().filter(|d| d.is_absolute());
        program.contains('/') || fixed.any(|d| runs(&d.join(program)))
    }

    /// How `line`, which runs `commands`, can call this very program: by its name when that is what
    /// `PATH` leads to and the line leaves `PATH` alone, else by its path; `None` when that would need
    /// quoting. A relative directory on `PATH` leads to another file in each project.
    fn evenkeel(&self, line: &str, commands: &[Vec<Word>]) -> Option<String> {
        let sets = |c: &Vec<Word>| {
            c.first()
                .is_some_and(|w| SETS_PATH.contains(&w.text.as_str()))
        };
        let same = !line.contains("PATH=") && !commands.iter().any(sets);
        let fixed = self.path.iter().take_while(|d| d.is_absolute());
        let found = fixed.map(|d| d.join("evenkeel")).find(|p| runs(p));
        let this = |p: PathBuf| p.canonicalize().ok() == self.me.canonicalize().ok();
        if same && found.is_some_and(this) {
            return Some("evenkeel".into());
        }
        let plain = |b: &u8| b.is_ascii_alphanumeric() || b"/._-+".contains(b);
        let me = self.me.as_os_str().as_bytes();
        let plain = me.starts_with(b"/") && me.iter().all(plain);
        plain.then(|| String::from_utf8_lossy(me).into_owned())
    }

    /// Where `evenkeel run --` goes in the command of `words`, when it is a heavy one: before its
    /// program, past assignments and launchers, but before a launcher that belongs inside, such as
    /// `timeout`.
    fn place(&self, line: &str, words: &[Word]) -> Option<Place> {
        let mut rest = words;
        let mut before = None;
        loop {
            while let Some((w, after)) = rest.split_first().filter(|(w, _)| assigns(line, w)) {
                if w.text == OFF {
                    return None;
                }
                rest = after;
            }
            let texts: Vec<&str> = rest.iter().map(|w| w.text.as_str()).collect();
            let Some((launcher, own)) = launchers::first(&texts) else {
                break;
            };
            // Under `env -u NAME` evenkeel may miss a variable of its own.
            if launcher.outside || (launcher.name == "env" && own? > 1) {
                before = before.or(rest.first().map(|w| w.at));
            }
            rest = rest.get(own?..)?;
        }
        let program = rest.first()?;
        let queued = heavy(rest, &self.own) && self.starts(&program.text);
        queued.then_some(Place {
            at: before.unwrap_or(program.at),
            program: words.len() - rest.len(),
        })
    }
}

/// Where the words go in a command, and which of its words is the heavy program.
struct Place {
    at: usize,
    program: usize,
}

/// Whether `w` assigns a variable: its name and the `=` stand in `line` unquoted.
fn assigns(line: &str, w: &Word) -> bool {
    let raw = line.get(w.at..).unwrap_or_default().as_bytes();
    let name = raw
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_');
    let n = name.count();
    n > 0 && !raw.first().is_some_and(u8::is_ascii_digit) && raw.get(n) == Some(&b'=')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory with evenkeel and the named tools.
    struct Tools(PathBuf);

    impl Tools {
        fn new(tag: &str) -> (Tools, Hook<'static>) {
            let dir =
                std::env::temp_dir().join(format!("evenkeel-hook-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir(&dir).unwrap();
            for name in ["evenkeel", "cargo", "npm", "xcodebuild", "make"] {
                std::fs::write(dir.join(name), "").unwrap();
                let run = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(dir.join(name), run).unwrap();
            }
            std::fs::write(dir.join("ninja"), "").unwrap();
            let hook = Hook {
                own: Own::default(),
                path: vec![dir.clone()],
                me: dir.join("evenkeel"),
                rules: &|| Rules::read(&[]),
            };
            (Tools(dir), hook)
        }
    }

    /// A question about a command line is about its first heavy command, else its first after
    /// what prepares for it; one the shell reader does not follow is taken word by word. Mutation:
    /// take the first command always.
    #[test]
    fn which_command_a_question_is_about() {
        let of = |line: &str| command_of(line, None).map(|w| w.join("|"));
        let heavy = "cd core && RUST_LOG=x nice /opt/bin/cargo test -p 'a b' 2>&1 | tail -5";
        assert_eq!(of(heavy).as_deref(), Some("/opt/bin/cargo|test|-p|a b"));
        assert_eq!(of("cd a && ls -la; pwd").as_deref(), Some("ls|-la"));
        assert_eq!(of("cd a").as_deref(), Some("cd|a"));
        assert_eq!(of("make 'unfinished").as_deref(), Some("make|'unfinished"));
        assert_eq!((of(""), of("  ")), (None, None));
    }

    impl Drop for Tools {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The words go before each heavy program and nothing else changes: past assignments and
    /// launchers, before a `timeout`, and by its path where the line sets `PATH`. A command that names
    /// the way out, one whose program only the shell knows, and one with an option that changes
    /// what a launcher does stay as they are. Mutation: insert at the command's first word.
    #[test]
    fn where_the_words_go() {
        let (tools, hook) = Tools::new("place");
        let path = tools.0.join("evenkeel");
        let by_path = |line: &str| line.replace('@', &format!("{} run --", path.display()));
        for (line, want) in [
            ("cargo test", "@ cargo test"),
            (
                "cd a && ./gradlew check 2>&1 | tail -5",
                "cd a && @ ./gradlew check 2>&1 | tail -5",
            ),
            (
                "A=1 cargo test; cargo build &",
                "A=1 @ cargo test; @ cargo build &",
            ),
            (
                "(B='x y' nice -n 10 cargo test) | tail",
                "(B='x y' nice -n 10 @ cargo test) | tail",
            ),
            (
                "env A=1 caffeinate -dims cargo test",
                "env A=1 caffeinate -dims @ cargo test",
            ),
            ("time -p cargo test", "time -p @ cargo test"),
            (
                "timeout -k 5 600 nice cargo test",
                "@ timeout -k 5 600 nice cargo test",
            ),
            (
                "nice xcrun xcodebuild build",
                "nice @ xcrun xcodebuild build",
            ),
            ("arch -x86_64 make -j4", "@ arch -x86_64 make -j4"),
            (
                "A=1 env -u B C=1 cargo test",
                "A=1 @ env -u B C=1 cargo test",
            ),
            (
                "echo $(cargo test 2>&1 | tail -1)",
                "echo $(@ cargo test 2>&1 | tail -1)",
            ),
            (
                "export PATH=/y:$PATH; cargo test",
                "export PATH=/y:$PATH; # cargo test",
            ),
            (
                "source ./env.sh && cargo test",
                "source ./env.sh && # cargo test",
            ),
            (". ./env.sh; cargo test", ". ./env.sh; # cargo test"),
            (
                "eval \"$(tool env)\" && cargo test",
                "eval \"$(tool env)\" && # cargo test",
            ),
        ] {
            let want = by_path(&want.replace('@', "evenkeel run --").replace('#', "@"));
            assert_eq!(hook.rewrite(line), Some(want), "{line}");
        }
        for line in [
            "ls",
            "EVENKEEL_HOOK=off cargo test",
            "A=1 EVENKEEL_HOOK=off nice cargo test",
            "command -v cargo test",
            "xcrun --find xcodebuild",
            "env -i cargo test",
            "sudo cargo test",
            "evenkeel run -- cargo test",
            // Neither is on `PATH`, or can be run.
            "bazel test //...",
            "ninja all",
            "cat > f <<EOF\ncargo test\nEOF",
        ] {
            assert_eq!(hook.rewrite(line), None, "{line}");
        }
    }

    /// Another evenkeel first on `PATH`, or a relative directory there, which a project could fill, and
    /// the line names this one by its path; a rule to refuse or to ask that speaks of the command, with its
    /// launchers or without, leaves the line alone. Mutations: call whatever `PATH` finds; look at the
    /// program alone.
    #[test]
    fn whom_the_line_calls_and_who_refuses() {
        let (tools, mut hook) = Tools::new("calls");
        let by_path = format!("{} run -- cargo test", tools.0.join("evenkeel").display());
        assert_eq!(
            hook.rewrite("cargo test").as_deref(),
            Some("evenkeel run -- cargo test")
        );
        hook.path.insert(0, "node_modules/.bin".into());
        assert_eq!(hook.rewrite("cargo test"), Some(by_path.clone()));
        let (other, _) = Tools::new("other");
        hook.path[0] = other.0.clone();
        assert_eq!(hook.rewrite("cargo test"), Some(by_path));

        for (rule, line, left) in [
            ("Bash(cargo test *)", "cd a && nice cargo test -p x", true),
            ("Bash(nice *)", "nice cargo test", true),
            ("Bash(cargo test *)", "\"cargo\"  test", true),
            ("Bash(cargo publish *)", "cargo test", false),
            ("Bash(cd * && cargo test *)", "cd a && cargo test", true),
            (
                "Bash(cargo test * && git *)",
                "cargo test -p x && git push",
                true,
            ),
        ] {
            let rules = || Rules::only(rule);
            let hook = Hook {
                own: Own::default(),
                path: hook.path.clone(),
                me: hook.me.clone(),
                rules: &rules,
            };
            assert_eq!(hook.rewrite(line).is_none(), left, "{line}");
        }
    }

    /// The answer carries every field of the input, with the command changed and, for a command the
    /// agent waits for, the time limit raised to the most there is, never lowered; it says nothing
    /// about permission. Where nothing waits for a turn, the limit is left alone. Another tool, a
    /// light command and an input that is none get no answer. Mutations: answer with the command
    /// alone; allow it; raise the limit always.
    #[test]
    fn what_the_agent_hears() {
        let (_tools, hook) = Tools::new("answer");
        let ask = |tool: &str, input: Value| {
            hook.answer(&json!({"tool_name": tool, "tool_input": input}), &|| {
                Some(600_000)
            })
        };
        let new = |input| json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "updatedInput": input}});
        let (old, line) = ("cargo test", "evenkeel run -- cargo test");
        for (input, want) in [
            (
                json!({"command": old, "description": "d"}),
                json!({"command": line, "description": "d", "timeout": 600_000}),
            ),
            (
                json!({"command": old, "timeout": 1000}),
                json!({"command": line, "timeout": 600_000}),
            ),
            (
                json!({"command": old, "timeout": 900_000}),
                json!({"command": line, "timeout": 900_000}),
            ),
            (
                json!({"command": old, "run_in_background": true}),
                json!({"command": line, "run_in_background": true}),
            ),
        ] {
            assert_eq!(ask("Bash", input), Some(new(want)));
        }
        assert_eq!(ask("Write", json!({"command": old})), None);
        assert_eq!(ask("Bash", json!({"command": "ls"})), None);
        assert_eq!(ask("Bash", json!({"command": 3})), None);
        assert_eq!(hook.answer(&Value::Null, &|| Some(1)), None);
        for limit in [json!({}), json!({"timeout": 1000})] {
            let with = |command: &str| {
                let mut input = limit.clone();
                input["command"] = command.into();
                input
            };
            let input = json!({"tool_name": "Bash", "tool_input": with(old)});
            assert_eq!(hook.answer(&input, &|| None), Some(new(with(line))));
        }
    }
}
