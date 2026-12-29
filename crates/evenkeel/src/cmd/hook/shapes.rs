//! Which commands are heavy enough for the queue: the builds and test runs that fill a machine's
//! cores or memory. One that is known to be light starts at once in the queue too, so a shape need not
//! be exact; but what serves or watches never ends and would keep its slot, so it is none.

use std::path::Path;

use evenkeel_core::config::Paths;

use super::shell::Word;

/// A heavy command: its first words, each any of the names between bars; what one of its other
/// words has to be, if anything; and what none of them may be, since then it serves, watches or only
/// says something. There a word counts by its part after the last colon, `*` stands for the start of a
/// name, and an option counts with a value too unless that is `false`.
struct Shape(&'static str, &'static str, &'static str);

const SHAPES: [Shape; 24] = [
    Shape(
        "cargo test|t|nextest|build|b|clippy|check|c|bench|doc|miri|llvm-cov",
        "",
        "",
    ),
    Shape("gradlew|gradle", "", LIGHT_GRADLE),
    Shape(
        "mvn|mvnw",
        "compile|test|package|verify|install",
        "run|dev|start",
    ),
    Shape("xcodebuild", "", LIGHT_XCODE),
    Shape("swift build|test", "", "--show-bin-path|list"),
    Shape("go test|build|vet", "...", ""),
    Shape("npm|pnpm|yarn|bun test|t|build", "", SCRIPT),
    Shape("npm|pnpm|yarn|bun run test|build", "", SCRIPT),
    Shape("jest", "", "--watch|--watchAll"),
    Shape("vitest", "", "watch|dev|--watch|-w|--ui"),
    Shape("tsc", "", "--watch|-w"),
    Shape("webpack", "", "watch|serve|--watch|-w"),
    Shape("next|vite build", "", "--watch|-w"),
    Shape("playwright test", "", "--ui|--debug"),
    Shape("turbo run|build|test", "", "watch|dev|serve|start"),
    Shape("pytest", "-n|--numprocesses", "-f|--looponfail"),
    Shape("bazel|bazelisk|buck2 build|test|coverage", "", ""),
    Shape("make|gmake", "-j|--jobs", "run|serve|watch|dev|start"),
    Shape("ninja", "", "-t"),
    Shape("cmake", "--build", ""),
    Shape("dotnet build|test|publish", "", ""),
    Shape("flutter build|test", "", ""),
    Shape("docker|podman build", "", ""),
    Shape("docker|podman buildx|compose build", "", ""),
];

const LIGHT_GRADLE: &str = "tasks|projects|properties|dependencies|dependencyInsight|help|init|\
    wrapper|run|*Run|*Dev|runIde|runClient|runServer|signingReport|--stop|--status|-t|--continuous|\
    -v|-m|--dry-run";
const LIGHT_XCODE: &str = "-list|-version|-usage|-help|-showsdks|-showdestinations|-showTestPlans|\
    -showBuildSettings|-exportArchive|-exportLocalizations|-importLocalizations|-downloadPlatform|\
    -runFirstLaunch|-checkFirstLaunchStatus";
/// A package's script by its name, and its options: npm's own `-w` names a workspace.
const SCRIPT: &str = "watch|dev|ui|serve|start|preview|open|debug|--watch|--watchAll|--ui";
/// No command with one of these is heavy: it only says something.
const NEVER: &str = "--help|-h|--version|-V";
/// Programs that run the tool named after them: `npx jest` is as heavy as `jest`.
const RUNNERS: [&str; 3] = ["npx|bunx|pnpx", "uv|poetry run", "python|python3"];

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
    let tool = RUNNERS.iter().find_map(|r| {
        let after = starts_as(&texts, r.split(' '))?.into_iter();
        Some(after.skip_while(|w| w.starts_with('-')).collect())
    });
    let tool: Vec<&str> = tool.unwrap_or_else(|| texts.clone());
    let shaped = |Shape(first, any, none): &Shape| {
        let Some(rest) = starts_as(&tool, first.split(' ')) else {
            return false;
        };
        let has = |list: &str, words: &[&str], is: fn(&str, &str) -> bool| {
            (list.split('|').filter(|l| !l.is_empty())).any(|l| words.iter().any(|w| is(w, l)))
        };
        let part = |w: &str, l: &str| w.starts_with(l) || w.ends_with(l);
        let args = tool.get(1..).unwrap_or_default();
        (any.is_empty() || has(any, &rest, part))
            && !has(none, args, says)
            && !has(NEVER, args, |w, l| w == l)
    };
    starts(&own.heavy) || SHAPES.iter().any(shaped)
}

/// Whether the argument `word` is what `name` in a shape's last list says: a Gradle task may be named
/// with its project, `:app:run`, and a package's script with what it does, `test:watch`.
fn says(word: &str, name: &str) -> bool {
    let last = word.rsplit(':').next().unwrap_or(word);
    if let Some(end) = name.strip_prefix('*') {
        return last.ends_with(end);
    }
    let value = word.strip_prefix(name).and_then(|v| v.strip_prefix('='));
    word == name || last == name || value.is_some_and(|v| v != "false")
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
    /// Mutations: match a program anywhere in the line; leave out what serves; look for it only after the
    /// command's first words; take any value of an option for `true`; look at `npx` and not at its tool.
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
            "npx jest --watchAll=false --ci",
            "npx jest -w 4",
            "npx -y vitest run --watch=false",
            "bunx turbo run build --filter=web",
            "npm run build -w packages/app",
            "cargo test serve",
            "cargo test -p dev watch::tests",
            "make -j8 -w",
            "uv run pytest -n 4",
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
            "npx vitest watch",
            "npx vitest --ui",
            "npx jest --watchAll=true",
            "npx playwright test --ui",
            "npx turbo watch build",
            "npx turbo run build dev",
            "npm run test:watch",
            "pnpm run test:ui",
            "npm run test:serve",
            "yarn build:start",
            "yarn test --watch",
            "webpack watch",
            "npx webpack serve",
            "npx vite build --watch",
            "./gradlew quarkusDev",
            "gradle appRun",
            "./gradlew :web:jsBrowserDevelopmentRun",
            "./gradlew check --dry-run",
            "mvn install spring-boot:run",
            "make -j8 serve",
            "pytest -n 4 -f",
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
