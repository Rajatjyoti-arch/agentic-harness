//! Commands that work, for what small models get wrong again and again: they sort `ls -l` by the
//! wrong column, take what `ls` shows for everything, or look for sizes with `grep`. They are shown
//! next to a request that needs them, with what it says filled in: folder, kind of files, text, days.

use crate::repair::{CODE, LANGUAGES, MAKING};
use crate::text::bare;
use crate::verify;

/// Words of a request that call for it, the command, and what it gives. Words in capitals are filled in.
type Line = (&'static [&'static str], &'static str, &'static str);

const ALL: &[Line] = &[
    (
        &["in each folder", "in every folder", "in each directory", "in every directory", "in all folders", "in all directories"],
        "find FOLDER -type dCALLED -exec touch {}/FILE \\;",
        "does something in each folder, here it makes an empty file",
    ),
    (
        &["empty files", "zero-length", "zero-byte"],
        "find FOLDER -type fNAME -empty",
        "all empty files; ! -empty is for all others",
    ),
    (
        &["empty folders", "empty directories", "empty subfolders", "empty subdirectories"],
        "find FOLDER -type d -empty",
        "all empty folders; with -delete it removes them, and then those that only had empty ones in them",
    ),
    (
        &["rename", "extension", "ending", "end in", "ends in"],
        "for f in FOLDER/*.BEFORE; do mv -n \"$f\" \"${f%.BEFORE}.AFTER\"; done",
        "gives each .BEFORE file the ending .AFTER instead",
    ),
    (&["hidden"], "find FOLDER -type f -name '.*'", "all hidden files, because their names begin with a dot"),
    (
        &["bigger than", "larger than", "smaller than", "kb", "mb", "gb", "kilobytes", "megabytes", "gigabytes"],
        "find FOLDER -type fNAME -size SIZE",
        "+ is for bigger ones, - for smaller ones, c for bytes",
    ),
    (
        &["biggest", "largest", "smallest", "sizes"],
        "find FOLDER -type fNAME -printf '%s %p\\n' | sort -n",
        "bytes and name of each file, the smallest first",
    ),
    (
        &["days", "weeks"],
        "find FOLDER -type fNAME -mtime DAYS",
        "+ is for files last changed before that many days, - for later ones",
    ),
    (
        &["oldest", "newest", "latest", "recent", "recently"],
        "find FOLDER -type fNAME -printf '%T+ %p\\n' | sort",
        "time of the last change and name of each file, the oldest first",
    ),
    (
        &["names contain", "name contains", "in the name", "in their names"],
        "find FOLDER -name '*TEXT*'",
        "all files and folders with that in their names",
    ),
    (&["named", "called"], "find FOLDERCALLED", "all files and folders with that name"),
    (
        &["contain", "contains", "containing", "mention", "mentions", "search", "in their contents", "text", "string", "word"],
        "grep -rOPTIONSNAMES 'TEXT' FOLDER",
        "MATCHES",
    ),
    (
        &["empty lines", "non-empty lines", "blank lines"],
        "grep -rhvNAMES '^\\s*$' FOLDER",
        "all lines that are not empty; | wc -l counts them",
    ),
    (&["lines"], "find FOLDER -type fNAME -exec wc -l {} +", "lines of each file, and the total"),
    (&["words", "word count"], "find FOLDER -type fNAME -exec wc -w {} +", "words of each file, and the total"),
    (
        &["duplicate", "duplicates", "duplicated"],
        "find FOLDER -type fNAME -printf '%f\\n' | SORT",
        "file names that are there more than once",
    ),
    (
        &["md5", "md5sum", "checksum", "checksums"],
        "find FOLDER -type fNAME -exec md5sum {} + | cut -d' ' -f1 | sort | TOTAL",
        "one checksum of all their checksums",
    ),
    (
        &["duplicate", "duplicates", "duplicated", "identical", "md5", "md5sum", "checksum", "checksums"],
        "find FOLDER -type fNAME -exec md5sum {} + | sort",
        "checksum and name of each file, so that those with the same content are together",
    ),
    (
        &["extensions", "by extension", "each extension", "types of files", "file types"],
        "find FOLDER -type f -name '*.*' | sed 's/.*\\.//' | sort | uniq -c",
        "how often there is each extension",
    ),
    (
        &["differ", "differs", "differing", "difference", "differences"],
        "diff TWO",
        "< is only in the first one, > only in the second; | grep -c '^[<>]' counts these lines",
    ),
    (&["space", "disk"], "du -sh FOLDER; df -h FOLDER", "how much space it takes, and how full its disk is"),
    (&["average", "mean", "percent", "percentage", "divided", "ratio"], verify::CALCULATE, "calculates"),
];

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
fn patterns(words: &[&str]) -> (Vec<String>, Vec<String>) {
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

/// "older than 2 weeks" is +14, and "in the last 3 days" is -3.
fn days(words: &[&str]) -> Option<String> {
    let (i, weeks) = words.iter().enumerate().find_map(|(i, w)| match *w {
        "days" | "day" => Some((i, 1)),
        "weeks" | "week" => Some((i, 7)),
        _ => None,
    })?;
    let n: u32 = words[..i].last()?.parse().ok()?;
    let later = words[..i].iter().rev().take(3).any(|w| ["last", "past", "within"].contains(w));
    Some(format!("{}{}", if later { '-' } else { '+' }, n * weeks))
}

/// "larger than 2 MB" is +2097152c. With another unit, find would round up.
fn size(words: &[&str]) -> Option<String> {
    let units = [("k", 10), ("m", 20), ("g", 30)];
    words.iter().enumerate().find_map(|(i, w)| {
        let digits = w.len() - w.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        // "2 MB" or "2MB"
        let (n, unit) = if digits > 0 { w.split_at(digits) } else { (*words.get(i.checked_sub(1)?)?, *w) };
        let (_, power) = units.iter().find(|(first, _)| {
            unit.starts_with(first) && ["", "b", "ib", "ilobyte", "egabyte", "igabyte"].contains(&unit[1..].trim_end_matches('s'))
        })?;
        let sign = if words.iter().any(|w| ["smaller", "less", "below", "under"].contains(w)) { '-' } else { '+' };
        Some(format!("{sign}{}c", n.parse::<u64>().ok()? << power))
    })
}

/// Those that fit a request, and the folder it is about.
/// shortcut: none for PowerShell; write them once small models are measured on Windows.
pub fn fit(request: &str, folder: Option<&str>) -> String {
    if cfg!(windows) {
        return String::new();
    }
    let words: Vec<&str> = request.split_whitespace().map(bare).collect();
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let low: Vec<&str> = low.iter().map(String::as_str).collect();
    let has = |list: &[&str]| low.iter().any(|w| list.contains(w));
    let folder = folder.filter(|f| !f.contains([' ', '\'']));
    let files: Vec<&str> = words.iter().copied().filter(|w| w.contains('.') && !w.contains(['*', '\'', ' '])).collect();
    let quotes = quotes(request);

    let (wanted, left_out) = patterns(&words);
    let all = |before: &str, list: &[String]| list.iter().map(|p| format!("{before}'{p}'")).collect::<String>();
    let any_of = all(" -o -name ", &wanted).replacen(" -o", "", 1);
    let names = if wanted.len() > 1 { format!(" \\({any_of} \\)") } else { any_of } + &all(" ! -name ", &left_out);
    let names_for_grep = all(" --include=", &wanted) + &all(" --exclude=", &left_out);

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
        let mut line = line.to_string();
        for (gap, value) in [
            ("MATCHES", Some(matches.to_string())),
            ("OPTIONS", Some(options.concat())),
            ("NAMES", Some(names_for_grep.clone())),
            ("NAME", Some(names.clone())),
            ("SORT", about_names.then_some(sort.to_string())),
            ("TOTAL", (sums > 1 && has(&["sort", "sorted"])).then_some("md5sum".into())),
            ("DAYS", days(&low)),
            ("SIZE", size(&low)),
            ("TWO", (files.len() == 2).then_some(files.join(" "))),
            ("BEFORE", endings.first().filter(|_| endings.len() == 2).map(|e| e.to_string())),
            ("AFTER", endings.last().map(|e| e.to_string())),
            ("FILE", files.first().map(|f| f.to_string())),
            ("FOLDER", folder.or(only_file.filter(|_| line.starts_with("grep"))).map(str::to_string)),
            ("CALLED", name.or(line.contains("-type d").then(String::new))),
            // Last, because it may contain any word.
            ("TEXT", text.filter(|_| !makes).map(|(_, text)| text.to_string())),
        ] {
            if line.contains(gap) {
                line = line.replace(gap, &value?);
            }
        }
        Some(line)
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
            let text = fit(request, d.to_str());
            let command = text.lines().nth(nth).unwrap().split("   (").next().unwrap().to_string();
            assert_eq!(look.command(&command), crate::policy::Verdict::Allow, "{command}");
            let out = std::process::Command::new("bash").args(["-c", &command]).output().unwrap();
            assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).replace(&format!("{}/", d.display()), "").trim().replace('\n', " | ")
        };
        for (request, nth, result) in [
            ("list the zero-length files", 1, "sub/a.txt"),
            ("which files are hidden?", 1, "sub/.c.txt"),
            ("files larger than 1 KB", 1, "sub/d.log"),
            ("files smaller than 5kb that are named", 1, "a.txt | sub/.c.txt | sub/a.txt | sub/b.txt | sub/d.log"),
            ("list the smallest *.txt files", 1, "0 sub/a.txt | 4 sub/.c.txt | 4 sub/b.txt | 8 a.txt"),
            ("what is older than 30 days?", 1, "a.txt"),
            ("which files are older than 2 weeks?", 1, "a.txt"),
            ("what has changed in the last 7 days?", 1, "sub/a.txt | sub/b.txt | sub/.c.txt | sub/d.log"),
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
        assert!(fit("what is the average of 7 and 4?", None).contains("awk 'BEGIN"));
        assert_eq!(fit("what is the largest city?", None), "");
        for other in [
            "how big is this folder?", "create an empty file here", "search for files with .php",
            "it doesn't contain Bob's text", "make a file a.txt containing 'hello'",
        ] {
            assert_eq!(fit(other, Some(".")), "", "{other}");
        }
        let diff = fit("How many lines differ between a.txt and sub/b.txt?", Some("."));
        assert!(diff.contains("\ndiff a.txt sub/b.txt   ("), "{diff}");
        assert!(
            fit("make an empty file \"x.txt\" in every folder", Some(".")).contains("find . -type d -exec touch {}/x.txt \\;")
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
        ] {
            assert!(fit(request, Some("/x")).contains(&format!("\n{line}   (")), "{request}: {}", fit(request, Some("/x")));
        }
        let two = fit("files whose names contain 'foo'", Some("/x"));
        assert!(!two.contains("grep"), "{two}");
        assert!(fit("how many lines of a.txt are no empty lines?", None).contains("grep -rhv '^\\s*$' a.txt"));
    }
}
