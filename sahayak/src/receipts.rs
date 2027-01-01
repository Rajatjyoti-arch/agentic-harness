//! A receipt for every action, written by the harness and never by the model.
//!
//! Each receipt carries the hash of the one before it, so a line that is changed, removed or
//! added later breaks the chain. This proves the record was not edited after the fact. It does
//! not protect against someone who rewrites the whole file, chain included.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub n: u32,
    pub tool: String,
    pub args: Value,
    pub ok: bool,
    /// Unix time in milliseconds.
    pub at: u64,
    pub ms: u64,
    pub bytes: usize,
    pub sha256: String,
    pub prev: String,
    pub hash: String,
}

impl Receipt {
    fn digest(&self) -> String {
        let mut bare = self.clone();
        bare.hash = String::new();
        hex(&serde_json::to_vec(&bare).unwrap_or_default())
    }
}

pub fn hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in Sha256::digest(data) {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub struct Ledger {
    dir: PathBuf,
    pub list: Vec<Receipt>,
    next: u32,
}

impl Ledger {
    /// Opens the ledger in a session folder, continuing it if one is there.
    pub fn open(dir: &Path) -> Self {
        let log = dir.join("receipts.jsonl");
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let list: Vec<Receipt> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        if !text.is_empty() && !text.ends_with('\n') {
            // The last line was cut off by a crash. The next one must not be glued to it.
            let _ = std::fs::write(&log, text.clone() + "\n");
        }
        // A damaged line still used up its number, and its saved output is still there.
        let used = list.iter().map(|r| r.n).max().unwrap_or(0).max(text.lines().count() as u32);
        Self { dir: dir.to_path_buf(), list, next: used + 1 }
    }

    pub fn next(&self) -> u32 {
        self.next
    }

    /// The hash of the last receipt. Whoever notes it down elsewhere can later prove that
    /// nothing in this session was changed.
    pub fn seal(&self) -> &str {
        self.list.last().map_or("", |r| &r.hash)
    }

    pub fn record(&mut self, tool: &str, args: &Value, ok: bool, ms: u64, output: &str) -> Receipt {
        let n = self.next;
        self.next += 1;
        let mut r = Receipt {
            n,
            tool: tool.to_string(),
            args: hide_args(args),
            ok,
            at: crate::sys::unix_ms(),
            ms,
            bytes: output.len(),
            sha256: hex(output.as_bytes()),
            prev: self.list.last().map_or_else(String::new, |r| r.hash.clone()),
            hash: String::new(),
        };
        r.hash = r.digest();
        let out = self.dir.join("out");
        let _ = std::fs::create_dir_all(&out);
        let _ = std::fs::write(out.join(format!("r{n}.txt")), output);
        if let Ok(line) = serde_json::to_string(&r)
            && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("receipts.jsonl"))
        {
            let _ = writeln!(f, "{line}");
        }
        self.list.push(r.clone());
        r
    }

    pub fn output(&self, n: u32) -> Option<String> {
        std::fs::read_to_string(self.dir.join("out").join(format!("r{n}.txt"))).ok()
    }
}

fn load(dir: &Path) -> Result<Vec<Receipt>, String> {
    let text = std::fs::read_to_string(dir.join("receipts.jsonl")).map_err(|e| e.to_string())?;
    text.lines()
        .enumerate()
        .map(|(i, l)| serde_json::from_str(l).map_err(|e| format!("line {} is damaged: {e}", i + 1)))
        .collect()
}

/// Checks the whole chain and every saved output. Returns how many receipts are intact.
pub fn check_chain(dir: &Path) -> Result<usize, String> {
    let list = load(dir)?;
    let mut prev = String::new();
    for (i, r) in list.iter().enumerate() {
        if r.n as usize != i + 1 {
            return Err(format!("receipt {} is missing", i + 1));
        }
        if r.prev != prev {
            return Err(format!("receipt r{} does not follow the one before it", r.n));
        }
        if r.hash != r.digest() {
            return Err(format!("receipt r{} was changed after it was written", r.n));
        }
        let out = std::fs::read(dir.join("out").join(format!("r{}.txt", r.n))).unwrap_or_default();
        if hex(&out) != r.sha256 {
            return Err(format!("the saved output of r{} was changed", r.n));
        }
        prev.clone_from(&r.hash);
    }
    Ok(list.len())
}

