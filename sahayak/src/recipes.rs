//! Commands that work, for what small models get wrong again and again: they sort `ls -l` by the
//! wrong column, take what `ls` shows for everything, or look for sizes with `grep`. They are shown
//! next to a request that needs them, with its folder filled in.

use crate::text::bare;

/// Words of a request that call for it, the command, and what it gives.
type Recipe = (&'static [&'static str], &'static str, &'static str);

const ALL: &[Recipe] = &[
    (
        &["empty files", "empty folders", "empty directories", "zero-length", "zero-byte"],
        "find FOLDER -type fNAME -empty",
        "all empty files; with -type d all empty folders",
    ),
    (&["hidden"], "find FOLDER -type f -name '.*'", "all hidden files, because their names begin with a dot"),
    (
        &["bigger than", "larger than", "smaller than", "kb", "mb", "gb", "kilobytes", "megabytes", "gigabytes"],
        "find FOLDER -type fNAME -size +1024c",
        "files of more than 1024 bytes; -1024c: of less; +100M: of more than 100 megabytes",
    ),
    (
        &["biggest", "largest", "smallest", "sizes"],
        "find FOLDER -type fNAME -printf '%s %p\\n' | sort -n",
        "bytes and name of each file, the smallest first",
    ),
    (&["days", "weeks"], "find FOLDER -type fNAME -mtime +30", "files changed more than 30 days ago; -30: in the last 30 days"),
    (
        &["oldest", "newest", "latest", "older", "newer", "recent", "recently"],
        "find FOLDER -type fNAME -printf '%T+ %p\\n' | sort",
        "time of the last change and name of each file, the oldest first",
    ),
    (
        &["names contain", "name contains", "in the name", "in their names", "named"],
        "find FOLDER -name '*TEXT*'",
        "all files and folders with that in their names",
    ),
    (
        &["contain", "contains", "containing", "mention", "mentions", "search", "searches", "text"],
        "grep -rnINCLUDE 'TEXT' FOLDER",
        "each line with that text, its file and number; -i if capital letters don't matter",
    ),
    (&["lines"], "find FOLDER -type fNAME -exec wc -l {} +", "lines of each file, and the total"),
    (&["words", "word count"], "find FOLDER -type fNAME -exec wc -w {} +", "words of each file, and the total"),
    (
        &["duplicate", "duplicates", "duplicated"],
        "find FOLDER -type fNAME -printf '%f\\n' | sort | uniq -d",
        "file names that are there more than once; with sort -f | uniq -di whatever their capital letters",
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
    (&["space", "disk"], "du -sh FOLDER; df -h FOLDER", "how much space it takes, and how full its disk is"),
    (&["average", "mean", "percent", "percentage", "divided", "ratio"], crate::verify::CALCULATE, "calculates"),
];

/// The first text in quotes that is no path and no pattern. The ' of "isn't" begins none.
fn quoted(s: &str) -> Option<&str> {
    s.char_indices().filter(|(i, c)| "\"'`“".contains(*c) && !s[..*i].ends_with(char::is_alphanumeric)).find_map(|(i, c)| {
        let rest = &s[i + c.len_utf8()..];
        let close = if c == '“' { '”' } else { c };
        let ends = |e: &usize| !rest[e + close.len_utf8()..].starts_with(char::is_alphanumeric);
        let text = &rest[..rest.match_indices(close).map(|(e, _)| e).find(ends)?];
        (!text.is_empty() && !text.contains(['/', '*', '\'']) && !text.starts_with('.')).then_some(text)
    })
}

/// Those that fit a request, and the folder it is about.
/// shortcut: none for PowerShell; write them once small models are measured on Windows.
pub fn fit(request: &str, folder: Option<&str>) -> String {
    if cfg!(windows) {
        return String::new();
    }
    let words: Vec<&str> = request.split_whitespace().map(bare).collect();
    let said = format!(" {} ", words.join(" ").to_lowercase());
    let pattern = words.iter().find(|w| w.starts_with('*') && w.len() > 2 && !w.contains(['/', '\'']));
    let named = |option: &str| pattern.map_or(String::new(), |p| format!(" {option}'{p}'"));
    let text = quoted(request);
    let lines: String = ALL
        .iter()
        .filter(|(phrases, ..)| phrases.iter().any(|p| said.contains(&format!(" {p} "))))
        .filter_map(|(_, command, gives)| {
            let command = command.replace("NAME", &named("-name ")).replace("INCLUDE", &named("--include="));
            let command = if command.contains("TEXT") { command.replace("TEXT", text?) } else { command };
            let command = if command.contains("FOLDER") {
                command.replace("FOLDER", folder.filter(|f| !f.contains([' ', '\'']))?)
            } else {
                command
            };
            Some(format!("{command}   ({gives})\n"))
        })
        .take(2)
        .collect();
    if lines.is_empty() { lines } else { format!("Commands that work here, if they fit:\n{lines}") }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn they_fit_and_they_work() {
        let d = std::env::temp_dir().join(format!("sahayak-recipes-{}", crate::sys::new_id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let big = "x\n".repeat(600);
        for (name, text) in
            [("a.txt", "one\ntwo\n"), ("sub/b.txt", "Two\n"), ("sub/a.txt", ""), ("sub/.c.txt", "Two\n"), ("sub/d.log", &big)]
        {
            std::fs::write(d.join(name), text).unwrap();
        }
        let days = std::time::Duration::from_secs(40 * 24 * 3600);
        std::fs::File::open(d.join("a.txt")).unwrap().set_modified(std::time::SystemTime::now() - days).unwrap();
        let run = |request: &str, nth: usize| {
            let text = fit(request, d.to_str());
            let command = text.lines().nth(nth).unwrap().split("   (").next().unwrap().to_string();
            let out = std::process::Command::new("bash").args(["-c", &command]).output().unwrap();
            assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).replace(&format!("{}/", d.display()), "").trim().replace('\n', " | ")
        };
        for (request, nth, result) in [
            ("list the zero-length files", 1, "sub/a.txt"),
            ("which files are hidden?", 1, "sub/.c.txt"),
            ("files larger than 1 KB", 1, "sub/d.log"),
            ("list the smallest *.txt files", 1, "0 sub/a.txt | 4 sub/.c.txt | 4 sub/b.txt | 8 a.txt"),
            ("what is older than 30 days?", 1, "a.txt"),
            ("find duplicate file names", 1, "a.txt"),
            ("count the files by extension", 1, "1 log |       4 txt"),
            ("which *.txt files contain 'two'?", 1, "a.txt:2:two"),
            ("list the files whose names contain \"b.\"", 1, "sub/b.txt"),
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
        assert!(run("count the words of all *.txt files", 1).ends_with("4 total"));
        assert!(run("which files are identical?", 1).contains("sub/b.txt"));
        assert!(run("how much space does it take?", 1).contains('%'));
        assert_eq!(run("show the lines containing 'two'", 1), "a.txt:2:two");
        std::fs::remove_dir_all(&d).unwrap();
        assert!(fit("what is the average of 7 and 4?", None).contains("awk 'BEGIN"));
        assert_eq!(fit("what is the largest city?", None), "");
        for other in [
            "how big is this folder?", "create an empty file here", "search for files with .php", "it doesn't contain Bob's text",
        ] {
            assert_eq!(fit(other, Some(".")), "", "{other}");
        }
        assert_eq!(quoted("Bob's '/a/' has *.c or \".c\" files with 'it's' and “so on”."), Some("so on"));
        assert!(fit("lines of the *.php files", Some("/x")).contains("find /x -type f -name '*.php' -exec wc -l {} +"));
    }
}
