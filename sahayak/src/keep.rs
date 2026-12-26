//! Sees what a command changed in the folder, and keeps what it removed. Small models delete the
//! wrong files now and then, and a command that prints nothing doesn't tell them.
//!
//! Before the command, every file gets a second name next to Sahayak's own records: a hard link,
//! which takes no space and hardly any time. What the command deletes or replaces lives on under
//! that name, and everything else loses it again. Small files are copied instead, because writing
//! into a file changes all of its names.

use crate::files::{Undo, Was};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A folder with more than this is left alone. Looking at it takes too long.
const MANY: usize = 20_000;
/// Only a folder with less than this gets copies of its small files.
const FEW: usize = 2_000;
const SMALL: u64 = 256 << 10;
/// All copies together.
const ROOM: u64 = 50 << 20;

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

/// Tells whether a file is still the same: its number, size, time and permissions. Those of a
/// folder change with every file in it, so only the permissions count there.
type State = (u64, u64, Option<SystemTime>, u32);

fn state(m: &Metadata) -> State {
    #[cfg(unix)]
    let (number, mode) = {
        use std::os::unix::fs::MetadataExt;
        (m.ino(), m.mode())
    };
    #[cfg(not(unix))]
    let (number, mode) = (0, u32::from(m.permissions().readonly()));
    if m.is_dir() { (0, 0, None, mode) } else { (number, m.len(), m.modified().ok(), mode) }
}

/// Everything in a folder, and whether all of it could be seen. `None` if it is too much.
fn walk(folder: &Path) -> Option<(BTreeMap<PathBuf, Metadata>, bool)> {
    let own = crate::sys::home();
    let (mut found, mut complete, mut open) = (BTreeMap::new(), true, vec![folder.to_path_buf()]);
    while let Some(dir) = open.pop() {
        let Ok(list) = fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        for entry in list.flatten().filter(|e| e.path() != own) {
            let Ok(meta) = entry.metadata() else {
                complete = false;
                continue;
            };
            if meta.is_dir() {
                open.push(entry.path());
            }
            found.insert(entry.path(), meta);
            if found.len() > MANY {
                return None;
            }
        }
    }
    Some((found, complete))
}

impl Before {
    pub fn look(folder: &Path, undo: &Undo) -> Option<Self> {
        let (found, mut complete) = walk(folder)?;
        let place = undo.place()?;
        let (few, mut room) = (found.len() < FEW, ROOM);
        let mut all = BTreeMap::new();
        for (i, (path, meta)) in found.into_iter().enumerate() {
            let to = place.join(i.to_string());
            let mut copy = || {
                let done = meta.is_file() && meta.len() <= room && fs::copy(&path, &to).is_ok();
                if done {
                    room -= meta.len();
                    // It should come back as old as it was.
                    let _ = meta.modified().and_then(|t| File::open(&to)?.set_modified(t));
                }
                done
            };
            let small = few && meta.len() <= SMALL;
            let was = if meta.is_dir() {
                Some(Was::Folder(meta.permissions()))
            } else if small && copy() || fs::hard_link(&path, &to).is_ok() || copy() {
                Some(Was::File(to))
            } else {
                // A socket or a pipe holds nothing.
                complete &= !meta.is_file() && !meta.is_symlink();
                None
            };
            all.insert(path, (state(&meta), was));
        }
        Some(Self { folder: folder.to_path_buf(), place, all, complete })
    }

    /// Says what is different now. All of it can then be undone in one step.
    pub fn after(mut self, undo: &mut Undo) -> String {
        let (mut removed, mut changed, mut step) = (vec![], vec![], vec![]);
        let new = walk(&self.folder).map(|(found, _)| found).unwrap_or_default();
        let new: Vec<PathBuf> = new.into_keys().filter(|p| !self.all.contains_key(p)).collect();
        for (path, (before, was)) in std::mem::take(&mut self.all) {
            let now = fs::symlink_metadata(&path).ok().map(|m| state(&m));
            if now == Some(before) {
                continue;
            }
            if now.is_none() { &mut removed } else { &mut changed }.push(path.clone());
            // If the command wrote into the file itself, its second name shows the same.
            let same = |kept: &Path| now.is_some() && fs::symlink_metadata(kept).ok().map(|m| state(&m)) == now;
            if let Some(was) = was.filter(|w| !matches!(w, Was::File(kept) if same(kept))) {
                step.push((path, was));
            }
        }
        let said: Vec<String> = [("removed", &removed), ("changed", &changed), ("new", &new)]
            .into_iter()
            .filter(|(_, paths)| !paths.is_empty())
            .map(|(what, paths)| self.list(what, paths))
            .collect();
        step.extend(new.into_iter().map(|p| (p, Was::Nothing)));
        undo.push(step);
        said.join("\n")
    }

    /// "[removed 13: a.out, build/ and 11 more]". A folder stands for everything in it.
    fn list(&self, what: &str, paths: &[PathBuf]) -> String {
        const SHOWN: usize = 12;
        let mut names: Vec<String> = Vec::new();
        let mut folder: Option<&Path> = None;
        for (i, p) in paths.iter().enumerate() {
            if folder.is_some_and(|f| p.starts_with(f)) {
                continue;
            }
            // What was removed can't be asked any more, but what was in it comes right after it.
            let is_folder = p.is_dir() || paths.get(i + 1).is_some_and(|next| next.starts_with(p));
            folder = is_folder.then_some(p);
            let name = p.strip_prefix(&self.folder).unwrap_or(p).display();
            names.push(format!("{name}{}", if is_folder { "/" } else { "" }));
        }
        let more = names.len().saturating_sub(SHOWN);
        let list = names[..names.len().min(SHOWN)].join(", ");
        format!("[{what} {}: {list}{}]", names.len(), if more > 0 { format!(" and {more} more") } else { String::new() })
    }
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

        let before = Before::look(&dir, &undo).unwrap();
        assert!(before.complete);
        assert_eq!(before.after(&mut undo), "");
        assert!(undo.pop().is_none());

        let before = Before::look(&dir, &undo).unwrap();
        fs::remove_dir_all(at("sub")).unwrap();
        fs::remove_file(at("big.bin")).unwrap();
        fs::rename(at("b.txt"), at("e.txt")).unwrap();
        fs::write(at("a.txt"), "new").unwrap();
        fs::create_dir(at("out")).unwrap();
        fs::write(at("out/f.txt"), "f").unwrap();
        let said = before.after(&mut undo);
        assert_eq!(said, "[removed 3: b.txt, big.bin, sub/]\n[changed 1: a.txt]\n[new 2: e.txt, out/]");
        let done = undo.pop().unwrap();
        assert!(!done.contains("couldn't"), "{done}");
        for name in ["a.txt", "b.txt", "sub/c.txt", "sub/deep/d.txt"] {
            assert_eq!(text(name).as_deref(), Some(name));
        }
        assert_eq!(fs::metadata(at("big.bin")).unwrap().len(), SMALL + 1);
        assert!(!at("e.txt").exists() && !at("out").exists());
        assert!(undo.pop().is_none());

        // Refused after all: nothing is left over, and nothing is lost.
        drop(Before::look(&dir, &undo));
        assert_eq!(text("a.txt").as_deref(), Some("a.txt"));
        // Only what was there before the undo is still kept: the two new files and the changed one.
        assert_eq!(fs::read_dir(base.join("undo")).unwrap().count(), 3);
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
        let before = Before::look(&dir, &undo).unwrap();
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
}
