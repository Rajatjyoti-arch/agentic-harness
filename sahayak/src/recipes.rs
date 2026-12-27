//! Commands that work, for what small models get wrong again and again: they sort `ls -l` by the
//! wrong column, take what `ls` shows for everything, or let `bc` cut off a number. They are shown
//! next to a request that needs them, with its folder filled in.

use crate::text::bare;

/// Words of a request that call for it, the command, and what it gives.
type Recipe = (&'static [&'static str], &'static str, &'static str);

const ALL: &[Recipe] = &[
    (
        &["biggest", "largest", "smallest", "bigger", "larger", "smaller", "sizes"],
        "find FOLDER -type fNAME -printf '%s %p\\n' | sort -n",
        "bytes and name of each file, the smallest first",
    ),
    (
        &["oldest", "newest", "latest", "older", "newer", "recent", "recently"],
        "find FOLDER -type fNAME -printf '%T+ %p\\n' | sort",
        "time of the last change and name of each file, the oldest first",
    ),
    (&["lines"], "find FOLDER -type fNAME -exec wc -l {} +", "lines of each file, and the total"),
    (
        &["duplicate", "duplicates", "duplicated"],
        "find FOLDER -type fNAME -printf '%f\\n' | sort | uniq -d",
        "file names that are there more than once",
    ),
    (
        &["extension", "extensions"],
        "find FOLDER -type f -name '*.*' | sed 's/.*\\.//' | sort | uniq -c",
        "how often there is each extension",
    ),
    (
        &["contain", "contains", "containing", "search", "searches", "occurrences", "matching", "matched"],
        "grep -rn 'TEXT' FOLDER",
        "each line with that text, its file and number; -i if capital letters don't matter",
    ),
    (&["average", "mean", "percent", "percentage", "divided", "ratio"], crate::verify::CALCULATE, "calculates"),
];

/// Those that fit a request, and the folder it is about.
pub fn fit(request: &str, folder: Option<&str>) -> String {
    let words: Vec<&str> = request.split_whitespace().map(bare).collect();
    let calls = |r: &&Recipe| words.iter().any(|w| r.0.contains(&w.to_lowercase().as_str()));
    let pattern = words.iter().find(|w| w.starts_with('*') && w.len() > 2 && !w.contains(['/', '\'']));
    let name = pattern.map_or(String::new(), |p| format!(" -name '{p}'"));
    let lines: String = ALL
        .iter()
        .filter(calls)
        .filter_map(|(_, command, gives)| {
            let command = match folder {
                Some(f) if f.contains([' ', '\'']) => return None,
                Some(f) => command.replace("FOLDER", f).replace("NAME", &name),
                None if command.contains("FOLDER") => return None,
                None => (*command).to_string(),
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
        for (name, text) in [("a.txt", "one\ntwo\n"), ("sub/b.txt", "Two\n"), ("sub/a.txt", "")] {
            std::fs::write(d.join(name), text).unwrap();
        }
        let hour = std::time::Duration::from_secs(3600);
        std::fs::File::open(d.join("a.txt")).unwrap().set_modified(std::time::SystemTime::now() - hour).unwrap();
        let run = |request: &str| {
            let text = fit(request, d.to_str());
            let command = text.lines().nth(1).unwrap().split("   (").next().unwrap().replace("TEXT", "two");
            let out = std::process::Command::new("bash").args(["-c", &command]).output().unwrap();
            assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).replace(&format!("{}/", d.display()), "").trim().replace('\n', " | ")
        };
        assert_eq!(run("list the 5 smallest files"), "0 sub/a.txt | 4 sub/b.txt | 8 a.txt");
        assert!(run("which file is the oldest?").split(" | ").next().unwrap().ends_with(" a.txt"));
        assert!(run("count the lines of all *.txt files").ends_with("3 total"));
        assert_eq!(run("find duplicate file names"), "a.txt");
        assert_eq!(run("count the files by extension"), "3 txt");
        assert!(run("show the lines containing it").ends_with(" 3 total"));
        assert_eq!(run("which files contain it?"), "a.txt:2:two");
        std::fs::remove_dir_all(&d).unwrap();
        assert!(fit("what is the average of 7 and 4?", None).contains("awk 'BEGIN"));
        assert_eq!(fit("what is the largest city?", None), "");
        assert_eq!(fit("how big is this folder?", Some(".")), "");
        assert!(fit("lines of the *.php files", Some("/x")).contains("find /x -type f -name '*.php' -exec wc -l {} +"));
    }
}
