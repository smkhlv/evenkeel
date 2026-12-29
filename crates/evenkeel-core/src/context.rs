//! What a run-log line carries for a model to learn from, beside the run's own figures (PROTOCOL.md
//! section 20): the words of its command as keyed hashes, which tell two commands apart and say
//! nothing of either, where it ran, and the machine at its start and over it.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;

use evenkeel_sys::fs::{OpenHow, write_once};
use serde::{Deserialize, Serialize};

use crate::spec::Locks;
use crate::store::Store;
use crate::store::layout::Entry;
use crate::store::policy::FILE_MODE;

/// The most words a line carries, the directory's included.
pub const MAX_WORDS: usize = 48;
/// The random key of the words, in `log/`: 16 bytes, made by the first run that needs it.
const KEY: &str = "words.key";
/// How many words tell what a command does, its program included.
const TELLING: usize = 3;
/// The longest `would` a reader takes.
const MAX_WOULD: usize = 32;

/// The keys of a line that a model learns from, each optional. A value out of its range reads as
/// unknown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Context {
    /// The command's words, hashed; the first is the directory it ran in, below its worktree.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<u32>,
    /// The command's form, hashed ([`Key::form`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form: Option<u32>,
    /// Its worktree's path, hashed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<u32>,
    /// How long the request waited in another queue before it came to this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_s: Option<f64>,
    /// The CPU seconds of the command and of the daemons that worked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_s: Option<f64>,
    /// The daemons' part of `mem_peak_kib`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_peak_kib: Option<u64>,
    /// At the start: the room admission counted, which may be below 0, the swap in use, the
    /// kernel's memory pressure level and the load average of a minute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_mib: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load: Option<f64>,
    /// Over the run, of the whole machine: the pages decompressed and swapped in, and the share
    /// of its CPU time that was busy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decomp: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swapins: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy: Option<f64>,
    /// The queue counted it as light, and the locks it asked for, as its hold names them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub light: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locks: Option<String>,
    /// For a run in shadow, what the queue would have done at its start: `start`, or why it would
    /// have kept it waiting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub would: Option<String>,
}

impl Context {
    /// The context with what is out of its range unknown.
    pub(crate) fn checked(mut self) -> Context {
        let known = |v: Option<f64>, max: f64| v.filter(|v| (0.0..=max).contains(v));
        self.words.truncate(MAX_WORDS);
        self.queued_s = known(self.queued_s, 1e9);
        self.cpu_s = known(self.cpu_s, 1e9);
        self.load = known(self.load, 1e6);
        self.busy = known(self.busy, 1.0);
        self.daemon_peak_kib = self.daemon_peak_kib.filter(|k| *k <= 1 << 40);
        self.would = self.would.filter(|w| w.len() <= MAX_WOULD);
        self.locks = self.locks.filter(|l| Locks::parse(l).is_some());
        self
    }

    /// The keys as JSON writes them inside an object, a comma before each; empty for none.
    pub(crate) fn members(&self) -> String {
        let text = serde_json::to_string(self).unwrap_or_default();
        let inner = text.strip_prefix('{').and_then(|t| t.strip_suffix('}'));
        inner
            .filter(|t| !t.is_empty())
            .map_or(String::new(), |t| format!(",{t}"))
    }
}

/// The key of this machine's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key([u64; 2]);

impl Key {
    fn new(b: [u8; 16]) -> Key {
        let n = u128::from_le_bytes(b);
        let half = |n: u128| u64::try_from(n & u128::from(u64::MAX)).unwrap_or(0);
        Key([half(n), half(n >> 64)])
    }

    /// `word` hashed: 32 bits of SipHash-2-4. Without the key nobody can look a word up in a list
    /// of likely ones.
    pub fn hash(&self, word: &[u8]) -> u32 {
        u32::try_from(self.sip(word) & u64::from(u32::MAX)).unwrap_or(0)
    }

    #[allow(deprecated)] // The one SipHash-2-4 with a key that std has; a test holds it to its paper.
    fn sip(&self, bytes: &[u8]) -> u64 {
        use std::hash::Hasher;
        let mut h = std::hash::SipHasher::new_with_keys(self.0[0], self.0[1]);
        h.write(bytes);
        h.finish()
    }

