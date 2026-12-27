//! What the user wants left alone: "all but the .txt files", "don't touch a.ini", "not in subfolders".
//!
//! Small models overlook such words. A command that goes against them is taken back at once, so
//! this only understands what is plain, and rather overlooks something than get it wrong.

use crate::files::{real, resolve};
use crate::text::glob;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq)]
pub struct Spared {
    /// Names, patterns, and folders with a `/` at the end.
    names: Vec<String>,
    /// Nothing deeper than the files in this folder.
    level: Option<PathBuf>,
}

struct Word<'a> {
    bare: &'a str,
    low: String,
    quoted: bool,
    comma: bool,
    /// A sentence ends here.
    stops: bool,
}

/// These say what to spare right after them.
const EXCEPT: &[&str] = &[
    "except for", "except", "excluding", "exclude", "other than", "apart from", "ignoring", "ignore", "skipping", "skip",
    "but not", "but keep", "but",
];
/// These too if something gets deleted, or with "alone". "Keep a.txt sorted" spares nothing.
const KEEP: &[&str] = &["leaving", "leave", "keeping", "keep"];
const DELETES: &[&str] =
    &["delete", "remove", "clean", "clear", "erase", "wipe", "purge", "empty", "deleting", "removing", "rid"];
const ALONE: &[&str] = &["alone", "untouched", "unchanged", "intact", "as"];
/// "But" only does after one of these.
const ALL: &[&str] = &["all", "every", "everything", "anything", "any", "each", "files", "folders"];

/// Or these, with a verb: "don't touch".
const NEVER: &[&str] = &["don't", "dont", "not", "never", "without", "nothing", "no"];
const VERBS: &[&str] = &[
    "touch", "delete", "delet", "remove", "remov", "change", "chang", "modify", "edit", "move", "mov", "rename", "renam",
    "overwrite", "overwrit", "replace", "replac", "include", "includ", "affect", "lose", "los",
];
const FILLERS: &[&str] = &[
    "the", "a", "an", "any", "all", "file", "files", "folder", "folders", "directory", "named", "called", "only", "just", "my",
    "your", "its", "it's", "those", "ones", "in", "inside", "with", "ending", "that", "end", "ends", "extension",
];

/// Understands the words of a request. Names in it are looked up from `cwd`.
pub fn spared(request: &str, cwd: &Path) -> Spared {
    let request = request.replace('’', "'");
    let words: Vec<Word<'_>> = request.split_whitespace().map(word).collect();
    let low = |i: usize| words.get(i).map_or("", |w| w.low.as_str());
    let said = |list: &[&str], mut at: std::ops::Range<usize>| at.any(|k| list.contains(&low(k)));
    let mut found = Spared::default();
    for i in 0..words.len() {
        let begins = |list: &[&str]| {
            let here = |m: &&&str| m.split(' ').enumerate().all(|(k, w)| low(i + k) == w);
            list.iter().find(here).map(|m| i + m.split(' ').count())
        };
        let sentence = words[..i].iter().rposition(|w| w.stops).map_or(0, |k| k + 1)..i;
        let never = NEVER.contains(&low(i));
        if never && let Some(at) = (i + 1..i + 4).find(|k| ["in", "inside", "into", "within"].contains(&low(*k))) {
            let sub = |w: &str| ["subfolder", "subdir"].iter().any(|s| w.replace('-', "").starts_with(s));
            // "Not only in subfolders" is about more, not less.
            if (at + 1..at + 4).any(|k| sub(low(k))) && !said(&["only", "just"], i..at) {
                let folder = words.iter().map(|w| resolve(cwd, w.bare)).find(|p| p.is_dir());
                found.level = real(&folder.unwrap_or_else(|| cwd.to_path_buf()));
            }
        }
        let (mut at, fillers) = if let Some(after) = begins(EXCEPT) {
            // "Nothing but a.txt" and "not a.txt but b.txt" mean the opposite.
            if said(NEVER, sentence.clone()) || low(i) == "but" && after == i + 1 && !said(ALL, sentence) {
                continue;
            }
            (after, FILLERS)
        } else if let Some(after) = begins(KEEP).filter(|_| said(DELETES, 0..i) || said(ALONE, i..i + 8)) {
            (after, FILLERS)
        } else if never && VERBS.contains(&low(i + 1).trim_end_matches("ing")) {
            (i + 2, FILLERS)
        } else if never {
            // "Not a.txt" is clear, "not in a.txt" is not.
            (i + 1, &FILLERS[..5])
        } else {
            continue;
        };
        loop {
            while fillers.contains(&low(at)) && !words[at].quoted {
                at += 1;
            }
            let Some(w) = words.get(at) else { break };
            let next = low(at + 1);
            let name = if w.quoted || w.bare.contains(['*', '?', '/']) || w.bare.trim_start_matches('.').contains('.') {
                w.bare.to_string()
            } else if w.bare.len() > 1 && w.bare.starts_with('.') {
                format!("*{}", w.bare)
            } else if matches!(next, "folder" | "directory") {
                format!("{}/", w.bare)
            } else if matches!(next, "file" | "files") && w.bare.len() < 6 {
                format!("*.{}", w.bare)
            } else {
                break;
            };
            // Said twice, it may be what the request is about: "edit a.txt, but a.txt is locked".
            if words.iter().filter(|o| o.bare == w.bare).count() == 1 {
                found.names.push(name);
            }
            at += 1;
            let joined = ["and", "or", "nor"].contains(&low(at));
            if !joined && !w.comma {
                break;
            }
            at += usize::from(joined);
        }
    }
    found
}

