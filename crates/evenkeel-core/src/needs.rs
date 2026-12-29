//! The needs file: one per machine, beside the configuration, with what a labelled run needs when
//! its `--mem` leaves it out.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::fmt;
use std::path::Path;

use crate::config::file::{read_followed, unknown};
use crate::spec::{Label, Locks, Mib};

/// A loaded needs file. An entry is read only when its label is looked up, so a bad entry fails
/// only the runs with that label.
#[derive(Debug, Default)]
pub struct Needs {
    entries: toml::Table,
}

/// What the needs file says about one label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The run is never stopped to free memory.
    pub no_restart: bool,
    /// The run may be stopped to free memory and is then run again, as with `--restart=yes`.
    pub restart: bool,
    /// The run's need; `None` when the entry leaves it out.
    pub mem: Option<Mib>,
    /// What the run holds alone, as with `--lock`.
    pub locks: Locks,
}

/// Why the needs file, or one of its entries, cannot be read. It holds the file's text as it is: a
/// printer escapes it.
#[derive(Debug, PartialEq, Eq)]
pub struct NeedsError(pub String);

impl fmt::Display for NeedsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NeedsError {}

/// Reads the needs file at `path` as the real configuration is read, through symbolic links and
/// without waiting on a file that is not regular. A missing file is an empty `Needs`.
pub fn load(path: &Path) -> Result<Needs, NeedsError> {
    text(path).and_then(|t| parse(&t))
}

/// The text of the file at `path`, empty when nothing is there.
fn text(path: &Path) -> Result<String, NeedsError> {
    let data = read_followed(path).map_err(NeedsError)?.unwrap_or_default();
    String::from_utf8(data).map_err(|_| NeedsError("the needs file is not valid UTF-8".into()))
}

/// What the needs file at `path` says without any effect, one line each, for `doctor`: all of it when
/// it cannot be read, an entry that the runs of its label would pass over, and a table or a key that
/// means nothing here, such as a misspelt one.
pub fn passed_over(path: &Path) -> Vec<String> {
    let read = text(path).and_then(|t| parse(&t).map(|needs| (t, needs)));
    let (text, needs) = match read {
        Ok(read) => read,
        Err(e) => return vec![e.0],
    };
    let raw: toml::Table = text.parse().unwrap_or_default();
    let others = raw.iter().filter(|(name, _)| *name != "needs");
    let mut all: Vec<String> = others
        .map(|(name, v)| unknown(name, v, "[needs.\"LABEL\"]"))
        .collect();
    for (name, entry) in &needs.entries {
        let label = Label::new(name.clone().into_bytes());
        match label.map(|l| needs.lookup(&l)) {
            Ok(Err(e)) => all.push(e.0),
            Ok(Ok(Some(_))) => {}
            _ => all.push(format!("[needs.\"{name}\"] names no run: that is no label")),
        }
        let keys = entry.as_table().into_iter().flatten().map(|(key, _)| key);
        let known = |key: &&String| KEYS.contains(&key.as_str());
        all.extend(keys.filter(|k| !known(k)).map(|key| {
            let known = KEYS.join(", ");
            format!("[needs.\"{name}\"] {key} means nothing here; what does: {known}")
        }));
    }
    all
}

/// The labels that the needs file at `path` names.
pub fn labels(path: &Path) -> Vec<String> {
    let needs = load(path).unwrap_or_default();
    needs.entries.into_iter().map(|(name, _)| name).collect()
}

/// The keys of an entry.
const KEYS: [&str; 4] = ["mem", "lock", "restart", "no_restart"];

/// Reads the text of a needs file. Only the TOML syntax and the shape of `[needs]` are checked
/// here; an entry is checked when it is looked up.
pub fn parse(text: &str) -> Result<Needs, NeedsError> {
    let mut raw: toml::Table = text
        .parse()
        .map_err(|err: toml::de::Error| NeedsError(err.to_string()))?;
    match raw.remove("needs") {
        None => Ok(Needs::default()),
        Some(toml::Value::Table(entries)) => Ok(Needs { entries }),
        Some(_) => Err(NeedsError("[needs] is not a table".into())),
    }
}

