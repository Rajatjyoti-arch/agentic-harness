//! Commands that work, for what small models get wrong again and again: they sort `ls -l` by the
//! wrong column, take what `ls` shows for everything, or look for sizes with `grep`. They are shown
//! next to a request that needs them, with what it says filled in: folder, kind of files, text, days.

use crate::repair::{CODE, LANGUAGES, MAKING};
use crate::text::{bare, shell_word};
use crate::verify;

/// Words of a request that call for it, the command, and what it gives. Words in capitals are filled in.
type Line = (&'static [&'static str], &'static str, &'static str);

const ALL: &[Line] = &[
    (
        &["differ", "differs", "differing", "difference", "differences"],
        "diff TWO | grep -c '^[<>]'COUNTS",
        "how many lines are only in one of them, so a changed line counts twice",
    ),
    (
        &["differ", "differs", "differing", "difference", "differences", "different", "compare", "changed"],
        "diff TWO",
        "< is only in the first one, > only in the second",
    ),
    (
        &["in each folder", "in every folder", "in each directory", "in every directory", "in all folders", "in all directories"],
        "find FOLDERGIT -type dCALLED -exec touch {}/FILE \\;MAKES",
        "does something in each folder, here it makes an empty file",
    ),
    (
        &["in each folder", "in every folder", "in each directory", "in every directory", "per folder", "per directory"],
        "find FOLDERGIT -type fNAME -printf '%h\\n' | sort | uniq -cCOUNTS",
        "how many files there are in each folder",
    ),
    (
        &["empty files", "zero-length", "zero-byte"],
        "find FOLDERGIT -type fNAME -empty",
        "all empty files; ! -empty is for all others",
    ),
    (
        &["empty folders", "empty directories", "empty subfolders", "empty subdirectories"],
        "find FOLDERGIT -type d -empty",
        "all empty folders; with -delete it removes them, and then those that only had empty ones in them",
    ),
    (
        &["rename", "extension", "ending", "end in", "ends in"],
        "for f in FOLDER/*.BEFORE; do mv -n \"$f\" \"${f%.BEFORE}.AFTER\"; done",
        "gives each .BEFORE file the ending .AFTER instead",
    ),
    (&["hidden"], "find FOLDERGIT -type f -name '.*'", "all hidden files, because their names begin with a dot"),
    (
        &["bigger than", "larger than", "smaller than", "kb", "mb", "gb", "kilobytes", "megabytes", "gigabytes"],
        "find FOLDERGIT -type fNAME -size SIZE",
        "+ is for bigger ones, - for smaller ones, c for bytes",
    ),
    (
        &["biggest", "largest", "smallest", "sizes"],
        "find FOLDERGIT -type fNAME -printf '%s %p\\n' | sort -n",
        "bytes and name of each file, the smallest first",
    ),
    (
        &["days", "weeks", "day", "week"],
        "find FOLDERGIT -type fNAME -mtime DAYS",
        "+ is for files last changed before that many days, - for later ones",
    ),
    (
        &["oldest", "newest", "latest", "recent", "recently"],
        "find FOLDERGIT -type fNAME -printf '%T+ %p\\n' | sort",
        "time of the last change and name of each file, the oldest first",
    ),
    (
        &["names contain", "name contains", "in the name", "in their names"],
        "find FOLDERGIT -name '*PART*'",
        "all files and folders with that in their names",
    ),
    (&["named", "called"], "find FOLDERGITCALLED", "all files and folders with that name"),
    (
        &["contain", "contains", "containing", "mention", "mentions", "search", "in their contents", "text", "string", "word"],
        "grep -rOPTIONSNAMES TEXT FOLDER",
        "MATCHES",
    ),
    (
        &["empty lines", "non-empty lines", "blank lines"],
        "grep -rhvNAMES '^\\s*$' FOLDER",
        "all lines that are not empty; | wc -l counts them",
    ),
    (&["errors", "warnings"], "grep -i KIND FILE | tail -n LAST", "the last ones"),
    (&["lines"], "find FOLDERGIT -type fNAME -exec wc -l {} +", "lines of each file, and the total"),
    (&["words", "word count"], "find FOLDERGIT -type fNAME -exec wc -w {} +", "words of each file, and the total"),
    (
        &["duplicate", "duplicates", "duplicated"],
        "find FOLDERGIT -type fNAME -printf '%f\\n' | SORT",
        "file names that are there more than once",
    ),
    (
        &["sorted files", "files sorted"],
        "find FOLDERGIT -type fNAME -print0 | sort -z | xargs -r0 md5sum | TOTAL",
        "one checksum of the names of all files and their checksums",
    ),
    (
        &["md5", "md5sum", "checksum", "checksums"],
        "find FOLDERGIT -type fNAME -exec md5sum {} + | cut -d' ' -f1 | sort | TOTALBYSUM",
        "one checksum of all their checksums",
    ),
    (
        &["duplicate", "duplicates", "duplicated", "identical", "md5", "md5sum", "checksum", "checksums"],
        "find FOLDERGIT -type fNAME -exec md5sum {} + | sort",
        "checksum and name of each file, so that those with the same content are together",
    ),
    (
        &["extensions", "by extension", "each extension", "types of files", "file types"],
        "find FOLDERGIT -type f -name '*.*' | sed 's/.*\\.//' | sort | uniq -c",
        "how often there is each extension",
    ),
    (&["most space"], "du -ah FOLDER | sort -rh | head", "size of each folder and file, the biggest first"),
    (&["space", "disk"], "du -sh FOLDER; df -h FOLDER", "how much space it takes, and how full its disk is"),
    (&["average", "mean", "percent", "percentage", "divided", "ratio"], verify::CALCULATE, "calculates"),
    (SUBFOLDERS, "find FOLDERGIT -type fNAMEFLAT", "only the files right in it, and none from its subfolders"),
];

