//! File tools. Every change keeps the previous version, so it can be undone.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::Metadata;
use std::io::Write as _;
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

/// Says what is missing and what is close to it, because small models misspell paths and leave
/// out folders.
fn not_found(path: &Path) -> String {
    let want = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let (dir, there) = (path.parent().unwrap_or(path), path.ancestors().skip(1).find(|d| d.is_dir()));
    let missing = if there == Some(dir) {
        format!("{} does not exist", path.display())
    } else {
        format!("there is no folder {}", dir.display())
    };
    let named = |rel: &str| rel.rsplit('/').next().unwrap_or(rel).to_lowercase() == want;
    let all = there.and_then(much).unwrap_or_default().into_iter().filter(|(rel, is_folder)| !is_folder && named(rel));
    let below: Vec<String> = all.take(5).map(|(rel, _)| there.unwrap_or(dir).join(rel).display().to_string()).collect();
    if !below.is_empty() {
        return format!("{missing}. But there is {}", below.join(", "));
    }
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
    if near.is_empty() { missing } else { format!("{missing}. Similar files there: {}", near.join(", ")) }
}

/// What was at a path before something changed it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Was {
    Nothing,
    /// With these permissions.
    Folder(u32),
    /// Its old version is here now.
    File(PathBuf),
    /// Nobody has kept it, but it was only moved, and this is it.
    Moved(PathBuf),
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

    /// Whether this file was changed in the conversation.
    pub fn has(&self, path: &Path) -> bool {
        self.log.iter().flatten().any(|(p, _)| p == path)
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

    /// Takes back only what the last step did to some of its files.
    pub fn pop_only(&mut self, these: impl Fn(&Path) -> bool) -> Option<String> {
        let (back, rest): (Vec<_>, Vec<_>) = self.log.pop()?.into_iter().partition(|(p, _)| these(p));
        let none = back.is_empty();
        self.log.extend([rest, back].into_iter().filter(|step| !step.is_empty()));
        if none { None } else { self.pop() }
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
                Err(_) => left.push((path.clone(), was.clone())),
            }
        }
        // A new folder can only go once the files that were moved into it are back.
        left.retain(|(path, was)| match self.put_back(path, was) {
            Ok(d) => {
                done.push(d);
                false
            }
            Err(e) => {
                said.push(format!("couldn't undo {}: {e}", path.display()));
                true
            }
        });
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
        let link = |folder: &Path| real(folder).as_deref() != Some(folder);
        if link(parent) || matches!(was, Was::Moved(to) if to.parent().is_some_and(link)) {
            return Err("its folder is a link now".into());
        }
        let there = std::fs::symlink_metadata(path).ok();
        let folder = there.as_ref().is_some_and(std::fs::Metadata::is_dir);
        match was {
            Was::Nothing if there.is_none() => return Ok(format!("already gone: {}", path.display())),
            Was::Moved(to) if to.symlink_metadata().is_err() => {
                return Ok(format!("couldn't bring back {}: it isn't in {} any more", path.display(), to.display()));
            }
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
            Was::Moved(to) => {
                std::fs::create_dir_all(parent).map_err(why)?;
                std::fs::rename(to, path).map_err(why)?;
                "restored"
            }
        };
        let kept = now.map_or_else(String::new, |n| format!("{ASIDE}{})", n.display()));
        Ok(format!("{done} {}{kept}", path.display()))
    }
}

/// What undo says if it finds something in the place of what it brings back.
pub const ASIDE: &str = " (what was there is kept in ";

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
    // A text consists of lines, and small models forget the end of the last one.
    let lines = content.contains('\n') || !content.is_empty() && old.ends_with(b"\n");
    let mut content = content.to_string() + if lines && !content.ends_with('\n') { "\n" } else { "" };
    if windows_ends(&String::from_utf8_lossy(&old)) && !content.contains('\r') {
        content = content.replace('\n', "\r\n");
    }
    let content = content.as_str();
    if existed && old == content.as_bytes() {
        return Ok(format!("{} already has exactly this content", path.display()));
    }
    keeps_what_was_hidden(content, &old)?;
    undo.keep(path)?;
    put(path, content.as_bytes())?;
    let lost = lost(&String::from_utf8_lossy(&old), content);
    let lost = if lost.is_empty() { String::new() } else { format!("\n[no longer in it: {}]", lost.join(", ")) };
    let did = if existed { "Replaced" } else { "Created" };
    Ok(format!("{did} {} ({} lines){lost}{}", path.display(), content.lines().count(), syntax(path)))
}

