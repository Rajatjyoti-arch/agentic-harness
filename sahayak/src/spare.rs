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

/// The end of a word may be the end of what belongs together.
struct Word<'a> {
    bare: &'a str,
    low: String,
    quoted: bool,
    ends: bool,
}

/// These say what to spare right after them.
const EXCEPT: &[&[&str]] = &[
    &["except", "for"],
    &["except"],
    &["excluding"],
    &["exclude"],
    &["other", "than"],
    &["apart", "from"],
    &["ignoring"],
    &["ignore"],
    &["skipping"],
    &["skip"],
    &["leaving"],
    &["leave"],
    &["keeping"],
    &["keep"],
    &["but", "not"],
    &["but", "keep"],
    &["but"],
];
/// Or these, with a verb: "don't touch".
const NEVER: &[&str] = &["don't", "dont", "not", "never", "without"];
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
    let mut found = Spared::default();
    for i in 0..words.len() {
        let never = NEVER.contains(&low(i));
        let except = EXCEPT.iter().find(|m| m.iter().enumerate().all(|(k, w)| low(i + k) == *w)).map(|m| m.len());
        let verb = never && VERBS.contains(&low(i + 1).trim_end_matches("ing"));
        if (never || low(i) == "but")
            && let Some(at) = (i + 1..words.len().min(i + 4)).find(|k| ["in", "inside", "into", "within"].contains(&low(*k)))
        {
            let sub = |w: &str| {
                let w = w.replace('-', "");
                w.starts_with("subfolder") || w.starts_with("subdir")
            };
            if (at + 1..at + 4).any(|k| sub(low(k))) {
                let folder = words.iter().map(|w| resolve(cwd, w.bare)).find(|p| p.is_dir());
                found.level = real(&folder.unwrap_or_else(|| cwd.to_path_buf()));
            }
        }
        // "Not a.txt" is clear, "not in a.txt" is not.
        let (mut at, fillers) = match except.or(verb.then_some(2)) {
            Some(n) => (i + n, FILLERS),
            None if never => (i + 1, &FILLERS[..5]),
            None => continue,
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
            if !joined && !w.ends {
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
    Word { bare, low: bare.to_lowercase(), quoted: end.starts_with(['"', '\'', '`']) && bare.len() > 1, ends: raw.ends_with(',') }
}

impl Spared {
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
                .map(|p| p.strip_prefix(&here).unwrap().display().to_string())
                .collect::<Vec<_>>()
        };
        let all = ["a.txt", "a.log", "sub/b.txt", "raw/c.log"];
        assert_eq!(hit("remove all *.txt files, but not in its sub-directories", &all), ["sub/b.txt", "raw/c.log"]);
        assert_eq!(hit("remove everything except .txt files", &all), ["a.txt", "sub/b.txt"]);
        assert_eq!(hit("remove all logs, but don't touch the raw folder", &all), ["raw/c.log"]);
        assert_eq!(hit("remove everything but raw/", &all), ["raw/c.log"]);
        assert_eq!(hit("remove all empty subfolders", &all), [""; 0]);
    }
}
