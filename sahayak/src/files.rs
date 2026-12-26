//! File tools. Every change keeps the previous version, so it can be undone.

use crate::cancel::Cancel;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Turns what the model wrote into a real path. Relative paths start at the working folder.
pub fn resolve(cwd: &Path, raw: &str) -> PathBuf {
    let raw = raw.trim().trim_matches(['"', '\'', '`']);
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    let p = match raw.strip_prefix('~') {
        Some("") => crate::sys::user_home(),
        Some(rest) if rest.starts_with(['/', '\\']) => crate::sys::user_home().join(&rest[1..]),
        _ => cwd.join(raw),
    };
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Where a path really leads once links are followed, also if the file doesn't exist yet.
/// `None` if a link on the way leads nowhere, because writing would create what it points to.
pub fn real(path: &Path) -> Option<PathBuf> {
    let mut probe = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = probe.canonicalize() {
            return Some(rest.iter().rev().fold(real, |p, part| p.join(part)));
        }
        if probe.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return None;
        }
        rest.push(probe.file_name()?);
        probe = probe.parent()?;
    }
}

/// Whether a path is inside the working folder once links are followed.
pub fn inside(cwd: &Path, path: &Path) -> bool {
    let root = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    real(path).is_some_and(|p| p.starts_with(&root))
}

/// Places in the home folder that hold passwords, keys or browsing history.
const PRIVATE: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".netrc", ".pgpass", ".git-credentials", ".npmrc", ".pypirc",
    ".password-store", ".Xauthority", ".mozilla", ".config/mozilla", ".thunderbird", ".config/gcloud", ".config/gh",
    ".config/google-chrome", ".config/chromium", ".config/BraveSoftware", ".config/microsoft-edge", ".config/vivaldi",
    ".var/app", ".local/share/keyrings", ".local/share/kwalletd", ".bash_history", ".zsh_history",
    ".local/share/fish/fish_history",
];

/// The private places, also under the names they really have if they are links.
pub fn private_places() -> &'static [PathBuf] {
    static PLACES: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    PLACES.get_or_init(|| {
        let home = crate::sys::user_home();
        let named = PRIVATE.iter().map(|p| home.join(p)).chain([crate::sys::home()]);
        let mut all: Vec<PathBuf> = named.flat_map(|p| [p.canonicalize().unwrap_or_else(|_| p.clone()), p]).collect();
        all.sort();
        all.dedup();
        all
    })
}

/// Whether a file usually holds passwords or keys, by its place, its name, or what it links to.
pub fn is_private(path: &Path) -> bool {
    let private = |p: &Path| {
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let sample = [".example", ".sample", ".template"].iter().any(|e| name.ends_with(e));
        (name == ".env" || name.starts_with(".env.")) && !sample
            || ["id_rsa", "id_ed25519", "id_ecdsa", "credentials.json", "shadow", "logins.json"].contains(&name.as_str())
            || [".pem", ".key", ".p12", ".pfx", ".kdbx", ".keystore"].iter().any(|e| name.ends_with(e))
            || p.components().any(|c| matches!(c.as_os_str().to_str(), Some(".ssh" | ".gnupg" | ".aws")))
            || private_places().iter().any(|place| p.starts_with(place)) && !p.starts_with(crate::sys::home().join("skills"))
    };
    private(path) || real(path).is_some_and(|p| private(&p))
}

/// Files above this are for programs that don't load them whole.
const LARGE: u64 = 20 * 1024 * 1024;

pub fn read_text(path: &Path) -> Result<String, String> {
    let show = path.display();
    let fail = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => not_found(path),
        _ => format!("can't read {show}: {e}"),
    };
    let meta = std::fs::metadata(path).map_err(fail)?;
    if meta.is_dir() {
        return Err(format!("{show} is a folder. To list it, run: ls -la"));
    }
    if !meta.is_file() {
        return Err(format!("{show} is a device or a pipe, not a file"));
    }
    if meta.len() > LARGE {
        return Err(format!("{show} has {} MB. Use grep, head or tail on it.", meta.len() >> 20));
    }
    let bytes = std::fs::read(path).map_err(fail)?;
    if bytes.starts_with(&[0xff, 0xfe]) {
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
        return Ok(String::from_utf16_lossy(&units));
    }
    if bytes.iter().take(4096).any(|b| *b == 0) {
        return Err(format!("{show} is not a text file ({} bytes). Use a command that understands its format.", bytes.len()));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Says what is missing and what is close to it, because small models misspell paths.
fn not_found(path: &Path) -> String {
    let want = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let Some(dir) = path.parent().filter(|d| d.is_dir()) else {
        return format!("there is no folder {}", path.parent().unwrap_or(path).display());
    };
    let stem = want.split('.').next().unwrap_or("").to_string();
    let near: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            let n = n.to_lowercase();
            stem.len() > 2 && (n.contains(&stem) || stem.contains(n.split('.').next().unwrap_or("?")))
        })
        .take(5)
        .collect();
    let mut s = format!("{} does not exist", path.display());
    if !near.is_empty() {
        let _ = write!(s, ". Similar files there: {}", near.join(", "));
    }
    s
}