const SUBFOLDERS: &[&str] =
    &["subfolders", "subdirectories", "subfolder", "subdirectory", "sub-folders", "sub-directories", "subdirs"];

/// Kinds of files that are called by their endings, besides those with code.
const KINDS: &[&str] = &["html", "css", "json", "csv", "log", "txt", "xml", "md", "pdf", "sql", "png", "zip"];

/// The texts in quotes that are no paths and no patterns, and where they begin.
fn quotes(s: &str) -> Vec<(usize, &str)> {
    let (mut found, mut from) = (Vec::new(), 0);
    while let Some((at, open)) = s[from..].char_indices().find(|(_, c)| "\"'`“".contains(*c)) {
        let begin = from + at;
        let rest = &s[begin + open.len_utf8()..];
        from = begin + open.len_utf8();
        let close = if open == '“' { '”' } else { open };
        let ends = |e: &usize| !rest[e + close.len_utf8()..].starts_with(char::is_alphanumeric);
        // The ' of "isn't" begins none.
        let end = rest.match_indices(close).map(|(e, _)| e).find(ends).filter(|_| !s[..begin].ends_with(char::is_alphanumeric));
        if let Some(end) = end {
            from += end + close.len_utf8();
            let text = &rest[..end];
            if !text.is_empty() && !text.contains(['/', '*', '\'']) && !text.starts_with('.') {
                found.push((begin, text));
            }
        }
    }
    found
}

fn is_ending(e: &str) -> bool {
    !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric())
}

/// How the files are called that a request is about, and those that it leaves out: "*.php", "'foo??'",
/// ".c and .h files", "all but Python files".
pub fn patterns(words: &[&str]) -> (Vec<String>, Vec<String>) {
    let ending = |w: &str| {
        let w = w.to_lowercase();
        let dotted = w.strip_prefix('.').filter(|e| is_ending(e));
        let known = || (CODE.contains(&w.as_str()) || KINDS.contains(&w.as_str())).then_some(w.as_str());
        let e = dotted.or_else(known).or_else(|| LANGUAGES.iter().find(|(name, _)| *name == w).map(|(_, e)| *e))?;
        Some(if ["yml", "yaml"].contains(&e) { "y*ml".to_string() } else { e.to_string() })
    };
    let (mut wanted, mut left_out) = (Vec::new(), Vec::new());
    for (i, w) in words.iter().enumerate() {
        let after = words[i + 1..].iter().find(|w| !["and", "or"].contains(w) && ending(w).is_none());
        let kind = after.is_some_and(|w| ["file", "files", "scripts", "code", "extension", "extensions"].contains(w));
        let pattern = match ending(w).filter(|_| kind) {
            Some(e) => format!("*.{e}"),
            None if w.contains(['*', '?']) && w.len() > 2 && !w.contains(['/', '\'']) => w.to_string(),
            None => continue,
        };
        let but = ["except", "but", "excluding", "ignoring", "without", "not"];
        let list = if words[..i].iter().rev().take(4).any(|w| but.contains(w)) { &mut left_out } else { &mut wanted };
        if !list.contains(&pattern) {
            list.push(pattern);
        }
    }
    (wanted, left_out)
}

