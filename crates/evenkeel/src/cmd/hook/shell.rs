//! The commands that a shell command line runs, each with the place of its words, so that something
//! can go before a program's word while every other byte stays as it is. It reads the syntax that
//! sh, bash and zsh share; a line with anything else, or with a syntax error, gives `None`: a
//! caller then leaves the line alone rather than change what it means.

/// A word of a command: where it starts in the line, and its text without the quoting.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub at: usize,
    pub text: String,
    /// The text is all there is: the shell puts no variable and no output into it.
    pub exact: bool,
}

/// The simple commands of `line`, in the order they are written, each as its words from any
/// assignments on, without its redirections. Those of a group, a loop, a pipe and a command
/// substitution are among them; those in backquotes and in a script passed as text are not.
pub fn commands(line: &str) -> Option<Vec<Vec<Word>>> {
    let mut scan = Scan {
        s: line.as_bytes(),
        i: 0,
        deep: 0,
        found: Vec::new(),
        bodies: Vec::new(),
    };
    scan.list(false)?;
    Some(scan.found)
}

struct Scan<'a> {
    s: &'a [u8],
    i: usize,
    /// In how many parentheses the command here stands.
    deep: usize,
    found: Vec<Vec<Word>>,
    /// The here-documents whose text starts after this line.
    bodies: Vec<Body>,
}

/// The text of a here-document.
struct Body {
    /// The line that ends it.
    end: String,
    /// The tabs a line starts with do not count.
    tabs: bool,
    /// That line was quoted, and a backslash at the end of one in the text is only that.
    quoted: bool,
}

/// The most parentheses a command may stand in: each takes its part of the stack.
const DEEPEST: usize = 64;

/// The words before which a command still has to come.
const BEFORE_A_COMMAND: [&[u8]; 10] = [
    b"if", b"then", b"elif", b"else", b"while", b"until", b"do", b"!", b"{", b"}",
];