/// Whether every line ends as on Windows.
fn windows_ends(text: &str) -> bool {
    let ends = text.matches("\r\n").count();
    ends > 0 && ends == text.matches('\n').count()
}

/// Functions and types that a new version no longer mentions. Small models write whole files anew
/// and forget some, or never looked at what was there.
pub fn lost(old: &str, new: &str) -> Vec<String> {
    let name = |l: &str| {
        let words: Vec<&str> = l.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
        let kinds = ["def", "class", "fn", "function", "func", "struct", "enum", "trait", "interface", "impl"];
        let at = words.iter().take(4).position(|w| kinds.contains(w))?;
        words.get(at + 1).map(|w| (*w).to_string())
    };
    let known: Vec<&str> = new.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
    let mut gone: Vec<String> = old.lines().filter_map(name).filter(|n| !known.contains(&n.as_str())).collect();
    gone.dedup();
    gone.truncate(12);
    gone
}

/// Says whether a file that was just written can be read by the program it is for.
pub fn syntax(path: &Path) -> String {
    match broken(path) {
        Some(why) => format!("\n[{why}]"),
        None if json(path) == Some(Ok(())) => "\n[it is valid JSON]".into(),
        None => String::new(),
    }
}

/// Whether a JSON file is right, and what is wrong with it.
fn json(path: &Path) -> Option<Result<(), String>> {
    // shortcut: bigger ones are left out, because they come from programs; raise it if a model ever writes one.
    if path.extension()? != "json" || path.metadata().ok()?.len() > 5_000_000 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    // Windows programs like to put this mark in front.
    let text = text.trim_start_matches('\u{feff}');
    let Err(e) = serde_json::from_str::<serde_json::Value>(text) else { return Some(Ok(())) };
    // Some programs allow comments in their settings.
    let comments = text.lines().any(|l| l.trim_start().starts_with("//") || l.trim_start().starts_with("/*"));
    let why = if e.is_eof() { format!("this is missing at its end: {}", unclosed(text)) } else { e.to_string() };
    (!comments).then(|| Err(format!("{} {why}", &BROKEN[1][1..])))
}

/// How the note begins that a file can't be read by what it is for.
pub const BROKEN: [&str; 2] = ["[a syntax error in it:", "[not valid JSON:"];

/// Why the program that a file is for can't read it.
pub fn broken(path: &Path) -> Option<String> {
    let (program, args): (&str, &[&str]) = match path.extension()?.to_str()? {
        "json" => return json(path)?.err(),
        // -I: nothing in the current folder may pose as a part of Python.
        "py" => ("python3", &["-I", "-c", "import ast,sys; ast.parse(open(sys.argv[1],'rb').read())"]),
        "sh" | "bash" => ("bash", &["-n"]),
        "js" | "mjs" | "cjs" => ("node", &["--check"]),
        _ => return None,
    };
    let program = crate::sys::which(program).filter(|_| path.is_file())?;
    let out = std::process::Command::new(program).args(args).arg(path).stdin(std::process::Stdio::null()).output().ok()?;
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    // Any other code means that the program itself didn't work, and Python 2 is another language.
    if !matches!(out.status.code(), Some(1 | 2)) || said.contains("Missing parentheses in call to") {
        return None;
    }
    let lines: Vec<&str> = said.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("Node.js")).collect();
    Some(format!("{}\n{}", &BROKEN[0][1..], lines[lines.len().saturating_sub(4)..].join("\n")))
}

