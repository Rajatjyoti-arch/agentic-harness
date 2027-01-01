//! Sees what a command changed in the folder, and keeps what it removed. Small models delete the
//! wrong files now and then, and a command that prints nothing doesn't tell them.
//!
//! Before the command, every file gets a second name next to Sahayak's own records: a hard link,
//! which takes no space and hardly any time. What the command deletes or replaces lives on under
//! that name, and everything else loses it again. Writing into a file changes all of its names, so
//! small files and those that the command names are copied instead.

use crate::files::{Undo, Was, real, walk};
use crate::spare::covers;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// A folder with more than this is left alone. Looking at it takes too long.
const MANY: usize = 20_000;
/// Only a folder with less than this gets copies of its small files.
const FEW: usize = 2_000;
const SMALL: u64 = 256 << 10;
/// All copies together.
const ROOM: u64 = 50 << 20;
/// On a slow disk or a network drive a second name can take long too.
const LONG: Duration = Duration::from_secs(3);
/// Whoever deletes more than this may have done it to get room on the disk.
const BIG: u64 = 500 << 20;

/// The files in a folder before a command.
pub struct Before {
    folder: PathBuf,
    /// Where they are kept.
    place: PathBuf,
    /// Without a `Was` it could not be kept.
    all: BTreeMap<PathBuf, (State, Option<Was>)>,
    /// Nothing is missing, so whatever a command deletes here can be brought back.
    pub complete: bool,
}

/// What a command did in the folder.
pub struct Changes {
    /// In words. Empty if nothing is different.
    pub said: String,
    /// What is gone or changed.
    pub touched: Vec<PathBuf>,
    /// What wasn't there before, apart from `.git`.
    pub new: Vec<PathBuf>,
    /// Where files are now that only have another name.
    pub moved: HashMap<PathBuf, PathBuf>,
    /// Gone or changed in place, and nobody kept a copy.
    pub lost: Vec<PathBuf>,
}

/// Tells whether a file is still the same: its number, size and time, and its permissions. Those of
/// a folder change with every file in it, so only the permissions count there.
type State = ((u64, u64, Option<SystemTime>), u32);

fn state(m: &Metadata) -> State {
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(m);
    #[cfg(not(unix))]
    let number = 0;
    (if m.is_dir() { (0, 0, None) } else { (number, m.len(), m.modified().ok()) }, mode(m))
}

fn mode(m: &Metadata) -> u32 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::mode(m);
    #[cfg(not(unix))]
    return u32::from(m.permissions().readonly());
}

impl Before {
    /// `about` names the files that are likely to change: the command, and what the user said.
    pub fn look(folder: &Path, undo: &Undo, about: &str) -> Option<Self> {
        let (folder, begin) = (real(folder)?, Instant::now());
        let (found, complete) = walk(&folder, MANY, LONG)?;
        let mut new = Self { folder, place: undo.place()?, all: BTreeMap::new(), complete };
        let (few, mut room) = (found.len() < FEW, ROOM);
        for (i, (path, meta)) in found.into_iter().enumerate() {
            if begin.elapsed() > LONG {
                return None;
            }
            let to = new.place.join(i.to_string());
            let mut copy = || {
                let done = meta.is_file() && meta.len() <= room && fs::copy(&path, &to).is_ok();
                if done {
                    room -= meta.len();
                    // It should come back as old as it was.
                    let _ = meta.modified().and_then(|t| File::open(&to)?.set_modified(t));
                }
                done
            };
            let named = path.file_name().is_some_and(|n| about.contains(&*n.to_string_lossy()));
            let was = if meta.is_dir() {
                Some(Was::Folder(mode(&meta)))
            } else if (few && meta.len() <= SMALL || named) && copy() || fs::hard_link(&path, &to).is_ok() || copy() {
                Some(Was::File(to))
            } else {
                // A socket or a pipe holds nothing.
                new.complete &= !meta.is_file() && !meta.is_symlink();
                None
            };
            new.all.insert(path, (state(&meta), was));
        }
        Some(new)
    }

    /// Whether these can be brought back, once they are gone.
    pub fn keeps(&self, said: &[PathBuf]) -> bool {
        self.complete || self.all.iter().all(|(p, (_, was))| was.is_some() || !covers(said, p))
    }