/// Which way the words around a limit go, and whether it is one of those that are meant: "more
/// than", "at most", "no older than", "or less". `None` if nothing says so.
fn limit(before: &[&str], after: &[&str]) -> Option<(bool, bool)> {
    const MORE: &[&str] =
        &["more", "over", "above", "larger", "bigger", "greater", "older", "exceed", "exceeds", "exceeding", ">"];
    const LESS: &[&str] =
        &["less", "under", "below", "smaller", "newer", "younger", "last", "past", "within", "most", "up", "least", "<"];
    let near = &before[before.len().saturating_sub(4)..];
    if let ["or", way, ..] = after {
        return Some((MORE.contains(way), true)).filter(|(more, _)| *more || LESS.contains(way));
    }
    let at = near.iter().rposition(|w| MORE.contains(w) || LESS.contains(w))?;
    let not = near[..at].iter().any(|w| matches!(*w, "not" | "no" | "never"));
    let more = MORE.contains(&near[at]) || near[at] == "least";
    Some((more != not, not || ["most", "up", "least"].contains(&near[at])))
}

/// "older than 2 weeks" is +14, and "in the last 3 days" is -3.
fn days(words: &[&str]) -> Option<String> {
    let (i, weeks) = words.iter().enumerate().find_map(|(i, w)| match *w {
        "days" | "day" => Some((i, 1)),
        "weeks" | "week" => Some((i, 7)),
        _ => None,
    })?;
    let (n, before) = match words[..i].split_last()? {
        // "in the last week", "older than a week"
        (w, _) if ["last", "past"].contains(w) => (1, &words[..i]),
        (w, before) => (if ["a", "one"].contains(w) { 1 } else { w.parse::<u64>().ok()? }, before),
    };
    let n = n.checked_mul(weeks)?;
    Some(match limit(before, &words[i + 1..])? {
        (true, own) => format!("+{}", n.saturating_sub(own.into())),
        (false, own) => format!("-{}", n + u64::from(own)),
    })
}

/// "larger than 2 MB" is +2097152c. With another unit, find would round up.
fn size(words: &[&str]) -> Option<String> {
    let units = [("k", 10), ("m", 20), ("g", 30)];
    words.iter().enumerate().find_map(|(i, w)| {
        let digits = w.len() - w.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        // "2 MB" or "2MB"
        let at = if digits > 0 { i } else { i.checked_sub(1)? };
        let (n, unit) = if digits > 0 { w.split_at(digits) } else { (words[at], *w) };
        let (_, power) = units.iter().find(|(first, _)| {
            unit.starts_with(first) && ["", "b", "ib", "ilobyte", "egabyte", "igabyte"].contains(&unit[1..].trim_end_matches('s'))
        })?;
        let bytes = n.parse::<u64>().ok()?.checked_mul(1 << power)?;
        Some(match limit(&words[..at], &words[i + 1..])? {
            (true, own) => format!("+{}c", bytes.saturating_sub(own.into())),
            (false, own) => format!("-{}c", bytes + u64::from(own)),
        })
    })
}