/// Prints a program with up to three brackets or colons put right, if Python can read it then.
const MEND: &str = r#"
import ast, re, sys
closing = {'(': ')', '[': ']', '{': '}'}
lines = sys.stdin.buffer.read().decode().split('\n')
did = []
for _ in range(4):
    try:
        ast.parse('\n'.join(lines))
    except SyntaxError as e:
        n, at, msg = e.lineno, e.offset - 1, e.msg
    else:
        sys.stdout.buffer.write('\n'.join(lines).encode())
        sys.exit('; '.join(did))
    line, which = lines[n - 1], re.findall("'(.)'", msg)
    end = len(line.rstrip().rstrip(':'))
    if msg.startswith('unmatched'):
        # In "a + b) / 2" the other one is missing.
        if re.match(r'\s*([-+*/%@&|^<>=!]|(and|or|if|else|in|is|not)\b)', line[at + 1:]):
            sys.exit()
        lines[n - 1] = line[:at] + line[at + 1:]
        did.append(f'line {n} had one {which[0]} too many')
    elif 'does not match' in msg:
        lines[n - 1] = line[:at] + closing[which[1]] + line[at + 1:]
        did.append(f'line {n} had {which[0]} instead of {closing[which[1]]}')
    elif 'never closed' in msg:
        lines[n - 1] = line[:end] + closing[which[0]] + line[end:]
        did.append(f'line {n} had no {closing[which[0]]} at its end')
    elif msg == "expected ':'":
        lines[n - 1] = line[:at] + ':' + line[at:]
        did.append(f'line {n} had no :')
    else:
        sys.exit()
"#;

/// Puts right what small models have trouble with, and says what it did: wrong brackets and typed `\n`
/// in a Python file, and the end of a JSON file.
pub fn mend(path: &Path) -> Option<String> {
    if path.extension()? == "json" {
        let text = std::fs::read_to_string(path).ok()?;
        let end = unclosed(&text);
        let whole = format!("{text}{end}\n");
        // Text that was cut short would stay so.
        if end.is_empty() || end.contains('"') || serde_json::from_str::<serde_json::Value>(&whole).is_err() {
            return None;
        }
        put(path, whole.as_bytes()).ok()?;
        return Some(format!("[{end} was missing at its end and has been added, so now it is valid JSON]"));
    }
    let python = crate::sys::which("python3").filter(|_| path.extension().is_some_and(|e| e == "py"))?;
    let text = std::fs::read_to_string(path).ok()?;
    let real = crate::repair::real_breaks(&text);
    let (right, did) = [&text, &real].into_iter().find_map(|text| {
        let mut mend = std::process::Command::new(&python);
        mend.args(["-I", "-W", "ignore", "-c", MEND]);
        let piped = std::process::Stdio::piped;
        let mut mend = mend.stdin(piped()).stdout(piped()).stderr(piped()).spawn().ok()?;
        mend.stdin.take()?.write_all(text.as_bytes()).ok()?;
        let out = mend.wait_with_output().ok()?;
        (!out.stdout.is_empty()).then(|| (out.stdout, String::from_utf8_lossy(&out.stderr).trim().to_string()))
    })?;
    put(path, &right).ok()?;
    let breaks = (right.iter().filter(|b| **b == b'\n').count() > text.matches('\n').count())
        .then(|| r"it had \n typed in place of line breaks".to_string());
    let did: Vec<String> = breaks.into_iter().chain((!did.is_empty()).then_some(did)).collect();
    Some(format!("[Python could not read it, so this was put right: {}]", did.join("; ")))
}

/// What would close all quotes and brackets that are still open at the end of a JSON text.
fn unclosed(text: &str) -> String {
    let (mut open, mut quoted, mut escaped) = (Vec::new(), false, false);
    for c in text.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = quoted,
            '"' => quoted = !quoted,
            '{' if !quoted => open.push('}'),
            '[' if !quoted => open.push(']'),
            '}' | ']' if !quoted => _ = open.pop(),
            _ => {}
        }
    }
    quoted.then_some('"').into_iter().chain(open.into_iter().rev()).collect()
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
    keeps_what_was_hidden(new, text.as_bytes())?;
    // They are put back at the end.
    let crlf = windows_ends(&text);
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
            let row = |n: usize| flat.lines().nth(n - 1).unwrap_or("").trim();
            let mut lines: Vec<usize> = many.iter().map(|i| number(*i)).collect();
            lines.dedup();
            let how = if lines.iter().all(|n| row(*n) == old.trim()) {
                "Say with \"line\" which one is meant."
            } else {
                "Give the whole line as \"old\", and the whole corrected line as \"new\"."
            };
            let shown: Vec<String> =
                lines.iter().take(6).map(|n| format!("{n}: {}", crate::text::one_line(row(*n), 120))).collect();
            return Err(format!("that text occurs {} times:\n{}\n{how}", many.len(), shown.join("\n")));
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
        "Changed {} at line {line}: {} line(s) became {}{}",
        path.display(),
        flat[start..end].lines().count(),
        new.lines().count(),
        syntax(path)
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

