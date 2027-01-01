//! Python's report on failed tests in a form that a small model can use: what the test does, and
//! what went wrong. The original spends most of its lines on frames and markers.
//!
//! shortcut: only `unittest`; pytest shows the code by itself, and most others are short. Add one if its
//! failures don't fit on a page.

use crate::text::one_line;
use std::path::{Path, PathBuf};

/// How many are shown in full.
const FULL: usize = 3;

const TRACE: &str = "Traceback (most recent call last):";

pub fn digest(out: &str, cwd: &Path) -> Option<String> {
    // The line and the name of each failed test, and what there is to say about it.
    let (mut all, mut name, mut lines) = (Vec::<(usize, String, String)>::new(), "", out.lines().peekable());
    while let Some(l) = lines.next() {
        name = l.strip_prefix("ERROR: ").or(l.strip_prefix("FAIL: ")).unwrap_or(name);
        if l != TRACE {
            continue;
        }
        let mut own = Vec::new();
        while let Some(l) = lines.next_if(|l| l.starts_with(' ')) {
            own.extend(frame(l).filter(|(p, _)| crate::files::inside(cwd, p)));
        }
        let mut error = one_line(lines.next().unwrap_or(""), 400);
        let notes: Vec<&str> = std::iter::from_fn(|| lines.next_if(|l| !l.starts_with("====") && *l != TRACE)).collect();
        let (Some((test, line)), Some((last, at))) = (own.first(), own.last()) else { continue };
        let mut text = body(test, *line);
        error.push_str(&remark(&error, &text).unwrap_or_default());
        error.push_str(&difference(&notes).unwrap_or_default());
        if last != test
            && let Ok(program) = std::fs::read_to_string(last)
        {
            let file = last.strip_prefix(cwd).unwrap_or(last).display();
            text.push_str(&format!("{file} line {at}: {}\n", program.lines().nth(at - 1).unwrap_or("").trim()));
        }
        let name = name.split_once(" (").map_or(name.to_string(), |(n, rest)| {
            // What follows the class tells the cases of one test apart.
            format!("{n}{}", rest.split_once(") ").map_or(String::new(), |(_, case)| format!(" {}", one_line(case, 150))))
        });
        // The later one of two for the same test happened while the first was handled.
        all.retain(|(_, n, _)| *n != name);
        all.push((*line, name, text + &error));
    }
    if all.is_empty() {
        return None;
    }
    // The first ones are usually the simplest.
    all.sort_by_key(|(line, ..)| *line);
    let mut text: String = all.iter().take(FULL).map(|(_, name, what)| format!("{name} fails:\n{what}\n\n")).collect();
    if all.len() > FULL {
        let names: Vec<&str> = all[FULL..].iter().map(|(_, name, _)| name.as_str()).collect();
        text.push_str(&format!("These fail too: {}\n\n", one_line(&names.join(", "), 400)));
    }
    // Without the time it took and addresses in memory, the same failures give the same text.
    let ran = out.lines().rev().find_map(|l| l.strip_prefix("Ran ")?.split(' ').next()).unwrap_or("1");
    let mut parts = text.split(" at 0x");
    let mut same = parts.next().unwrap_or("").to_string();
    parts.for_each(|p| same.push_str(p.trim_start_matches(|c: char| c.is_ascii_hexdigit())));
    Some(format!("{same}{} of {ran} failed.", all.len()))
}

/// How many of a thousand tests passed: "2 of 29 failed", "1 failed, 3 passed", "3 passed; 1 failed".
pub fn passing(out: &str) -> usize {
    let count = |line: &str| {
        let words: Vec<&str> = line.split([' ', ',', ';', '.']).filter(|w| !w.is_empty()).collect();
        let before = |what: &str| words.windows(2).find(|w| w[1] == what).and_then(|w| w[0].parse::<usize>().ok());
        let (failed, all) = match words[..] {
            [failed, "of", all, "failed"] => (failed.parse().ok()?, all.parse().ok()?),
            _ => before("failed").zip(before("passed")).map(|(f, p)| (f, f + p))?,
        };
        (failed <= all && all > 0).then(|| (all - failed) * 1000 / all)
    };
    out.lines().rev().find_map(count).unwrap_or(0)
}