/// What was at a path before something changed it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Was {
    Nothing,
    /// With these permissions.
    Folder(u32),
    /// Its old version is here now.
    File(PathBuf),
}

/// Old versions of changed files, step by step, newest last. The list lies next to them, so
/// everything can still be undone after this process has ended.
#[derive(Debug)]
pub struct Undo {
    dir: PathBuf,
    log: Vec<Vec<(PathBuf, Was)>>,
}

impl Undo {
    pub fn new(dir: PathBuf) -> Self {
        let log = std::fs::read(dir.join("log.json")).ok().and_then(|t| serde_json::from_slice(&t).ok());
        Self { dir, log: log.unwrap_or_default() }
    }

    fn note(&self) {
        let _ = crate::config::save_json(&self.dir.join("log.json"), &self.log);
    }

    pub fn steps(&self) -> usize {
        self.log.len()
    }

    fn keep(&mut self, path: &Path) -> Result<(), String> {
        // Behind a link, it is the file it points to that changes.
        let real = real(path).unwrap_or_else(|| path.to_path_buf());
        let was = if real.exists() { Was::File(self.save(&real)?) } else { Was::Nothing };
        self.log.push(vec![(real, was)]);
        self.note();
        Ok(())
    }

    /// Gives a file a second name. Whoever changes it afterwards has to put another in its place.
    fn save(&self, path: &Path) -> Result<PathBuf, String> {
        let fail = |e| format!("can't back up {}: {e}", path.display());
        std::fs::create_dir_all(&self.dir).map_err(fail)?;
        let to = self.dir.join(crate::sys::new_id());
        std::fs::hard_link(path, &to).or_else(|_| std::fs::copy(path, &to).map(|_| ())).map_err(fail)?;
        Ok(to)
    }

    /// An empty folder for what may change next.
    pub fn place(&self) -> Option<PathBuf> {
        let place = self.dir.join(crate::sys::new_id());
        std::fs::create_dir_all(&place).ok().map(|()| place)
    }

    /// Adds everything that one command changed.
    pub fn push(&mut self, mut step: Vec<(PathBuf, Was)>) {
        for (_, was) in &mut step {
            if let Was::File(kept) = was {
                let to = self.dir.join(crate::sys::new_id());
                if std::fs::rename(&kept, &to).is_ok() {
                    *kept = to;
                }
            }
        }
        if !step.is_empty() {
            self.log.push(step);
            self.note();
        }
    }

    /// Takes over what a helper changed, so that this can be undone too.
    pub fn adopt(&mut self, helper: Undo) {
        self.log.extend(helper.log);
        self.note();
    }