    /// Says what is different now. All of it can then be undone in one step.
    pub fn after(mut self, undo: &mut Undo) -> Changes {
        let (mut removed, mut changed, mut lost, mut step, mut size) = (vec![], vec![], vec![], vec![], 0);
        let mut found = walk(&self.folder, MANY, LONG).map(|(found, _)| found).unwrap_or_default();
        found.retain(|p, _| !self.all.contains_key(p));
        let mut other_names: HashMap<_, _> = found.iter().map(|(p, m)| (state(m).0, p)).filter(|(s, _)| s.0 != 0).collect();
        let (mut moved, mut lost_sizes) = (HashMap::new(), vec![]);
        for (path, (before, was)) in std::mem::take(&mut self.all) {
            let now = fs::symlink_metadata(&path).ok().map(|m| state(&m));
            if now == Some(before) {
                continue;
            }
            // `sed -i` writes a new file even if it finds nothing to replace.
            let same = |now: &State, kept: &Path| {
                (now.0.0 != before.0.0 && (now.0.1, now.1) == (before.0.1, before.1) && now.0.1 <= SMALL)
                    && same_content(kept, &path)
            };
            if let (Some(now), Some(Was::File(kept))) = (&now, &was)
                && same(now, kept)
            {
                continue;
            }
            if now.is_none() {
                size += before.0.1;
                removed.push(path.clone());
                moved.extend(other_names.remove(&before.0).map(|to| (path.clone(), to.clone())));
            } else {
                changed.push(path.clone());
            }
            // If the command wrote into the file itself, its second name shows the same.
            let spoilt = |kept: &Path| {
                let kept = fs::symlink_metadata(kept).ok().map(|m| state(&m));
                kept.is_some_and(|k| Some(k) == now || k.0.0 == before.0.0 && k.0 != before.0)
            };
            let was = was.filter(|w| !matches!(w, Was::File(kept) if spoilt(kept)));
            match was.or_else(|| moved.get(&path).cloned().map(Was::Moved)) {
                Some(was) => step.push((path, was)),
                None => {
                    lost.push(path);
                    lost_sizes.push(before.0.1);
                }
            }
        }
        let new: Vec<PathBuf> = found.keys().cloned().collect();
        let mut said: Vec<String> = [("removed", &removed), ("changed", &changed), ("new", &new)]
            .into_iter()
            .filter(|(_, paths)| !paths.is_empty())
            .map(|(what, paths)| list(&self.folder, what, paths))
            .collect();
        if !lost.is_empty() {
            said.push(list(&self.folder, "undo can't bring back", &lost));
        }
        if size > BIG {
            let place = self.place.parent().unwrap_or(&self.place).display();
            said.push(format!("[kept for undo, so the disk has no more room yet. To free {} MB: rm -r {place}]", size >> 20));
        }
        // What git or the sandbox puts in there is nothing that was moved.
        let own = new.iter().filter(|p| !p.components().any(|c| c.as_os_str() == ".git")).cloned().collect();
        // What is lost may live on in something new: in an archive, or in a copy of the same size.
        // Then that is all there is of it, and stays.
        let gone = lost.iter().any(|p| p.symlink_metadata().is_err());
        found.retain(|_, m| !gone && !(m.is_file() && lost_sizes.contains(&m.len())));
        let back: HashSet<PathBuf> =
            step.iter().filter_map(|(_, w)| if let Was::Moved(to) = w { Some(to.clone()) } else { None }).collect();
        step.extend(found.into_keys().filter(|p| !back.contains(p)).map(|p| (p, Was::Nothing)));
        undo.push(step);
        removed.append(&mut changed);
        Changes { said: said.join("\n"), touched: removed, new: own, moved, lost }
    }
}

/// Two files with the same text, or two links to the same place. Reading a pipe would wait for ever.
fn same_content(a: &Path, b: &Path) -> bool {
    let kind = |p: &Path| fs::symlink_metadata(p).ok().map(|m| m.file_type());
    match (kind(a), kind(b)) {
        (Some(a_is), Some(b_is)) if a_is.is_file() && b_is.is_file() => fs::read(a).ok() == fs::read(b).ok(),
        (Some(a_is), Some(b_is)) if a_is.is_symlink() && b_is.is_symlink() => fs::read_link(a).ok() == fs::read_link(b).ok(),
        _ => false,
    }
}

fn list(root: &Path, what: &str, paths: &[PathBuf]) -> String {
    let (n, names) = names(root, paths);
    format!("[{what} {n}: {names}]")
}

