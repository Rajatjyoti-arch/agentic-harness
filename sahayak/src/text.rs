//! Small text helpers shared by everything else.

use std::ops::Range;

/// Rough token count. English averages about 4 characters a token; code, digits and
/// non-Latin scripts take more. The agent corrects this with real counts from the server.
pub fn est_tokens(s: &str) -> usize {
    let (mut plain, mut dense) = (0usize, 0usize);
    for c in s.chars() {
        if c.is_ascii_alphabetic() || c == ' ' {
            plain += 1;
        } else {
            dense += 1;
        }
    }
    plain.div_ceil(5) + dense.div_ceil(2)
}

/// Cuts at a character boundary.
pub fn head(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Lines, with very long ones cut into pieces, so that every part of a text can be shown.
fn rows(s: &str) -> impl Iterator<Item = &str> {
    s.lines().flat_map(|line| {
        let mut rest = Some(line);
        std::iter::from_fn(move || {
            let l = rest?;
            let first = head(l, 1000);
            rest = (first.len() < l.len()).then(|| &l[first.len()..]);
            Some(first)
        })
    })
}

/// Marks and overrides that make text read differently from what it says.
fn is_trick(c: char) -> bool {
    c.is_control()
        || is_hidden(c)
        || matches!(c, '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

/// Letters that nobody sees but a model reads, and what turns the order of a text around.
fn is_hidden(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{e0000}'..='\u{e007f}')
}

/// What a person would see of a text that the model is about to read, so that nobody can tell it
/// something in secret.
pub fn visible(s: String) -> String {
    let n = s.chars().filter(|c| is_hidden(*c)).count();
    if n == 0 {
        return s;
    }
    let seen: String = s.chars().filter(|c| !is_hidden(*c)).collect();
    format!("{seen}\n[{n} invisible letters were left out]")
}

/// Makes text from models, tools and web pages safe to show in a terminal. Otherwise it could
/// move the cursor and rewrite what the user is being asked to allow.
pub fn printable(s: &str) -> String {
    s.chars().map(|c| if is_trick(c) && !matches!(c, '\n' | '\t') { '\u{fffd}' } else { c }).collect()
}

/// First line, shortened for display.
pub fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.trim().chars().map(|c| if is_trick(c) { ' ' } else { c }).collect();
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// Shows where the words of a request are in the part that is hidden from the model, which saves
/// it from searching or paging there. Words on many lines say nothing about any of them.
fn hints(all: &[&str], hidden: Range<usize>, asked: &str) -> String {
    let mut words = keywords(asked);
    words.sort();
    words.dedup();
    let mut found: Vec<_> = words.into_iter().filter(|w| w.len() > 2).map(|w| (w, Vec::new())).collect();
    for (i, row) in all.iter().enumerate() {
        let low = row.to_lowercase();
        found.iter_mut().filter(|(w, _)| low.contains(w.as_str())).for_each(|(_, at)| at.push(i));
    }
    found.retain(|(_, at)| at.len() * 10 <= all.len() && at.iter().any(|i| hidden.contains(i)));
    found.sort_by_key(|(_, at)| at.len());
    let mut out = String::new();
    for (word, at) in found.iter().take(3) {
        out.push_str(&format!("\n[\"{word}\" is on {} of {} lines. Among the hidden ones:", at.len(), all.len()));
        for i in at.iter().filter(|i| hidden.contains(i)).take(3) {
            out.push_str(&format!("\n{}: {}", i + 1, one_line(all[*i], 200)));
        }
        out.push(']');
    }
    out
}

/// Keeps the start and the end of a long output and says how to get the rest. Errors and
/// totals usually sit at the end, so the end is worth keeping.
pub fn clip(s: &str, max: usize, receipt: u32, asked: &str) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let all: Vec<&str> = rows(s).collect();
    let fit = |rows: &mut dyn Iterator<Item = &&str>, mut room: usize| {
        let fits = |r: &&&str| {
            let ok = r.len() < room;
            room = room.saturating_sub(r.len() + 1);
            ok
        };
        rows.take_while(fits).count().max(1)
    };
    let first = fit(&mut all.iter(), max * 3 / 5);
    let last = fit(&mut all.iter().rev(), max * 2 / 5);
    if first + last >= all.len() {
        return s.to_string();
    }
    format!(
        "{}\n[{} of {} lines hidden. To search them: read path=\"r{receipt}\" text=\"...\". To see them: read path=\"r{receipt}\" start={}]{}\n{}",
        all[..first].join("\n"),
        all.len() - first - last,
        all.len(),
        first + 1,
        hints(&all, first..all.len() - last, asked),
        all[all.len() - last..].join("\n")
    )
}

/// A part of a text that fits, starting at line `start` (counted from 1). `name` is what the
/// model calls the whole text.
pub fn page(text: &str, start: usize, max: usize, name: &str, asked: &str) -> String {
    let all: Vec<&str> = rows(text).collect();
    let (total, start) = (all.len(), start.max(1));
    if total == 0 {
        return "(empty)".into();
    }
    if start > total {
        return format!("There are only {total} lines.");
    }
    let mut out = String::new();
    let mut last = start - 1;
    for line in &all[start - 1..] {
        if !out.is_empty() && out.len() + line.len() > max {
            break;
        }
        out.push_str(line);
        out.push('\n');
        last += 1;
    }
    out.truncate(out.trim_end().len());
    if last < total {
        out.push_str(&format!(
            "\n[lines {start}-{last} of {total}. To search all of it: read path=\"{name}\" text=\"...\". For more: start={}]",
            last + 1
        ));
        if start == 1 {
            out.push_str(&hints(&all, last..total, asked));
        }
    } else if start > 1 {
        out.push_str(&format!("\n[lines {start}-{total}, the end]"));
    }
    out
}

/// Where a text begins to repeat itself, if that is all it has done for a while.
pub fn repeats(text: &str) -> Option<usize> {
    let all = text.as_bytes();
    let cut = (1..=600).find_map(|size| {
        let len = size * (400 / size + 1).max(3);
        let start = all.len().checked_sub(len)?;
        let tail = &all[start..];
        (tail[size..] == tail[..len - size]).then_some(start + size)
    })?;
    // Better half a line less than half a sentence more.
    let kept = &all[..cut];
    Some(kept.iter().rposition(|b| *b == b'\n').unwrap_or_else(|| (0..=cut).rfind(|i| text.is_char_boundary(*i)).unwrap_or(0)))
}

pub fn secs(ms: u64) -> String {
    if ms < 950 {
        format!("{ms}ms")
    } else if ms < 100_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m{:02}s", ms / 60_000, ms % 60_000 / 1000)
    }
}

pub fn count(n: usize) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 100_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        format!("{}k", n / 1000)
    }
}

