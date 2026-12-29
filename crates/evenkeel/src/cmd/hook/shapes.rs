//! Which commands are heavy enough for the queue: the builds and test runs that fill a machine's
//! cores or memory. One that is known to be light starts at once in the queue too, so a shape need not
//! be exact; but what serves or watches never ends and would keep its slot, so it is none.

use std::path::Path;

use evenkeel_core::config::Paths;

use super::shell::Word;

/// A heavy command: its first words, each any of the names between bars; what one of its other
/// words has to be, if anything; and what none of them may be.
struct Shape(&'static str, &'static str, &'static str);

const SHAPES: [Shape; 23] = [
    Shape(
        "cargo test|t|nextest|build|b|clippy|check|c|bench|doc|miri|llvm-cov",
        "",
        "",
    ),
    Shape("gradlew|gradle", "", LIGHT_GRADLE),
    Shape("mvn|mvnw", "compile|test|package|verify|install", ""),
    Shape("xcodebuild", "", LIGHT_XCODE),
    Shape("swift build|test", "", "--show-bin-path|list"),
    Shape("go test|build|vet", "...", ""),
    Shape("npm|pnpm|yarn|bun test|t|build", "", ""),
    Shape("npm|pnpm|yarn|bun run test|build", "", ""),
    Shape("npx|bunx|pnpx jest|vitest|tsc|webpack|turbo", "", ""),
    Shape("npx|bunx|pnpx next|vite|playwright build|test", "", ""),
    Shape("jest|vitest|tsc|webpack", "", ""),
    Shape("turbo run|build|test", "", "dev"),
    Shape("pytest", "-n|--numprocesses", ""),
    Shape("python|python3 pytest", "-n|--numprocesses", ""),
    Shape("uv|poetry run pytest", "-n|--numprocesses", ""),
    Shape("bazel|bazelisk|buck2 build|test|coverage", "", ""),
    Shape("make|gmake", "-j|--jobs", ""),
    Shape("ninja", "", "-t"),
    Shape("cmake", "--build", ""),
    Shape("dotnet build|test|publish", "", ""),
    Shape("flutter build|test", "", ""),
    Shape("docker|podman build", "", ""),
    Shape("docker|podman buildx|compose build", "", ""),
];

const LIGHT_GRADLE: &str = "tasks|projects|properties|dependencies|dependencyInsight|help|init|\
    wrapper|run|bootRun|signingReport|--stop|--status|-t|--continuous|-v";
const LIGHT_XCODE: &str = "-list|-version|-usage|-help|-showsdks|-showdestinations|-showTestPlans|\
    -showBuildSettings|-exportArchive|-exportLocalizations|-importLocalizations|-downloadPlatform|\
    -runFirstLaunch|-checkFirstLaunchStatus";
/// No command with one of these is heavy: it serves, watches or only says something.
const NEVER: &str = "--watch|--watchAll|-w|--help|-h|--version|-V|serve|dev";

/// What the configuration says of its own commands: `[hook]`, with `heavy` and `light`, each a
/// list of a command's first words such as `"just ci"`.
#[derive(Debug, Default, PartialEq)]
pub struct Own {
    heavy: Vec<String>,
    light: Vec<String>,
}

impl Own {
    /// The table of `paths`' configuration; none when it is missing or cannot be read, which
    /// every run says for itself.
    pub fn read(paths: &Paths) -> Own {
        let text = std::fs::read_to_string(&paths.config_file).unwrap_or_default();
        Own::parse(&text)
    }

    fn parse(text: &str) -> Own {
        let doc: toml::Table = text.parse().unwrap_or_default();
        let list = |key| {
            let list = doc.get("hook").and_then(|h| h.get(key)?.as_array());
            let texts = list.into_iter().flatten().filter_map(|v| v.as_str());
            texts.map(str::to_owned).collect()
        };
        Own {
            heavy: list("heavy"),
            light: list("light"),
        }
    }
}

/// Whether the command of `words`, from its program on, is one for the queue.
pub fn heavy(words: &[Word], own: &Own) -> bool {
    if words.first().is_none_or(|w| !w.exact) {
        return false;
    }
    let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    let starts = |list: &[String]| {
        (list.iter()).any(|own| starts_as(&texts, own.split_whitespace()).is_some())
    };
    if starts(&own.light) {
        return false;
    }
    let shaped = |Shape(first, any, none): &Shape| {
        let Some(rest) = starts_as(&texts, first.split(' ')) else {
            return false;
        };
        let has = |list: &str, is: fn(&str, &str) -> bool| {
            (list.split('|').filter(|l| !l.is_empty())).any(|l| rest.iter().any(|w| is(w, l)))
        };
        // A Gradle task may be named with its project: `:app:run`.
        let is = |w: &str, l: &str| w == l || w.rsplit(':').next() == Some(l);
        (any.is_empty() || has(any, |w, l| w.starts_with(l) || w.ends_with(l)))
            && !has(none, is)
            && !has(NEVER, |w, l| w == l)
    };
    starts(&own.heavy) || SHAPES.iter().any(shaped)
}

/// The words of `texts` after the first ones, when those are as `first` says: each one of the names
/// between its bars, the program by its file name unless `first` gives a path, and options passed
/// over between them.
fn starts_as<'t, 'a>(
    texts: &'t [&'t str],
    first: impl Iterator<Item = &'a str>,
) -> Option<Vec<&'t str>> {
    let mut rest = texts.iter().copied();
    let mut passed = Vec::new();
    for (i, names) in first.enumerate() {
        let word = loop {
            let word = rest.next()?;
            if i == 0 || !word.starts_with(['-', '+']) {
                break word;
            }
            passed.push(word);
        };
        let is = |name: &str| {
            let file = Path::new(word).file_name().and_then(|f| f.to_str());
            let of_a_path = |w: &str| w.strip_suffix(name).is_some_and(|w| w.ends_with('/'));
            match i {
                0 if name.contains('/') => word == name || of_a_path(word),
                0 => file == Some(name),
                // `npm run test:unit` is a test run.
                _ => word == name || word.strip_prefix(name).is_some_and(|w| w.starts_with(':')),
            }
        };
        if !names.split('|').any(is) {
            return None;
        }
    }
    Some(passed.into_iter().chain(rest).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::hook::shell::commands;

    fn is_heavy(line: &str, own: &Own) -> bool {
        heavy(&commands(line).unwrap()[0], own)
    }

    /// The builds and test runs that fill a machine, however their program is named, and what only
    /// looks like one: it lists, serves, watches, or is another program with such an argument.
    /// Mutations: match a program anywhere in the line; leave out what serves.
    #[test]
    fn what_is_heavy() {
        let own = Own::default();
        for line in [
            "cargo test -p x --test y",
            "cargo +nightly --offline build",
            "/Users/x/.cargo/bin/cargo clippy",
            "./gradlew check",
            "../android/gradlew :app:testDebugUnitTest --offline",
            "xcodebuild -scheme A build",
            "swift test",
            "go test ./...",
            "go vet ./cmd/...",
            "npm test",
            "npm run test:unit",
            "npx tsc --noEmit",
            "npx playwright test",
            "pytest -n 8 tests",
            "python3 -m pytest -n4",
            "make -j8 all",
            "cmake --build build",
            "docker compose build web",
            "mvn -q verify",
        ] {
            assert!(is_heavy(line, &own), "{line}");
        }
        for line in [
            "cargo run -p gateway",
            "cargo xtask ci",
            "cargo --version",
            "cargo test --help",
            "echo cargo test",
            "git commit -m test",
            "./gradlew tasks",
            "./gradlew :app:run",
            "./gradlew --stop",
            "xcodebuild -list",
            "xcodebuild -scheme A -showBuildSettings",
            "go test ./pkg",
            "npm run dev",
            "npm start",
            "npx vitest --watch",
            "tsc -w",
            "pytest tests/one.py",
            "make clean",
            "docker ps",
            "$CARGO test",
            "evenkeel run -- cargo test",
            "python3 scripts/build-slot.py -- ./gradlew check",
        ] {
            assert!(!is_heavy(line, &own), "{line}");
        }
    }

    /// The configuration adds commands and takes some out, a program given with a path by the end
    /// of its own; what is not a list of texts says nothing. Mutation: let `heavy` win over `light`.
    #[test]
    fn what_the_configuration_says() {
        let own = Own::parse(
            "[hook]\nheavy = [\"just ci\", \"scripts/e2e.sh\", \"cargo xtask\"]\nlight = [\"cargo check\", \"cargo xtask fmt\"]\n",
        );
        for (line, want) in [
            ("just ci --fast", true),
            ("just fmt", false),
            ("./scripts/e2e.sh", true),
            ("/x/scripts/e2e.sh all", true),
            ("other-scripts/e2e.sh", false),
            ("e2e.sh", false),
            ("cargo check -p x", false),
            ("cargo test", true),
            ("cargo xtask ci", true),
            ("cargo xtask fmt", false),
        ] {
            assert_eq!(is_heavy(line, &own), want, "{line}");
        }
        for text in ["", "[hook]\nheavy = 3", "hook = 1", "not toml ["] {
            assert_eq!(Own::parse(text), Own::default(), "{text}");
        }
    }
}