impl Scan<'_> {
    /// The byte `n` further on, 0 past the end.
    fn at(&self, n: usize) -> u8 {
        self.s.get(self.i + n).copied().unwrap_or(0)
    }

    /// Reads commands to the end of the line, or a `nested` list to its closing parenthesis.
    fn list(&mut self, nested: bool) -> Option<()> {
        // Whose text would the next line be?
        if nested && (!self.bodies.is_empty() || self.deep == DEEPEST) {
            return None;
        }
        self.deep += usize::from(nested);
        let mut words: Vec<Word> = Vec::new();
        while let Some(&c) = self.s.get(self.i) {
            match c {
                b' ' | b'\t' => self.i += 1,
                b'\\' if self.at(1) == b'\n' => self.i += 2,
                b'#' => self.i += self.to(b'\n').unwrap_or(self.s.len() - self.i),
                b'\n' => {
                    self.end(&mut words);
                    self.i += 1;
                    self.pass_bodies()?;
                }
                // `;;` belongs to a `case`, whose patterns end in a lone parenthesis.
                b';' if matches!(self.at(1), b';' | b'&' | b'|') => return None,
                b'&' if self.at(1) == b'>' => {
                    self.i += 1;
                    self.redirection()?;
                }
                b';' | b'&' | b'|' => {
                    self.end(&mut words);
                    let two = matches!([c, self.at(1)], [b'&', b'&'] | [b'|', b'|' | b'&']);
                    self.i += 1 + usize::from(two);
                }
                b'(' if words.is_empty() && self.at(1) != b'(' => {
                    self.i += 1;
                    self.list(true)?;
                }
                b')' if nested => {
                    self.end(&mut words);
                    self.i += 1;
                    self.deep -= 1;
                    return self.bodies.is_empty().then_some(());
                }
                b'(' | b')' => return None,
                b'<' | b'>' => self.redirection()?,
                _ => {
                    let word = self.word()?;
                    let raw = self.s.get(word.at..self.i)?;
                    let number = raw.iter().all(u8::is_ascii_digit);
                    if number && matches!(self.at(0), b'<' | b'>') {
                        continue; // the descriptor of the redirection that follows
                    }
                    if words.is_empty() && matches!(raw, b"case" | b"function" | b"[[") {
                        return None;
                    }
                    if !words.is_empty() || !BEFORE_A_COMMAND.contains(&raw) {
                        words.push(word);
                    }
                }
            }
        }
        self.end(&mut words);
        (!nested && self.bodies.is_empty()).then_some(())
    }

    fn end(&mut self, words: &mut Vec<Word>) {
        if !words.is_empty() {
            self.found.push(std::mem::take(words));
        }
    }

    /// How far on the next `c` is.
    fn to(&self, c: u8) -> Option<usize> {
        self.s.get(self.i..)?.iter().position(|&b| b == c)
    }

    /// Passes over the texts of the here-documents, each to its last line. A line that goes on in the
    /// next after a backslash is one with it; where such a one is the last, shells disagree.
    fn pass_bodies(&mut self) -> Option<()> {
        for body in std::mem::take(&mut self.bodies) {
            let (mut line, mut joined) = (Vec::new(), false);
            loop {
                let rest = self.s.get(self.i..).filter(|r| !r.is_empty())?;
                let len = self.to(b'\n').unwrap_or(rest.len());
                let mut part = rest.get(..len)?;
                while let (true, Some((b'\t', p))) = (body.tabs, part.split_first()) {
                    part = p;
                }
                self.i += (len + 1).min(rest.len());
                let slashes = part.iter().rev().take_while(|b| **b == b'\\').count();
                if !body.quoted && slashes % 2 == 1 {
                    line.extend_from_slice(part.get(..part.len() - 1)?);
                    joined = true;
                    continue;
                }
                line.extend_from_slice(part);
                if line == body.end.as_bytes() {
                    if joined {
                        return None;
                    }
                    break;
                }
                (line, joined) = (Vec::new(), false);
            }
        }
        Some(())
    }

    fn blanks(&mut self) {
        while matches!(self.at(0), b' ' | b'\t') {
            self.i += 1;
        }
    }

    /// Passes over a redirection and what it names.
    fn redirection(&mut self) -> Option<()> {
        let rest = self.s.get(self.i..)?;
        if rest.starts_with(b"<<<") {
            self.i += 3;
        } else if rest.starts_with(b"<<") {
            let tabs = rest.get(2) == Some(&b'-');
            self.i += 2 + usize::from(tabs);
            self.blanks();
            let end = self.word().filter(|w| w.exact)?;
            let raw = self.s.get(end.at..self.i)?;
            self.bodies.push(Body {
                end: end.text,
                tabs,
                quoted: raw.iter().any(|b| b"'\"\\".contains(b)),
            });
            return Some(());
        } else if !self.process()? {
            self.i += 1 + usize::from(matches!(self.at(1), b'<' | b'>' | b'&' | b'|'));
        } else {
            return Some(());
        }
        self.blanks();
        match self.process()? {
            true => Some(()),
            false => self.word().map(|_| ()),
        }
    }

    /// Passes over a process substitution, if one is here.
    fn process(&mut self) -> Option<bool> {
        let here = matches!([self.at(0), self.at(1)], [b'<' | b'>', b'(']);
        if here {
            self.i += 2;
            self.list(true)?;
        }
        Some(here)
    }

    /// Reads one word, which has to be there.
    fn word(&mut self) -> Option<Word> {
        let (at, mut text, mut exact) = (self.i, Vec::new(), true);
        while let Some(&c) = self.s.get(self.i) {
            match c {
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b')' => break,
                // An array, a function's name or a pattern.
                b'(' => return None,
                b'\'' => {
                    self.i += 1;
                    let len = self.to(b'\'')?;
                    text.extend_from_slice(self.s.get(self.i..self.i + len)?);
                    self.i += len + 1;
                }
                b'"' => exact &= self.double_quoted(&mut text)?,
                b'\\' => {
                    let next = *self.s.get(self.i + 1)?;
                    text.extend((next != b'\n').then_some(next));
                    self.i += 2;
                }
                b'$' | b'`' => {
                    exact = false;
                    self.expansion(false)?;
                }
                _ => {
                    text.push(c);
                    self.i += 1;
                }
            }
        }
        let text = String::from_utf8(text).ok()?;
        (self.i > at).then_some(Word { at, text, exact })
    }

    /// Reads a text in double quotes into `text`, and says whether that is all of it.
    fn double_quoted(&mut self, text: &mut Vec<u8>) -> Option<bool> {
        self.i += 1;
        let mut exact = true;
        loop {
            match *self.s.get(self.i)? {
                b'"' => {
                    self.i += 1;
                    return Some(exact);
                }
                b'\\' => {
                    let next = *self.s.get(self.i + 1)?;
                    match next {
                        b'\n' => {}
                        b'"' | b'\\' | b'$' | b'`' => text.push(next),
                        _ => text.extend([b'\\', next]),
                    }
                    self.i += 2;
                }
                b'$' | b'`' => {
                    exact = false;
                    self.expansion(true)?;
                }
                c => {
                    text.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// Passes over what starts with `$` or a backquote, `quoted` when inside double quotes.
    fn expansion(&mut self, quoted: bool) -> Option<()> {
        // To the next `end` that no backslash escapes, the `skip` bytes here aside.
        let to = |s: &Self, skip: usize, end: u8| {
            let mut j = s.i + skip;
            loop {
                match *s.s.get(j)? {
                    b'\\' => j += 2,
                    c if c == end => return Some(j + 1),
                    _ => j += 1,
                }
            }
        };
        match [self.at(0), self.at(1), self.at(2)] {
            [b'`', ..] => self.i = to(self, 1, b'`')?,
            [_, b'\'', _] if !quoted => self.i = to(self, 2, b'\'')?,
            // Arithmetic: to the parenthesis that closes the first.
            [_, b'(', b'('] => {
                let mut depth = 0;
                self.i += 1;
                loop {
                    match *self.s.get(self.i)? {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        b'\'' | b'"' | b'`' | b'\\' | b'#' => return None,
                        _ => {}
                    }
                    self.i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            [_, b'(', _] => {
                self.i += 2;
                self.list(true)?;
            }
            [_, b'{', _] => {
                self.i += 2;
                while self.at(0) != b'}' {
                    // What nests in it may hold a brace of its own.
                    if matches!(self.at(0), 0 | b'{' | b'\'' | b'"' | b'`' | b'\\' | b'(') {
                        return None;
                    }
                    self.i += 1;
                }
                self.i += 1;
            }
            _ => self.i += 1,
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commands of `line`, their words joined by `_` and a word that is not exact marked `~`.
    fn read(line: &str) -> Option<String> {
        let word = |w: &Word| format!("{}{}", if w.exact { "" } else { "~" }, w.text);
        let command = |c: &Vec<Word>| c.iter().map(word).collect::<Vec<_>>().join("_");
        let all: Option<Vec<Vec<Word>>> = commands(line);
        all.map(|all| all.iter().map(command).collect::<Vec<_>>().join(" | "))
    }

    /// Every way a command can follow another, and what is part of a word, of a redirection or of
    /// nothing. Each row that a simpler reader gets wrong would have it write into a file's text or
    /// into an argument.
    #[test]
    fn the_commands_of_a_line() {
        for (line, want) in [
            ("cargo test", "cargo_test"),
            ("  a\tb  ", "a_b"),
            (
                "a && b || c; d & e | f |& g\nh",
                "a | b | c | d | e | f | g | h",
            ),
            (
                "A=1 B='x y' cargo test 2>&1 | tail -5",
                "A=1_B=x y_cargo_test | tail_-5",
            ),
            ("a > out 2>err <in >>log &>all &>>more b", "a_b"),
            ("a >&2 2>&- b 3", "a_b_3"),
            ("a <<<'x; y' b", "a_b"),
            ("(cd x && a) 2>&1 | b", "cd_x | a | b"),
            ("( a; (b) ); c", "a | b | c"),
            ("{ a; b; } > log && c", "a | b | c"),
            (
                "if a; then b; elif c; then d; else e; fi",
                "a | b | c | d | e | fi",
            ),
            (
                "for x in 1 2; do a \"$x\"; done",
                "for_x_in_1_2 | a_~x | done",
            ),
            ("while ! a; do sleep 1; done", "a | sleep_1 | done"),
            ("a \"b; c && d\" 'e | f' g\\;h", "a_b; c && d_e | f_g;h"),
            ("a \"x $(b 'c)' | d) y\" e", "b_c) | d | a_~x  y_e"),
            ("a `b; c` d", "a_~_d"),
            (
                "a $((1 + (2 * 3))) ${X} ${X:-y} $'q\\'; z' b",
                "a_~_~_~_~_b",
            ),
            ("diff <(a) <(b c) > >(tee log)", "a | b_c | tee_log | diff"),
            ("a # b; c\nd#e f", "a | d#e_f"),
            ("a \\\n  b", "a_b"),
            ("a\\\nb", "ab"),
            (
                "cat > f <<'EOF'\ncargo test\nEOF\ncargo build",
                "cat | cargo_build",
            ),
            ("cat <<-E && b\n\tx\n\tE\nc", "cat | b | c"),
            ("cat <<A <<B; b\nx\nA\ny\nB\nc", "cat | b | c"),
            // The first `E` is part of the line before it.
            ("cat <<E\nx \\\nE\na\nE\nb", "cat | b"),
            ("cat <<-E\n\tx \\\n\tE\n\ta\n\tE\nb", "cat | b"),
            ("cat <<E\nx \\\\\nE\na", "cat | a"),
            ("cat <<'E'\nx \\\nE\na", "cat | a"),
            ("cat <<\\E\nx \\\nE\na", "cat | a"),
            ("cat <<EOF\nno end of it: $(\n\"\nEOF", "cat"),
            (
                "echo \"it's\" \"a \\\" b\" \"$'\" c",
                "echo_it's_a \" b_~'_c",
            ),
            ("", ""),
        ] {
            assert_eq!(read(line).as_deref(), Some(want), "{line}");
        }
    }

    /// What is not understood, or is no command line, is left alone. Mutation: read on past an
    /// unknown construct, and a `case` pattern's parenthesis ends the list around it.
    #[test]
    fn what_is_left_alone() {
        for line in [
            "a 'b",
            "a \"b",
            "a \"$(b\"",
            "a (b",
            "a)",
            "(a",
            "f() { a; }",
            "function f { a; }",
            "x=(1 2) a",
            "case $x in a) b;; esac",
            "$(case $x in a) b;; esac)",
            "[[ a == b ]] && c",
            "((x = 1)); a",
            "a ${X:-\"}\"}",
            "cat <<EOF\nx",
            "cat <<$X\nx\n$X",
            "cat <<E\nx\n\\\nE\na",
            "cat <<-E\n\\\n\tE\na\n\tE",
            "cat <<EF\nx\nE\\\nF\na",
            "cat <<E\nx\\",
            "cat <<EOF $(b\nc)\nEOF",
            "a >",
            "a \\",
            "a `b",
        ] {
            assert_eq!(read(line), None, "{line}");
        }
    }

    /// A line of deeper parentheses than any person writes is left alone, however long it is. Mutations:
    /// no bound, and the last line ends the program; no way out of a parenthesis, and many beside each
    /// other count as deep.
    #[test]
    fn how_deep_it_reads() {
        let deep = |n: usize| format!("a {}b{}", "$(".repeat(n), ")".repeat(n));
        assert!(commands(&deep(DEEPEST)).is_some());
        assert_eq!(commands(&deep(DEEPEST + 1)), None);
        assert_eq!(commands(&deep(200_000)), None);
        assert!(commands(&"(a); ".repeat(DEEPEST + 1)).is_some());
    }

    /// A word is found where it starts, also after other alphabets.
    #[test]
    fn where_a_word_starts() {
        let line = "echo 'привет' && A=1 cargo test";
        let all = commands(line).unwrap_or_default();
        let cargo = all.get(1).and_then(|c| c.get(1)).unwrap();
        assert_eq!(line.get(cargo.at..), Some("cargo test"));
    }
}