    /// Takes the last step back. Returns what was done.
    pub fn pop(&mut self) -> Option<String> {
        let mut step = self.log.pop()?;
        // New files go before the folder they are in, and folders come back before their files.
        step.sort_by(|(a, x), (b, y)| match (x, y) {
            (Was::Nothing, Was::Nothing) => b.cmp(a),
            _ => {
                let rank = |w: &Was| (!matches!(w, Was::Nothing), matches!(w, Was::File(_)));
                rank(x).cmp(&rank(y)).then_with(|| a.cmp(b))
            }
        });
        let (mut done, mut left, mut said) = (Vec::new(), Vec::new(), Vec::new());
        for (path, was) in &step {
            match self.put_back(path, was) {
                Ok(d) => done.push(d),
                Err(e) => {
                    said.push(format!("couldn't undo {}: {e}", path.display()));
                    left.push((path.clone(), was.clone()));
                }
            }
        }
        #[cfg(unix)]
        for (path, was) in &step {
            use std::os::unix::fs::PermissionsExt;
            // Only now, or its files could not be put into a folder that is read-only.
            if let Was::Folder(mode) = was {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode));
            }
        }
        if !left.is_empty() {
            self.log.push(left);
        }
        self.note();
        let more = done.len().saturating_sub(10);
        done.truncate(10);
        said.extend(done);
        if more > 0 {
            said.push(format!("and {more} more"));
        }
        Some(said.join("\n"))
    }

    fn put_back(&self, path: &Path, was: &Was) -> Result<String, String> {
        let why = |e: std::io::Error| e.to_string();
        // A command may have put a link in the place of a folder. Behind it are other files.
        let parent = path.parent().unwrap_or(path);
        if real(parent).as_deref() != Some(parent) {
            return Err("its folder is a link now".into());
        }
        let there = std::fs::symlink_metadata(path).ok();
        let folder = there.as_ref().is_some_and(std::fs::Metadata::is_dir);
        match was {
            Was::Nothing if there.is_none() => return Ok(format!("already gone: {}", path.display())),
            Was::Folder(_) if folder => return Ok(format!("restored {}", path.display())),
            // With something in it that came later, it stays.
            _ if folder => std::fs::remove_dir(path).map_err(why)?,
            _ => {}
        }
        // The user may have worked on it since, so what is there now is kept too.
        let now = there.filter(|_| !folder).map(|_| self.save(path)).transpose()?;
        if now.is_some() {
            std::fs::remove_file(path).map_err(why)?;
        }
        let done = match was {
            Was::Nothing => "removed",
            Was::Folder(_) => {
                std::fs::create_dir_all(path).map_err(why)?;
                "restored"
            }
            Was::File(old) => {
                std::fs::create_dir_all(parent).map_err(why)?;
                // This brings back everything about it. Another disk needs a copy.
                std::fs::rename(old, path).or_else(|_| std::fs::copy(old, path).map(|_| ())).map_err(why)?;
                "restored"
            }
        };
        let kept = now.map_or_else(String::new, |n| format!(" (what was there is kept in {})", n.display()));
        Ok(format!("{done} {}{kept}", path.display()))
    }
}

/// Writes through a temporary file, so a crash never leaves a half-written one.
fn put(path: &Path, content: &[u8]) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("can't write {}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    // Follow a link so the file it points to is replaced, not the link itself.
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let tmp = real.with_file_name(format!(".{}.sahayak", crate::sys::new_id()));
    std::fs::write(&tmp, content).map_err(fail)?;
    if let Ok(meta) = std::fs::metadata(&real) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, &real).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fail(e)
    })
}

/// The model is never shown keys, nor letters in an old encoding, but a stand-in for them. If it
/// writes that back, the real ones are gone.
fn keeps_what_was_hidden(new: &str, old: &[u8]) -> Result<(), String> {
    let had = |s: &str| old.windows(s.len()).any(|w| w == s.as_bytes());
    match ["[secret hidden]", "[private key hidden]", "\u{fffd}"].iter().find(|s| new.contains(**s) && !had(s)) {
        Some(s) => Err(format!(
            "\"{s}\" stands for something real that was not shown to you, so writing this would destroy it. Use edit to change only the part you mean, or a command such as cp."
        )),
        None => Ok(()),
    }
}

pub fn write(path: &Path, content: &str, undo: &mut Undo) -> Result<String, String> {
    if path.is_dir() {
        return Err(format!("{} is a folder", path.display()));
    }
    let existed = path.exists();
    let old = if existed { std::fs::read(path).map_err(|e| e.to_string())? } else { vec![] };
    if existed && old == content.as_bytes() {
        return Ok(format!("{} already has exactly this content", path.display()));
    }
    keeps_what_was_hidden(content, &old)?;
    undo.keep(path)?;
    put(path, content.as_bytes())?;
    Ok(format!("{} {} ({} lines)", if existed { "Replaced" } else { "Created" }, path.display(), content.lines().count()))
}