impl Needs {
    /// The entry for `label`. An empty label finds nothing. `mem` is a size above 0, a string or
    /// an integer of GiB; `lock` is a lock's name, or several with commas between; `restart` and
    /// `no_restart` are booleans, and `no_restart` wins. Other keys are ignored; a known key with a
    /// bad value is an error naming the label and the key.
    pub fn lookup(&self, label: &Label) -> Result<Option<Entry>, NeedsError> {
        let Ok(name) = std::str::from_utf8(label.as_bytes()) else {
            return Ok(None);
        };
        if name.is_empty() {
            return Ok(None);
        }
        let Some(value) = self.entries.get(name) else {
            return Ok(None);
        };
        let Some(table) = value.as_table() else {
            return Err(NeedsError(format!("[needs.\"{name}\"] is not a table")));
        };
        let bad = |key: &str, why: String| NeedsError(format!("[needs.\"{name}\"] {key}: {why}"));
        let mut entry = Entry::default();
        if let Some(value) = table.get("mem") {
            entry.mem = Some(size(value).map_err(|why| bad("mem", why))?);
        }
        if let Some(value) = table.get("lock") {
            let locks = value.as_str().and_then(Locks::parse);
            entry.locks = locks.ok_or_else(|| bad("lock", format!("{value}: want {LOCK_WANT}")))?;
        }
        for (key, to) in [
            ("no_restart", &mut entry.no_restart),
            ("restart", &mut entry.restart),
        ] {
            if let Some(value) = table.get(key) {
                let value = value.as_bool();
                *to = value.ok_or_else(|| bad(key, "want a boolean".into()))?;
            }
        }
        Ok(Some(entry))
    }
}

/// What the name of a lock may be, for a message.
pub const LOCK_WANT: &str = "a name of a to z, 0 to 9, -, _ and ., such as phone, at most 4";

