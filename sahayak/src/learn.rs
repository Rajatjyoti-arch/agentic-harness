//! Gets better with use, without spending model time on it.
//!
//! A recipe is a request whose facts became slots, and the steps that answered it. When a
//! request of exactly the same shape comes back, its steps run straight away and the model only
//! has to word the answer. A fix is a call that failed, and a similar one that then worked. The
//! model sees it when the same trouble comes back.

use crate::policy::{self, Risk};
use crate::scan::{self, Kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub tool: String,
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    pub steps: Vec<Step>,
    /// Where it was learned. "Run the tests" means something else in another project.
    pub dir: PathBuf,
    pub wins: u32,
    pub fails: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Learned {
    pub recipes: BTreeMap<String, Recipe>,
    /// By the tool and the shape of the error.
    /// shortcut: old ones stay; remove the oldest if the file ever gets slow to load.
    pub fixes: BTreeMap<String, String>,
}

/// One finished tool call, as learning needs it.
pub struct Done<'a> {
    pub tool: &'a str,
    pub args: &'a Value,
    pub ok: bool,
    /// A web page or a stranger's text may have led to it.
    pub tainted: bool,
    pub out: &'a str,
}

/// Programs that people run over and over. Repeating anything else that changes things, such as
/// `mv`, is wrong the second time.
const AGAIN: &[&str] = &[
    "nmap", "nikto", "gobuster", "ffuf", "dirb", "whatweb", "ping", "traceroute", "dig", "host", "whois", "curl", "make",
    "cargo", "go", "npm", "pnpm", "yarn", "pytest", "mvn", "gradle", "ctest", "tsc", "eslint", "ruff", "mypy", "checkupdates",
];

/// Words that point at the conversation, so the request means nothing without it.
const POINTS_BACK: &[&str] = &[
    "it", "its", "that", "those", "them", "they", "same", "previous", "earlier", "above", "also", "too", "instead", "another",
    "else",
];

fn repeatable(d: &Done<'_>, request: &str) -> bool {
    let arg = |k: &str| d.args[k].as_str().unwrap_or("");
    !d.tainted
        && match d.tool {
            "write" | "edit" | "browser" | "delegate" => false,
            "run" => match policy::risk(arg("command")) {
                Risk::Reads => true,
                Risk::Changes(programs) => !programs.is_empty() && programs.iter().all(|p| AGAIN.contains(&p.as_str())),
                _ => false,
            },
            // "r3" is a result of this conversation.
            "read" | "table" => arg("path").strip_prefix('r').is_none_or(|n| n.parse::<u32>().is_err()),
            "web" => true,
            // A longer text for any other tool was written for the occasion.
            _ => d
                .args
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(_, v)| v.as_str())
                .all(|s| s.split_whitespace().count() <= 5 || request.contains(s)),
        }
}

/// "Scan the open ports on 10.0.0.5" -> "scan open ports on _address_" and ["10.0.0.5"].
fn shape(text: &str) -> (String, Vec<(Kind, String)>) {
    let (mut shape, mut slots, mut at) = (String::new(), Vec::new(), 0);
    for f in scan::facts(text) {
        if f.start < at {
            continue; // inside quoted text that is already a slot
        }
        shape.push_str(&text[at..f.start]);
        shape.push_str(&format!(" \u{1}{}\u{1} ", f.kind.label()));
        at = f.end;
        slots.push((f.kind, f.text));
    }
    shape.push_str(&text[at..]);
    // Signs matter: "files in /" is not "files in ~", and C is not C++.
    let bare = |w: &str| {
        let t = w.trim_matches(|c| ".,;:!?\"'()".contains(c));
        if t.is_empty() { w.to_string() } else { t.to_string() }
    };
    let words: Vec<String> = shape
        .to_lowercase()
        .split_whitespace()
        .map(bare)
        .filter(|w| !matches!(w.as_str(), "please" | "the" | "a" | "an" | "again" | "now"))
        .map(|w| w.replace('\u{1}', "_"))
        .collect();
    (words.join(" "), slots)
}

/// The shape of a request that means the same whenever it is said.
fn pattern(request: &str) -> Option<(String, Vec<(Kind, String)>)> {
    let (shape, slots) = Some(request).filter(|r| r.len() <= 300).map(shape)?;
    let clear = !shape.is_empty() && !shape.split(' ').any(|w| POINTS_BACK.contains(&w.split('\'').next().unwrap_or("")));
    clear.then_some((shape, slots))
}