fn word(raw: &str) -> Word<'_> {
    let end = raw.trim_end_matches([',', ';', ':', '.', '!', '?', ')']);
    // "raw/." ends a sentence, and "..." is no name.
    let bare = end.trim_start_matches('(').trim_matches(['"', '\'', '`']);
    Word {
        bare,
        low: bare.to_lowercase(),
        quoted: end.starts_with(['"', '\'', '`']) && bare.len() > 1,
        comma: raw.ends_with(','),
        stops: raw.ends_with(['.', '!', '?', ';', ':']),
    }
}

impl Spared {
    /// How to delete everything else. Shell patterns can't say "all but these", and small models
    /// try it with `*[^.txt]*`.
    pub fn all_but(&self) -> String {
        let names: String = self.names.iter().filter(|n| !n.contains('/')).map(|n| format!(" ! -name '{n}'")).collect();
        let level = if self.level.is_some() { " -maxdepth 1" } else { "" };
        if names.is_empty() {
            return names;
        }
        format!(" This deletes all but such files: find FOLDER{level} -type f{names} -delete")
    }

    /// Those of the paths that the user wants left alone.
    pub fn hit<'a>(&self, cwd: &Path, paths: &'a [PathBuf]) -> Vec<&'a PathBuf> {
        let named = |p: &Path, n: &String| {
            let text = p.to_string_lossy().replace('\\', "/");
            let full = resolve(cwd, n);
            match n.strip_suffix('/') {
                Some(folder) => p.starts_with(&full) || !folder.contains('/') && p.components().any(|c| c.as_os_str() == folder),
                None if n.contains('/') => p.starts_with(&full) || glob(&full.to_string_lossy().replace('\\', "/"), &text),
                None => glob(n, text.rsplit('/').next().unwrap_or(&text)),
            }
        };
        let deeper = |p: &Path| self.level.as_ref().is_some_and(|l| p.starts_with(l) && p.parent() != Some(l) && p != l);
        paths.iter().filter(|p| deeper(p) || self.names.iter().any(|n| named(p, n))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_what_to_spare() {
        let names = |request: &str| spared(request, Path::new("/nowhere")).names;
        for (request, names_in_it) in [
            ("Recursively removes all files in the /x/folder1 folder but '*txt' files.", vec!["*txt"]),
            ("delete all files but the .txt files", vec!["*.txt"]),
            ("Delete everything except keep.txt, notes.md and the raw folder.", vec!["keep.txt", "notes.md", "raw/"]),
            ("clean up this folder, but don't touch config.ini", vec!["config.ini"]),
            ("Remove all the logs, keep error.log", vec!["error.log"]),
            ("Rename every .jpeg to .jpg without changing the ones in raw/", vec!["raw/"]),
            ("remove all files that are not .txt", vec!["*.txt"]),
            ("delete all but the log files", vec!["*.log"]),
            ("Clean up here and leave a.txt alone", vec!["a.txt"]),
            ("The right one is b.txt. Fix it, not a.txt", vec!["a.txt"]),
        ] {
            assert_eq!(names(request), names_in_it, "{request}");
        }
        for request in [
            "Repair settings.json without changing any value.",
            "Keep only the last 10 lines of log.txt",
            "If the word is not in a.txt, add it there.",
            "Edit a.txt, but a.txt is read-only, so use sudo.",
            "Don't ask, just delete old.log",
            "Read a.txt but change b.txt",
            "Keep a copy of a.txt in b.txt",
            "Delete the files that are not needed. a.txt is one.",
            "Keep notes.txt sorted by date.",
            "Don't change anything except a.txt",
            "Delete nothing but a.txt",
            "Read a.txt, but b.txt is what has to be fixed",
        ] {
            assert_eq!(names(request), Vec::<String>::new(), "{request}");
        }
    }

    #[test]
    fn finds_what_should_have_been_spared() {
        let here = std::env::temp_dir().canonicalize().unwrap();
        let paths = |all: &[&str]| all.iter().map(|p| here.join(p)).collect::<Vec<_>>();
        let hit = |request: &str, all: &[&str]| {
            let paths = paths(all);
            spared(request, &here)
                .hit(&here, &paths)
                .into_iter()
                .map(|p| p.strip_prefix(&here).unwrap().display().to_string().replace('\\', "/"))
                .collect::<Vec<_>>()
        };
        let how = spared("delete all but *.md and a.txt, but not in subfolders", &here).all_but();
        assert!(how.ends_with("find FOLDER -maxdepth 1 -type f ! -name '*.md' ! -name 'a.txt' -delete"), "{how}");
        assert_eq!(spared("remove everything but raw/", &here).all_but(), "");
        let all = ["a.txt", "a.log", "sub/b.txt", "raw/c.log"];
        assert_eq!(hit("remove all *.txt files, but not in its sub-directories", &all), ["sub/b.txt", "raw/c.log"]);
        assert_eq!(hit("remove everything except .txt files", &all), ["a.txt", "sub/b.txt"]);
        assert_eq!(hit("remove all logs, but don't touch the raw folder", &all), ["raw/c.log"]);
        assert_eq!(hit("remove everything but raw/", &all), ["raw/c.log"]);
        assert_eq!(hit("remove all empty subfolders", &all), [""; 0]);
        assert_eq!(hit("remove all logs, not only in this folder but also in subfolders", &all), [""; 0]);
        assert_eq!(hit("remove all logs, not just in subfolders", &all), [""; 0]);
    }
}