    /// The words of a line: the directory `dir`, relative to the worktree, then those of `argv`,
    /// [`MAX_WORDS`] in all at most.
    pub fn words(&self, dir: &OsStr, argv: &[OsString]) -> Vec<u32> {
        let dir = [b"dir:", dir.as_bytes()].concat();
        let words = std::iter::once(dir).chain(argv.iter().flat_map(|a| spoken(a.as_bytes())));
        words.take(MAX_WORDS).map(|w| self.hash(&w)).collect()
    }

    /// The form of the command `argv`: what it shares with the same command given other values. Its
    /// first [`TELLING`] words count as they are, up to an option after its second, whose value the next
    /// may be; each option without the value after its `=`, a script passed as text as it is, and of any
    /// other word only that there is one.
    pub fn form(&self, argv: &[OsString]) -> u32 {
        let mut telling = TELLING;
        let mut one = |arg: &OsString| {
            let arg = arg.as_bytes();
            if arg.len() > 1 && arg.starts_with(b"-") {
                if telling < TELLING - 1 {
                    telling = 0;
                }
                return arg.split(|b| *b == b'=').next().unwrap_or(arg).to_vec();
            }
            let words = spoken(arg);
            let told = words.len() > 1 || telling > 0;
            telling = telling.saturating_sub(1);
            if told { words.join(&b' ') } else { Vec::new() }
        };
        let form: Vec<Vec<u8>> = argv.iter().map(&mut one).collect();
        self.hash(&form.join(&0))
    }
}

/// The words of one argument: a script's are split at its spaces and stripped of the quotes and
/// separators around them, and a path that starts at the root, also as an option's value, is its
/// last element, so that a command reads the same in every worktree.
fn spoken(arg: &[u8]) -> Vec<Vec<u8>> {
    let around = |b: &u8| b"'\"();&|`{}".contains(b);
    let strip = |w: &[u8]| {
        let from = w.iter().position(|b| !around(b))?;
        let to = w.iter().rposition(|b| !around(b))?;
        w.get(from..=to).map(<[u8]>::to_vec)
    };
    let short = |w: Vec<u8>| {
        let rooted =
            |i: &usize| w.get(*i) == Some(&b'/') && (*i == 0 || w.get(i - 1) == Some(&b'='));
        let Some(at) = (0..w.len()).find(rooted) else {
            return w;
        };
        let path = w.get(at..).unwrap_or_default();
        let last = path.split(|b| *b == b'/').rfind(|p| !p.is_empty());
        [w.get(..at).unwrap_or_default(), last.unwrap_or_default()].concat()
    };
    let words = arg.split(u8::is_ascii_whitespace);
    words.filter_map(strip).map(short).collect()
}

impl Store {
    /// The key of this machine's words; `None` when no run has made one yet.
    pub fn known_words_key(&self) -> Option<Key> {
        let o = self.open_entry(Entry::Log, OsStr::new(KEY), OpenHow::READ);
        let (mut f, mut b) = (o.ok()?.file, [0; 16]);
        f.read_exact(&mut b).ok().map(|()| Key::new(b))
    }