/// What a person sees at once and a small model doesn't: that 'A' and ['A'] are not the same kind of
/// thing, that only blanks differ, that the test calls it in another way.
fn remark(error: &str, test: &str) -> Option<String> {
    if error.contains("positional argument") || error.contains("got multiple values for") {
        // "TypeError: Garden.__init__() missing ..." is about Garden(...). The program may have called it, too.
        let called = error.split_once(": ")?.1.split_once("()")?.0.trim_end_matches(".__init__").rsplit('.').next()?;
        if !test.contains(&format!("{called}(")) {
            return None;
        }
        if test.contains(&format!("{called}(*")) {
            return Some(" (the * passes each item by itself, so it has to take any number of them, as in def f(*items))".into());
        }
        let name = error.split_once("missing 1 ")?.1.split('\'').nth(1)?;
        return Some(format!(" (the test calls it without {name}, so {name} needs a default value, such as {name}=None)"));
    }
    if error.starts_with("UnboundLocalError") {
        return Some(" (no line that ran before this one has given it a value)".into());
    }
    if error.contains(r"bad escape \p") {
        return Some(r" (Python has no \p{...}. [^\w\s] is anything but letters, digits, _ and blanks)".into());
    }
    let kind = |s: &str| match s.chars().next()? {
        '\'' | '"' => Some("a string"),
        '[' => Some("a list"),
        '(' => Some("a tuple"),
        '{' => Some("a dict or set"),
        '0'..='9' | '-' => Some("a number"),
        'N' => Some("None"),
        'T' | 'F' => Some("a yes or no"),
        _ => None,
    };
    let (a, b) = error.strip_prefix("AssertionError: ")?.split_once(" != ")?;
    let numbers = a.parse::<f64>().ok().zip(b.split(' ').next()?.parse::<f64>().ok());
    if numbers.is_some_and(|(a, b)| (a - b).abs() < b.abs() / 100.0) && a.contains('.') {
        return Some(" (nearly right: maybe something is rounded too early, before the last step)".into());
    }
    let solid = |s: &str| s.replace(r"\n", "").replace(' ', "");
    if a.starts_with(['\'', '"']) && a != b && solid(a) == solid(b) {
        let lines = |s: &str| s.trim_matches(['\'', '"']).split(r"\n").map(|l| l.trim_end().to_string()).collect::<Vec<_>>();
        let (with, without) = if a.len() > b.len() { ("first", "second") } else { ("second", "first") };
        return Some(match lines(a) == lines(b) {
            true => format!(" (only this differs: the {with} has blanks at the end of lines that the {without} doesn't have)"),
            false => " (only blanks and line breaks differ)".into(),
        });
    }
    let (a, b) = (kind(a)?, kind(b)?);
    let why = if a == "None" { ". A function that ends without return gives None" } else { "" };
    (a != b).then(|| format!(" (one is {a}, the other {b}{why})"))
}

/// Python's notes about two lists that differ, in one line. In two long lists small models don't see
/// that only the last item is missing.
fn difference(notes: &[&str]) -> Option<String> {
    let after = |what: &str, n: usize| {
        let i = notes.iter().position(|l| l.starts_with(what))?;
        Some((notes[i].trim_end_matches(':').rsplit(' ').next()?, one_line(notes.get(i + n)?, 200)))
    };
    if let (Some((at, a)), Some((_, b))) = (after("First differing element", 1), after("First differing element", 2)) {
        return Some(format!(" (the first difference is at index {at}: {a} and {b})"));
    }
    let more = notes.iter().find(|l| l.contains(" contains ") && l.ends_with(" additional elements."))?;
    let (which, how_many) = (more.split(' ').next()?.to_lowercase(), more.split(' ').rev().nth(2)?);
    Some(format!(" (the {which} one has {how_many} more at its end: {})", after("First extra element", 1)?.1))
}