/// Those that fit a request, and the folder it is about. `git`: there is a repository in it.
/// shortcut: none for PowerShell; write them once small models are measured on Windows.
pub fn fit(request: &str, folder: Option<&str>, git: bool) -> String {
    if cfg!(windows) {
        return String::new();
    }
    let words: Vec<&str> = request.split_whitespace().map(bare).collect();
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let low: Vec<&str> = low.iter().map(String::as_str).collect();
    let has = |list: &[&str]| low.iter().any(|w| list.contains(w));
    let files: Vec<&str> = words.iter().copied().filter(|w| w.contains('.') && !w.contains(['*', '\'', ' '])).collect();
    let quotes = quotes(request);

    let (wanted, left_out) = patterns(&words);
    let all = |before: &str, list: &[String]| list.iter().map(|p| format!("{before}'{p}'")).collect::<String>();
    let any_of = all(" -o -name ", &wanted).replacen(" -o", "", 1);
    let names = if wanted.len() > 1 { format!(" \\({any_of} \\)") } else { any_of } + &all(" ! -name ", &left_out);
    let no_git = if git { " --exclude-dir=.git" } else { "" };
    let names_for_grep = all(" --include=", &wanted) + &all(" --exclude=", &left_out) + no_git;

    let any_case = verify::any_case(request);
    let line_number = low.windows(2).any(|w| w[0] == "number" && w[1] != "of");
    let only_files = has(&["files", "file", "scripts"]) && !has(&["line", "lines", "numbers"]) && !line_number;
    let options = [
        if any_case { "i" } else { "" },
        if request.to_lowercase().contains("whole word") { "w" } else { "" },
        if only_files { "lI" } else { "nI" },
    ];
    let matches = match only_files {
        true => "each file with that text; with -n instead of -l its lines",
        false => "each line with that text, its file and number; with -l instead of -n only the files",
    };
    let sort = if any_case { "sort -f | uniq -di" } else { "sort | uniq -d" };
    let sums = low.iter().filter(|w| w.starts_with("md5") || w.starts_with("checksum")).count();
    let about_names = has(&["names", "name", "filenames", "filename"]);
    // "Make a file containing 'x'" doesn't look for it.
    let makes = verify::sentences(request).into_iter().any(|s| verify::order(s, MAKING).is_some());

    let mut endings: Vec<&str> = words.iter().filter_map(|w| w.strip_prefix('.')).filter(|e| is_ending(e)).collect();
    endings.dedup();

    let before = endings.iter().position(|e| wanted.contains(&format!("*.{e}"))).unwrap_or(0);

    // "All files in x, but not in its subfolders"
    let but = ["not", "don't", "no", "without", "except", "excluding", "ignore", "ignoring", "skip"];
    // "Don't forget the subfolders", "not only here", "no matter in which subfolder"
    let too = ["forget", "skip", "ignore", "leave", "miss", "omit", "exclude", "only", "just", "matter"];
    let all = low.windows(2).any(|w| but.contains(&w[0]) && too.contains(&w[1]));
    let without = |i: usize| !all && low[..i].iter().rev().take(4).any(|w| but.contains(w));
    let flat = low.iter().enumerate().any(|(i, w)| SUBFOLDERS.contains(w) && low[i.max(1) - 1] != "all" && without(i));

    // Puts in what the request says. A line that needs something else is left out.
    let fill = |line: &str, phrase: &str| {
        let at = request.to_ascii_lowercase().find(phrase).unwrap_or(0);
        let after = request.get(at + phrase.len()..).unwrap_or("");
        let name = [" named", " called"].iter().find_map(|w| after.strip_prefix(w)).unwrap_or(after).trim_start();
        let name = quotes.iter().find(|(i, _)| *i == request.len() - name.len()).map(|(_, text)| format!(" -name '{text}'"));
        let next = quotes.iter().find(|(i, _)| *i > at);
        let text = match phrase {
            // "The word 'x'", but not "the text files called 'x'".
            "text" | "string" | "word" => next.filter(|(i, _)| *i == request.len() - after.trim_start().len()),
            // "Files called 'a' that contain 'b'", but also "'b' in their contents".
            _ => next.or(quotes.last()),
        };
        let only_file = files.first().copied().filter(|_| files.len() == 1);
        let text = text.filter(|_| !makes).map(|(_, text)| *text);
        // For `grep` these would be a pattern.
        let exact = text.is_some_and(|t| t.contains(['.', '[', ']', '^', '$', '\\']));
        let dash = if text.is_some_and(|t| t.starts_with('-')) { "-e " } else { "" };
        let git = match (git, line.contains("-type d")) {
            (false, _) => "",
            (true, false) => " ! -path '*/.git/*'",
            (true, true) => " ! -path '*/.git/*' ! -name .git",
        };
        let yes = |b: bool| b.then(String::new);
        if flat && line.starts_with("grep -r") {
            return None;
        }
        let depth = if flat && line.starts_with("find") { " -maxdepth 1" } else { "" };
        let gaps = [
            ("MATCHES", Some(matches.to_string())),
            ("OPTIONS", Some(options.concat() + if exact { "F" } else { "" })),
            ("NAMES", Some(names_for_grep.clone())),
            ("NAME", Some(names.clone())),
            ("SORT", about_names.then_some(sort.to_string())),
            ("TOTAL", (sums > 1 && has(&["sort", "sorted"])).then_some("md5sum".into())),
            ("BYSUM", yes(!["sorted files", "files sorted"].iter().any(|s| low.join(" ").contains(s)))),
            ("DAYS", days(&low)),
            ("SIZE", size(&low)),
            ("TWO", (files.len() == 2).then(|| files.iter().map(|f| shell_word(f)).collect::<Vec<_>>().join(" "))),
            ("BEFORE", endings.get(before).filter(|_| endings.len() == 2).map(|e| e.to_string())),
            ("AFTER", endings.get(1 - before.min(1)).map(|e| e.to_string())),
            ("FILE", files.first().map(|f| shell_word(f))),
            ("KIND", Some(phrase.trim_end_matches('s').to_string())),
            (
                "LAST",
                low.windows(3)
                    .find(|w| w[0] == "last" && w[2] == phrase)
                    .and_then(|w| w[1].parse::<u32>().ok())
                    .map(|n| n.to_string()),
            ),
            ("FOLDER", folder.or(only_file.filter(|_| line.starts_with("grep"))).map(|f| shell_word(f) + depth)),
            ("FLAT", yes(flat)),
            ("GIT", Some(git.to_string())),
            ("CALLED", name.or(yes(line.contains("-type d")))),
            ("TEXT", text.map(|t| format!("{dash}'{t}'"))),
            ("PART", text.map(|t| t.replace('[', "\\["))),
            ("MAKES", yes(makes)),
            ("COUNTS", yes(has(&["many", "count", "number"]))),
        ];
        // What is put in may contain any of these words itself.
        let (mut filled, mut rest) = (String::new(), line);
        while let Some((at, gap, value)) =
            gaps.iter().filter_map(|(gap, value)| Some((rest.find(gap)?, gap, value))).min_by_key(|(at, ..)| *at)
        {
            filled = filled + &rest[..at] + value.as_ref()?;
            rest = &rest[at + gap.len()..];
        }
        Some(filled + rest)
    };

    let mut said = format!(" {} ", low.join(" "));
    let mut lines: Vec<String> = Vec::new();
    for (phrases, command, gives) in ALL {
        let mut fitting = phrases.iter().filter(|p| said.contains(&format!(" {p} ")));
        let filled = fitting.find_map(|p| Some((p, fill(command, p)?, fill(gives, p)?)));
        let Some((phrase, command, gives)) = filled else { continue };
        // "Whose names contain" says nothing about what the files contain.
        said = said.replace(&format!(" {phrase} "), " , ");
        lines.push(format!("{command}   ({gives})\n"));
        // One checksum of all of them is an answer. The next line would only give a part of it.
        if command.ends_with("| md5sum") {
            break;
        }
    }
    lines.truncate(2);
    if lines.is_empty() { String::new() } else { format!("Commands that work here, if they fit:\n{}", lines.concat()) }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn they_fit_and_they_work() {
        let d = std::env::temp_dir().join(format!("sahayak-cheatsheet-{}", crate::sys::new_id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let big = "x\n".repeat(600);
        for (name, text) in
            [("a.txt", "one\ntwo\n"), ("sub/b.txt", "Two\n"), ("sub/a.txt", ""), ("sub/.c.txt", "Two\n"), ("sub/d.log", &big)]
        {
            std::fs::write(d.join(name), text).unwrap();
        }
        let days = std::time::Duration::from_secs(40 * 24 * 3600);
        std::fs::File::open(d.join("a.txt")).unwrap().set_modified(std::time::SystemTime::now() - days).unwrap();
        let none = std::collections::BTreeSet::new();
        let mode = crate::policy::Mode::Read;
        let look = crate::policy::Setting { mode, allowed: &none, cwd: &d, sandboxed: false, tainted: false, undoable: false };
        let run = |request: &str, nth: usize| {
            let text = fit(request, d.to_str(), false);
            let command = text.lines().nth(nth).unwrap().split("   (").next().unwrap().to_string();
            assert_eq!(look.command(&command), crate::policy::Verdict::Allow, "{command}");
            let out = std::process::Command::new("bash").args(["-c", &command]).output().unwrap();
            assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).replace(&format!("{}/", d.display()), "").trim().replace('\n', " | ")
        };
        for (request, nth, result) in [
            ("list the zero-length files", 1, "sub/a.txt"),
            ("which files are hidden?", 1, "sub/.c.txt"),
            ("Remove all *.txt files here but not in it's subdirectories", 1, "a.txt"),
            ("the largest .txt file here, not counting subfolders", 1, "8 a.txt"),
            ("files larger than 1 KB", 1, "sub/d.log"),
            ("files smaller than 5kb that are named", 1, "a.txt | sub/.c.txt | sub/a.txt | sub/b.txt | sub/d.log"),
            ("list the smallest *.txt files", 1, "0 sub/a.txt | 4 sub/.c.txt | 4 sub/b.txt | 8 a.txt"),
            ("what is older than 30 days?", 1, "a.txt"),
            ("which files are older than 2 weeks?", 1, "a.txt"),
            ("what has changed in the last 7 days?", 1, "sub/a.txt | sub/b.txt | sub/.c.txt | sub/d.log"),
            ("what has changed in the last week?", 1, "sub/a.txt | sub/b.txt | sub/.c.txt | sub/d.log"),
            ("files of at least 1200 bytes, so 1 KB or more", 1, "sub/d.log"),
            ("which files have at most 1 KB?", 1, "a.txt | sub/.c.txt | sub/a.txt | sub/b.txt"),
            ("which files are not older than 40 days?", 1, "a.txt | sub/a.txt | sub/b.txt | sub/.c.txt | sub/d.log"),
            ("which files are not older than 38 days?", 1, "sub/a.txt | sub/b.txt | sub/.c.txt | sub/d.log"),
            ("how many .txt files are in each folder?", 1, &format!("1 {} |       3 sub", d.display())),
            ("find duplicate file names", 1, "a.txt"),
            ("count the files by extension", 1, "1 log |       4 txt"),
            ("which *.txt files contain 'two'?", 1, "a.txt"),
            ("which *.txt files contain 'two' in any case?", 1, "a.txt | sub/b.txt | sub/.c.txt"),
            ("which files named *.txt contain the text 'two'?", 1, "a.txt"),
            ("where is the file named 'b.txt'?", 1, "sub/b.txt"),
            ("list the files whose names contain \"b.\"", 1, "sub/b.txt"),
            ("the sizes of all files except .log files", 1, "0 sub/a.txt | 4 sub/.c.txt | 4 sub/b.txt | 8 a.txt"),
            ("what is the largest of the .log and .md files?", 1, "1200 sub/d.log"),
            ("which text files called 'b.txt' have 'two' in their contents, in any case?", 2, "a.txt | sub/.c.txt | sub/b.txt"),
        ] {
            let mut got: Vec<String> = run(request, nth).split(" | ").map(str::to_string).collect();
            let mut want: Vec<String> = result.split(" | ").map(str::to_string).collect();
            if !result.starts_with('0') {
                got.sort();
                want.sort();
            }
            assert_eq!(got, want, "{request}");
        }
        assert!(run("which file is the oldest?", 1).split(" | ").next().unwrap().ends_with(" a.txt"));
        assert!(run("count the lines of all *.txt files", 1).ends_with("4 total"));
        assert!(run("count the lines of all TXT and log files", 1).ends_with("604 total"));
        assert_eq!(run("show the non-empty lines of the txt files", 1).split(" | ").count(), 4);
        assert!(run("count the words of all *.txt files", 1).ends_with("4 total"));
        assert!(run("which files are identical?", 1).contains("sub/b.txt"));
        assert!(run("how much space does it take?", 1).contains('%'));
        assert_eq!(run("show the lines containing 'two'", 1), "a.txt:2:two");
        std::fs::remove_dir_all(&d).unwrap();
        assert!(fit("what is the average of 7 and 4?", None, false).contains("awk 'BEGIN"));
        assert_eq!(fit("what is the largest city?", None, false), "");
        for other in [
            "how big is this folder?", "create an empty file here", "search for files with .php",
            "it doesn't contain Bob's text", "make a file a.txt containing 'hello'", "which file has 2 MB?", "what day is it?",
            "all files here and in its subfolders",
        ] {
            assert_eq!(fit(other, Some("."), false), "", "{other}");
        }
        for too in [
            "and don't forget the subfolders",
            "no matter in which subfolder they are",
            "not only in this folder but also in subfolders",
            "without asking in all subfolders",
        ] {
            assert!(!fit(&format!("find all .log files here, {too}"), Some("."), false).contains("maxdepth"), "{too}");
        }
        let flat = fit("which *.md files contain 'foo'? Don't look into subfolders", Some("."), false);
        assert!(flat.contains(":\nfind . -maxdepth 1 -type f -name '*.md'   (only "), "{flat}");
        let sums = |request: &str| fit(request, Some("."), false).lines().nth(1).unwrap_or("").to_string();
        let names = sums("the md5 sum of the md5 sum of all the sorted files");
        assert!(names.starts_with("find . -type f -print0 | sort -z | xargs -r0 md5sum | md5sum   ("), "{names}");
        assert_eq!(fit("the md5 sum of the md5 sum of all the sorted files", Some("."), false).lines().count(), 2);
        let last = |request: &str| fit(request, None, false).lines().nth(1).map(str::to_string);
        assert_eq!(last("show me the last 3 errors in a.log").unwrap(), "grep -i error a.log | tail -n 3   (the last ones)");
        assert_eq!(last("why are there errors in a.log?"), None);
        assert!(sums("the md5sum of the sorted list of md5 sums").contains("| cut -d' ' -f1 | sort | md5sum   ("));
        // What a small model sees, it runs: a count would be no answer to "what is different?".
        let diff = |request: &str| fit(request, Some("."), false).lines().nth(1).unwrap_or("").to_string();
        assert!(diff("How many lines differ between a.txt and sub/b.txt?").starts_with("diff a.txt sub/b.txt | grep -c "));
        assert!(diff("What are the differences between a.txt and sub/b.txt?").starts_with("diff a.txt sub/b.txt   ("));
        assert!(diff("What takes up the most space here?").starts_with("du -ah . | sort -rh | head   ("));
        assert!(
            fit("make an empty file \"x.txt\" in every folder", Some("."), true)
                .contains("find . ! -path '*/.git/*' ! -name .git -type d -exec touch {}/x.txt \\;")
        );
        let texts = |s| quotes(s).into_iter().map(|(_, text)| text).collect::<Vec<_>>();
        assert_eq!(texts("Bob's '/a/' has *.c or \".c\" files with 'it's' and “so on”."), ["so on"]);
        assert_eq!(texts("'a)' and \"b\", 'c d'"), ["a)", "b", "c d"]);
        for (request, line) in [
            ("lines of the *.php files", "find /x -type f -name '*.php' -exec wc -l {} +"),
            ("files with the whole word \"foo\" as a string, ignoring case", "grep -riwlI 'foo' /x"),
            ("which Python scripts contain 'foo'?", "grep -rlI --include='*.py' 'foo' /x"),
            ("which files contain 'foo', except *.o files?", "grep -rlI --exclude='*.o' 'foo' /x"),
            ("put a file a.txt in each folder called \"b\"", "find /x -type d -name 'b' -exec touch {}/a.txt \\;"),
            ("files with 'foo??' in the name", "find /x -name '*foo??*'"),
            (
                "the md5sum of the sorted md5sums of the *.py files",
                "find /x -type f -name '*.py' -exec md5sum {} + | cut -d' ' -f1 | sort | md5sum",
            ),
            ("find duplicate files", "find /x -type f -exec md5sum {} + | sort"),
            (
                "Rename every .htm file so that it ends in .html instead.",
                "for f in /x/*.htm; do mv -n \"$f\" \"${f%.htm}.html\"; done",
            ),
            ("how many lines of Rust code are here?", "find /x -type f -name '*.rs' -exec wc -l {} +"),
            ("Give the .md ending to all .txt files.", "for f in /x/*.txt; do mv -n \"$f\" \"${f%.txt}.md\"; done"),
            ("which files contain 'items[0]'?", "grep -rlIF 'items[0]' /x"),
            ("which files contain \"--force\"?", "grep -rlI -e '--force' /x"),
            ("which files contain 'foo TEXT FOLDER'?", "grep -rlI 'foo TEXT FOLDER' /x"),
        ] {
            let text = fit(request, Some("/x"), false);
            assert!(text.contains(&format!("\n{line}   (")), "{request}: {text}");
        }
        assert!(
            fit("which files in TEXTE contain 'foo'?", Some("TEXTE"), true).contains("-rlI --exclude-dir=.git 'foo' TEXTE   (")
        );
        assert!(
            fit("delete the empty folders in R&D", Some("R&D"), true)
                .contains("\nfind 'R&D' ! -path '*/.git/*' ! -name .git -type d")
        );
        let two = fit("files whose names contain 'foo'", Some("/x"), false);
        assert!(!two.contains("grep"), "{two}");
        assert!(fit("how many lines of a.txt are no empty lines?", None, false).contains("grep -rhv '^\\s*$' a.txt"));
    }
}
