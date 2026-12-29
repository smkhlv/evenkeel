//! Programs that run the command given after their own arguments, such as `nice` and `timeout`. What a run
//! is, by its label and its words, and whether the queue is for it, is the command after them.

use std::borrow::Cow;
use std::ffi::OsString;

/// One such program.
pub struct Launcher {
    pub name: &'static str,
    /// Its options that take the next word as their value. One left out here would have its value taken
    /// for the command, and written into the label.
    values: &'static [&'static str],
    /// Whether an option that is not among those leaves what the program does alone. With another option
    /// it is no launcher: `command -v` only says where a program is.
    others: bool,
    /// How many words of its own come after its options.
    own: usize,
    /// Whether `evenkeel run` belongs before it and not after: a `timeout` is to time the command and not
    /// its wait, and `arch` could not start this program for another processor.
    pub outside: bool,
}

const fn launcher(name: &'static str, values: &'static [&'static str], others: bool) -> Launcher {
    Launcher {
        name,
        values,
        others,
        own: 0,
        outside: false,
    }
}

const LAUNCHERS: [Launcher; 13] = [
    Launcher {
        own: 1,
        outside: true,
        ..launcher("timeout", &["-k", "-s", "--kill-after", "--signal"], true)
    },
    Launcher {
        outside: true,
        ..launcher("arch", &["-arch", "-d", "-e"], true)
    },
    Launcher {
        outside: true,
        ..launcher(
            "xcrun",
            &["--sdk", "-sdk", "--toolchain", "-toolchain"],
            false,
        )
    },
    launcher("nice", &["-n", "--adjustment"], true),
    launcher("caffeinate", &["-t", "-w"], true),
    launcher(
        "stdbuf",
        &["-i", "-o", "-e", "--input", "--output", "--error"],
        true,
    ),
    launcher("time", &["-f", "-o", "--format", "--output"], true),
    launcher("env", &["-u", "--unset"], false),
    launcher("command", &[], false),
    launcher("exec", &[], false),
    launcher("nohup", &[], false),
    launcher("noglob", &[], false),
    launcher("nocorrect", &[], false),
];

/// The launcher that `words` start with, and how many of them are its own; that is `None` when an option
/// changes what it does, or no command follows. Homebrew's GNU tools have a `g` before their name.
pub fn first(words: &[&str]) -> Option<(&'static Launcher, Option<usize>)> {
    let name = words.first()?.rsplit('/').next()?;
    let is = |l: &&Launcher| name == l.name || name.strip_prefix('g') == Some(l.name);
    let launcher = LAUNCHERS.iter().find(is)?;
    let mut at = 1;
    while let Some(option) = words.get(at).filter(|w| w.starts_with('-')) {
        let value = launcher.values.contains(option);
        if !value && !launcher.others {
            return Some((launcher, None));
        }
        at += 1 + usize::from(value);
    }
    at += launcher.own;
    let follows = words.get(at).is_some_and(|w| !w.is_empty());
    Some((launcher, follows.then_some(at)))
}

/// The command that the launchers in `argv` run, `argv` itself without one.
pub fn command(argv: &[OsString]) -> &[OsString] {
    let texts: Vec<Cow<str>> = argv.iter().map(|a| a.to_string_lossy()).collect();
    let texts: Vec<&str> = texts.iter().map(|t| &**t).collect();
    argv.get(before(&texts)..).unwrap_or_default()
}

/// How many of `argv` come before that command; assignments for it count as its launchers'. A launcher
/// whose command cannot be told is itself the command.
fn before(argv: &[&str]) -> usize {
    let mut from = 0;
    while let Some((_, Some(own))) = argv.get(from..).and_then(first) {
        let mut rest = argv.iter().enumerate().skip(from + own);
        match rest.find(|(_, w)| !w.contains('=')) {
            Some((at, w)) if !w.is_empty() && !w.starts_with('-') => from = at,
            _ => break,
        }
    }
    from
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command of a line is what its last launcher runs, past the launchers' options, their values
    /// and the assignments; a launcher that has an option which changes what it does, or nothing to run, is
    /// itself the command. Mutations: leave a value option out; count no time for a `timeout`; forget the
    /// `g` of Homebrew's names.
    #[test]
    fn the_command_a_line_is_for() {
        for (line, command) in [
            ("make all", "make all"),
            ("nice make", "make"),
            ("nice -n 10 make", "make"),
            ("nice -10 make", "make"),
            ("/usr/bin/time -l make", "make"),
            ("time -o t.log make", "make"),
            ("timeout 10m make", "make"),
            ("timeout -k 5 10m make -j8", "make -j8"),
            ("timeout --signal=KILL 10m make", "make"),
            ("timeout --kill-after 5 10m make", "make"),
            ("gtimeout 600 gnice -n 5 make", "make"),
            ("caffeinate -dims -t 60 make", "make"),
            ("stdbuf -oL -e 0 make", "make"),
            ("arch -x86_64 make", "make"),
            ("arch -arch arm64 make", "make"),
            ("xcrun --sdk iphoneos xcodebuild", "xcodebuild"),
            ("xcrun simctl list", "simctl list"),
            ("env A=1 B=/x/y make", "make"),
            ("env -u RUSTFLAGS A=1 make", "make"),
            ("env A=1 timeout 5 nohup make", "make"),
            ("env -i PATH=/bin make", "env -i PATH=/bin make"),
            ("env -S secret make", "env -S secret make"),
            ("nice env -S secret make", "env -S secret make"),
            ("xcrun --find make", "xcrun --find make"),
            ("command -v make", "command -v make"),
            ("env A=1", "env A=1"),
            ("env A=1 timeout 10m", "timeout 10m"),
            ("timeout 5 /opt/a=b/run", "timeout 5 /opt/a=b/run"),
            ("nohup  make", "nohup  make"),
            ("timeout", "timeout"),
            ("grep make", "grep make"),
        ] {
            let argv: Vec<&str> = line.split(' ').collect();
            assert_eq!(argv[before(&argv)..].join(" "), command, "{line}");
        }
        assert_eq!(before(&[]), 0);
    }
}
