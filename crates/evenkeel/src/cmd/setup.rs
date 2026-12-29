//! `evenkeel setup [--apply]`: what puts evenkeel into the coding agents of this machine. For Claude
//! Code that is a plugin whose files this program carries: `--apply` writes them into a folder of the
//! user's and installs the plugin from there. For every other agent it prints the lines for the
//! instructions file it reads and the command of the MCP server. Nothing comes from the network.

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use evenkeel_core::config;
use evenkeel_sys::spawn::{Captured, Exit, Input, Output, capture, is_executable};
use serde_json::Value;

use crate::cli::DoctorOpts;
use crate::exit::{ExitStatus, Io};
use crate::support::problem;
use crate::text::escaped;

type Env = (OsString, OsString);

/// What an agent without the plugin adds to the instructions file it reads.
pub const AGENTS_SNIPPET: &str = "Heavy commands (builds, test suites, type checks) run through \
evenkeel, a queue that all agents on this
machine share: `evenkeel run -- <command>`. It waits for its turn, runs the command and exits with the
command's own status. Run it in the background if your shell has a time limit, and do not start it again
while it waits. Add `--lock <name>` for something only one command may use at a time, such as a phone or a
simulator. Servers and watchers, which never end, run without it.";

/// The agent the plugin is for: its program.
const CLAUDE: &str = "claude";
/// The plugin's id: its name and its marketplace's.
pub const PLUGIN: &str = "evenkeel@evenkeel";
const UNDO: &str = "claude plugin uninstall evenkeel@evenkeel; claude plugin marketplace remove \
                    evenkeel";

macro_rules! files {
    ($($path:literal),* $(,)?) => {
        [$(($path, include_str!(concat!("../../../../", $path)))),*]
    };
}

/// The plugin and the marketplace that offers it, by their paths in the repository, which are the paths
/// in the folder [`write`] fills.
const FILES: [(&str, &str); 9] = files![
    ".claude-plugin/marketplace.json",
    "plugin/.claude-plugin/plugin.json",
    "plugin/.mcp.json",
    "plugin/LICENSE",
    "plugin/README.md",
    "plugin/hooks/hooks.json",
    "plugin/skills/heavy-commands/SKILL.md",
    "plugin/skills/queue-setup/SKILL.md",
    "plugin/skills/slow-builds/SKILL.md",
];

/// Where a plugin's hooks are, below its folder.
const HOOKS: &str = "hooks/hooks.json";

/// Whether the plugin is installed and enabled, as Claude Code's own `plugin list --json` says.
pub enum PluginState {
    /// Enabled for the user.
    Enabled(Installed),
    /// Enabled for the current project alone, so not in the user's other projects.
    ProjectOnly,
    Absent,
    CouldNotTell(String),
}

/// The plugin as it is installed.
pub struct Installed {
    pub version: String,
    /// The program its hook calls; `None` when its files cannot be read.
    pub calls: Option<PathBuf>,
}

/// The first executable file named `name` in an absolute entry of `path`.
fn find(name: &str, path: &OsStr) -> Option<PathBuf> {
    let dirs = std::env::split_paths(path).filter(|d| d.is_absolute());
    dirs.map(|d| d.join(name)).find(|p| is_executable(p))
}

/// The program `name` that `PATH` leads to.
pub fn on_path(name: &str) -> Option<PathBuf> {
    find(name, &std::env::var_os("PATH").unwrap_or_default())
}

/// Claude Code's program, when `PATH` has one.
pub fn claude() -> Option<PathBuf> {
    on_path(CLAUDE)
}

/// What a program that [`captured`] gave up on is said to have given.
pub(crate) const TIMED_OUT: &str = "no answer within 10s";

/// `program args` to its end with stdin `/dev/null`, in a process group of its own that is killed
/// after 10 s: an agent's program can be a wrapper whose own child holds the output open.
pub(crate) fn captured(program: &OsStr, args: &[OsString], env: &[Env]) -> io::Result<Captured> {
    let limit = Duration::from_secs(10);
    capture(
        program,
        args,
        env,
        Input::Null,
        Output::Captured,
        limit,
        1 << 20,
    )
}

/// [`captured`] of `program args`: its output when it exits 0, else why it gave none.
fn answer(program: &OsStr, args: &[&str]) -> Result<Vec<u8>, String> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let env: Vec<Env> = std::env::vars_os().collect();
    match captured(program, &args, &env) {
        Ok(c) if c.exit == Exit::Code(0) => Ok(c.stdout),
        Ok(c) => Err(failed(&c)),
        Err(e) if e.kind() == ErrorKind::TimedOut => Err(TIMED_OUT.into()),
        Err(e) => Err(e.to_string()),
    }
}

/// How the program of `c` ended, and the last line it left on stderr, if any.
pub(crate) fn failed(c: &Captured) -> String {
    let how = match c.exit {
        Exit::Code(n) => format!("exited {n}"),
        Exit::Signal(n) => format!("was killed by signal {n}"),
    };
    match last_line(&c.stderr) {
        line if line.is_empty() => how,
        line => format!("{how}: {line}"),
    }
}

