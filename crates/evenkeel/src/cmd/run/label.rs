//! The label of a run that names none: the command's shape and the name of the repository it runs
//! in, such as `go test@proj`.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use evenkeel_core::spec::Label;
use evenkeel_sys::spawn::{Input, Output};

use crate::{launchers, support};

/// How many words a shape has at most, the program's included.
const SHAPE_WORDS: usize = 3;
/// Options that no program gives a value, and that `npx` often has before the tool it is to run.
const YES: [&[u8]; 2] = [b"-y", b"--yes"];
/// The longest `git` may take: a hung one costs the run at most this.
const GIT_DEADLINE: Duration = Duration::from_secs(2);

/// The label of a run of `argv` in the working directory: its shape, then `@` and the
/// repository's name when there is one; empty when that is no valid label.
pub fn auto(argv: &[OsString]) -> Label {
    let mut label = shape(argv);
    let dir = std::env::current_dir().ok();
    let repo = dir.and_then(|d| repo_name(&d, &git_common_dir()?));
    if let Some(repo) = repo {
        label.push(b'@');
        label.extend_from_slice(&repo);
    }
    Label::new(label).unwrap_or_else(|_| Label::new(Vec::new()).unwrap_or_else(|_| unreachable!()))
}

/// The last element of a path, as Go's `filepath.Base` takes it; the whole argument when it has
/// none.
fn base(arg: &[u8]) -> &[u8] {
    let name = Path::new(OsStr::from_bytes(arg)).file_name();
    name.map_or(arg, OsStr::as_bytes)
}

/// An empty argument, or one that starts with `-`.
fn option(a: &OsString) -> bool {
    a.as_bytes().first().is_none_or(|&c| c == b'-')
}

/// The base name of the program, or of the command its launchers run, and its leading word-like
/// arguments, `SHAPE_WORDS` in all at most: it stops at the first that starts with `-` or a digit,
/// or holds `/`, `=` or `.`.
fn shape(argv: &[OsString]) -> Vec<u8> {
    let Some((program, args)) = launchers::command(argv).split_first() else {
        return Vec::new();
    };
    let wordlike = |a: &&OsString| {
        let b = a.as_bytes();
        !option(a)
            && !b.first().is_some_and(u8::is_ascii_digit)
            && !b.contains(&b'/')
            && !b.contains(&b'=')
            && !b.contains(&b'.')
    };
    let args = args.iter().skip_while(|a| YES.contains(&a.as_bytes()));
    let words = args.take_while(wordlike).take(SHAPE_WORDS - 1);
    let words = std::iter::once(base(program.as_bytes())).chain(words.map(|a| a.as_bytes()));
    words.collect::<Vec<_>>().join(&b' ')
}

/// The name of the repository the directory `dir` belongs to, from git's common directory
/// `common`, which every worktree of a repository shares: the name of its parent when it is
/// `.git`, else its own less a `.git` suffix (a submodule's or a bare repository's).
pub(crate) fn repo_name(dir: &Path, common: &[u8]) -> Option<Vec<u8>> {
    let common = common.trim_ascii();
    if common.is_empty() {
        return None;
    }
    let mut path = PathBuf::new();
    for c in dir.join(OsStr::from_bytes(common)).components() {
        match c {
            Component::ParentDir => _ = path.pop(),
            Component::CurDir => {}
            c => path.push(c),
        }
    }
    let name = path.file_name()?.as_bytes();
    let name = match name {
        b".git" => path.parent()?.file_name()?.as_bytes(),
        _ => name.strip_suffix(b".git").unwrap_or(name),
    };
    Some(name.to_vec())
}

/// What `git rev-parse --git-common-dir` prints in the working directory, or `None` when it
/// cannot be run, fails, or has not ended within `GIT_DEADLINE`, when it is killed. A `git` found
/// through a relative or empty `PATH` entry is not run.
fn git_common_dir() -> Option<Vec<u8>> {
    let (at, args) = (("-C", Path::new(".")), ["rev-parse", "--git-common-dir"]);
    support::git(
        at,
        &args,
        &[],
        (Input::Null, Output::Captured),
        GIT_DEADLINE,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape_of(line: &str) -> String {
        let argv: Vec<OsString> = line
            .split(' ')
            .map(|w| w.replace('_', " ").into())
            .collect();
        String::from_utf8(shape(&argv)).unwrap()
    }

    /// The shapes: the program's name and the words after it, up to an option, a number, a path
    /// or an assignment, of the command that the launchers before it run; one whose command cannot be
    /// told keeps its own name, and the log gets no word that may be a secret. Mutations: take the
    /// shape of `argv` itself; take the words after any option.
    #[test]
    fn the_shape_of_a_command() {
        let rows = [
            ("go test ./...", "go test"),
            ("npm run test:unit", "npm run test:unit"),
            ("pytest -n 8 tests/", "pytest"),
            ("cargo build --release", "cargo build"),
            ("/usr/bin/make all check -j8", "make all check"),
            ("./gradlew build -x test", "gradlew build"),
            ("make CC=clang all", "make"),
            ("node 8080", "node"),
            ("caffeinate make", "make"),
            ("npx --yes jest --ci", "npx jest"),
            ("env A=1 make", "make"),
            ("nice make", "make"),
            ("nohup make", "make"),
            ("stdbuf make", "make"),
            ("time make", "make"),
            ("timeout 10m npx jest --ci", "npx jest"),
            ("env A=1 B=2 go test ./...", "go test"),
            ("env a/b=hunter2 deploy", "deploy"),
            ("timeout 10m ./scripts/x.sh", "x.sh"),
            ("env A=1 timeout 10m npm run check", "npm run check"),
            ("/usr/bin/time make all", "make all"),
            ("nice -n 10 make", "make"),
            ("timeout -k 5 10m make", "make"),
            ("env -i PATH=/bin make", "env"),
            ("env -S deploy_--token_hunter2 x", "env"),
            ("time -p make", "make"),
            ("gtimeout --signal KILL 10m make", "make"),
            ("timeout 5 /opt/a=b/run", "timeout"),
            ("env", "env"),
            ("env A=1 timeout 10m", "timeout"),
            ("sh -c go_test_./...", "sh"),
            ("python -m pytest", "python"),
        ];
        for (line, want) in rows {
            assert_eq!(shape_of(line), want, "{line}");
        }
        let empty = [OsString::from("nohup"), OsString::new(), "make".into()];
        assert_eq!(shape(&empty), b"nohup");
    }

    /// Every worktree names the repository by the parent of the common directory, a relative
    /// answer is taken from the directory git ran in, and a common directory not named `.git`
    /// names it by its own base. Mutation: name the checkout's own directory, and the worktree
    /// row gives `proj-feature`.
    #[test]
    fn repository_names() {
        let name = |dir: &str, common: &str| {
            let got = repo_name(Path::new(dir), common.as_bytes());
            got.map(|n| String::from_utf8(n).unwrap())
        };
        let rows = [
            ("/x/proj", "/x/proj/.git\n", Some("proj")),
            ("/x/proj-feature", "/x/proj/.git", Some("proj")),
            ("/x/proj/sub", "../.git", Some("proj")),
            ("/x/proj", ".git", Some("proj")),
            ("/y", "/x/super/.git/modules/lib", Some("lib")),
            ("/y", "/x/proj.git", Some("proj")),
            ("/y", "", None),
        ];
        for (dir, common, want) in rows {
            assert_eq!(name(dir, common).as_deref(), want, "{dir} {common}");
        }
    }
}