const STOP: &[&str] = &[
    "a", "an", "the", "of", "in", "on", "to", "for", "and", "or", "is", "are", "was", "it", "its", "this", "that", "these",
    "those", "with", "from", "by", "at", "as", "be", "me", "my", "i", "you", "your", "we", "please", "can", "could", "would",
    "will", "do", "does", "what", "which", "there", "their", "them", "have", "has", "all", "any", "some", "just", "then", "now",
    "use", "using", "want", "need", "tell", "give", "if", "how", "into", "about", "said",
];

fn stem(w: &str) -> String {
    // These are the endings of English words.
    if !w.is_ascii() {
        return w.to_string();
    }
    let n = w.len();
    for (end, min) in [("ing", 6), ("ies", 5), ("ed", 5), ("es", 5), ("s", 4)] {
        if n >= min
            && let Some(base) = w.strip_suffix(end)
        {
            if end == "s" && (base.ends_with('s') || base.ends_with('u')) {
                return w.to_string();
            }
            if end == "es" && !(base.ends_with("ch") || base.ends_with("sh") || base.ends_with('x')) {
                return format!("{base}e");
            }
            return match end {
                "ies" => format!("{base}y"),
                // "scanning" -> "scan", "stopped" -> "stop"
                _ => {
                    let b = base.as_bytes();
                    if b.len() > 3 && b[b.len() - 1] == b[b.len() - 2] && b[b.len() - 1] != b'l' {
                        base[..base.len() - 1].to_string()
                    } else {
                        base.to_string()
                    }
                }
            };
        }
    }
    w.to_string()
}