/// `line` says which one is meant if the text occurs more than once.
pub fn edit(path: &Path, old: &str, new: &str, line: Option<u64>, undo: &mut Undo) -> Result<String, String> {
    let text = read_text(path)?;
    if old.is_empty() {
        return Err("\"old\" is empty. Give the exact text to replace, or use write.".into());
    }
    if std::fs::read(path).is_ok_and(|raw| raw != text.as_bytes()) {
        return Err(format!("{} is not written in UTF-8, so changing it here would damage it. Use a command.", path.display()));
    }
    // Windows line ends are put back at the end, which only works if every line has them.
    keeps_what_was_hidden(new, text.as_bytes())?;
    let ends = text.matches("\r\n").count();
    let crlf = ends > 0 && ends == text.matches('\n').count();
    let flat = if crlf { text.replace("\r\n", "\n") } else { text };
    let (old, new) = (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
    if old == new {
        return Err("\"old\" and \"new\" are the same, so nothing would change.".into());
    }
    let number = |i: usize| flat[..i].matches('\n').count() + 1;
    let mut at: Vec<usize> = flat.match_indices(&old).map(|(i, _)| i).collect();
    if at.len() > 1 {
        let here: Vec<usize> = at.iter().copied().filter(|i| line == Some(number(*i) as u64)).collect();
        // "port = 80" doesn't mean the end of "old_port = 80".
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
        let splits = |i: usize| {
            word(flat[..i].chars().next_back()) && word(old.chars().next())
                || word(flat[i + old.len()..].chars().next()) && word(old.chars().next_back())
        };
        let whole: Vec<usize> = at.iter().copied().filter(|i| !splits(*i)).collect();
        at = [here, whole].into_iter().find(|v| v.len() == 1).unwrap_or(at);
    }
    let (start, end, new) = match at.as_slice() {
        [i] => (*i, i + old.len(), new),
        [] => loose_match(&flat, &old, &new).ok_or_else(|| no_match(&flat, &old, path))?,
        many => {
            let row = |n: usize| crate::text::one_line(flat.lines().nth(n - 1).unwrap_or(""), 120);
            let lines: Vec<String> = many.iter().take(6).map(|i| number(*i)).map(|n| format!("{n}: {}", row(n))).collect();
            return Err(format!(
                "that text occurs {} times. Say which one is meant with \"line\":\n{}",
                many.len(),
                lines.join("\n")
            ));
        }
    };
    let mut out = format!("{}{}{}", &flat[..start], new, &flat[end..]);
    let line = number(start);
    if crlf {
        out = out.replace('\n', "\r\n");
    }
    undo.keep(path)?;
    put(path, out.as_bytes())?;
    Ok(format!(
        "Changed {} at line {line}: {} line(s) became {}",
        path.display(),
        flat[start..end].lines().count(),
        new.lines().count()
    ))
}

/// Matches whole lines while ignoring indentation, then keeps the file's own indentation.
fn loose_match(text: &str, old: &str, new: &str) -> Option<(usize, usize, String)> {
    let want: Vec<&str> = old.trim_matches('\n').lines().map(str::trim).collect();
    if want.iter().all(|l| l.is_empty()) {
        return None;
    }
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let lines: Vec<&str> = text.split('\n').collect();
    let mut hits = (0..lines.len().saturating_sub(want.len() - 1))
        .filter(|i| want.iter().enumerate().all(|(k, w)| lines[i + k].trim() == *w));
    let (i, None) = (hits.next()?, hits.next()) else {
        return None;
    };
    let indent = |l: &str| l.len() - l.trim_start().len();
    let first_old = old.trim_matches('\n').lines().next().unwrap_or("");
    let have = &lines[i][..indent(lines[i])];
    let gave = &first_old[..indent(first_old)];
    let fixed: Vec<String> = new
        .trim_matches('\n')
        .lines()
        .map(|l| match l.strip_prefix(gave) {
            Some(rest) if !l.trim().is_empty() => format!("{have}{rest}"),
            _ => l.to_string(),
        })
        .collect();
    let last = i + want.len() - 1;
    Some((starts[i], starts[last] + lines[last].len(), fixed.join("\n")))
}

fn no_match(text: &str, old: &str, path: &Path) -> String {
    let probe = old.lines().map(str::trim).find(|l| l.len() > 3).unwrap_or(old.trim());
    let words = crate::text::keywords(probe);
    let best = text
        .lines()
        .enumerate()
        .map(|(i, l)| {
            let have = crate::text::keywords(l);
            (words.iter().filter(|w| have.contains(w)).count(), i, l)
        })
        .max_by_key(|(n, i, _)| (*n, std::cmp::Reverse(*i)))
        .filter(|(n, ..)| *n > 0);
    match best {
        Some((_, i, l)) => {
            format!("that text is not in {}. The closest line is {}: {}", path.display(), i + 1, crate::text::one_line(l, 160))
        }
        None => format!("that text is not in {}. Read the file first.", path.display()),
    }
}

/// Folders full of files nobody wrote. They are looked into only when asked for by name.
const SKIP: &[&str] = &[".git", "node_modules", "target", ".venv", "venv", "__pycache__", ".cache", "dist", ".idea"];

/// Lists files, or finds lines that contain `text`. It can take a while, so it runs in its own
/// thread and watches `cancel`.
pub fn find(root: &Path, text: Option<&str>, name: Option<&str>, max: usize, cancel: &Cancel) -> Result<String, String> {
    let what = if text.is_some() { "matching lines" } else { "entries" };
    let (mut out, mut total) = (Vec::new(), 0);
    if root.is_file() {
        let Some(t) = text else {
            return Ok(root.display().to_string());
        };
        total = search_file(root, "", t, max, &mut out).map_err(|why| format!("{} was not searched: {why}", root.display()))?;
        return Ok(finish(&out, total, what));
    }
    if !root.is_dir() {
        return Err(not_found(root));
    }
    let mut w = Walk {
        root,
        deep: text.is_some() || name.is_some(),
        cancel,
        until: Instant::now() + Duration::from_secs(60),
        files: Vec::new(),
        skipped: BTreeMap::new(),
        cut: false,
    };
    w.go(root, 0);
    let mut files = std::mem::take(&mut w.files);
    files.sort();
    let names = name.map(|n| braces(n.trim_start_matches("./")));
    let wanted = |rel: &str| {
        let base = rel.trim_end_matches('/').rsplit('/').next().unwrap_or(rel);
        names.as_ref().is_none_or(|all| {
            all.iter().any(|n| {
                if n.contains(['*', '?']) {
                    crate::text::glob(n, rel) || crate::text::glob(n, base)
                } else {
                    rel.to_lowercase().contains(&n.to_lowercase())
                }
            })
        })
    };
    for rel in files.iter().filter(|r| wanted(r)) {
        if let Some(t) = text {
            if w.over() {
                break;
            }
            match search_file(&root.join(rel), rel, t, max, &mut out) {
                Ok(n) => total += n,
                Err(why) => w.skip(why),
            }
        } else {
            total += 1;
            if out.len() < max {
                out.push(rel.clone());
            }
        }
    }
    let mut s = finish(&out, total, what);
    // Small models give a name as `text`, and take "no matching lines" for "no such files".
    if let Some(t) = text.filter(|_| total == 0) {
        let t = t.trim_matches('*').to_lowercase();
        let named: Vec<&str> = files.iter().filter(|f| f.to_lowercase().contains(&t)).map(String::as_str).collect();
        if !named.is_empty() {
            let _ = write!(s, "\n[but {} names contain it: {}]", named.len(), named[..named.len().min(20)].join(", "));
        }
    }
    if !w.skipped.is_empty() {
        let list: Vec<String> = w.skipped.iter().map(|(what, n)| format!("{n} {what}")).collect();
        let _ = write!(s, "\n[not searched: {}]", list.join(", "));
    }
    if w.cut {
        s.push_str("\n[stopped before everything was searched. Give a smaller folder.]");
    }
    Ok(s)
}

/// "*.{txt,md}" means "*.txt" or "*.md".
pub fn braces(p: &str) -> Vec<String> {
    let parts = p.split_once('{').and_then(|(a, rest)| rest.split_once('}').map(|(mid, b)| (a, mid, b)));
    match parts {
        Some((a, mid, b)) => mid.split(',').flat_map(|m| braces(&format!("{a}{m}{b}"))).take(64).collect(),
        None => vec![p.to_string()],
    }
}

fn finish(out: &[String], total: usize, what: &str) -> String {
    if total == 0 {
        return format!("No {what}.");
    }
    let shown = out.len();
    let mut s = out.join("\n");
    if total > shown {
        let _ = write!(s, "\n[{total} {what} in total, first {shown} shown]");
    } else {
        let _ = write!(s, "\n[{total} {what}]");
    }
    s
}

/// One walk through a folder. It counts what it leaves out, so that "nothing found" is never
/// said about files nobody looked at.
struct Walk<'a> {
    root: &'a Path,
    deep: bool,
    cancel: &'a Cancel,
    until: Instant,
    files: Vec<String>,
    skipped: BTreeMap<String, usize>,
    cut: bool,
}