/// The file and line in `  File "/a/b.py", line 3, in f`.
fn frame(l: &str) -> Option<(PathBuf, usize)> {
    let (path, rest) = l.trim().strip_prefix("File \"")?.split_once("\", line ")?;
    let line = rest.split(',').next()?.trim().parse().ok().filter(|n| *n > 0)?;
    Some((path.into(), line))
}

/// What a test does up to the line where it failed.
fn body(file: &Path, line: usize) -> String {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    let Some(failed) = all.get(line - 1) else { return String::new() };
    let deep = |l: &str| l.len() - l.trim_start().len();
    let begins = |l: &&str| l.trim_start().starts_with("def ") && deep(l) < deep(failed);
    let from = all[..line - 1].iter().rposition(begins).map_or(line - 1, |i| i + 1).max(line.saturating_sub(12));
    // A call may go on for some lines.
    let open = |l: &str| l.matches(['(', '[', '{']).count() as i32 - l.matches([')', ']', '}']).count() as i32;
    let (mut to, mut depth) = (line, open(failed));
    while depth > 0 && to < all.len().min(line + 12) {
        depth += open(all[to]);
        to += 1;
    }
    let left = all[from..to].iter().filter(|l| !l.trim().is_empty()).map(|l| deep(l)).min().unwrap_or(0);
    all[from..to].iter().map(|l| format!("    {}\n", l.get(left..).unwrap_or(""))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_what_the_test_does_and_what_went_wrong() {
        let dir = std::env::temp_dir().join(format!("sahayak-fail-{}", crate::sys::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let test = "import unittest\n\nclass T(unittest.TestCase):\n    def test_b(self):\n        m = Matrix(\"1 2\\n3 4\")\n        self.assertEqual(\n            m.row(2),\n            [3, 4],\n        )\n\n    def test_c(self):\n        self.assertEqual(f(1), 2)\n";
        std::fs::write(dir.join("m_test.py"), test).unwrap();
        std::fs::write(dir.join("m.py"), "class Matrix:\n    def row(self, i):\n        return self.rows[i]\n").unwrap();
        let d = dir.display();
        let out = format!(
            "FE\n======\nFAIL: test_c (m_test.T.test_c)\n------\nTraceback (most recent call last):\n  File \"{d}/m_test.py\", line 12, in test_c\n    self.assertEqual(f(1), 2)\n    ~~~^^^\nAssertionError: <m.X object at 0x7f12> != 2\n\n======\nERROR: test_b (m_test.T.test_b) [case 1] (s='1')\n------\nTraceback (most recent call last):\n  File \"/usr/lib/python3.13/unittest/case.py\", line 58, in run\n    x\n  File \"{d}/m_test.py\", line 6, in test_b\n    self.assertEqual(\n    ~~~^^^\n  File \"{d}/m.py\", line 3, in row\n    return self.rows[i]\n           ~~~~~~~~~^^^\nIndexError: list index out of range\n\n------\nRan 5 tests in 0.002s\n\nFAILED (failures=1, errors=1)\n"
        );
        let want = "test_b [case 1] (s='1') fails:\n    m = Matrix(\"1 2\\n3 4\")\n    self.assertEqual(\n        m.row(2),\n        [3, 4],\n    )\nm.py line 3: return self.rows[i]\nIndexError: list index out of range\n\ntest_c fails:\n    self.assertEqual(f(1), 2)\nAssertionError: <m.X object> != 2\n\n2 of 5 failed.";
        assert_eq!(digest(&out, &dir).as_deref(), Some(want));
        // An error before any test can run.
        std::fs::write(dir.join("m.py"), "def f(:\n").unwrap();
        let out = format!(
            "Traceback (most recent call last):\n  File \"{d}/m_test.py\", line 1, in <module>\n    import unittest\n  File \"{d}/m.py\", line 1\n    def f(:\n          ^\nSyntaxError: invalid syntax\n"
        );
        assert!(
            digest(&out, &dir).unwrap().ends_with("m.py line 1: def f(:\nSyntaxError: invalid syntax\n\n1 of 1 failed."),
            "{:?}",
            digest(&out, &dir)
        );
        // An error while another one was handled: the last one counts.
        let first = format!(
            "  File \"{d}/m_test.py\", line 6, in test_b\n    x\n  File \"{d}/m.py\", line 1, in f\n    x\nValueError: x\n"
        );
        let then = first.replace("ValueError: x", "KeyError: 'x'");
        let out = format!(
            "===\nERROR: test_b (m_test.T.test_b)\n---\n{TRACE}\n{first}\nDuring handling of the above exception, another exception occurred:\n\n{TRACE}\n{then}\n---\nRan 2 tests in 0.001s\n"
        );
        let said = digest(&out, &dir).unwrap();
        assert!(said.contains("KeyError: 'x'") && !said.contains("ValueError") && said.ends_with("1 of 2 failed."), "{said}");
        assert_eq!(digest("test result: FAILED. 1 passed; 1 failed", &dir), None);
        let says = |error: &str, test: &str, what: &str| {
            let said = remark(error, test).unwrap_or_default();
            assert!(if what.is_empty() { said.is_empty() } else { said.contains(what) }, "{error}: {said}");
        };
        says("AssertionError: 'A' != ['A']", "", "(one is a string, the other a list)");
        says("AssertionError: None != 3", "", "(one is None, the other a number. A function that ends without return");
        says("AssertionError: 'one hundredten' != 'one hundred ten'", "", "(only blanks and line breaks differ)");
        says(r"AssertionError: 'a \nb. ' != 'a\nb.'", "", "the first has blanks at the end of lines that the second doesn't");
        says(r"AssertionError: ' a\nb' != ' a \nb'", "", "the second has blanks at the end of lines");
        says("AssertionError: 'a' != 'b'", "", "");
        let missing = "TypeError: Garden.__init__() missing 1 required positional argument: 'students'";
        says(missing, "    garden = Garden(\"RC\")\n", "needs a default value, such as students=None");
        says(missing, "    garden = Garden(*rows)\n", "any number of them");
        says("TypeError: tax() missing 1 required positional argument: 'rate'", "    self.assertEqual(total(100), 119)\n", "");
        says("TypeError: f() takes 1 positional argument but 2 were given", "    f(1, 2)\n", "");
        says("TypeError: f() got multiple values for argument 'q'", "    f(*a, q=1)\n", "any number of them");
        says(
            "UnboundLocalError: cannot access local variable 'a' where it is not associated with a value",
            "",
            "no line that ran",
        );
        let notes = [
            "",
            "Second list contains 2 additional elements.",
            "First extra element 1:",
            "' A '",
            "",
            "- ['B']",
            "+ ['B', ' A ', 'C']",
        ];
        assert_eq!(difference(&notes).as_deref(), Some(" (the second one has 2 more at its end: ' A ')"));
        let notes = ["", "First differing element 1:", "'B'", "'B B'", "", "First list contains 1 additional elements."];
        assert_eq!(difference(&notes).as_deref(), Some(" (the first difference is at index 1: 'B' and 'B B')"));
        assert_eq!(difference(&["", "- abc", "+ abd"]), None);
        says("AssertionError: 9.79 != 9.78", "", "(nearly right");
        for (out, share) in [
            ("x fails:\n    f()\n\n2 of 4 failed.", 500),
            ("FAILED a.py::b - assert 1\n========= 1 failed, 3 passed in 0.02s =========", 750),
            ("test result: FAILED. 9 passed; 1 failed; 0 ignored; finished in 0.1s\n\nerror: test failed", 900),
            ("1 of 1 failed.", 0),
            ("FAIL  example.com/a  0.003s", 0),
        ] {
            assert_eq!(passing(out), share, "{out}");
        }
        for plain in ["1.5 != 9.78", "1000 != 1001", "1 != 2", "ValueError not raised"] {
            says(&format!("AssertionError: {plain}"), "", "");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