/// The last line of `bytes`, escaped for a terminal.
pub(crate) fn last_line(bytes: &[u8]) -> String {
    let line = bytes.trim_ascii().rsplit(|&b| b == b'\n').next();
    escaped(line.unwrap_or_default())
}

/// The plugin's state in the Claude Code `program`, from its `plugin list --json`: an array with an
/// entry per scope, a project's enabled only inside it.
pub fn plugin_state(program: &Path) -> PluginState {
    let out = match answer(program.as_os_str(), &["plugin", "list", "--json"]) {
        Ok(out) => out,
        Err(why) => return PluginState::CouldNotTell(why),
    };
    let list: Value = serde_json::from_slice(&out).unwrap_or_default();
    let Some(list) = list.as_array() else {
        return PluginState::CouldNotTell("its list is not in the shape known".into());
    };
    let ours = |e: &&Value| e["id"] == PLUGIN && e["enabled"] == true;
    let project = |e: &Value| e["scope"] == "project" || e["scope"] == "local";
    let found: Vec<&Value> = list.iter().filter(ours).collect();
    match found.iter().find(|e| !project(e)) {
        Some(e) => {
            let text = |key: &str| e[key].as_str();
            // One from a folder is read there, any other from Claude Code's copy.
            let folder = text("readFromFolder").or(text("installPath"));
            PluginState::Enabled(Installed {
                version: text("folderVersion")
                    .or(text("version"))
                    .unwrap_or("")
                    .into(),
                calls: folder.and_then(|f| calls(Path::new(f))),
            })
        }
        None if found.is_empty() => PluginState::Absent,
        None => PluginState::ProjectOnly,
    }
}