impl Walk<'_> {
    fn over(&mut self) -> bool {
        self.cut |= self.files.len() >= 50_000 || self.cancel.is_set() || Instant::now() > self.until;
        self.cut
    }

    fn skip(&mut self, what: &str) {
        *self.skipped.entry(what.to_string()).or_default() += 1;
    }

    fn go(&mut self, dir: &Path, depth: usize) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) if depth <= 24 => e,
            _ => return self.skip("folders that can't be opened"),
        };
        for e in entries.flatten() {
            if self.over() {
                return;
            }
            let Ok(kind) = e.file_type() else { continue };
            let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            let rel = path.strip_prefix(self.root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if !kind.is_dir() {
                self.files.push(rel);
            } else if !self.deep {
                self.files.push(format!("{rel}/"));
            } else if !SKIP.contains(&name.as_str()) {
                self.go(&path, depth + 1);
            } else if name != ".git" {
                self.skip(&format!("{name}/"));
            }
        }
    }
}

/// Counts the lines with `text` and shows the first ones. The error says why it didn't look.
fn search_file(path: &Path, rel: &str, text: &str, max: usize, out: &mut Vec<String>) -> Result<usize, &'static str> {
    // For a file named directly, the user has been asked already.
    if !rel.is_empty() && is_private(path) {
        return Err("private");
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "unreadable")?;
    if !rel.is_empty() && !meta.is_file() {
        return Err("links or pipes");
    }
    if meta.len() > LARGE {
        return Err("over 20 MB");
    }
    let body = read_text(path).map_err(|_| "not text")?;
    Ok(matches(&body, rel, text, max, out))
}

