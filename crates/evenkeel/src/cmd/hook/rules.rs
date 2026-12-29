//! What the agent's own settings refuse, or ask about first. Such a rule names a command by how it
//! starts, and `evenkeel run --` before it would take it out of the rule: so a command that a rule
//! speaks of stays as it is. Rules given on the agent's command line (`--settings`,
//! `--disallowedTools`) are not to be seen from here.

use std::io::ErrorKind::NotFound;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The patterns of the settings' `Bash(…)` rules under `deny` and `ask`; `None` when a settings
/// file is there and cannot be read, and then every command stays as it is.
#[derive(Debug)]
pub struct Rules(Option<Vec<String>>);

impl Rules {
    /// The rules in force for a session in `project`: the machine's, the user's and the project's.
    pub fn of(project: Option<&Path>) -> Rules {
        let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        let home = || Some(PathBuf::from(var("HOME")?).join(".claude"));
        let user = var("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(home);
        let project = project.map(|p| p.join(".claude"));
        let machine = match cfg!(target_os = "macos") {
            true => "/Library/Application Support/ClaudeCode",
            false => "/etc/claude-code",
        };
        let machine = Path::new(machine);
        let parts = std::fs::read_dir(machine.join("managed-settings.d"));
        let parts = parts.into_iter().flatten().flatten().map(|e| e.path());
        let mut files = vec![machine.join("managed-settings.json")];
        files.extend(parts.filter(|p| p.extension().is_some_and(|e| e == "json")));
        // The second is what the organisation's server last sent.
        for name in ["settings.json", "remote-settings.json"] {
            files.extend(user.iter().map(|d| d.join(name)));
        }
        for name in ["settings.json", "settings.local.json"] {
            files.extend(project.iter().map(|d| d.join(name)));
        }
        let managed = Path::new("/Library/Managed Preferences");
        let own = var("USER").map(|u| managed.join(u));
        let mut managed = std::iter::once(managed.to_owned()).chain(own);
        if managed.any(|d| speaks_of_bash(&d.join("com.anthropic.claudecode.plist"))) {
            return Rules(None);
        }
        Rules::read(&files)
    }

    pub fn read(files: &[PathBuf]) -> Rules {
        let mut all = Vec::new();
        for file in files {
            let settings: Value = match std::fs::read(file).map(|b| serde_json::from_slice(&b)) {
                Ok(Ok(v)) => v,
                Err(e) if e.kind() == NotFound => continue,
                _ => return Rules(None),
            };
            let lists = ["deny", "ask"].map(|k| settings.pointer(&format!("/permissions/{k}")));
            let rules = lists.into_iter().flatten().filter_map(Value::as_array);
            let rules = rules.flatten().filter_map(Value::as_str);
            all.extend(rules.filter_map(pattern));
        }
        Rules(Some(all))
    }

    /// The one rule `rule`.
    #[cfg(test)]
    pub fn only(rule: &str) -> Rules {
        Rules(Some(pattern(rule).into_iter().collect()))
    }

    /// Whether a rule may speak of a command that starts as `text` does.
    pub fn speak_of(&self, text: &str) -> bool {
        let Rules(Some(all)) = self else {
            return true;
        };
        all.iter().any(|p| starts_as(text, p))
    }
}

/// Whether a device manager's settings may have a rule for a shell command. They are a binary property
/// list, which is not decoded here; it holds such a text as it is.
fn speaks_of_bash(file: &Path) -> bool {
    match std::fs::read(file) {
        Ok(b) => b.windows(4).any(|w| w == b"Bash"),
        Err(e) => e.kind() != NotFound,
    }
}

/// The start of a command that `rule` names, `*` in it any text; `None` for another tool's rule.
fn pattern(rule: &str) -> Option<String> {
    let of = rule.strip_prefix("Bash")?;
    if of.is_empty() {
        return Some(String::new());
    }
    let of = of.strip_prefix('(')?.strip_suffix(')')?;
    let start = of.strip_suffix(":*").or(of.strip_suffix(" *"));
    Some(start.unwrap_or(of).to_owned())
}

/// Whether `text` starts as `pattern` says.
fn starts_as(text: &str, pattern: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().and_then(|p| text.strip_prefix(p));
    let next = |rest: &str, part: &str| {
        let at = rest.find(part)? + part.len();
        rest.get(at..).map(str::to_owned)
    };
    first.is_some_and(|rest| {
        parts
            .try_fold(rest.to_owned(), |rest, p| next(&rest, p))
            .is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rule speaks of the commands it would match, and of a few more that start the same way; one
    /// for another tool, and an `allow`, speak of none. Mutation: read `deny` alone.
    #[test]
    fn what_a_rule_speaks_of() {
        let dir = std::env::temp_dir().join(format!("evenkeel-rules-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let rules = |text: &str| {
            std::fs::write(&file, text).unwrap();
            Rules::read(&[dir.join("none.json"), file.clone()])
        };
        for (rule, line, want) in [
            ("Bash(cargo test *)", "cargo test -p x", true),
            ("Bash(cargo test:*)", "cargo test", true),
            ("Bash(cargo test)", "cargo test && ls", true),
            ("Bash(cargo publish *)", "cargo test", false),
            (
                "Bash(cargo * --release)",
                "cargo build -p x --release",
                true,
            ),
            ("Bash(cargo * --release)", "cargo build -p x", false),
            ("Bash(*)", "cargo build", true),
            ("Bash", "cargo build", true),
            ("BashOutput", "cargo build", false),
            ("Read(cargo *)", "cargo build", false),
        ] {
            for list in ["deny", "ask"] {
                let r = rules(&format!(r#"{{"permissions":{{"{list}":["{rule}"]}}}}"#));
                assert_eq!(r.speak_of(line), want, "{list} {rule}: {line}");
            }
            let r = rules(&format!(r#"{{"permissions":{{"allow":["{rule}"]}}}}"#));
            assert!(!r.speak_of(line), "allow {rule}");
        }
        assert!(!rules("{}").speak_of("cargo test"));
        // What cannot be read may hold any rule.
        assert!(rules("{").speak_of("cargo test"));
        for (text, want) in [
            ("bplist00_\x10\x10Bash(cargo test)", true),
            ("bplist00", false),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(speaks_of_bash(&file), want, "{text}");
        }
        assert!(!speaks_of_bash(&dir.join("none")) && speaks_of_bash(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