/// The program the hook of the plugin in `folder` calls, looked up on `PATH` when it is a bare name.
fn calls(folder: &Path) -> Option<PathBuf> {
    let hooks = std::fs::read(folder.join(HOOKS)).ok()?;
    let hooks: Value = serde_json::from_slice(&hooks).ok()?;
    let program = hooks["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str()?;
    if program.contains('/') {
        return Some(program.into());
    }
    Some(on_path(program).unwrap_or_else(|| program.into()))
}

/// The text of the plugin's file `path`, with `me` as the program that its hook and its MCP server
/// call: what `PATH` an agent's own processes have is not known here.
fn filled(path: &str, text: &str, me: &str) -> String {
    if path != "plugin/.mcp.json" && !path.ends_with(HOOKS) {
        return text.into();
    }
    fn fill(v: &mut Value, me: &str) {
        match v {
            Value::Object(o) => {
                for (key, v) in o {
                    match (key.as_str(), v.as_str()) {
                        ("command", Some("evenkeel")) => *v = me.into(),
                        _ => fill(v, me),
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| fill(v, me)),
            _ => {}
        }
    }
    let Ok(mut doc) = serde_json::from_str(text) else {
        return text.into();
    };
    fill(&mut doc, me);
    format!("{doc:#}\n")
}

/// Writes the plugin's files into `dir`, each in one step. It refuses a folder that is a link: that one
/// leads to files that are not this program's to replace, such as a clone's.
fn write(dir: &Path, me: &str) -> io::Result<()> {
    for (path, text) in FILES {
        let to = dir.join(path);
        let folders = to.ancestors().skip(1).take_while(|p| p.starts_with(dir));
        for folder in folders {
            if folder.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                let why = format!(
                    "{} is a link",
                    escaped(folder.as_os_str().as_encoded_bytes())
                );
                return Err(io::Error::other(why));
            }
        }
        if let Some(folder) = to.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let aside = to.with_extension(format!("new-{}", std::process::id()));
        let written = std::fs::write(&aside, filled(path, text, me));
        written
            .and_then(|()| std::fs::rename(&aside, &to))
            .inspect_err(|_| _ = std::fs::remove_file(&aside))?;
    }
    Ok(())
}

/// `text` as one word of a POSIX shell.
fn word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@:=".contains(c);
    match !text.is_empty() && text.chars().all(plain) {
        true => text.into(),
        false => format!("'{}'", text.replace('\'', r"'\''")),
    }
}

/// Says what there is to do for the agents, and with `apply` does it for Claude Code: writes the plugin,
/// runs the two commands that install it, each with stdin `/dev/null`, stops at one that fails (1), and
/// ends with `doctor`, whose status it exits with. Both commands may be repeated.
pub fn run(apply: bool, io: &mut Io) -> ExitStatus {
    let (dir, me) = match (config::plugin_dir(), std::env::current_exe()) {
        (Ok(dir), Ok(me)) => (dir, me),
        (Err(e), _) => return problem(io, "setup", &e.text()),
        (_, Err(e)) => return problem(io, "setup", &format!("cannot tell its own path: {e}")),
    };
    let (Some(at), Some(me)) = (dir.to_str(), me.to_str()) else {
        return problem(
            io,
            "setup",
            "a path that is not UTF-8 cannot go into the plugin",
        );
    };
    let claude = claude();
    let commands = [
        vec!["plugin", "marketplace", "add", at],
        vec!["plugin", "install", PLUGIN],
    ];
    let line = |args: &[&str]| {
        let words: Vec<String> = args.iter().map(|a| word(a)).collect();
        format!("{CLAUDE} {}", words.join(" "))
    };
    if !apply {
        let mut text = format!(
            "evenkeel setup --apply writes the plugin for Claude Code to\n  {at}\n\
             (a hook that puts heavy commands into the queue, an MCP server that answers questions, \
             three skills;\nthey call {me})",
        );
        match claude {
            None => text += ".\nClaude Code is not on PATH, so nothing installs it.\n",
            Some(_) => {
                text += " and runs\n";
                commands
                    .iter()
                    .for_each(|c| text += &format!("  {}\n", line(c)));
                text += &format!("To undo: {UNDO}\n");
            }
        }
        text += &format!(
            "\nFor any other agent, add this to the instructions file it reads:\n\n{AGENTS_SNIPPET}\n\n\
             Its MCP server is the command {me} mcp, for Codex:\n  \
             codex mcp add evenkeel -- {} mcp\n\
             An agent that reads Agent Skills can use the folders in\n  {at}/plugin/skills",
            word(me)
        );
        return io.out(&text).map_or_else(|s| s, |()| ExitStatus::Ok);
    }
    if let Err(e) = write(&dir, me) {
        return problem(
            io,
            "setup",
            &format!("cannot write the plugin to {at}: {e}"),
        );
    }
    if let Err(s) = io.out(&format!("wrote the plugin to {at}; it calls {me}")) {
        return s;
    }
    let Some(program) = claude else {
        return problem(
            io,
            "setup",
            "claude is not on PATH, so nothing was installed",
        );
    };
    for args in &commands {
        let status = Command::new(&program)
            .args(args)
            .stdin(Stdio::null())
            .status();
        let failed = match status {
            Ok(s) if s.success() => continue,
            Ok(s) => s
                .code()
                .map_or("was killed by a signal".into(), |n| format!("exited {n}")),
            Err(e) => format!("did not start: {e}"),
        };
        return problem(io, "setup", &format!("{} {failed}", line(args)));
    }
    if let Err(s) = io.out("a session that is open already has it after /reload-plugins\n") {
        return s;
    }
    crate::cmd::doctor::run(&DoctorOpts::default(), io)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program carries every file of the plugin's folder: one that is only in the repository would
    /// be missing from every installation. Mutation: leave a skill out of the list.
    #[test]
    fn every_file_of_the_plugin_is_carried() {
        fn below(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                match p.is_dir() {
                    true => below(&p, out),
                    false => out.push(p),
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut there = vec![root.join(".claude-plugin/marketplace.json")];
        below(&root.join("plugin"), &mut there);
        there.retain(|p| p.file_name() != Some(OsStr::new(".DS_Store")));
        there.sort();
        let carried: Vec<PathBuf> = FILES.iter().map(|f| root.join(f.0)).collect();
        assert_eq!(there, carried);
    }

    /// The hook and the server call the program by its path, each as a program with arguments and not
    /// as a line for a shell; nothing else changes. Mutation: leave the bare name.
    #[test]
    fn the_plugin_calls_this_program() {
        let me = "/opt/with a space/evenkeel";
        let doc = |path: &str| -> Value {
            let text = FILES.iter().find(|f| f.0 == path).unwrap().1;
            serde_json::from_str(&filled(path, text, me)).unwrap()
        };
        let hook = &doc("plugin/hooks/hooks.json")["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"], "Bash");
        let (one, args) = (&hook["hooks"][0], serde_json::json!(["hook"]));
        assert_eq!((&one["command"], &one["args"]), (&me.into(), &args));
        let server = &doc("plugin/.mcp.json")["mcpServers"]["evenkeel"];
        let args = serde_json::json!(["mcp"]);
        assert_eq!((&server["command"], &server["args"]), (&me.into(), &args));
        assert_eq!(
            filled("plugin/README.md", "command evenkeel", me),
            "command evenkeel"
        );
    }

    /// The plugin is of the program's version, so that `doctor` can tell an old one.
    #[test]
    fn the_plugin_has_the_programs_version() {
        let (_, text) = FILES[1];
        let doc: Value = serde_json::from_str(text).unwrap();
        assert_eq!(doc["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn words_of_a_shell() {
        let rows = [
            ("/a/b-c_1.x", "/a/b-c_1.x"),
            ("/a b", "'/a b'"),
            ("it's", r"'it'\''s'"),
        ];
        for (text, want) in rows {
            assert_eq!(word(text), want);
        }
    }
}
