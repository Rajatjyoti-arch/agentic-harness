//! How it looks on a terminal: the sign at the start, answers in Markdown, changes to files, progress.
//! Only text goes in and out, and nothing of what the model wrote is lost: a mark without its
//! counterpart stays as it is.

use crate::text::one_line;

const SIGN: [(&str, &str); 6] = [
    ("38;5;208", "███████╗ █████╗ ██╗  ██╗ █████╗ ██╗   ██╗ █████╗ ██╗  ██╗"),
    ("38;5;214", "██╔════╝██╔══██╗██║  ██║██╔══██╗╚██╗ ██╔╝██╔══██╗██║ ██╔╝"),
    ("38;5;223", "███████╗███████║███████║███████║ ╚████╔╝ ███████║█████╔╝ "),
    ("38;5;194", "╚════██║██╔══██║██╔══██║██╔══██║  ╚██╔╝  ██╔══██║██╔═██╗ "),
    ("38;5;114", "███████║██║  ██║██║  ██║██║  ██║   ██║   ██║  ██║██║  ██╗"),
    ("38;5;71", "╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═╝   ╚═╝   ╚═╝  ╚═╝╚═╝  ╚═╝"),
];

/// The colour of everything that is Sahayak's own.
pub const OWN: &str = "38;5;208";

const CODE: &str = "38;5;180";

pub fn paint(code: &str, s: &str) -> String {
    format!("\x1b[{code}m{s}\x1b[0m")
}

pub fn sign(columns: usize) -> String {
    if columns < 62 {
        return paint(&format!("1;{OWN}"), "  Sahayak");
    }
    SIGN.iter().map(|(color, row)| format!("  {}", paint(color, row))).collect::<Vec<_>>().join("\n")
}

/// Ten boxes, and as many of them full as `part` says.
pub fn bar(part: f64) -> String {
    let full = (part.clamp(0.0, 1.0) * 10.0) as usize;
    format!("{}{}", paint(OWN, &"▰".repeat(full)), paint("2", &"▱".repeat(10 - full)))
}

/// How many lines two texts share at the start, and how many at the end.
pub fn same_ends(a: &[&str], b: &[&str]) -> (usize, usize) {
    let n = a.len().min(b.len());
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let end = a.iter().rev().zip(b.iter().rev()).take(n - start).take_while(|(x, y)| x == y).count();
    (start, end)
}

/// The lines that differ between two versions of a file, or the first of them.
pub fn change(old: &str, new: &str, columns: usize) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let (start, end) = same_ends(&a, &b);
    let some = |color: &str, sign: char, lines: &[&str]| {
        let line = |l: &&str| {
            // The indentation may be all that changed.
            let text = l.trim_start();
            let indent = l[..l.len() - text.len()].replace('\t', "    ");
            let room = columns.saturating_sub(8 + indent.len()).max(10);
            format!("    {}", paint(color, &format!("{sign} {indent}{}", one_line(text, room))))
        };
        let more = (lines.len() > 6).then(|| paint("2", &format!("    {} more", lines.len() - 5)));
        let shown = if more.is_some() { 5 } else { lines.len() };
        lines.iter().take(shown).map(line).chain(more).collect::<Vec<_>>()
    };
    let gone = some("38;5;203", '-', &a[start..a.len() - end]);
    gone.into_iter().chain(some("38;5;114", '+', &b[start..b.len() - end])).collect::<Vec<_>>().join("\n")
}

/// Breaks lines between words instead of anywhere, also while a text is being written. Colours take no
/// room. Code and what is longer than a line stay in one piece, so that they can be copied.
// shortcut: every letter counts as one column and only blanks part words, upgrade for Chinese or Japanese.
#[derive(Default)]
pub struct Wrap {
    /// How much of the line is used, the line ends and blanks that may follow, and the word that isn't
    /// complete yet. Models often end with empty lines, and those would only take room.
    used: usize,
    lines: usize,
    blanks: usize,
    word: String,
    /// The word is code, and its blanks are part of it.
    code: bool,
}

impl Wrap {
    pub fn add(&mut self, s: &str, columns: usize) -> String {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                ' ' if !self.code => {
                    self.put(&mut out, columns);
                    self.blanks += 1;
                }
                '\n' => {
                    self.put(&mut out, columns);
                    self.lines += 1;
                    self.blanks = 0;
                }
                _ => {
                    self.word.push(c);
                    if c == 'm' && self.word.ends_with(&format!("\x1b[{CODE}m")) {
                        self.code = true;
                    } else if c == 'm' && self.word.ends_with("\x1b[0m") {
                        self.code = false;
                    }
                }
            }
        }
        out
    }

    pub fn end(&mut self, columns: usize) -> String {
        let mut out = String::new();
        self.put(&mut out, columns);
        *self = Self::default();
        out
    }

    fn put(&mut self, out: &mut String, columns: usize) {
        if self.word.is_empty() {
            return;
        }
        if self.lines > 0 {
            out.push_str(&"\n".repeat(self.lines));
            (self.lines, self.used) = (0, 0);
        }
        let (mut wide, mut color) = (0, false);
        for c in self.word.chars() {
            match (color, c) {
                (false, '\x1b') => color = true,
                (true, 'm') => color = false,
                (false, _) => wide += 1,
                _ => {}
            }
        }
        if self.used > 0 && self.used + self.blanks + wide > columns {
            out.push('\n');
            self.used = 0;
        } else {
            out.push_str(&" ".repeat(self.blanks));
            self.used += self.blanks;
        }
        self.used += wide;
        if self.used > columns && columns > 0 {
            self.used %= columns;
        }
        self.blanks = 0;
        out.push_str(&std::mem::take(&mut self.word));
    }
}