/// Everything in a folder, and whether all of it could be seen. `None` if it is too much.
pub fn walk(folder: &Path, many: usize, long: Duration) -> Option<(BTreeMap<PathBuf, Metadata>, bool)> {
    let (own, begin) = (real(&crate::sys::home()), Instant::now());
    let (mut found, mut complete, mut open) = (BTreeMap::new(), true, vec![folder.to_path_buf()]);
    while let Some(dir) = open.pop() {
        let Ok(list) = std::fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        for entry in list.flatten().filter(|e| Some(e.path()) != own) {
            let Ok(meta) = entry.metadata() else {
                complete = false;
                continue;
            };
            if meta.is_dir() {
                open.push(entry.path());
            }
            found.insert(entry.path(), meta);
            if found.len() > many || begin.elapsed() > long {
                return None;
            }
        }
    }
    Some((found, complete))
}

/// Whether there is a git repository in a folder, or in one of those in it.
pub fn has_repo(folder: &Path) -> bool {
    let mut below = folder.read_dir().into_iter().flatten().flatten();
    folder.join(".git").exists() || below.any(|e| e.path().join(".git").exists())
}

/// Parts of a path that hold nothing a person has put there.
fn skipped(rel: &str) -> bool {
    rel.split('/').any(|part| part.starts_with('.') || SKIP.contains(&part))
}

/// All files and folders below one, unless there are too many to look at in half a second.
fn much(root: &Path) -> Option<Vec<(String, bool)>> {
    let (all, _) = walk(root, 20_000, Duration::from_millis(500))?;
    let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
    Some(all.iter().map(|(p, m)| (rel(p), m.is_dir())).filter(|(rel, _)| !skipped(rel)).collect())
}

/// How many files are in subfolders, and in which: "3 more files inside sub/ (2), other/ (1)".
pub fn deeper(folder: &Path) -> Option<String> {
    let folder = real(folder)?;
    let Some(all) = much(&folder) else {
        let is_folder =
            |e: std::fs::DirEntry| e.file_type().is_ok_and(|t| t.is_dir()) && !skipped(&e.file_name().to_string_lossy());
        return folder.read_dir().ok()?.flatten().any(is_folder).then(|| "all the files inside its many subfolders".into());
    };
    let mut inside: BTreeMap<String, usize> = BTreeMap::new();
    for (rel, _) in all.iter().filter(|(_, is_folder)| !is_folder) {
        if let Some((top, _)) = rel.split_once('/') {
            *inside.entry(top.to_string()).or_default() += 1;
        }
    }
    let list: Vec<String> = inside.iter().take(8).map(|(top, n)| format!("{top}/ ({n})")).collect();
    (!list.is_empty()).then(|| format!("{} more files inside {}", inside.values().sum::<usize>(), list.join(", ")))
}