const KEY_STARTS: &[(&str, usize)] = &[
    ("sk-", 20),
    ("gsk_", 30),
    ("xai-", 30),
    ("sk_live_", 16),
    ("rk_live_", 16),
    ("ghp_", 30),
    ("gho_", 30),
    ("ghs_", 30),
    ("github_pat_", 30),
    ("glpat-", 18),
    ("xoxb-", 20),
    ("xoxp-", 20),
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 30),
    ("hf_", 28),
    ("npm_", 30),
    ("eyJhbGciOi", 40),
];

/// Removes keys and private-key blocks, so they reach neither the model nor the log.
pub fn hide_secrets(s: &str) -> String {
    let mut out = s.to_string();
    let mut from = 0;
    while let Some(i) = out[from..].find("-----BEGIN ") {
        let a = from + i;
        from = a + 11;
        let head_end = out[a..].find('\n').map_or(out.len(), |i| a + i);
        if !out[a..head_end].contains("PRIVATE KEY") {
            continue; // a certificate, which is public
        }
        let end = out[a..]
            .find("-----END ")
            .and_then(|i| out[a + i + 9..].find("-----").map(|j| a + i + 9 + j + 5))
            .unwrap_or(out.len());
        out.replace_range(a..end, "[private key hidden]");
        from = a;
    }
    for (start, min) in KEY_STARTS {
        let mut from = 0;
        while let Some(i) = out[from..].find(start) {
            let a = from + i;
            let fresh = a == 0 || !out.as_bytes()[a - 1].is_ascii_alphanumeric();
            let len = out[a + start.len()..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
                .unwrap_or(out.len() - a - start.len());
            if fresh && len >= *min {
                out.replace_range(a..a + start.len() + len, "[secret hidden]");
            }
            from = (a + start.len()).min(out.len());
        }
    }
    out
}

fn hide_args(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(hide_secrets(s)),
        Value::Array(a) => a.iter().map(hide_args).collect(),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), hide_args(v))).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("sahayak-rc-{}", crate::sys::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn chain_survives_reopening_and_catches_tampering() {
        let d = dir();
        let mut l = Ledger::open(&d);
        l.record("run", &json!({"command": "ls"}), true, 5, "a.txt");
        l.record("run", &json!({"command": "id"}), true, 5, "uid=1000");
        let mut l = Ledger::open(&d);
        assert_eq!(l.record("read", &json!({"path": "a"}), false, 1, "missing").n, 3);
        assert_eq!(check_chain(&d), Ok(3));
        assert_eq!(l.output(2).as_deref(), Some("uid=1000"));

        std::fs::write(d.join("out/r2.txt"), "uid=0").unwrap();
        assert!(check_chain(&d).unwrap_err().contains("output of r2"));
        std::fs::write(d.join("out/r2.txt"), "uid=1000").unwrap();

        let log = d.join("receipts.jsonl");
        let good = std::fs::read_to_string(&log).unwrap();
        std::fs::write(&log, good.replace("\"ok\":false", "\"ok\":true")).unwrap();
        assert!(check_chain(&d).unwrap_err().contains("r3 was changed"));
        let without_first: Vec<&str> = good.lines().skip(1).collect();
        std::fs::write(&log, without_first.join("\n")).unwrap();
        assert!(check_chain(&d).is_err());

        // A crash in the middle of a line loses that line, not the rest, and no number is used twice.
        std::fs::write(&log, &good[..good.len() - 40]).unwrap();
        let mut l = Ledger::open(&d);
        assert_eq!((l.list.len(), l.next()), (2, 4));
        l.record("run", &json!({}), true, 1, "x");
        assert_eq!(Ledger::open(&d).list.len(), 3);
        assert!(check_chain(&d).unwrap_err().contains("line 3 is damaged"));
        assert_eq!(l.output(3).as_deref(), Some("missing"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn hides_keys_but_not_ordinary_text() {
        let key = format!("token=ghp_{} ok", "a1".repeat(18));
        assert_eq!(hide_secrets(&key), "token=[secret hidden] ok");
        let pem = "x\n-----BEGIN RSA PRIVATE KEY-----\nMII\n-----END RSA PRIVATE KEY-----\ny";
        assert_eq!(hide_secrets(pem), "x\n[private key hidden]\ny");
        let both = format!("-----BEGIN CERTIFICATE-----\nMIIC\n-----END CERTIFICATE-----\n{pem}");
        assert!(!hide_secrets(&both).contains("MII\n") && hide_secrets(&both).contains("MIIC"));
        for plain in ["risk-based task-list", "sk-short", "-----BEGIN CERTIFICATE-----"] {
            assert_eq!(hide_secrets(plain), plain);
        }
    }
}
