//! The repository's documents against the program. Every link and every Markdown name leads to a file,
//! every command and option they show exists, every configuration they show is one evenkeel reads, and no
//! file names a folder of the machine it was written on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_evenkeel");

fn root() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.ancestors().nth(2).unwrap().to_owned()
}

/// Every file of the repository below `dir`, by its path from the root. What git ignores is left out by
/// its folder's name.
fn files() -> BTreeSet<PathBuf> {
    fn below(root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let (e, skip) = (
                e.unwrap(),
                ["target", ".git", ".claude", "corpus", "artifacts"],
            );
            let name = e.file_name();
            match e.file_type().unwrap() {
                _ if skip.iter().any(|s| name == *s) || name == ".DS_Store" => {}
                t if t.is_dir() => below(root, &e.path(), out),
                _ => _ = out.insert(e.path().strip_prefix(root).unwrap().to_owned()),
            }
        }
    }
    let (root, mut out) = (root(), BTreeSet::new());
    below(&root, &root, &mut out);
    out
}

fn documents() -> Vec<(PathBuf, String)> {
    let md = |p: &PathBuf| p.extension().is_some_and(|e| e == "md");
    let read = |p: PathBuf| (p.clone(), std::fs::read_to_string(root().join(p)).unwrap());
    let found: Vec<_> = files().into_iter().filter(md).map(read).collect();
    assert!(found.len() >= 10, "{found:?}");
    found
}

