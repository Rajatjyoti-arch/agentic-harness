//! What the user wants left alone: "all but the .txt files", "don't touch a.ini", "not in subfolders".
//!
//! Small models overlook such words. What a command does to such files is taken back at once, so
//! this only understands what is plain, and rather overlooks something than get it wrong.

use crate::files::{real, resolve};
use crate::text::{bare, glob};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// What was said about it in a conversation.
#[derive(Clone, Debug, Default)]
pub struct Spared {
    names: Vec<Name>,
    /// Nothing deeper than the files in this folder.
    level: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct Name {
    /// Or a pattern, or a folder with a `/` at the end.
    name: String,
    how: How,
}

#[derive(Clone, Copy, Debug)]
struct How {
    /// "Don't touch a.txt" counts until the user speaks of it again, "all but a.txt" for one job.
    always: bool,
    /// "Don't delete a.txt": it may change, but has to stay.
    may_change: bool,
}

const EXCEPTED: How = How { always: false, may_change: false };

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
const ALONE: &[&str] = &["alone", "untouched", "unchanged", "intact", "as-is"];
/// "But" only does after one of these.
const ALL: &[&str] = &["all", "every", "everything", "anything", "any", "each", "files", "folders"];

/// Or these, with a verb: "don't touch", "without changing". After "does" or "can" that is no order.
pub const NEVER: &[&str] = &["don't", "dont", "not", "never", "without", "nothing", "no"];
pub const TELLS: &[&str] = &["does", "did", "is", "are", "was", "were", "has", "have", "can", "could", "would"];
const FILLERS: &[&str] = &[
    "the", "a", "an", "any", "all", "file", "files", "folder", "folders", "directory", "named", "called", "only", "just", "my",
    "your", "its", "it's", "those", "ones", "in", "inside", "with", "ending", "that", "end", "ends", "extension", "other",
];

/// "Everything works except a.py" and "the tests pass, but not a.py" order nothing.
const SUBJECTS: &[&str] = &[
    "everything", "all", "every", "each", "it", "this", "that", "these", "those", "the", "there", "my", "our", "i", "we", "they",
    "most", "some",
];
const STATES: &[&str] = &["works", "work", "working", "passes", "pass", "loads", "runs", "compiles", "fine", "ok"];
const WISHES: &[&str] = &["should", "must", "can", "may", "want", "need", "needs", "please"];
/// "Call it a.txt, not b.txt" is about a name.
const NAMING: &[&str] = &["to", "into", "as", "call", "called", "name", "named", "rename", "if"];
/// "Don't change a.txt too much" allows it.
const LIMITS: &[&str] = &["too", "much", "more", "unless", "if"];

/// What "don't" means together with a verb.
fn forbids(verb: &str, adds: bool) -> Option<How> {
    let may_change = match verb.trim_end_matches("ing").trim_end_matches('e') {
        "touch" | "chang" | "modify" | "edit" | "includ" | "affect" => false,
        // "Don't overwrite a.txt, append to it."
        "overwrit" | "replac" => adds,
        "delet" | "remov" | "mov" | "renam" | "los" => true,
        _ => return None,
    };
    Some(How { always: true, may_change })
}

impl Spared {
    /// Takes in what a request says about it. Names are looked up from `cwd`, so this has to come
    /// before anything is deleted there.
    pub fn hear(&mut self, request: &str, cwd: &Path) {
        let request = request.replace('’', "'");
        let words: Vec<Word<'_>> = request.split_whitespace().map(word).collect();
        let low = |i: usize| words.get(i).map_or("", |w| w.low.as_str());
        let said = |list: &[&str], mut at: Range<usize>| at.any(|k| list.contains(&low(k)));

        // After "yes" or "do it" it is still the same job.
        if words.len() > 3 && !["yes", "yep", "ok", "okay", "sure", "go", "do", "right", "continue"].contains(&low(0)) {
            self.names.retain(|n| n.how.always);
            self.level = None;
        }
        // Whoever speaks of a file has it in mind, also as "the notes" or ".txt files".
        let names_it = |name: &str| {
            let plain = name.trim_end_matches('/');
            let forms = [plain, plain.trim_start_matches('*'), plain.trim_start_matches(['*', '.']), stem(plain)];
            words.iter().any(|w| forms.iter().any(|f| !f.is_empty() && f.eq_ignore_ascii_case(w.bare)))
        };
        self.names.retain(|n| !names_it(&n.name));

        for i in (0..words.len()).filter(|i| !words[*i].quoted) {
            let begins = |list: &[&str]| {
                let here = |m: &&&str| m.split(' ').enumerate().all(|(k, w)| low(i + k) == w);
                list.iter().find(here).map(|m| i + m.split(' ').count())
            };
            let start = words[..i].iter().rposition(|w| w.stops).map_or(0, |k| k + 1);
            // What comes after the last comma, if that is more than "but".
            let more = |k: usize| (k + 1..i).any(|j| !["but", "and", "so"].contains(&low(j)));
            let clause = (start..i).rev().find(|k| words[*k].comma && more(*k)).map_or(start, |k| k + 1);
            let states = SUBJECTS.contains(&low(clause)) || said(STATES, clause..i);
            let never = NEVER.contains(&low(i));
            if never && let Some(at) = (i + 1..i + 4).find(|k| ["in", "inside", "into", "within"].contains(&low(*k))) {
                let sub = |w: &str| ["subfolder", "subdir"].iter().any(|s| w.replace('-', "").starts_with(s));
                // "Not only in subfolders" is about more, not less.
                if (at + 1..at + 4).any(|k| sub(low(k))) && !said(&["only", "just"], i..at) {
                    let folder = words.iter().map(|w| resolve(cwd, w.bare)).find(|p| p.is_dir());
                    self.level = real(&folder.unwrap_or_else(|| cwd.to_path_buf()));
                }
            }
            let adds = said(&["append", "add", "insert"], 0..words.len());
            let told = said(TELLS, i.saturating_sub(1)..i);
            let as_it_is = (i..i + 8).any(|k| low(k) == "as" && ["it", "is", "they"].contains(&low(k + 1)));
            let (mut at, how, fillers) = if let Some(after) = begins(EXCEPT) {
                let order = !states || said(WISHES, clause..i) || ["exclude", "ignore", "skip"].contains(&low(i));
                // "Nothing but a.txt" and "not a.txt but b.txt" mean the opposite.
                let opposite = said(NEVER, start..i) || low(i) == "but" && after == i + 1 && !said(ALL, start..i);
                if opposite || !order {
                    continue;
                }
                (after, How { may_change: low(after - 1) == "keep", ..EXCEPTED }, FILLERS)
            } else if let Some(after) = begins(KEEP).filter(|_| said(ALONE, i..i + 8) || as_it_is) {
                (after, How { always: true, may_change: false }, FILLERS)
            } else if let Some(after) = begins(KEEP).filter(|_| said(DELETES, 0..i)) {
                (after, How { may_change: true, ..EXCEPTED }, FILLERS)
            } else if let Some(how) = forbids(low(i + 1), adds).filter(|_| never && !told) {
                (i + 2, how, FILLERS)
            } else if low(i) == "not" && !states && !said(NAMING, start..i) {
                // "Not a.txt" is clear, "not in a.txt" is not.
                (i + 1, EXCEPTED, &FILLERS[..5])
            } else {
                continue;
            };
            let first = at;
            loop {
                while fillers.contains(&low(at)) && !words[at].quoted {
                    at += 1;
                }
                let Some(w) = words.get(at) else { break };
                let kind = ["file", "files", "folder", "folders", "directory"].contains(&low(at + 1));
                let last = at + usize::from(kind);
                // "Don't touch a.ini, b.log can go."
                if at > first && (said(WISHES, last + 1..last + 2) || said(TELLS, last + 1..last + 2)) {
                    break;
                }
                // Said twice, it may be what the request is about: "edit a.txt, but a.txt is locked".
                let once = how.may_change || words.iter().filter(|o| o.bare == w.bare).count() == 1;
                if once && !said(LIMITS, last + 1..last + 2) {
                    // "Don't change the order" is not about order.py, and neither is "fix order.py".
                    let loose = !low(i + 1).starts_with("chang")
                        && !words.iter().any(|o| o.low.len() > w.low.len() && o.low.starts_with(&w.low));
                    for name in names(w, low(at + 1), cwd, loose) {
                        if !self.names.iter().any(|n| n.name == name) {
                            self.names.push(Name { name, how });
                        }
                    }
                }
                at = last + 1;
                let joined = ["and", "or", "nor"].contains(&low(at));
                if !joined && !words.get(last).is_some_and(|w| w.comma) {
                    break;
                }
                at += usize::from(joined);
            }
        }
    }