/// How many there are, and "a.out, build/ and 11 more". A folder stands for everything in it.
pub fn names(root: &Path, paths: &[impl AsRef<Path>]) -> (usize, String) {
    const SHOWN: usize = 12;
    let mut names: Vec<String> = Vec::new();
    let mut folder: Option<&Path> = None;
    for (i, p) in paths.iter().map(AsRef::as_ref).enumerate() {
        // What git does in there means nothing to anybody.
        let p = p.ancestors().find(|a| a.ends_with(".git")).unwrap_or(p);
        if folder.is_some_and(|f| p.starts_with(f)) {
            continue;
        }
        // What was removed can't be asked any more, but what was in it comes right after it.
        let is_folder = p.is_dir() || paths.get(i + 1).is_some_and(|next| next.as_ref().starts_with(p));
        folder = is_folder.then_some(p);
        let name = p.strip_prefix(root).unwrap_or(p).display();
        names.push(format!("{name}{}", if is_folder { "/" } else { "" }));
    }
    let more = names.len().saturating_sub(SHOWN);
    let list = names[..names.len().min(SHOWN)].join(", ");
    (names.len(), if more > 0 { format!("{list} and {more} more") } else { list })
}

impl Drop for Before {
    /// Only second names and copies are in there. What is needed for undo has left already.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_can_be_undone() {
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, mut undo) = (base.join("work"), Undo::new(base.join("undo")));
        let at = |name: &str| dir.join(name);
        let text = |name: &str| fs::read_to_string(at(name)).ok();
        fs::create_dir_all(at("sub/deep")).unwrap();
        for name in ["a.txt", "b.txt", "sub/c.txt", "sub/deep/d.txt"] {
            fs::write(at(name), name).unwrap();
        }
        fs::write(at("big.bin"), vec![7; SMALL as usize + 1]).unwrap();

        let before = Before::look(&dir, &undo, "").unwrap();
        assert!(before.complete);
        assert_eq!(before.after(&mut undo).said, "");
        assert!(undo.pop().is_none());

        let before = Before::look(&dir, &undo, "").unwrap();
        fs::remove_dir_all(at("sub")).unwrap();
        fs::remove_file(at("big.bin")).unwrap();
        fs::rename(at("b.txt"), at("e.txt")).unwrap();
        fs::write(at("a.txt"), "new").unwrap();
        fs::create_dir(at("out")).unwrap();
        fs::write(at("out/f.txt"), "f").unwrap();
        let said = before.after(&mut undo).said;
        assert_eq!(said, "[removed 3: b.txt, big.bin, sub/]\n[changed 1: a.txt]\n[new 2: e.txt, out/]");
        // Another process can do it too.
        let mut undo = Undo::new(base.join("undo"));
        let done = undo.pop().unwrap();
        assert!(!done.contains("couldn't"), "{done}");
        for name in ["a.txt", "b.txt", "sub/c.txt", "sub/deep/d.txt"] {
            assert_eq!(text(name).as_deref(), Some(name));
        }
        assert_eq!(fs::metadata(at("big.bin")).unwrap().len(), SMALL + 1);
        assert!(!at("e.txt").exists() && !at("out").exists());
        assert!(undo.pop().is_none());

        // `sed -i` puts a new file there even if it finds nothing to replace.
        let before = Before::look(&dir, &undo, "").unwrap();
        fs::copy(at("a.txt"), at("a.tmp")).unwrap();
        fs::rename(at("a.tmp"), at("a.txt")).unwrap();
        assert_eq!(before.after(&mut undo).said, "");

        // Refused after all: nothing is left over, and nothing is lost.
        drop(Before::look(&dir, &undo, ""));
        assert_eq!(text("a.txt").as_deref(), Some("a.txt"));
        // Only what was there before the undo is still kept, the two new files and the changed one,
        // and the list.
        assert_eq!(fs::read_dir(base.join("undo")).unwrap().count(), 4);
        fs::remove_dir_all(base).unwrap();
    }

    /// The new link is as long as the old one, and nobody may read the pipe.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_place_and_a_new_pipe_are_changes() {
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, mut undo) = (base.join("work"), Undo::new(base.join("undo")));
        let (link, pipe, new) = (dir.join("current"), dir.join("pipe"), dir.join("new"));
        let fifo = |at: &Path| assert!(std::process::Command::new("mkfifo").arg(at).status().unwrap().success());
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("v1", &link).unwrap();
        fifo(&pipe);
        let before = Before::look(&dir, &undo, "").unwrap();
        std::os::unix::fs::symlink("v2", &new).unwrap();
        fs::rename(&new, &link).unwrap();
        fifo(&new);
        fs::rename(&new, &pipe).unwrap();
        assert_eq!(before.after(&mut undo).said, "[changed 2: current, pipe]");
        undo.pop().unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("v1"));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_big_file_that_the_command_names_is_copied() {
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, mut undo) = (base.join("work"), Undo::new(base.join("undo")));
        fs::create_dir_all(&dir).unwrap();
        let data = vec![7; SMALL as usize + 1];
        for name in ["data.csv", "other.csv"] {
            fs::write(dir.join(name), &data).unwrap();
        }
        let before = Before::look(&dir, &undo, "echo > data.csv; ./other").unwrap();
        for name in ["data.csv", "other.csv"] {
            // This writes into the file that is there.
            fs::write(dir.join(name), "\n").unwrap();
        }
        let done = before.after(&mut undo);
        assert_eq!(done.said, "[changed 2: data.csv, other.csv]\n[undo can't bring back 1: other.csv]");
        assert_eq!(done.lost, [dir.canonicalize().unwrap().join("other.csv")]);
        undo.pop().unwrap();
        assert!(fs::read(dir.join("data.csv")).unwrap() == data);
        // shortcut: this one is lost. Copy all if disks get faster.
        assert_eq!(fs::read(dir.join("other.csv")).unwrap(), b"\n");
        fs::remove_dir_all(base).unwrap();
    }

    /// Files on a stick get no second name, and big ones no copy either.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_was_moved_on_another_disk_comes_back() {
        let id = crate::sys::new_id();
        let (dir, home) = (PathBuf::from(format!("/dev/shm/sahayak-keep-{id}")), std::env::temp_dir().join(id));
        let mut undo = Undo::new(home.join("undo"));
        let at = |name: &str| dir.join(name);
        if fs::create_dir_all(at("old")).is_err() {
            eprintln!("skipped: no second disk here");
            return;
        }
        for (name, more) in [("a.mp4", 1), ("b.mp4", 2), ("old/c.mp4", 3)] {
            File::create(at(name)).unwrap().set_len(ROOM + more).unwrap();
        }
        fs::write(at("small"), "s").unwrap();
        let before = Before::look(&dir, &undo, "").unwrap();
        assert!(!before.complete);
        fs::create_dir(at("videos")).unwrap();
        for name in ["a.mp4", "b.mp4", "small"] {
            fs::rename(at(name), at("videos").join(name)).unwrap();
        }
        fs::rename(at("old/c.mp4"), at("d.mp4")).unwrap();
        fs::remove_dir(at("old")).unwrap();
        let done = before.after(&mut undo);
        assert!(done.lost.is_empty(), "{}", done.said);
        assert_eq!((done.moved.len(), &done.moved[&at("a.mp4")]), (4, &at("videos/a.mp4")));
        let said = undo.pop().unwrap();
        assert!(!said.contains("couldn't") && undo.pop().is_none(), "{said}");
        for (name, size) in [("a.mp4", ROOM + 1), ("b.mp4", ROOM + 2), ("old/c.mp4", ROOM + 3), ("small", 1)] {
            assert_eq!(fs::metadata(at(name)).unwrap().len(), size, "{name}");
        }
        assert!(!at("videos").exists() && !at("d.mp4").exists());

        // Here the new file is all there is of the old one, so it stays. `cp` leaves out the zeros, because
        // there isn't much room here in a container.
        for how in ["cp a.mp4 more && printf x >> more && rm a.mp4", "cp old/c.mp4 c.bak && printf x >> old/c.mp4"] {
            let before = Before::look(&dir, &undo, "").unwrap();
            assert!(std::process::Command::new("sh").args(["-c", how]).current_dir(&dir).status().unwrap().success());
            let done = before.after(&mut undo);
            assert!(!done.lost.is_empty() && done.moved.is_empty(), "{how}");
            undo.pop();
        }
        assert_eq!(fs::metadata(at("more")).unwrap().len(), ROOM + 2);
        assert_eq!(fs::metadata(at("c.bak")).unwrap().len(), ROOM + 3);
        for d in [dir, home] {
            fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn says_what_matters() {
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, mut undo) = (base.join("work"), Undo::new(base.join("undo")));
        fs::create_dir_all(dir.join(".git/refs")).unwrap();
        fs::write(dir.join(".git/index"), "1").unwrap();
        File::create(dir.join("film.iso")).unwrap().set_len(BIG + 1).unwrap();
        let before = Before::look(&dir, &undo, "").unwrap();
        for name in [".git/index", ".git/refs/new", "code.rs"] {
            fs::write(dir.join(name), "22").unwrap();
        }
        assert_eq!(before.after(&mut undo).said, "[changed 1: .git/]\n[new 2: .git/, code.rs]");
        let before = Before::look(&dir, &undo, "").unwrap();
        fs::remove_file(dir.join("film.iso")).unwrap();
        let said = before.after(&mut undo).said;
        assert!(said.starts_with("[removed 1: film.iso]\n[kept for undo, so the disk has no more room yet."), "{said}");
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_and_permissions_come_back_as_they_were() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, mut undo) = (base.join("work"), Undo::new(base.join("undo")));
        fs::create_dir_all(dir.join("closed")).unwrap();
        fs::write(dir.join("closed/a"), "a").unwrap();
        fs::write(dir.join("b"), "b").unwrap();
        symlink("b", dir.join("link")).unwrap();
        fs::set_permissions(dir.join("closed"), fs::Permissions::from_mode(0o700)).unwrap();
        let before = Before::look(&dir, &undo, "").unwrap();
        fs::remove_dir_all(dir.join("closed")).unwrap();
        fs::remove_file(dir.join("link")).unwrap();
        // The old b must not end up in what the new link points to.
        fs::write(dir.join("other"), "other").unwrap();
        fs::remove_file(dir.join("b")).unwrap();
        symlink("other", dir.join("b")).unwrap();
        before.after(&mut undo);
        undo.pop().unwrap();
        assert_eq!(fs::metadata(dir.join("closed")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::read_link(dir.join("link")).unwrap(), Path::new("b"));
        assert!(!dir.join("b").is_symlink());
        assert_eq!(fs::read_to_string(dir.join("link")).unwrap(), "b");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn some_of_it_can_be_undone() {
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, mut undo) = (base.join("work"), Undo::new(base.join("undo")));
        fs::create_dir_all(dir.join("src")).unwrap();
        for name in ["a", "b", "src/c"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let before = Before::look(&dir, &undo, "").unwrap();
        fs::remove_file(dir.join("a")).unwrap();
        fs::remove_file(dir.join("b")).unwrap();
        fs::remove_dir_all(dir.join("src")).unwrap();
        before.after(&mut undo);
        assert!(undo.pop_only(|_| false).is_none());
        let done = undo.pop_only(|p| p.ends_with("a") || p.ends_with("src") || p.ends_with("c")).unwrap();
        assert!(done.matches("restored").count() == 3 && !dir.join("b").exists(), "{done}");
        assert_eq!(fs::read_to_string(dir.join("src/c")).unwrap(), "src/c");
        // The rest is still one step.
        undo.pop().unwrap();
        assert!(dir.join("b").exists() && undo.pop().is_none());
        fs::remove_dir_all(base).unwrap();
    }

    /// Undo works outside the sandbox, so no command may lead it to other files.
    #[cfg(unix)]
    #[test]
    fn undo_does_not_follow_links() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("sahayak-keep-{}", crate::sys::new_id()));
        let (dir, other, mut undo) = (base.join("work"), base.join("other"), Undo::new(base.join("undo")));
        for d in [&dir.join("a"), &other] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(dir.join("a/key"), "from the command").unwrap();
        fs::write(other.join("key"), "mine").unwrap();
        fs::write(other.join("new"), "mine").unwrap();
        // It puts a link in the place of the folder. That one is seen, and taken back first.
        let before = Before::look(&dir, &undo, "").unwrap();
        fs::remove_dir_all(dir.join("a")).unwrap();
        symlink(&other, dir.join("a")).unwrap();
        before.after(&mut undo);
        undo.pop().unwrap();
        assert_eq!(fs::read_to_string(dir.join("a/key")).unwrap(), "from the command");
        // A program in the background does it later, when nobody looks.
        let before = Before::look(&dir, &undo, "").unwrap();
        fs::remove_file(dir.join("a/key")).unwrap();
        fs::write(dir.join("a/new"), "1").unwrap();
        before.after(&mut undo);
        fs::remove_dir_all(dir.join("a")).unwrap();
        symlink(&other, dir.join("a")).unwrap();
        assert_eq!(undo.pop().unwrap().matches("its folder is a link now").count(), 2);
        assert_eq!(fs::read_to_string(other.join("key")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(other.join("new")).unwrap(), "mine");
        fs::remove_dir_all(base).unwrap();
    }
}