/// A value written as a size above 0, a string or a TOML integer of GiB, in MiB.
fn size(value: &toml::Value) -> Result<Mib, String> {
    let text = match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Integer(n) => n.to_string(),
        other => return Err(format!("want a string or an integer, not {other}")),
    };
    match crate::spec::parse_size(text.as_bytes()) {
        None => Err(format!(
            "\"{text}\" is not a size: want a number of GiB, such as 3 or 2.5G, or of MiB, such as 768M"
        )),
        Some(Mib(0)) => Err("needs more than 0".into()),
        Some(mib) => Ok(mib),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::spec::Untrusted;
    use crate::wire::escape::escape_human;

    fn label(text: &str) -> Label {
        Label::new(text.as_bytes().to_vec()).unwrap()
    }

    /// A fresh directory under the system's temporary one, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir =
                std::env::temp_dir().join(format!("evenkeel-needs-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // An entry holds a mem pin, as a string or a TOML integer of GiB, its locks, and the marks
    // no_restart and restart; a key it does not know is ignored, the removed docker_mem and docker_forward among them even
    // with values they never took, and an empty label finds nothing. Mutation: read only strings
    // → entry "b" red; reject an unknown key → entry "a" red.
    #[test]
    fn needs_entry() {
        let needs = parse(
            r#"
[needs."a"]
mem = "2G"
no_restart = true
colour = "red"
docker_mem = "0"
docker_forward = "yes"
[needs."b"]
mem = 3
restart = true
lock = "stack,phone"
[needs.""]
mem = 1
"#,
        )
        .unwrap();
        for (name, want) in [
            (
                "a",
                Entry {
                    mem: Some(Mib(2048)),
                    no_restart: true,
                    restart: false,
                    locks: Locks::default(),
                },
            ),
            (
                "b",
                Entry {
                    mem: Some(Mib(3072)),
                    no_restart: false,
                    restart: true,
                    locks: Locks::parse("phone,stack").unwrap(),
                },
            ),
        ] {
            assert_eq!(needs.lookup(&label(name)), Ok(Some(want)), "{name}");
        }
        for name in ["", "c"] {
            assert_eq!(needs.lookup(&label(name)), Ok(None), "{name:?}");
        }
        let bare = parse("[needs.\"a\"]\nno_restart = false\n").unwrap();
        assert_eq!(bare.lookup(&label("a")), Ok(Some(Entry::default())));
    }

    // A bad value is an error naming the label and the key, the value as it is, for the printer to
    // escape once. Mutations: drop the key from the message → red; quote the value with `Debug` →
    // its backslash is doubled before the printer doubles it.
    #[test]
    fn lookup_bad_value() {
        let needs = parse("[needs.a]\nmem = 'p\\q'\n").unwrap();
        let err = needs.lookup(&label("a")).unwrap_err().0;
        assert!(err.contains(r#"mem: "p\q" is not a size"#), "{err}");
        for key in [
            r#"mem = "x""#,
            r#"mem = "0""#,
            "mem = 0",
            "mem = -1",
            "mem = 1.5",
            r#"no_restart = "no""#,
            "restart = 1",
            "lock = 1",
            r#"lock = "Phone""#,
            r#"lock = """#,
        ] {
            let needs = parse(&format!("[needs.\"a\"]\n{key}\n")).unwrap();
            let err = needs.lookup(&label("a")).unwrap_err().0;
            let name = key.split_whitespace().next().unwrap();
            assert!(err.contains("\"a\"") && err.contains(name), "{key}: {err}");
        }
        let needs = parse("[needs]\na = 1\n").unwrap();
        assert_eq!(
            needs.lookup(&label("a")),
            Err(NeedsError("[needs.\"a\"] is not a table".into()))
        );
    }

    /// What `doctor` says of a file: each entry that its runs would pass over, with a run's own words,
    /// and what means nothing here. Mutations: check the keys alone; check the first entry alone.
    #[test]
    fn what_the_file_says_in_vain() {
        let dir = TempDir::new("vain");
        let file = dir.0.join("needs.toml");
        let over = |body: &str| {
            std::fs::write(&file, body).unwrap();
            passed_over(&file).join(" | ")
        };
        let all =
            "[needs.\"a\"]\nmem = \"2G\"\nlock = \"phone\"\nrestart = true\nno_restart = false\n";
        assert_eq!(over(all), "");
        assert_eq!(over(""), "");
        assert_eq!(
            over(
                "[need.x]\nmem = 1\n[needs.a]\nmem = 1\n[needs.b]\nlock = \"Phone\"\n\
                 [needs.c]\nlocks = \"phone\"\n[needs.\"\"]\nmem = 1\n"
            ),
            format!(
                "[need] means nothing here; what does: [needs.\"LABEL\"] | \
                 [needs.\"\"] names no run: that is no label | \
                 [needs.\"b\"] lock: \"Phone\": want {LOCK_WANT} | \
                 [needs.\"c\"] locks means nothing here; what does: mem, lock, restart, no_restart"
            )
        );
        assert!(
            over("[needs").contains("TOML parse error"),
            "{}",
            over("[needs")
        );
        assert_eq!(over("needs = 1"), "[needs] is not a table");
        std::fs::remove_file(&file).unwrap();
        assert_eq!(passed_over(&file), [] as [String; 0]);
    }

    // The label is in the message as it is, for the printer to escape once. Mutation: quote it with
    // `Debug`, and its backslash is doubled twice.
    #[test]
    fn a_bad_entry_leaves_the_label_to_the_printer() {
        let needs = parse("[needs.'a\\b']\nmem = 0\n[needs]\n'c\\d' = 1\n").unwrap();
        for (name, want) in [
            ("a\\b", r#"[needs."a\\b"] mem"#),
            ("c\\d", r#"[needs."c\\d"] is"#),
        ] {
            let err = needs.lookup(&label(name)).unwrap_err().0;
            let shown = escape_human(&Untrusted::new(err.into_bytes()));
            assert!(shown.starts_with(want), "{shown}");
        }
    }

    // The file is checked as TOML and for a [needs] that is a table, and nothing more: a bad
    // entry fails only its own label. Mutation: check every entry on load → the good label red.
    #[test]
    fn parse_checks_only_the_shape() {
        assert!(parse("[needs\n").is_err());
        assert_eq!(
            parse("needs = 1\n").unwrap_err(),
            NeedsError("[needs] is not a table".into())
        );
        let needs = parse("[other]\nx = 1\n").unwrap();
        assert_eq!(needs.lookup(&label("a")), Ok(None));
        let needs =
            parse("[needs.\"bad\"]\nmem = \"x\"\n[needs.\"good\"]\nmem = \"1G\"\n").unwrap();
        assert!(needs.lookup(&label("bad")).is_err());
        assert_eq!(
            needs.lookup(&label("good")),
            Ok(Some(Entry {
                mem: Some(Mib(1024)),
                ..Entry::default()
            }))
        );
    }

    #[test]
    fn load_missing() {
        let dir = TempDir::new("missing");
        let needs = load(&dir.0.join("needs.toml")).unwrap();
        assert_eq!(needs.lookup(&label("a")), Ok(None));
    }

    // A FIFO that nobody writes to is an error at once, also behind a link. Mutation: open the
    // file blocking → red after 3 s.
    #[test]
    fn load_does_not_wait_on_a_fifo() {
        let dir = TempDir::new("fifo");
        let (fifo, link) = (dir.0.join("fifo"), dir.0.join("needs.toml"));
        let made = crate::store::spawn(std::process::Command::new("mkfifo").arg(&fifo)).wait();
        assert!(made.unwrap().success());
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        for path in [fifo, link] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(load(&path).map(|_| ())));
            let got = rx.recv_timeout(std::time::Duration::from_secs(3));
            assert_eq!(got, Ok(Err(NeedsError("not a regular file".into()))));
        }
    }

    // A dotfile manager links the needs file: it is read through the link. Mutation: refuse a
    // symbolic link → red.
    #[test]
    fn load_through_a_symlink() {
        let dir = TempDir::new("symlink");
        let real = dir.0.join("real.toml");
        std::fs::write(&real, "[needs.\"a\"]\nmem = \"768M\"\n").unwrap();
        let link = dir.0.join("needs.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            load(&link).unwrap().lookup(&label("a")),
            Ok(Some(Entry {
                mem: Some(Mib(768)),
                ..Entry::default()
            }))
        );
        std::fs::write(&real, [0xff, b'\n']).unwrap();
        assert!(load(&link).is_err());
        assert!(load(&dir.0).is_err());
    }
}