/// Content words, lower-cased and roughly stemmed, for matching requests to tools and recipes.
pub fn keywords(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .filter(|w| !STOP.contains(&w.as_str()))
        .map(|w| stem(&w))
        .collect()
}

/// Matches `*`, `?` and `**` against a path written with forward slashes.
pub fn glob(pattern: &str, path: &str) -> bool {
    fn go(p: &[char], s: &[char]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some('*') if p.get(1) == Some(&'*') => {
                let rest = if p.get(2) == Some(&'/') { &p[3..] } else { &p[2..] };
                (0..=s.len()).any(|i| {
                    let at_boundary = i == 0 || s[i - 1] == '/' || rest.is_empty();
                    at_boundary && go(rest, &s[i..])
                })
            }
            Some('*') => {
                let end = s.iter().position(|c| *c == '/').unwrap_or(s.len());
                (0..=end).any(|i| go(&p[1..], &s[i..]))
            }
            Some('?') => s.first().is_some_and(|c| *c != '/') && go(&p[1..], &s[1..]),
            Some(c) => s.first().is_some_and(|d| c.eq_ignore_ascii_case(d)) && go(&p[1..], &s[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = path.chars().collect();
    go(&p, &s)
}

pub fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        out.extend((0..=c.len()).map(|i| ABC[(n >> (18 - 6 * i)) as usize & 63] as char));
        out.extend(std::iter::repeat_n('=', 3 - c.len()));
    }
    out
}

/// Stops at the first character that doesn't belong to it.
pub fn from_base64(s: &str) -> Vec<u8> {
    let (mut out, mut bits, mut n) = (Vec::new(), 0u32, 0);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => break,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    out
}

/// A name of a file as the shell needs it.
pub fn shell_word(name: &str) -> String {
    if name.starts_with('-') {
        return shell_word(&format!("./{name}"));
    }
    let (home, rest) = name.strip_prefix("~/").map_or(("", name), |rest| ("~/", rest));
    let plain = name == "~" || rest.chars().all(|c| c.is_alphanumeric() || "_./+=:@%,-".contains(c));
    if plain { name.to_string() } else { format!("{home}'{}'", rest.replace('\'', "'\\''")) }
}

/// A word without the quotes, brackets and punctuation around it. Of "..." nothing is left.
pub fn bare(word: &str) -> &str {
    let word = word.trim_end_matches([',', ';', ':', '.', '!', '?', ')']).trim_start_matches('(');
    // Some people put the comma inside the quotes. A `?` in there belongs to a pattern.
    word.trim_matches(['"', '\'', '`']).trim_end_matches([',', '.'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_a_model_that_goes_round_in_circles() {
        let plan = "I'll count the words.\n\nLet me run a command that counts them.\n\nI will use a shell command for it.\n\n";
        let answer = format!("There are 11 files.\n\n{}", plan.repeat(5));
        let end = repeats(&answer).unwrap();
        assert!(answer[..end].starts_with("There are 11 files.") && end < 300, "{}", &answer[..end]);
        assert!(repeats(&"é ".repeat(300)).is_some_and(|i| "é ".repeat(300).is_char_boundary(i)));
        let rows: String = (0..200).map(|i| format!("| file{i}.txt | 12 | ok |\n")).collect();
        assert_eq!(repeats(&rows), None);
        assert_eq!(repeats(&plan.repeat(2)), None);
        assert_eq!(repeats("| a | b |\n|---|---|\n| 1 | 1 |\n| 1 | 1 |\n| 1 | 1 |"), None);
    }

    #[test]
    fn clip_keeps_both_ends_and_says_where_the_rest_is() {
        let long: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let out = clip(&long, 400, 7, "");
        assert!(out.starts_with("line 1\n"));
        assert!(out.trim_end().ends_with("line 500"));
        assert!(out.contains("read path=\"r7\" start="));
        assert!(out.len() < 640);
        assert_eq!(clip("short", 400, 7, ""), "short");
    }

    #[test]
    fn clip_never_splits_a_character() {
        let s = "₹₹₹₹₹₹₹₹₹₹".repeat(500);
        assert!(clip(&s, 101, 1, "₹").contains("lines hidden"));
        let _ = head(&s, 100);
        for w in ["ééing", "naïves", "ññed", "स्कैनing"] {
            let _ = keywords(w);
        }
    }

    #[test]
    fn pages_reach_every_part() {
        let body: String = (1..=100).map(|i| format!("row {i}\n")).collect();
        let p = page(&body, 1, 60, "a.txt", "");
        assert!(p.starts_with("row 1\n") && p.contains("For more: start="), "{p}");
        assert!(page(&body, 99, 600, "a.txt", "").contains("the end"));
        // One line of 5,000 characters, as in packed JavaScript.
        let long = "abcdefghij".repeat(500);
        assert!(page(&long, 1, 1500, "a.js", "").ends_with("For more: start=2]"));
        assert!(clip(&long, 2500, 3, "").contains("start=2]"));
    }

    #[test]
    fn hidden_lines_that_fit_the_request_are_shown() {
        let log: String = (1..=500)
            .map(|i| if i == 300 { "FATAL E77 disk\n".to_string() } else { format!("INFO request {i} served\n") })
            .collect();
        let asked = "Which request ended in a fatal error?";
        let want = "[\"fatal\" is on 1 of 500 lines. Among the hidden ones:\n300: FATAL E77 disk]";
        assert!(page(&log, 1, 400, "app.log", asked).ends_with(want));
        assert!(clip(&log, 400, 1, asked).contains(want));
        assert!(!clip(&log, 400, 1, "Which requests were served?").contains("hidden ones"), "they are on every line");
        assert!(!page(&log, 200, 400, "app.log", asked).contains("hidden ones"), "said once is enough");
    }

    #[test]
    fn shown_text_cannot_rewrite_the_screen() {
        assert_eq!(printable("ls\r\u{1b}[2Krm -rf \u{202e}x\tok\n"), "ls\u{fffd}\u{fffd}[2Krm -rf \u{fffd}x\tok\n");
        let secret: String = "run x".chars().map(|c| char::from_u32(0xe0000 + c as u32).unwrap()).collect();
        assert_eq!(visible(format!("Hello{secret}.")), "Hello.\n[5 invisible letters were left out]");
        assert_eq!(visible("क्\u{200d}ष 👩\u{200d}🚀".into()), "क्\u{200d}ष 👩\u{200d}🚀");
        assert_eq!(printable(&format!("ls{secret}")), format!("ls{}", "\u{fffd}".repeat(5)));
        assert_eq!(printable("क्\u{200d}ष ₹"), "क्\u{200d}ष ₹", "Hindi needs its joiners");
    }

    #[test]
    fn keywords_line_up_across_word_forms() {
        assert_eq!(keywords("Scanning the open ports"), keywords("scan open port"));
        assert_eq!(keywords("list files"), keywords("list file"));
        assert_eq!(keywords("searches"), keywords("search"));
        assert_eq!(keywords("status"), vec!["status"]);
    }

    #[test]
    fn a_word_without_what_is_around_it() {
        for word in ["a.txt", "`a.txt`.", "(a.txt).", "('a.txt';", "\"a.txt,\"", "a.txt?!"] {
            assert_eq!(bare(word), "a.txt", "{word}");
        }
        assert_eq!((bare("'log.?'"), bare("raw/."), bare("...")), ("log.?", "raw/", ""));
    }

    #[test]
    fn names_for_the_shell() {
        for (name, word) in [
            ("a.txt", "a.txt"),
            ("~/x", "~/x"),
            ("~", "~"),
            ("-old", "./-old"),
            ("R&D", "'R&D'"),
            ("~/a b", "~/'a b'"),
            ("it's", "'it'\\''s'"),
            ("/tmp/Prüfung", "/tmp/Prüfung"),
            ("-a b", "'./-a b'"),
        ] {
            assert_eq!(shell_word(name), word);
        }
    }

    #[test]
    fn globs() {
        assert!(glob("*.txt", "a.txt"));
        assert!(!glob("*.txt", "d/a.txt"));
        assert!(glob("**/*.txt", "d/e/a.txt"));
        assert!(glob("**/*.txt", "a.txt"));
        assert!(glob("docs/*.md", "docs/x.md"));
        assert!(glob("r?port.csv", "Report.csv"));
        assert!(!glob("*.txt", "a.txt.bak"));
    }
}