fn matches(body: &str, rel: &str, text: &str, max: usize, out: &mut Vec<String>) -> usize {
    let want = text.to_lowercase();
    let mut n = 0;
    for (i, line) in body.lines().enumerate().filter(|(_, l)| l.to_lowercase().contains(&want)) {
        n += 1;
        if out.len() < max {
            let sep = if rel.is_empty() { "" } else { ":" };
            out.push(format!("{rel}{sep}{}: {}", i + 1, crate::text::one_line(line, 200)));
        }
    }
    n
}

/// Finds lines in a text that is not a file.
pub fn find_in(body: &str, text: &str, max: usize) -> String {
    let mut out = Vec::new();
    let total = matches(body, "", text, max, &mut out);
    finish(&out, total, "matching lines")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("sahayak-files-{}", crate::sys::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn write_edit_and_undo() {
        let d = dir();
        let mut undo = Undo::new(d.join("undo"));
        let f = d.join("sub/a.txt");
        assert!(write(&f, "one\ntwo\n", &mut undo).unwrap().starts_with("Created"));
        assert!(edit(&f, "two", "2", None, &mut undo).unwrap().contains("line 2"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\n2\n");
        std::fs::write(&f, "one\n2\nmine").unwrap();
        assert!(undo.pop().unwrap().starts_with("restored"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\ntwo\n");
        assert!(undo.pop().unwrap().starts_with("removed"));
        assert!(!f.exists());
        assert!(undo.pop().is_none());
        let kept = std::fs::read_dir(d.join("undo")).unwrap().flatten();
        assert!(kept.into_iter().any(|e| std::fs::read(e.path()).unwrap() == b"one\n2\nmine"), "undo lost the user's own change");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_key_is_not_replaced_by_its_stand_in() {
        let d = dir();
        let mut undo = Undo::new(d.join("undo"));
        let f = d.join("settings.py");
        std::fs::write(&f, "KEY = \"sk-real\"\nPORT = 8000\n").unwrap();
        assert!(write(&f, "KEY = \"[secret hidden]\"\nPORT = 9000\n", &mut undo).unwrap_err().contains("edit"));
        assert!(edit(&f, "PORT = 8000", "KEY = \"[secret hidden]\"", None, &mut undo).is_err());
        assert!(edit(&f, "PORT = 8000", "PORT = 9000", None, &mut undo).is_ok());
        assert!(std::fs::read_to_string(&f).unwrap().starts_with("KEY = \"sk-real\""));
        std::fs::write(&f, b"caf\xe9 8000").unwrap();
        assert!(write(&f, "caf\u{fffd} 9000", &mut undo).is_err(), "an old encoding");
        std::fs::write(&f, "# writes [secret hidden]\n").unwrap();
        assert!(write(&f, "# prints [secret hidden]\n", &mut undo).is_ok(), "it was really there");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn edit_forgives_indentation_and_keeps_line_endings() {
        let d = dir();
        let mut undo = Undo::new(d.join("undo"));
        let f = d.join("a.py");
        std::fs::write(&f, "def f():\r\n    x = 1\r\n    return x\r\n").unwrap();
        edit(&f, "x = 1\nreturn x", "x = 2\nreturn x", None, &mut undo).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "def f():\r\n    x = 2\r\n    return x\r\n");
        let e = edit(&f, "y = 9", "z", None, &mut undo).unwrap_err();
        assert!(e.contains("not in"), "{e}");
        std::fs::write(&f, "port = 80\nold_port = 80\n").unwrap();
        edit(&f, "port = 80", "port = 90", None, &mut undo).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "port = 90\nold_port = 80\n", "a part of a longer word isn't meant");
        std::fs::write(&f, "[a]\n  on = 1\n[b]\non = 1\n").unwrap();
        let e = edit(&f, "on = 1", "on = 2", None, &mut undo).unwrap_err();
        assert!(e.contains("2 times") && e.contains("\n2: on = 1\n4: on = 1"), "{e}");
        edit(&f, "on = 1", "on = 2", Some(4), &mut undo).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "[a]\n  on = 1\n[b]\non = 2\n");
        std::fs::write(&f, "one\r\ntwo\nthree\r\n").unwrap();
        edit(&f, "two", "2", None, &mut undo).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"one\r\n2\nthree\r\n", "other lines must stay as they are");
        std::fs::write(&f, b"caf\xe9\n").unwrap();
        assert!(edit(&f, "caf", "tea", None, &mut undo).unwrap_err().contains("UTF-8"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn missing_files_suggest_close_names() {
        let d = dir();
        std::fs::write(d.join("report_final.txt"), "x").unwrap();
        let e = read_text(&d.join("report.txt")).unwrap_err();
        assert!(e.contains("does not exist") && e.contains("report_final.txt"), "{e}");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn links_cannot_lead_outside() {
        let d = dir();
        let (work, out) = (d.join("work"), d.join("out"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        assert!(inside(&work, &resolve(&work, "new/deep/file.txt")));
        assert!(!inside(&work, &resolve(&work, "../out/x")));
        assert!(!inside(&work, &resolve(&work, "/etc/passwd")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&out, work.join("link")).unwrap();
            assert!(!inside(&work, &work.join("link/x.txt")));
            std::os::unix::fs::symlink(d.join("nowhere"), work.join("dangling")).unwrap();
            assert!(!inside(&work, &work.join("dangling")));
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn searches_and_says_what_it_left_out() {
        let d = dir();
        let get = |text, name| find(&d, text, name, 50, &Cancel::default()).unwrap();
        let body: String = (1..=100).map(|i| format!("row {i}\n")).collect();
        std::fs::write(d.join("t.log"), &body).unwrap();
        let hits = get(Some("ROW 10"), None);
        assert!(hits.contains("t.log:10: row 10") && hits.ends_with("[2 matching lines]"), "{hits}");
        assert!(get(None, Some("*.log")).contains("t.log"));
        assert!(get(None, Some("./*.{txt,log}")).contains("t.log"));
        assert_eq!(get(None, Some("*.zip")), "No entries.");

        std::fs::write(d.join(".env"), "PASSWORD=row 10").unwrap();
        std::fs::write(d.join("a.bin"), b"\0row 10").unwrap();
        std::fs::create_dir(d.join("node_modules")).unwrap();
        let hits = get(Some("password"), None);
        assert_eq!(hits, "No matching lines.\n[not searched: 1 node_modules/, 1 not text, 1 private]");
        std::fs::write(d.join("cat.JPEG"), "").unwrap();
        let hits = get(Some(".jpeg"), None);
        assert!(hits.starts_with("No matching lines.\n[but 1 names contain it: cat.JPEG]"), "{hits}");
        #[cfg(unix)]
        {
            // Reading a pipe would wait for ever.
            let pipe = d.join("pipe");
            assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            assert!(get(Some("password"), None).contains("1 links or pipes"));
            assert!(read_text(&pipe).is_err());
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn private_files() {
        for p in ["/x/.env", "/x/.env.local", "/home/a/.ssh/config", "/x/server.key"] {
            assert!(is_private(Path::new(p)), "{p}");
        }
        for p in ["/x/.env.example", "/x/keyboard.txt", "/x/environment.md"] {
            assert!(!is_private(Path::new(p)), "{p}");
        }
    }
}