    /// The key of this machine's words, made at the first call; `None` when it cannot be read or
    /// written, and then a line carries no words. One cut short by a full disk is made again.
    pub fn words_key(&self) -> Option<Key> {
        if let Some(key) = self.known_words_key() {
            return Some(key);
        }
        let name = OsStr::new(KEY);
        let how = OpenHow {
            write: true,
            create_excl: true,
            append: true,
            mode: FILE_MODE,
        };
        if let Ok(Some(d)) = self.existing_dir(Entry::Log) {
            let _ = d.unlink(name);
        }
        let mut b = [0; 16];
        std::fs::File::open("/dev/urandom")
            .ok()?
            .read_exact(&mut b)
            .ok()?;
        if let Ok(o) = self.open_entry(Entry::Log, name, how) {
            let _ = write_once(o.file.as_fd(), &b);
        }
        // What the file now holds: another run may have made it at the same moment.
        self.known_words_key()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::store::policy::tests::{Scratch, open};

    /// The hash is SipHash-2-4: the vector of its paper's appendix, and the first of its reference
    /// code's list.
    #[test]
    fn the_hash_is_siphash_2_4() {
        let count = |n: u8| (0..n).collect::<Vec<u8>>();
        let key = Key::new(count(16).try_into().unwrap());
        assert_eq!(key.sip(&count(15)), 0xa129_ca61_49be_45e5);
        assert_eq!(key.sip(&[]), 0x726f_db47_dd0e_0e31);
        assert_eq!(key.hash(&count(15)), 0x49be_45e5);
    }

    fn words(arg: &str) -> String {
        let words = spoken(arg.as_bytes());
        let words = words.into_iter().map(|w| String::from_utf8(w).unwrap());
        words.collect::<Vec<_>>().join(" ")
    }

    /// Mutations: keep a rooted path whole, and a worktree's name tells its commands from another
    /// one's; do not split a script.
    #[test]
    fn a_command_reads_the_same_in_every_worktree() {
        let rows = [
            ("check", "check"),
            (":app:testDebug", ":app:testDebug"),
            ("/w/one/ios/scripts/test.sh", "test.sh"),
            ("scripts/test.sh", "scripts/test.sh"),
            ("--path=/w/one/out/", "--path=out"),
            ("generic/platform=iOS", "generic/platform=iOS"),
            (
                "cd '/w/one' && ./gradlew check; echo \"$?\"",
                "cd one ./gradlew check echo $?",
            ),
            ("/", ""),
            ("  ;; ", ""),
        ];
        for (arg, want) in rows {
            assert_eq!(words(arg), want, "{arg}");
        }
    }

    /// The directory comes first and is no word of the command; a long command is cut.
    #[test]
    fn the_words_of_a_line() {
        let key = Key::new([7; 16]);
        let argv = ["make", "-j8"].map(OsString::from);
        let got = key.words(OsStr::new("core"), &argv);
        assert_eq!(
            got,
            [&b"dir:core"[..], b"make", b"-j8"].map(|w| key.hash(w))
        );
        assert_ne!(key.words(OsStr::new("make"), &argv)[0], got[1]);
        let long = vec![OsString::from("a b c"); 40];
        assert_eq!(key.words(OsStr::new(""), &long).len(), MAX_WORDS);
    }

    /// Other values leave the form of a command as it is; another target, also after the program's own
    /// options, another option or none, one word more and another script do not. Mutations: a form of
    /// options alone; of the values too; a script as a value like any other; an option before the target
    /// that hides it.
    #[test]
    fn the_form_of_a_command() {
        let key = Key::new([7; 16]);
        let form = |line: &str| {
            let argv = line.split(' ').map(|w| w.replace('_', " ").into());
            key.form(&argv.collect::<Vec<OsString>>())
        };
        let same = [
            ("cargo test -p tiny", "cargo test -p huge"),
            (
                "cargo test -p a --test=x one",
                "cargo test -p b --test=y two",
            ),
            (
                "/w/one/ios/scripts/test.sh x -q a",
                "/w/two/ios/scripts/test.sh x -q b",
            ),
            ("sh -c cd_/w/one;_make x y", "sh -c cd_/v/one;_make x z"),
            ("cargo -q test -p tiny", "cargo -q test -p huge"),
        ];
        for (a, b) in same {
            assert_eq!(form(a), form(b), "{a} | {b}");
        }
        let other = [
            ("cargo test -p tiny", "cargo test --workspace"),
            ("cargo test -p tiny", "cargo test"),
            ("cargo test -p tiny", "cargo test -p tiny -p huge"),
            ("cargo test -p tiny", "cargo test -p tiny one"),
            ("cargo test -p tiny", "cargo test --package tiny"),
            ("./gradlew :app:help -q", "./gradlew :app:check -q"),
            (
                "docker run x sh -c make_help",
                "docker run x sh -c make_check",
            ),
            ("make -j4", "make x"),
            ("make -j4 clean", "make -j4 all"),
            ("npx --yes -q prettier", "npx --yes -q jest"),
        ];
        for (a, b) in other {
            assert_ne!(form(a), form(b), "{a} | {b}");
        }
    }

    /// The key is made once, is the same for the next run, is private, differs between machines,
    /// and is made again when it was cut short. Mutation: make it anew at each call.
    #[test]
    fn the_key_is_made_once() {
        use std::os::unix::fs::PermissionsExt;
        let (s, other) = (Scratch::new(), Scratch::new());
        let key = open(&s).words_key().unwrap();
        assert_eq!(open(&s).words_key(), Some(key));
        assert_ne!(open(&other).words_key(), Some(key));
        let path = s.state().join("log").join(KEY);
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!((meta.len(), meta.permissions().mode() & 0o777), (16, 0o600));
        std::fs::write(&path, b"short").unwrap();
        let again = open(&s).words_key().unwrap();
        assert_eq!(open(&s).words_key(), Some(again));
    }
}