/// `ls` and `ls *.txt` leave out subfolders, and small models take what they show for everything.
/// Says what else there is. `words` are those of one command.
pub fn left_out(cwd: &Path, words: &[String]) -> Option<String> {
    let descends = |w: &String| {
        // `ls -ltr` only turns the order around.
        let flags = w.starts_with('-') && !w.starts_with("--") && (w.contains('R') || w.contains('r') && words[0] != "ls");
        flags || w.contains("**") || w == "--recursive" || ["find", "fd", "rg", "tree", "locate"].contains(&w.as_str())
    };
    let named = |w: &&String| {
        let name = w.rsplit('/').next().unwrap_or(w);
        name.contains('*') && name.contains(char::is_alphanumeric)
    };
    if words.iter().any(descends) {
        return None;
    }
    let Some(pattern) = words.iter().find(named) else {
        let (flags, folders): (Vec<&String>, Vec<&String>) = words.get(1..)?.iter().partition(|w| w.starts_with('-'));
        let (what, folder) = match words[0].as_str() {
            "ls" if flags.iter().any(|f| f.contains('d')) || folders.len() > 1 => return None,
            "ls" => ("ls", folders.first().map_or(".", |f| f.as_str())),
            "du" | "rm" | "mv" | "tar" | "git" => return None,
            // `for f in a/*` sees no more than `ls a`.
            _ => folders
                .iter()
                .find_map(|w| Some((w.as_str(), w.strip_suffix('*').filter(|f| f.is_empty() || f.ends_with('/'))?)))?,
        };
        return deeper(&resolve(cwd, folder)).map(|more| format!("[{what} leaves out {more}]"));
    };
    // The folder is what comes before the first part with a `*`.
    let start = pattern[..pattern.find('*')?].rfind('/').map_or(0, |i| i + 1);
    let root = real(&resolve(cwd, &pattern[..start]))?;
    let (below, name) = (braces(&pattern[start..]), braces(pattern.rsplit('/').next()?));
    let fits = |patterns: &[String], s: &str| patterns.iter().any(|p| crate::text::glob(p, s));
    let more: Vec<String> = much(&root)?
        .into_iter()
        .filter(|(rel, _)| !fits(&below, rel) && fits(&name, rel.rsplit('/').next().unwrap_or(rel)))
        .map(|(rel, is_folder)| if is_folder { rel + "/" } else { rel })
        .collect();
    let shown = more[..more.len().min(5)].join(", ");
    (!more.is_empty()).then(|| format!("[{pattern} leaves out {} more with such a name: {shown}]", more.len()))
}

/// Puts names with a blank into quotes, as `ls` does on a terminal. Small models take "./photo 1.jpg"
/// for a file in a folder "photo".
pub fn quote_names(cwd: &Path, out: &str) -> String {
    let quoted = |l: &str| match l.trim().contains(' ') && !l.contains('\'') && resolve(cwd, l).exists() {
        true => format!("'{l}'"),
        false => l.to_string(),
    };
    out.lines().map(quoted).collect::<Vec<_>>().join("\n")
}

/// `xargs` and `$(...)` take "my file.txt" for two names, and what comes out is hard to understand.
/// Finds the real one behind "my: No such file or directory".
pub fn split_name(cwd: &Path, out: &str) -> Option<String> {
    let failed = out.lines().filter_map(|l| l.split_once(": No such file or directory").map(|(before, _)| before));
    failed.take(20).find_map(|l| {
        // "ls: cannot access 'my'", "cat: my"
        let name = l.split('\'').nth(1).or(l.rsplit(": ").next())?;
        let path = resolve(cwd, name);
        let start = format!("{} ", path.file_name()?.to_str()?);
        let there = path.parent()?.read_dir().ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        there.into_iter().find(|n| n.starts_with(&start))
    })
}

/// "*.{txt,md}" means "*.txt" or "*.md".
pub fn braces(p: &str) -> Vec<String> {
    let parts = p.split_once('{').and_then(|(a, rest)| rest.split_once('}').map(|(mid, b)| (a, mid, b)));
    match parts {
        Some((a, mid, b)) => mid.split(',').flat_map(|m| braces(&format!("{a}{m}{b}"))).take(64).collect(),
        None => vec![p.to_string()],
    }
}