/// What went wrong, whatever the file or the address was. Errors usually end with the reason.
fn trouble(tool: &str, out: &str) -> Option<String> {
    let last = out.lines().rev().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('['))?;
    // Only what was tried can fail. The rest is about permissions.
    let tried = !["Not run", "Not allowed", "not done: ", crate::verify::SAID_NO].iter().any(|w| out.starts_with(w));
    tried.then(|| format!("{tool}: {}", shape(crate::text::head(last, 300)).0))
}

/// What a call says, for people and models.
fn said(args: &Value) -> String {
    args["command"].as_str().map_or_else(|| args.to_string(), str::to_string)
}

/// Nearly the same, but not only with another file or address.
fn alike(a: &Value, b: &Value) -> bool {
    let words = |v: &Value| {
        let mut all = String::new();
        map_strings(v, &mut |s| {
            all.push_str(s);
            all.push(' ');
            String::new()
        });
        shape(&all).0.split(' ').map(str::to_string).collect::<HashSet<_>>()
    };
    let (a, b) = (words(a), words(b));
    a != b && 2 * a.intersection(&b).count() >= a.len().min(b.len())
}

fn slot(i: usize) -> String {
    format!("⟦{i}⟧")
}

fn map_strings(v: &Value, f: &mut dyn FnMut(&str) -> String) -> Value {
    match v {
        Value::String(s) => Value::String(f(s)),
        Value::Array(a) => a.iter().map(|x| map_strings(x, f)).collect(),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), map_strings(x, f))).collect()),
        other => other.clone(),
    }
}

/// Replaces whole occurrences only, so the "5" of "5 files" is not found inside "8050".
fn replace_whole(s: &str, from: &str, to: &str) -> (String, bool) {
    let (mut out, mut at, mut hit) = (String::new(), 0, false);
    for (i, _) in s.match_indices(from) {
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        if i >= at && edge(s[..i].chars().next_back()) && edge(s[i + from.len()..].chars().next()) {
            out.push_str(&s[at..i]);
            out.push_str(to);
            at = i + from.len();
            hit = true;
        }
    }
    out.push_str(&s[at..]);
    (out, hit)
}

/// Whether a step uses something an earlier step found out, something said earlier in the
/// conversation, or today's date. All of these will be different next time.
fn depends(args: &Value, request: &str, before: &str, background: &str) -> bool {
    let text = args.to_string();
    let words = text.split(|c: char| c.is_whitespace() || "\"'`=|;,()\\{}".contains(c));
    let new: Vec<&str> = words.filter(|w| w.len() > 2 && !request.contains(w)).collect();
    text.contains(&crate::sys::today())
        || new.iter().any(|w| before.contains(w))
        || new.iter().any(|w| background.contains(w) && scan::facts(w).iter().any(|f| f.kind != Kind::Num))
}

