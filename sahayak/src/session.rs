//! One folder per conversation: messages, receipts, full outputs and old file versions.

use crate::msg::Msg;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Older conversations are removed, so the disk never fills up. Those of scripts are counted by
/// themselves, or a job that runs every few minutes would push out the others.
const KEEP: usize = 100;
/// So many conversations can still be undone.
const KEEP_DELETED: usize = 10;

pub struct Session {
    pub dir: PathBuf,
}

impl Session {
    pub fn start(home: &Path, cwd: &Path, script: bool) -> Result<Self, String> {
        let dir = home.join("sessions").join(crate::sys::new_id());
        crate::config::save_json(&dir.join("meta.json"), &json!({"cwd": cwd, "script": script}))?;
        // From now on it is suspicious if this file is missing.
        std::fs::write(dir.join("receipts.jsonl"), "").map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            // Outputs can hold private things, so other users of the computer can't read them.
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700));
        }
        // Starting without saying anything must not push out real conversations either.
        let real = |d: &PathBuf| d.join("chat.jsonl").exists() && meta(d)["script"] != json!(true);
        let (talks, others): (Vec<_>, Vec<_>) = list(home).into_iter().partition(real);
        // What was deleted would otherwise fill the disk for months.
        for old in talks.iter().skip(KEEP_DELETED).chain(others.iter().skip(KEEP_DELETED)) {
            let _ = std::fs::remove_dir_all(old.join("undo"));
        }
        for old in talks.into_iter().skip(KEEP).chain(others.into_iter().skip(KEEP)) {
            let _ = std::fs::remove_dir_all(old);
        }
        Ok(Self { dir })
    }

    /// The folder of a swarm agent, inside its parent's.
    pub fn child(&self, n: usize) -> Self {
        let dir = self.dir.join(format!("agent{n}-{}", crate::sys::new_id()));
        let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join("receipts.jsonl"), ""));
        Self { dir }
    }

    /// The most recent conversation held in this folder.
    pub fn last(home: &Path, cwd: &Path) -> Option<Self> {
        list(home).into_iter().find(|d| meta(d)["cwd"] == json!(cwd) && d.join("chat.jsonl").exists()).map(|dir| Self { dir })
    }

    pub fn save(&self, m: &Msg) {
        if let Ok(line) = serde_json::to_string(m)
            && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("chat.jsonl"))
        {
            let _ = writeln!(f, "{line}");
        }
    }

    /// What was said before is kept in the file, but the conversation goes on without it.
    pub fn cut(&self) {
        self.save(&Msg::System { text: String::new() });
    }

    pub fn load(&self) -> Vec<Msg> {
        let text = std::fs::read_to_string(self.dir.join("chat.jsonl")).unwrap_or_default();
        let mut all: Vec<Msg> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let from = all.iter().rposition(|m| matches!(m, Msg::System { .. })).map_or(0, |i| i + 1);
        all.split_off(from)
    }
}

fn meta(dir: &Path) -> Value {
    std::fs::read_to_string(dir.join("meta.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Every conversation, newest first. Folder names start with the time.
pub fn list(home: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(home.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("meta.json").exists())
        .collect();
    all.sort();
    all.reverse();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_last_conversation_of_a_folder() {
        let home = std::env::temp_dir().join(format!("sahayak-ses-{}", crate::sys::new_id()));
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let first = Session::start(&home, a, false).unwrap();
        first.save(&Msg::User { text: "hi".into(), skip: 0, pictures: vec![] });
        first.cut();
        first.save(&Msg::User { text: "hello".into(), skip: 0, pictures: vec![] });
        let _empty = Session::start(&home, a, false).unwrap();
        let other = Session::start(&home, b, false).unwrap();
        other.save(&Msg::User { text: "yo".into(), skip: 0, pictures: vec![] });
        let got = Session::last(&home, a).unwrap();
        assert_eq!(got.dir, first.dir, "skips the empty one and the other folder");
        assert_eq!(got.load(), vec![Msg::User { text: "hello".into(), skip: 0, pictures: vec![] }]);
        assert!(Session::last(&home, Path::new("/c")).is_none());
        for _ in 0..KEEP + 5 {
            Session::start(&home, a, true).unwrap().save(&Msg::User { text: "cron".into(), skip: 0, pictures: vec![] });
        }
        assert!(first.dir.exists() && other.dir.exists(), "scripts don't push out what a person said");
        assert_eq!(list(&home).len(), KEEP + 2);
        std::fs::remove_dir_all(home).unwrap();
    }
}