/// A whole text with its lines broken between words.
pub fn wrap(s: &str, columns: usize) -> String {
    let mut w = Wrap::default();
    let text = w.add(s, columns);
    let ends = "\n".repeat(if w.word.is_empty() { w.lines } else { 0 });
    text + &w.end(columns) + &ends
}

/// Shows Markdown while it is being written. What may be the start of a mark is held back until it is
/// clear, but not for longer than a line.
#[derive(Default)]
pub struct Markdown {
    held: String,
    /// Something of this line has been shown.
    inside: bool,
    /// Between two lines with ```.
    code: bool,
    /// The last letter that was shown.
    before: char,
}

impl Markdown {
    pub fn add(&mut self, s: &str) -> String {
        self.held.push_str(s);
        let mut out = String::new();
        while let Some((shown, used)) = self.next(false) {
            self.before = self.held.drain(..used).last().unwrap_or(self.before);
            out.push_str(&shown);
        }
        out
    }

    /// The rest, when nothing more will come.
    pub fn end(&mut self) -> String {
        let mut out = String::new();
        while let Some((shown, used)) = self.next(true) {
            self.before = self.held.drain(..used).last().unwrap_or(self.before);
            out.push_str(&shown);
        }
        *self = Self::default();
        out
    }

    /// What can be shown now, and how many bytes of `held` that was.
    fn next(&mut self, last: bool) -> Option<(String, usize)> {
        let held = self.held.as_str();
        if held.is_empty() {
            return None;
        }
        let line = held.find('\n');
        let whole = line.is_some() || last;
        if !self.inside {
            let text = held.trim_start_matches([' ', '\t']);
            let indent = &held[..held.len() - text.len()];
            if text.starts_with("```") || "```".starts_with(text) {
                if !whole {
                    return None;
                }
                let end = line.map_or(held.len(), |i| i + 1);
                let rest = text[..end - indent.len()].trim_start_matches('`');
                // A command may stand between the marks on one line.
                let fence = if self.code { rest.trim().is_empty() } else { !rest.contains('`') };
                if text.starts_with("```") && fence {
                    self.code = !self.code;
                    return Some((String::new(), end));
                }
            }
            if !self.code && text.starts_with('#') {
                if !whole {
                    return None;
                }
                let end = line.unwrap_or(held.len());
                let title = text[..end - indent.len()].trim_start_matches('#').trim_start_matches([' ', '\t']);
                if title.starts_with(|c: char| !c.is_whitespace()) && held[..end - title.len()].ends_with(' ') {
                    self.inside = true;
                    let plain = title.strip_prefix("**").and_then(|t| t.strip_suffix("**")).unwrap_or(title);
                    return Some((paint(&format!("1;{OWN}"), plain), end));
                }
            }
            if !self.code && ["- ", "* "].iter().any(|m| text.starts_with(m)) {
                let shown = format!("{indent}{} ", paint(OWN, "•"));
                self.inside = true;
                return Some((shown, indent.len() + 2));
            }
            if !self.code && matches!(text, "-" | "*") && !last {
                return None;
            }
        }
        self.inside = true;
        if held.starts_with('\n') {
            self.inside = false;
            return Some(("\n".into(), 1));
        }
        if self.code {
            let end = line.unwrap_or(held.len());
            return Some((paint(CODE, &held[..end]), end));
        }
        let end = held.find(['\n', '*', '`']).unwrap_or(held.len());
        if end > 0 {
            return Some((held[..end].to_string(), end));
        }
        // Here begins a mark, or something that looks like one.
        let (mark, color) = match held {
            h if h.starts_with("**") => ("**", "1"),
            h if h.starts_with("```") => ("```", CODE),
            _ => ("`", CODE),
        };
        let row = &held[..line.unwrap_or(held.len())];
        if matches!(held, "*" | "``") && !last {
            return None;
        }
        let inner = row.strip_prefix(mark).and_then(|rest| rest.split_once(mark));
        // In 2**10 and src/**/*.rs they are no marks.
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '/');
        let other = |i: &str, after: &str| {
            let ends = word(Some(self.before)) || word(after.chars().next());
            mark == "**" && (ends || i.starts_with('/') || i.ends_with('/'))
        };
        match inner {
            // What follows decides about it.
            Some((_, "")) if mark == "**" && !whole => None,
            Some((i, after)) if !i.is_empty() && i.trim() == i && !other(i, after) => {
                Some((paint(color, i), i.len() + 2 * mark.len()))
            }
            None if row.starts_with(mark) && !whole && row.len() < 120 => None,
            _ => {
                let n = if row.starts_with(mark) { mark.len() } else { 1 };
                Some((row[..n].to_string(), n))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without colours.
    fn bare(s: &str) -> String {
        let mut parts = s.split("\x1b[");
        let first = parts.next().unwrap_or_default().to_string();
        parts.fold(first, |all, p| all + p.split_once('m').unwrap().1)
    }

    /// The same, whether it comes in one piece or letter by letter.
    fn shown(text: &str) -> String {
        let mut m = Markdown::default();
        let whole = m.add(text) + &m.end();
        let slow: String = text.chars().map(|c| m.add(&c.to_string())).collect();
        assert_eq!(bare(&(slow + &m.end())), bare(&whole));
        whole
    }

    #[test]
    fn markdown_is_shown_and_not_written() {
        let text = "# Result\n\nThere are **3 files**:\n- `a.txt`\n* b\n```sh\nls **/*\n# no title\n```\ndone";
        let got = shown(text);
        assert_eq!(bare(&got), "Result\n\nThere are 3 files:\n• a.txt\n• b\nls **/*\n# no title\ndone");
        assert!(got.contains(&paint("1", "3 files")) && got.contains(&paint(CODE, "a.txt")), "{got:?}");
        let text = "Run:\n```rm -rf build```\nthen `make`, **now**.\n- **done**\n## # **foo**\n### **Bar**\n**शब्द**में";
        assert_eq!(bare(&shown(text)), "Run:\nrm -rf build\nthen make, now.\n• done\n# **foo**\nBar\nशब्दमें");
        assert_eq!(bare(&shown("```py\nx = a\n```b\n```  \n**c**")), "x = a\n```b\nc");
    }

    #[test]
    fn what_only_looks_like_markdown_stays() {
        for text in [
            "2**10 is 1024", "2**10 = 1024 and 2**20 = 1048576", "It matches **/*.rs and src/**.", "a/**/b/**/c",
            "def f(*args, **kwargs):", "a ** b ** c", "5 * 3 = 15", "**", "*", "`", "-", "#", "##\n#5", "-1 and --all",
            "an `open one\nand more", "**/*.txt", "``", "  indented", "", "\n\n", "#!/bin/sh", "*a*",
        ] {
            assert_eq!(bare(&shown(text)), text);
        }
    }

    #[test]
    fn breaks_lines_between_words() {
        assert_eq!(wrap("one two three", 8), "one two\nthree");
        assert_eq!(wrap("one two", 3), "one\ntwo");
        assert_eq!(wrap("a\n\n  b c\n", 9), "a\n\n  b c\n");
        assert_eq!(wrap("see averyveryverylongname now", 10), "see\naveryveryverylongname now");
        let red = paint("31", "two");
        assert_eq!(wrap(&format!("one {red}"), 7), format!("one {red}"));
        let code = shown("Do:\n```\n  docker run -p 80:80 nginx\n```\nand so on");
        assert_eq!(bare(&wrap(&code, 12)), "Do:\n  docker run -p 80:80 nginx\nand so on");
        let (mut w, text) = (Wrap::default(), "a text that is written letter by letter");
        let slow: String = text.chars().map(|c| w.add(&c.to_string(), 12)).collect();
        assert_eq!(slow + &w.end(12), wrap(text, 12));
        assert_eq!(w.add("done.\n\n\n", 12) + &w.end(12), "done.");
        assert!(wrap(text, 12).lines().all(|l| l.len() <= 12));
    }

    #[test]
    fn shows_only_the_lines_that_changed() {
        let got = |a: &str, b: &str| bare(&change(a, b, 80));
        assert_eq!(got("a\nb\nc\n", "a\nx\nc\n"), "    - b\n    + x");
        assert_eq!(got("", "a\n"), "    + a");
        assert_eq!(got("a\na\n", "a\na\na\n"), "    + a");
        assert_eq!(got("a\n", "a\n"), "");
        assert_eq!(got("if a:\nb()\n", "if a:\n    b()\n"), "    - b()\n    +     b()");
        let long: String = (0..9).map(|n| format!("{n}\n")).collect();
        assert!(got(&long, "").ends_with("    - 4\n    4 more"), "{}", got(&long, ""));
    }

    #[test]
    fn a_bar_is_always_as_long() {
        assert_eq!([-1.0, 0.0, 0.55, 1.0, 9.0].map(|p| bare(&bar(p)).matches('▰').count()), [0, 0, 5, 10, 10]);
        assert_eq!(bare(&bar(f64::NAN)).chars().count(), 10);
    }
}