impl Learned {
    pub fn load(home: &Path) -> Self {
        std::fs::read_to_string(home.join("learned.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, home: &Path) {
        let _ = crate::config::save_json(&home.join("learned.json"), self);
    }

    /// Keeps what a clean, checked turn did, if every step of it would be right next time too.
    pub fn keep(&mut self, request: &str, done: &[Done<'_>], cwd: &Path, background: &str) {
        let Some((shape, slots)) = pattern(request).filter(|_| crate::verify::needs_action(request)) else { return };
        let known = format!("{request} {}", cwd.display());
        let mut used = vec![false; slots.len()];
        let (mut steps, mut before) = (Vec::new(), String::new());
        for d in done.iter().filter(|d| d.ok) {
            if !repeatable(d, request) || depends(d.args, &known, &before, background) {
                return;
            }
            before.push_str(d.out);
            let args = map_strings(d.args, &mut |s| {
                let mut s = s.to_string();
                for (i, (_, text)) in slots.iter().enumerate() {
                    let (new, hit) = replace_whole(&s, text, &slot(i));
                    s = new;
                    used[i] |= hit;
                }
                s
            });
            let step = Step { tool: d.tool.to_string(), args };
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
        // A fact the steps never used means they don't really answer this shape of request.
        if steps.is_empty() || used.contains(&false) {
            return;
        }
        let old = self.recipes.get(&shape).filter(|r| r.steps == steps).map_or((0, 0), |r| (r.wins, r.fails));
        self.recipes.insert(shape, Recipe { steps, dir: cwd.to_path_buf(), wins: old.0 + 1, fails: old.1 });
    }

    /// Keeps which call worked after a similar one had failed.
    pub fn note(&mut self, done: &[Done<'_>]) {
        // The other tools say themselves what is wrong.
        let ours = ["read", "write", "edit", "table", "web", "browser", "delegate", "scan_ports"];
        for (i, bad) in done.iter().enumerate().filter(|(_, d)| !d.ok && !d.tainted && !ours.contains(&d.tool)) {
            let works = |d: &&Done<'_>| d.ok && !d.tainted && d.tool == bad.tool && alike(d.args, bad.args);
            let Some(good) = done[i..].iter().find(works) else { continue };
            let (bad_call, good_call) = (said(bad.args), said(good.args));
            if let Some(what) = trouble(bad.tool, bad.out).filter(|_| bad_call.len() + good_call.len() < 600) {
                self.fixes
                    .insert(what, format!("Before, this went wrong the same way: {bad_call}\nWhat worked then: {good_call}"));
            }
        }
    }

    pub fn fix(&self, tool: &str, out: &str) -> Option<&str> {
        self.fixes.get(&trouble(tool, out)?).map(String::as_str)
    }

    /// The steps for a request seen before, with this request's facts filled in.
    pub fn recall(&self, request: &str, cwd: &Path) -> Option<Vec<Step>> {
        let (shape, slots) = pattern(request)?;
        let r = self.recipes.get(&shape)?;
        // Only what is about an address means the same in every folder.
        let address = |k: &Kind| matches!(k, Kind::Ip | Kind::Url | Kind::Host | Kind::Email);
        let anywhere = slots.iter().any(|(k, _)| address(k))
            && slots.iter().all(|(k, _)| address(k) || *k == Kind::Num)
            && !r.steps.iter().any(|s| s.args.to_string().contains(&*r.dir.to_string_lossy()));
        if !anywhere && r.dir != cwd {
            return None;
        }
        let fill = |s: &str| slots.iter().enumerate().fold(s.to_string(), |s, (i, (_, text))| s.replace(&slot(i), text));
        Some(r.steps.iter().map(|s| Step { tool: s.tool.clone(), args: map_strings(&s.args, &mut |x| fill(x)) }).collect())
    }

    /// A replay went wrong. A recipe that fails more often than it works is forgotten.
    pub fn failed(&mut self, request: &str) {
        let Some((shape, _)) = pattern(request) else { return };
        let Some(r) = self.recipes.get_mut(&shape) else { return };
        r.fails += 1;
        if r.fails > r.wins {
            self.recipes.remove(&shape);
        }
    }

    /// The user said the answer was wrong, so whatever led to it is not worth keeping.
    pub fn forget(&mut self, request: &str) {
        if let Some((shape, _)) = pattern(request) {
            self.recipes.remove(&shape);
        }
    }
}

/// Whether a message says the last answer was wrong.
pub fn is_complaint(message: &str) -> bool {
    let low = message.trim().to_lowercase();
    [
        "no,", "no.", "nope", "wrong", "that's wrong", "thats wrong", "that is wrong", "not what i", "incorrect", "that's not",
        "thats not",
    ]
    .iter()
    .any(|w| low.starts_with(w))
        || low == "no"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn done<'a>(tool: &'a str, args: &'a Value, out: &'a str) -> Done<'a> {
        Done { tool, args, ok: true, tainted: false, out }
    }

    fn learned(request: &str, tool: &str, args: Value, dir: &str) -> Learned {
        let mut l = Learned::default();
        l.keep(request, &[done(tool, &args, "")], Path::new(dir), "");
        l
    }

    #[test]
    fn replays_the_same_shape_with_new_facts() {
        let l = learned("Scan the open ports on 10.0.0.5", "run", json!({"command": "nmap -p- 10.0.0.5"}), "/w");
        let got = l.recall("scan open ports on 10.0.0.77 again, please", Path::new("/other")).unwrap();
        assert_eq!(got[0].args, json!({"command": "nmap -p- 10.0.0.77"}));
        for other in [
            "scan closed ports on 10.0.0.5", "scan open ports on 10.0.0.5 slowly", "scan open ports",
            "scan open ports on myhost.local",
        ] {
            assert!(l.recall(other, Path::new("/w")).is_none(), "{other}");
        }
    }

    #[cfg(unix)] // for its commands
    #[test]
    fn keeps_word_order_so_comparing_is_never_reversed() {
        let l = learned("show what a.txt has that b.txt lacks", "run", json!({"command": "comm -23 a.txt b.txt"}), "/w");
        assert!(l.recipes.is_empty(), "\"that\" may point back");
        let l = learned("list lines from a.txt missing in b.txt", "run", json!({"command": "comm -23 a.txt b.txt"}), "/w");
        assert!(l.recall("list lines missing in c.txt from d.txt", Path::new("/w")).is_none());
        assert_eq!(
            l.recall("list lines from x.md missing in y.md", Path::new("/w")).unwrap()[0].args,
            json!({"command": "comm -23 x.md y.md"})
        );
        assert!(
            l.recall("list lines from x.md missing in y.md", Path::new("/elsewhere")).is_none(),
            "files belong to their folder"
        );
    }

    /// Whatever would be wrong or harmful the second time is not learned at all.
    #[test]
    fn refuses_what_it_cannot_repeat() {
        let today = crate::sys::today();
        for (request, tool, args) in [
            ("scan 10.0.0.5", "run", json!({"command": "nmap 10.0.0.9"})),
            ("fix a.txt", "edit", json!({"path": "a.txt", "old": "x", "new": "y"})),
            ("what files changed today", "run", json!({"command": format!("find . -newermt {today}")})),
            ("show 5 lines of a.txt", "run", json!({"command": "head -n50 a.txt"})),
            ("move a.txt to b.txt", "run", json!({"command": "mv a.txt b.txt"})),
            ("delete a.txt", "run", json!({"command": "rm a.txt"})),
            ("scan it", "run", json!({"command": "nmap 10.0.0.5"})),
            ("show the result file", "read", json!({"path": "r3"})),
            (
                "send a mail to me@site.com",
                "mail_send",
                json!({"to": "me@site.com", "text": "Hello, here is the report you asked for"}),
            ),
            ("hello there", "run", json!({"command": "ls"})),
        ] {
            assert!(learned(request, tool, args, "/w").recipes.is_empty(), "{request}");
        }
        let mut l = Learned::default();
        let w = Path::new("/w");
        let (a, b) = (json!({"command": "ls -S *.log"}), json!({"command": "wc -l big.log"}));
        l.keep("how long is my biggest log file", &[done("run", &a, "big.log\nsmall.log"), done("run", &b, "90")], w, "");
        let page = json!({"command": "nmap 10.0.0.5"});
        l.keep("scan 10.0.0.5", &[Done { tainted: true, ..done("run", &page, "") }], w, "");
        let earlier = json!({"command": "nmap 10.0.0.5"});
        l.keep("scan all open ports", &[done("run", &earlier, "")], w, "my server is 10.0.0.5");
        assert!(l.recipes.is_empty(), "{:?}", l.recipes);
    }

    #[cfg(unix)] // for its commands
    #[test]
    fn forgets_what_stops_working() {
        let w = Path::new("/w");
        let mut l = learned("check disk space", "run", json!({"command": "df -h"}), "/w");
        l.failed("check disk space");
        assert!(l.recall("check disk space", w).is_some());
        l.failed("check disk space");
        assert!(l.recall("check disk space", w).is_none());
    }

    #[cfg(unix)] // for its commands
    #[test]
    fn quoted_text_is_one_slot() {
        let l = learned(
            "find \"port 80 on 10.0.0.1\" in these files",
            "run",
            json!({"command": "grep -rn 'port 80 on 10.0.0.1' ."}),
            "/w",
        );
        let r = l.recall("find \"é 7\" in these files", Path::new("/w")).unwrap();
        assert_eq!(r[0].args, json!({"command": "grep -rn 'é 7' ."}));
    }

    #[test]
    fn remembers_what_worked_after_a_failure() {
        let failed = |line: u8, what: &str| format!("/bin/bash: line {line}: {what}\n[failed with exit code 127]");
        let cmd = |c: &str| json!({"command": c});
        let after = |tool: &str, bad: &Value, out: &str, good: &Value| {
            let mut l = Learned::default();
            l.note(&[Done { ok: false, ..done(tool, bad, out) }, done(tool, good, "fine")]);
            l
        };
        let missing = "python: command not found";
        let l = after("run", &cmd("python a.py"), &failed(1, missing), &cmd("python3 a.py"));
        assert!(l.fix("run", &failed(7, missing)).unwrap().ends_with("worked then: python3 a.py"));
        assert!(l.fix("run", &failed(1, "ruby: command not found")).is_none());
        let (all, range) = (json!({"target": "10.0.0.5", "ports": "all"}), json!({"target": "10.0.0.5", "ports": "1-65535"}));
        let l = after("kali_scan", &all, "error: bad port range", &range);
        assert!(l.fix("kali_scan", "error: bad port range").unwrap().contains("1-65535"));
        // Another file, something else altogether, and a missing yes teach nothing.
        for (bad, out, good) in [
            ("cat a.txt", "cat: a.txt: No such file or directory", "cat b.txt"),
            ("make test", "make: No rule to make target", "ls"),
            ("sudo nmap 10.0.0.5", "Not run: this needs a yes", "nmap 10.0.0.5"),
        ] {
            assert!(after("run", &cmd(bad), out, &cmd(good)).fixes.is_empty(), "{bad}");
        }
    }

    #[test]
    fn hears_a_complaint() {
        assert!(is_complaint("No, I meant the other server") && is_complaint("wrong"));
        assert!(!is_complaint("Now scan 10.0.0.1") && !is_complaint("notes.txt is where?"));
    }
}