    /// Those of the paths that are to be left alone.
    pub fn hit<'a>(&self, cwd: &Path, paths: &'a [PathBuf]) -> Vec<&'a PathBuf> {
        let cwd = &real(cwd).unwrap_or_else(|| cwd.to_path_buf());
        let named = |p: &Path, n: &str| {
            let (full, text) = (resolve(cwd, n), slashes(p));
            match n.strip_suffix('/') {
                // "The raw folder" may be deeper.
                Some(folder) => {
                    p.starts_with(&full) || p.strip_prefix(cwd).unwrap_or(p).components().any(|c| c.as_os_str() == folder)
                }
                None if n.contains('/') => p.starts_with(&full) || glob(&slashes(&full), &text),
                None => glob(n, text.rsplit('/').next().unwrap_or(&text)),
            }
        };
        // Nobody means what git and Python put into folders of their own.
        let own = |c: std::path::Component<'_>| c.as_os_str().to_string_lossy().starts_with(['.', '_']);
        let deeper = |p: &Path| {
            let below = self.level.as_ref().and_then(|l| p.strip_prefix(l).ok());
            below.is_some_and(|b| b.components().count() > 1 && !b.components().any(own))
        };
        let gone = |p: &Path| p.symlink_metadata().is_err();
        let hit = |p: &Path| deeper(p) || self.names.iter().any(|n| named(p, &n.name) && (!n.how.may_change || gone(p)));
        paths.iter().filter(|p| hit(p)).collect()
    }

    /// Whether a command with these paths and patterns in it could do something to them.
    pub fn meant(&self, cwd: &Path, said: &[PathBuf]) -> bool {
        !self.hit(cwd, said).is_empty() || self.names.iter().any(|n| covers(said, &resolve(cwd, &n.name)))
    }

    pub fn names(&self) -> String {
        self.names.iter().map(|n| n.name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// Whether one of these is the path, a pattern for it, or a folder it is in.
pub fn covers(said: &[PathBuf], path: &Path) -> bool {
    said.iter().any(|s| path.starts_with(s) || glob(&slashes(s), &slashes(path)))
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn stem(name: &str) -> &str {
    name.trim_start_matches('.').split('.').next().unwrap_or(name)
}

/// What a word stands for in a list of exceptions.
fn names(w: &Word<'_>, next: &str, cwd: &Path, loose: bool) -> Vec<String> {
    let path = resolve(cwd, w.bare);
    let folder = path.is_dir() || matches!(next, "folder" | "folders" | "directory");
    if w.bare.is_empty() {
        return vec![];
    }
    let plain = w.quoted || w.bare.contains(['*', '?', '/']) || w.bare.trim_start_matches('.').contains('.');
    if plain || folder || path.symlink_metadata().is_ok() {
        let end = if folder && !w.bare.ends_with('/') { "/" } else { "" };
        return vec![format!("{}{end}", w.bare)];
    }
    if w.bare.starts_with('.') && w.bare.len() > 1 {
        return vec![format!("*{}", w.bare)];
    }
    if matches!(next, "file" | "files") && w.bare.len() < 6 {
        return vec![format!("*.{}", w.bare)];
    }
    if !loose {
        return vec![];
    }
    // "The readme"
    let there = std::fs::read_dir(cwd).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    there.filter(|n| stem(n).eq_ignore_ascii_case(w.bare)).collect()
}

fn word(raw: &str) -> Word<'_> {
    let bare = bare(raw);
    Word {
        bare,
        low: bare.to_lowercase(),
        quoted: raw.starts_with(['"', '\'', '`']) && bare.len() > 1,
        comma: raw.ends_with(','),
        stops: raw.ends_with(['.', '!', '?', ';', ':']),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_in(request: &str, cwd: &Path) -> Vec<String> {
        let mut s = Spared::default();
        s.hear(request, cwd);
        s.names.into_iter().map(|n| n.name).collect()
    }

    #[test]
    fn understands_what_to_spare() {
        for (request, names) in [
            ("Recursively removes all files in the /x/folder1 folder but '*txt' files.", vec!["*txt"]),
            ("delete all files but the .txt files", vec!["*.txt"]),
            ("Delete everything except keep.txt, notes.md and the raw folder.", vec!["keep.txt", "notes.md", "raw/"]),
            ("Delete all but the raw folder, a.txt and b.txt", vec!["raw/", "a.txt", "b.txt"]),
            ("clean up this folder, but don't touch config.ini", vec!["config.ini"]),
            ("Remove all the logs, keep error.log", vec!["error.log"]),
            ("Rename every .jpeg to .jpg without changing the ones in raw/", vec!["raw/"]),
            ("remove all files that are not .txt", vec!["*.txt"]),
            ("delete all but the log files", vec!["*.log"]),
            ("Clean up here and leave a.txt alone", vec!["a.txt"]),
            ("The right one is b.txt. Fix it, not a.txt", vec!["a.txt"]),
            ("My disk is full, delete everything except a.txt", vec!["a.txt"]),
            ("I want all of this gone except a.txt", vec!["a.txt"]),
            ("Don't touch a.ini, b.log can go", vec!["a.ini"]),
            ("Convert the pictures to jpg, except logo.png", vec!["logo.png"]),
            ("delete all .log files, but not error.log", vec!["error.log"]),
            ("Convert all .wav files to .mp3, but keep the .wav files", vec!["*.wav"]),
            ("Keep a.txt as it is and create b.txt", vec!["a.txt"]),
        ] {
            assert_eq!(names_in(request, Path::new("/nowhere")), names, "{request}");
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
            "Everything works except login.py. Fix it.",
            "Great, everything works except login.py. Fix it.",
            "So far all tests pass, but not login.py. Fix it.",
            "The site loads fine apart from index.html, repair it",
            "The file should be called report.txt, not reprot.txt. Rename it.",
            "Rename it to report.txt, not reprot.txt",
            "The script does not delete a.tmp. Fix it.",
            "If there is no notes.txt, create it",
            "Edit a.txt only. Do not edit any other file.",
            "Write main.py without utils.py",
            "Don't change a.txt too much, just fix the typos",
            "Keep config.json as backup and write a new one",
            "In config.json set \"exclude\" to \"dist/\"",
        ] {
            assert_eq!(names_in(request, Path::new("/nowhere")), Vec::<String>::new(), "{request}");
        }
    }

    #[test]
    fn knows_what_is_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("sahayak-spare-{}", crate::sys::new_id()));
        for d in ["src", ".github", ".git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["Makefile", "README.md", ".env", "order.py"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        for (request, names) in [
            ("Delete everything except src and README.md", vec!["src/", "README.md"]),
            ("Clean up here, but don't touch the Makefile and README.md", vec!["Makefile", "README.md"]),
            ("Delete everything except the .github folder, .git and .env", vec![".github/", ".git/", ".env"]),
            ("Delete everything except the readme", vec!["README.md"]),
            ("Delete everything except docs and the readme", vec!["README.md"]),
            ("Sort the lines, but don't change the order of the names", vec![]),
            ("Fix order.py, but don't touch the order", vec![]),
        ] {
            assert_eq!(names_in(request, &dir), names, "{request}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remembers_it_for_the_conversation() {
        let names = |requests: &[&str]| {
            let mut s = Spared::default();
            requests.iter().for_each(|r| s.hear(r, Path::new("/nowhere")));
            s.names.into_iter().map(|n| n.name).collect::<Vec<_>>()
        };
        let clean = "Clean up this folder, but don't touch notes.md";
        assert_eq!(names(&[clean, "yes, do it", "Now delete everything in here too"]), ["notes.md"]);
        assert_eq!(names(&[clean, "The notes can go too, delete them"]), [""; 0]);
        let all = "Delete everything except a.txt";
        assert_eq!(names(&[all, "yes, all of them"]), ["a.txt"]);
        assert_eq!(names(&[all, "Now delete the .log files too"]), [""; 0]);
    }

    #[test]
    fn finds_what_should_have_been_spared() {
        let here = std::env::temp_dir().canonicalize().unwrap();
        let hit = |request: &str, all: &[&str]| {
            let (mut s, paths) = (Spared::default(), all.iter().map(|p| here.join(p)).collect::<Vec<_>>());
            s.hear(request, &here);
            let short = |p: &PathBuf| p.strip_prefix(&here).unwrap().display().to_string().replace('\\', "/");
            s.hit(&here, &paths).into_iter().map(short).collect::<Vec<_>>()
        };
        let all = ["a.txt", "a.log", "sub/b.txt", "raw/c.log", ".git/x/index"];
        assert_eq!(hit("remove all *.txt files, but not in its sub-directories", &all), ["sub/b.txt", "raw/c.log"]);
        assert_eq!(hit("remove everything except .txt files", &all), ["a.txt", "sub/b.txt"]);
        assert_eq!(hit("remove all logs, but don't touch the raw folder", &all), ["raw/c.log"]);
        assert_eq!(hit("remove everything but raw/", &all), ["raw/c.log"]);
        assert_eq!(hit("remove all empty subfolders", &all), [""; 0]);
        assert_eq!(hit("remove all logs, not only in this folder but also in subfolders", &all), [""; 0]);
        assert_eq!(hit("remove all logs, not just in subfolders", &all), [""; 0]);
        // The folder that all of this is in has the same name.
        let inside = here.file_name().unwrap().to_string_lossy();
        assert_eq!(hit(&format!("add a line to a.txt, but don't touch the {inside} folder"), &["b.txt"]), [""; 0]);
        // It may change, but not disappear.
        let own = format!("sahayak-spare-{}.txt", crate::sys::new_id());
        let ask = format!("Don't overwrite {own}, append the line milk to it");
        assert_eq!(hit(&ask, &[&own]), [own.as_str()]);
        std::fs::write(here.join(&own), "").unwrap();
        assert_eq!(hit(&ask, &[&own]), [""; 0]);
        assert_eq!(hit(&format!("Don't overwrite {own}"), &[&own]), [own.as_str()]);
        std::fs::remove_file(here.join(&own)).unwrap();
    }
}