/// `path` as it is said in `file`: from the root when it starts there, else from the file's folder.
fn said_in(file: &Path, path: &str) -> PathBuf {
    let from = match path.strip_prefix('/') {
        Some(path) => PathBuf::from(path),
        None => file.parent().unwrap().join(path),
    };
    let mut out = PathBuf::new();
    for c in from.components() {
        match c {
            Component::ParentDir => _ = out.pop(),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// The name a heading's link ends with on GitHub.
fn anchor(heading: &str) -> String {
    let text = heading.trim_start_matches('#').trim().to_lowercase();
    let kept = text
        .chars()
        .filter(|c| c.is_alphanumeric() || " -_".contains(*c));
    kept.map(|c| if c == ' ' { '-' } else { c }).collect()
}

/// The text of a document apart from its fenced blocks, and the blocks with their languages.
fn parts(text: &str) -> (String, Vec<(String, String)>) {
    let (mut prose, mut blocks, mut open) = (String::new(), Vec::new(), None);
    for line in text.lines() {
        match (line.trim_start().strip_prefix("```"), &mut open) {
            (Some(lang), None) => open = Some((lang.to_owned(), String::new())),
            (Some(_), Some(_)) => blocks.extend(open.take()),
            (None, Some((_, body))) => *body += &format!("{line}\n"),
            (None, None) => prose += &format!("{line}\n"),
        }
    }
    assert!(open.is_none(), "a fence is not closed:\n{text}");
    (prose, blocks)
}

/// What stands in backquotes in `prose`, which may go on in the next line.
fn spans(prose: &str) -> Vec<String> {
    let within = prose
        .split("\n\n")
        .flat_map(|p| p.split('`').skip(1).step_by(2));
    within.map(|s| s.replace('\n', " ")).collect()
}

/// A link leads to a file of the repository, and to a heading of it when it names one; a Markdown name in
/// any other text is a file's too. Mutations: rename a document; change a heading that a link names.
#[test]
fn every_link_leads_somewhere() {
    // Files of other projects, which an agent reads its instructions from.
    const OTHERS: [&str; 3] = ["GEMINI.md", "CLAUDE.md", "CLAUDE.local.md"];
    let (docs, files) = (documents(), files());
    let bases: BTreeSet<_> = files.iter().filter_map(|f| f.file_name()).collect();
    let headings: BTreeMap<&Path, BTreeSet<String>> = (docs.iter())
        .map(|(p, text)| {
            let of = parts(text).0;
            let of = of.lines().filter(|l| l.starts_with('#')).map(anchor);
            (p.as_path(), of.collect())
        })
        .collect();
    let mut wrong = Vec::new();
    for (file, text) in &docs {
        for link in text.split("](").skip(1).filter_map(|t| t.split(')').next()) {
            if link.contains("://") || link.starts_with("mailto:") {
                continue;
            }
            let (path, to) = link.split_once('#').unwrap_or((link, ""));
            let at = match path {
                "" => file.clone(),
                path => said_in(file, path),
            };
            let there = files.contains(&at) || root().join(&at).is_dir();
            let known = headings.get(at.as_path()).is_some_and(|h| h.contains(to));
            if !there || !(to.is_empty() || known) {
                wrong.push(format!("{}: {link}", file.display()));
            }
        }
        let word = |c: char| c.is_ascii_alphanumeric() || "_./-:".contains(c);
        for name in text
            .split(|c| !word(c))
            .map(|w| w.trim_end_matches(['.', ':']))
        {
            let markdown = name.ends_with(".md") && !name.contains("://") && name != ".md";
            let alone = !name.contains('/');
            let known = files.contains(&said_in(file, name))
                || files.contains(Path::new(name))
                || alone && (bases.contains(Path::new(name).as_os_str()) || OTHERS.contains(&name));
            if markdown && !known {
                wrong.push(format!("{}: {name}", file.display()));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The first paragraph of `evenkeel <command> --help`, or `None` when there is no such command.
fn synopsis(command: &str) -> Option<String> {
    let out = Command::new(BIN)
        .args([command, "--help"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let first = text.split("\n\n").next().unwrap().to_owned();
    (out.status.success() && first.contains(&format!("evenkeel {command}"))).then_some(first)
}

/// Every command of evenkeel's that a document shows in a code block or in backquotes exists, and so do the
/// options after it, up to the `--` before a command of somebody else's. Mutations: rename a command or an
/// option in the program alone.
#[test]
fn every_command_shown_exists() {
    let mut known: BTreeMap<String, Option<String>> = BTreeMap::new();
    let (mut wrong, mut seen) = (Vec::new(), 0);
    for (file, text) in documents() {
        let (prose, blocks) = parts(&text);
        let lines = blocks.iter().flat_map(|b| b.1.lines().map(str::to_owned));
        for line in lines.chain(spans(&prose)) {
            // A comment after a command is prose, and so is what evenkeel itself prints.
            let line = line.split(" #").next().unwrap_or_default().to_owned();
            for call in line.split("evenkeel ").skip(1) {
                let mut words = call.split_whitespace();
                let command = words.next().unwrap_or_default();
                let bare = |c: char| c.is_ascii_lowercase() || c == '-';
                let before = line.split("evenkeel ").next().unwrap_or_default();
                let named =
                    before.ends_with(|c: char| c.is_ascii_alphanumeric() || "-_".contains(c));
                if command.is_empty() || !command.chars().all(bare) || named {
                    continue;
                }
                if command.starts_with('-') {
                    continue;
                }
                seen += 1;
                let of = known
                    .entry(command.into())
                    .or_insert_with(|| synopsis(command));
                let Some(of) = of else {
                    wrong.push(format!("{}: evenkeel {command}", file.display()));
                    continue;
                };
                for w in words.take_while(|w| *w != "--") {
                    let option = w.trim_start_matches(['[', '(']);
                    let end = |c: char| !(c.is_ascii_lowercase() || c == '-');
                    let option = option.split(end).next().unwrap_or_default();
                    if option.len() > 2 && option.starts_with("--") && option != "--help" {
                        let has = of.split(|c: char| end(c)).any(|o| o == option);
                        if !has {
                            wrong.push(format!("{}: {command} {option}", file.display()));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(
        seen >= 50,
        "only {seen} commands found: the documents are not read"
    );
}

/// Every `toml` block a document shows is a configuration or a needs file that `doctor` finds nothing wrong
/// with, and none of its keys is one evenkeel does not know, which it would ignore without a word.
/// Mutations: write a rule's name wrong in a document; write a key wrong.
#[test]
fn every_configuration_shown_is_read() {
    let known = |table: &str| -> &[&str] {
        match table {
            "queue" => &["rule", "slots", "guard", "small"],
            "hook" => &["heavy", "light"],
            "watch" => &["mode"],
            "telemetry" => &["enabled"],
            "needs" => &["mem", "lock", "restart", "no_restart"],
            _ => &[],
        }
    };
    let dir = std::env::temp_dir().join(format!("evenkeel-repo-{}", std::process::id()));
    let mut seen = 0;
    for (file, text) in documents() {
        for (_, body) in parts(&text).1.iter().filter(|b| b.0 == "toml") {
            let doc: toml::Table = body
                .parse()
                .unwrap_or_else(|e| panic!("{file:?}: {e}\n{body}"));
            let needs = doc.contains_key("needs");
            for (name, table) in &doc {
                let of = table
                    .as_table()
                    .unwrap_or_else(|| panic!("{file:?}: {name}"));
                let entries: Vec<_> = match needs {
                    true => of.values().filter_map(|e| e.as_table()).collect(),
                    false => vec![of],
                };
                for key in entries.into_iter().flat_map(|e| e.keys()) {
                    assert!(
                        known(name).contains(&key.as_str()),
                        "{file:?}: [{name}] {key}"
                    );
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
            std::fs::set_permissions(&dir, mode).unwrap();
            let name = if needs { "needs.toml" } else { "config.toml" };
            std::fs::write(dir.join(name), body).unwrap();
            let mut doctor = Command::new(BIN);
            doctor
                .arg("doctor")
                .env("EVENKEEL_STATE_DIR", &dir)
                .env("PATH", "");
            let out = doctor.output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{file:?}\n{body}\n{said}");
            seen += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        seen >= 5,
        "only {seen} blocks found: the documents are not read"
    );
}

/// The places in `line` that name a folder of one machine: a home directory of anybody but the people of the
/// examples, a folder for temporary files, and a path written as one name.
fn local(line: &str) -> Vec<String> {
    let name = |rest: &str| -> String {
        let end = |c: char| !(c.is_alphanumeric() || "_.-".contains(c));
        rest.split(end).next().unwrap_or_default().to_owned()
    };
    let mut out = Vec::new();
    for homes in ["/Users/", "/home/"] {
        let names = line.split(homes).skip(1).map(name);
        let real =
            |n: &String| !n.is_empty() && !["ana", "tester", "me", "x"].contains(&n.as_str());
        out.extend(names.filter(real).map(|n| format!("{homes}{n}")));
    }
    let folders = [
        concat!("/private", "/tmp/"),
        concat!("/private", "/var/"),
        concat!("/var", "/folders/"),
    ];
    out.extend(
        folders
            .iter()
            .filter(|f| line.contains(*f))
            .map(|f| f.to_string()),
    );
    let flat = line
        .split("-Users-")
        .skip(1)
        .map(name)
        .filter(|n| n.contains('-'));
    out.extend(flat.map(|n| format!("-Users-{n}")));
    out
}

/// No file of the repository names a folder of the machine it was written on. Mutation: put the path of a
/// checkout into a document.
#[test]
fn no_file_names_a_folder_of_one_machine() {
    let mut wrong = Vec::new();
    for file in files() {
        let bytes = std::fs::read(root().join(&file)).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for (n, line) in text.lines().enumerate() {
            let at = |p| format!("{}:{}: {p}", file.display(), n + 1);
            wrong.extend(local(line).into_iter().map(at));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let caught = [
        "/Users/|bob/x",
        "cd /home/|bob",
        "-Users-|bob-Documents-x",
        "/private|/tmp/x",
    ];
    let passed = ["/Users/|ana/x", "/Users/|<name>/x", "docs/users/|bob"];
    for (lines, want) in [(&caught[..], true), (&passed[..], false)] {
        for line in lines {
            assert_eq!(!local(&line.replace('|', "")).is_empty(), want, "{line}");
        }
    }
}