/// The lines of a text that contain another, with their numbers.
pub fn find_in(body: &str, text: &str, max: usize) -> String {
    let want = text.to_lowercase();
    let hits: Vec<(usize, &str)> = body.lines().enumerate().filter(|(_, l)| l.to_lowercase().contains(&want)).collect();
    let shown: Vec<String> =
        hits.iter().take(max).map(|(i, l)| format!("{}: {}", i + 1, crate::text::one_line(l, 200))).collect();
    match hits.len() {
        0 => "No matching lines.".into(),
        n if n > max => format!("{}\n[{n} matching lines in total, first {max} shown]", shown.join("\n")),
        n => format!("{}\n[{n} matching lines]", shown.join("\n")),
    }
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
    fn a_name_with_a_blank_is_one_name() {
        let d = std::env::temp_dir().join(format!("sahayak-blank-{}", crate::sys::new_id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/my file.txt"), "").unwrap();
        for said in ["ls: cannot access './sub/my': No such file or directory", "cat: sub/my: No such file or directory"] {
            let out = format!("fine\n{said}\ncat: file.txt: No such file or directory");
            assert_eq!(split_name(&d, &out).unwrap(), "my file.txt", "{said}");
        }
        for other in ["cat: my: No such file or directory", "cat: sub/m: No such file or directory", "sub/my"] {
            assert_eq!(split_name(&d, other), None, "{other}");
        }
        assert_eq!(quote_names(&d, "sub\nsub/my file.txt\nsub/no file.txt"), "sub\n'sub/my file.txt'\nsub/no file.txt");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn says_what_a_pattern_leaves_out() {
        let d = dir();
        for f in ["a.php", "sub/b.php", "sub/deep/c.php", "sub/d.txt", ".git/e.php", "node_modules/x/f.php"] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "").unwrap();
        }
        let ask = |cmd: &str| left_out(&d, &cmd.split(' ').map(String::from).collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(ask("ls *.php"), "[*.php leaves out 2 more with such a name: sub/b.php, sub/deep/c.php]");
        assert_eq!(ask("wc -l *.{md,txt}"), "[*.{md,txt} leaves out 1 more with such a name: sub/d.txt]");
        assert_eq!(ask("ls d*"), "[d* leaves out 2 more with such a name: sub/d.txt, sub/deep/]");
        let full = format!("{}/*/*.php", d.display());
        assert_eq!(
            ask(&format!("for f in {full}")),
            format!("[{full} leaves out 2 more with such a name: a.php, sub/deep/c.php]")
        );
        assert_eq!(ask("ls -la"), "[ls leaves out 3 more files inside sub/ (3)]");
        assert_eq!(ask("ls -ltr"), ask("ls -la"), "that is only another order");
        // On most computers this is too much to look at.
        assert_eq!(ask("ls /usr").contains(" leaves out "), Path::new("/usr").exists());
        assert_eq!(ask("ls sub"), "[ls leaves out 1 more files inside deep/ (1)]");
        assert_eq!(ask("wc -l *"), "[* leaves out 3 more files inside sub/ (3)]");
        assert_eq!(ask("for f in sub/*"), "[sub/* leaves out 1 more files inside deep/ (1)]");
        assert_eq!((ask("du -s *"), ask("cp -r * x"), ask("grep .* a.php"), ask("echo 2 3")), Default::default());
        for fine in [
            "find . -name *.php", "grep -rn x *.php", "ls -R *.php", "ls sub/deep/*.php", "ls *", "ls -R", "ls sub/deep",
            "ls -d sub", "awk $1*$2", "du",
        ] {
            assert_eq!(ask(fine), "", "{fine}");
        }
        std::fs::remove_dir_all(d).unwrap();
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
        std::fs::write(&f, "one\r\ntwo\r\n").unwrap();
        write(&f, "1\n2\n3", &mut undo).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"1\r\n2\r\n3\r\n", "Windows programs may need them");
        std::fs::write(&f, "one\n").unwrap();
        write(&f, "two", &mut undo).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"two\n");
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
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/b.txt"), "x").unwrap();
        for wrong in ["b.txt", "other/B.txt", "sub/more/b.txt"] {
            let e = read_text(&d.join(wrong)).unwrap_err();
            let (_, there) = e.split_once(". But there is ").unwrap();
            assert_eq!(Path::new(there), d.join("sub").join("b.txt"));
        }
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
    fn puts_wrong_brackets_right() {
        if crate::sys::which("python3").is_none() {
            return;
        }
        let d = dir();
        let file = d.join("a.py");
        let mended = |text: &str| {
            std::fs::write(&file, text).unwrap();
            let said = mend(&file).unwrap_or_default();
            (std::fs::read_to_string(&file).unwrap(), said)
        };
        // All of these were written by a small model.
        let (now, said) = mended("a = 1\nif a:\n    a = f\"for {a}.\")\nelse:\n    a = f\"want {a}.\")\n");
        assert_eq!(now, "a = 1\nif a:\n    a = f\"for {a}.\"\nelse:\n    a = f\"want {a}.\"\n");
        assert_eq!(
            said,
            "[Python could not read it, so this was put right: line 3 had one ) too many; line 5 had one ) too many]"
        );
        for (wrong, right, said) in [
            ("a = \"\\n\".join(b}", "a = \"\\n\".join(b)", "line 1 had } instead of )"),
            ("a = b + c(d=e\r\n", "a = b + c(d=e)\r\n", "line 1 had no ) at its end"),
            ("def f(a, b:\n    d()\n", "def f(a, b):\n    d()\n", "line 1 had no ) at its end"),
            ("if a in \"[{(\"\n    b()\n", "if a in \"[{(\":\n    b()\n", "line 1 had no :"),
            (
                "class A:\\n\n    def b(self):\\n        # don't\\n        return [\\n            \"\\n\", 'c')\\n",
                "class A:\n\n    def b(self):\n        # don't\n        return [\n            \"\\n\", 'c']\n",
                "it had \\n typed in place of line breaks",
            ),
        ] {
            let (now, how) = mended(wrong);
            assert!(now == right && how.contains(said), "{now} {how}");
        }
        for text in [
            "a = 1 +\n", "a = 'b\n", "a = ((((((((1\n", "print \"Python 2\"\n", "a = 1)  # \u{e9}\nb = = 2\n", "a = b + c) / 2\n",
        ] {
            assert_eq!(mended(text), (text.to_string(), String::new()));
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn puts_the_end_of_json_right() {
        let d = dir();
        let file = d.join("a.json");
        let mended = |text: &str| {
            std::fs::write(&file, text).unwrap();
            let said = mend(&file).unwrap_or_default();
            (std::fs::read_to_string(&file).unwrap(), said)
        };
        let (now, said) = mended("{\n  \"a\": [1, {\"b\": \"]\"}],\n  \"c\": [2\n");
        assert_eq!(now, "{\n  \"a\": [1, {\"b\": \"]\"}],\n  \"c\": [2\n]}\n");
        assert_eq!(said, "[]} was missing at its end and has been added, so now it is valid JSON]");
        // Another mistake, a text that was cut short, or none.
        for text in ["{\"a\": [1,", "{\"a\": 1, \"b\": \"c", "{\"a\":", "{\"a\": 1}}", "", "// why\n{\"a\": 1"] {
            assert_eq!(mended(text), (text.to_string(), String::new()));
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn says_what_got_lost_and_what_cannot_be_read() {
        let d = dir();
        let mut undo = Undo::new(d.join("undo"));
        let mut put = |name: &str, text: &str| write(&d.join(name), text, &mut undo).unwrap();
        put("a.py", "import os\n\ndef one():\n    pass\n\nclass Two:\n    async def three(self): pass\n");
        let said = put("a.py", "def one():\n    return 1\n");
        assert!(said.ends_with("(2 lines)\n[no longer in it: Two, three]"), "{said}");
        if crate::sys::which("python3").is_some() {
            let said = put("a.py", "def one()\n    return 1\n");
            assert!(said.contains("[a syntax error in it:") && said.contains("SyntaxError"), "{said}");
        }
        let said = put("s.json", "{\"a\": [1, 2,]}");
        assert!(said.ends_with("[not valid JSON: trailing comma at line 1 column 13]"), "{said}");
        assert!(put("s.json", "{\"a\": [1, 2]}").ends_with("[it is valid JSON]"));
        assert!(put("t.json", "{\n// why\n\"a\": 1}").ends_with("lines)"));
        let half = put("half.json", "{\n\"a\": [1, \"]\", {\"b\": 2");
        assert!(half.ends_with("[not valid JSON: this is missing at its end: }]}]"), "{half}");
        assert_eq!(std::fs::read_to_string(d.join("t.json")).unwrap().lines().count(), 3);
        assert!(std::fs::read_to_string(d.join("t.json")).unwrap().ends_with("1}\n"));
        assert_eq!(broken(&d.join("not there.json")), None);
        assert!(put("bom.json", "\u{feff}{\"a\": 1}").ends_with("[it is valid JSON]"));
        assert!(put("old.py", "print \"Python 2\"\n").ends_with("(1 lines)"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn searches_a_text() {
        let body: String = (1..=100).map(|i| format!("row {i}\n")).collect();
        assert_eq!(find_in(&body, "ROW 10", 50), "10: row 10\n100: row 100\n[2 matching lines]");
        assert_eq!(find_in(&body, "ROW 10", 1), "10: row 10\n[2 matching lines in total, first 1 shown]");
        assert_eq!(find_in(&body, "ROW x", 1), "No matching lines.");
    }

    #[cfg(unix)]
    #[test]
    fn reading_a_pipe_would_wait_for_ever() {
        let d = dir();
        let pipe = d.join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert!(read_text(&pipe).is_err());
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
