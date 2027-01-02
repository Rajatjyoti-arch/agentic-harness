//! The shelf: every tool that exists beyond the few always shown to the model.
//!
//! Describing 60 tools costs thousands of tokens on every fresh prompt, and small models pick
//! worse as the list grows. So the harness chooses by comparing words in the request with words
//! in the tools, shows the few that fit, and lets the model ask for others by name.

use crate::msg::ToolDef;
use crate::text::{est_tokens, keywords};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Builtin,
    /// `closed` means it promises to return nothing written by strangers.
    Mcp {
        server: String,
        tool: String,
        reads: bool,
        closed: bool,
    },
    Skill(PathBuf),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub def: ToolDef,
    pub source: Source,
    /// Words that identify it strongly: its name, its server, built-in triggers.
    strong: HashSet<String>,
    weak: HashSet<String>,
}

impl Item {
    pub fn new(def: ToolDef, source: Source, triggers: &str) -> Self {
        let mut strong: HashSet<String> = keywords(&def.name).into_iter().collect();
        strong.extend(keywords(triggers));
        if let Source::Mcp { server, .. } = &source {
            strong.extend(keywords(server));
        }
        let mut weak: HashSet<String> = keywords(&def.about).into_iter().collect();
        for (k, v) in def.params["properties"].as_object().into_iter().flatten() {
            weak.extend(keywords(k));
            weak.extend(keywords(v["description"].as_str().unwrap_or("")));
        }
        if source == Source::Builtin {
            weak.clear(); // the triggers say it all
        }
        Self { def, source, strong, weak }
    }
}

/// Words that appear in descriptions of all kinds of tools.
const VAGUE: &[&str] = &[
    "find", "search", "get", "show", "list", "make", "check", "open", "file", "folder", "read", "write", "name", "create", "new",
    "add", "set", "number", "text", "data", "user", "time",
];

/// Items that fit the request, best first.
pub fn rank<'a>(items: &'a [Item], request: &str) -> Vec<(f64, &'a Item)> {
    let words: HashSet<String> = keywords(request).into_iter().collect();
    let mut seen_in: HashMap<&str, usize> = HashMap::new();
    for w in &words {
        let n = items.iter().filter(|i| i.strong.contains(w) || i.weak.contains(w)).count();
        seen_in.insert(w, n);
    }
    let total = items.len() as f64;
    let mut out: Vec<(f64, &Item)> = items
        .iter()
        .filter_map(|i| {
            let (mut score, mut strong, mut weak) = (0.0, 0, 0);
            for w in &words {
                // A word shared by every tool says little about which one is meant.
                let rare = (1.0 + total / (seen_in[w.as_str()].max(1) as f64)).ln();
                if i.strong.contains(w) {
                    score += 3.0 * rare;
                    strong += 1;
                } else if i.weak.contains(w) {
                    score += rare;
                    weak += 1;
                }
            }
            // One word from a description is enough only if it says what the tool is about.
            let telling = words.iter().any(|w| i.weak.contains(w) && seen_in[w.as_str()] <= 2 && !VAGUE.contains(&w.as_str()));
            (strong > 0 || weak > 1 || telling).then_some((score, i))
        })
        .collect();
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.def.name.cmp(&b.1.def.name)));
    out
}

/// The few tools worth showing for this request, within a token budget.
pub fn pick<'a>(items: &'a [Item], request: &str, budget: usize) -> Vec<&'a Item> {
    let mut ranked = rank(items, request);
    let words = keywords(request);
    let named = |i: &Item| matches!(&i.source, Source::Mcp { server, .. } if keywords(server).iter().any(|k| words.contains(k)));
    if ranked.iter().any(|(_, i)| named(i)) {
        // "Use the kali mcp" means that one, and not something of ours that does the same.
        ranked.retain(|(_, i)| i.source != Source::Builtin);
    }
    let best = ranked.first().map_or(0.0, |(s, _)| *s);
    let mut left = budget;
    let mut out = Vec::new();
    for (score, item) in ranked {
        if score < best * 0.45 || out.len() >= 5 {
            continue;
        }
        let cost = est_tokens(&describe(&item.def));
        if cost <= left || out.is_empty() && cost <= budget * 2 {
            left = left.saturating_sub(cost);
            out.push(item);
        }
    }
    out
}

/// One line that tells the model all it needs to call a tool.
pub fn describe(d: &ToolDef) -> String {
    let required = |k: &str| d.params["required"].as_array().is_some_and(|r| r.iter().any(|x| x == k));
    let args: Vec<String> = d.params["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let mut s = k.clone();
            if !required(k) {
                s.push_str(" (optional)");
            }
            if let Some(e) = v["enum"].as_array() {
                let e: Vec<String> = e.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string)).collect();
                s.push_str(&format!(" = {}", e.join(" | ")));
            } else if let Some(t) = v["type"].as_str().filter(|t| *t != "string") {
                s.push_str(&format!(" ({t})"));
            }
            if let Some(a) = v["description"].as_str() {
                s.push_str(&format!(" - {a}"));
            }
            s
        })
        .collect();
    let about = d.about.trim_end_matches('.');
    if args.is_empty() { format!("- {}: {about}", d.name) } else { format!("- {}: {about}. Args: {}", d.name, args.join("; ")) }
}

/// Shrinks a tool description written for large models. Keeps names, types and choices.
pub fn slim(schema: &Value, about: &str) -> Value {
    let docs = arg_docs(about);
    let Some(props) = schema["properties"].as_object() else {
        return json!({"type": "object", "properties": {}});
    };
    let mut out = serde_json::Map::new();
    for (k, v) in props {
        let mut p = serde_json::Map::new();
        let v = simplest(v);
        if let Some(t) = v["type"].as_str() {
            p.insert("type".into(), json!(t));
        }
        if let Some(d) = v["description"].as_str().or(docs.get(k.as_str()).copied()) {
            let d = first_sentence(d, 70);
            if !d.is_empty() {
                p.insert("description".into(), json!(d));
            }
        }
        for key in ["enum", "items"] {
            if !v[key].is_null() {
                let val = if key == "items" {
                    json!({"type": simplest(&v[key])["type"].as_str().unwrap_or("string")})
                } else {
                    v[key].clone()
                };
                p.insert(key.into(), val);
            }
        }
        out.insert(k.clone(), Value::Object(p));
    }
    let mut s = json!({"type": "object", "properties": out});
    if schema["required"].as_array().is_some_and(|r| !r.is_empty()) {
        s["required"] = schema["required"].clone();
    }
    s
}

/// Python servers explain arguments in an "Args:" part of the description, not in the schema.
fn arg_docs(about: &str) -> HashMap<&str, &str> {
    about
        .lines()
        .map(str::trim)
        .skip_while(|l| !matches!(l.to_lowercase().as_str(), "args:" | "arguments:" | "parameters:"))
        .skip(1)
        .take_while(|l| {
            !matches!(l.to_lowercase().as_str(), "returns:" | "return:" | "raises:" | "example:" | "examples:" | "notes:")
        })
        .filter_map(|l| l.trim_start_matches(['-', '*', ' ']).split_once(':'))
        .map(|(k, v)| (k.split([' ', '(']).next().unwrap_or(k).trim_matches('`'), v.trim()))
        .collect()
}

/// "string or null" is just an optional string.
fn simplest(v: &Value) -> Value {
    for k in ["anyOf", "oneOf"] {
        if let Some(options) = v[k].as_array()
            && let Some(real) = options.iter().find(|o| o["type"] != json!("null"))
        {
            let mut r = real.clone();
            if r["description"].is_null() && !v["description"].is_null() {
                r["description"] = v["description"].clone();
            }
            return r;
        }
    }
    if let Some(types) = v["type"].as_array() {
        let mut r = v.clone();
        r["type"] = types.iter().find(|t| *t != "null").cloned().unwrap_or(json!("string"));
        return r;
    }
    v.clone()
}

pub fn first_sentence(s: &str, max: usize) -> String {
    let s = s.trim();
    let line = s.lines().next().unwrap_or("").trim();
    let end = line.find(". ").map_or(line.len(), |i| i + 1);
    crate::text::one_line(line[..end].trim_end_matches('.'), max)
}

pub struct Skill {
    pub name: String,
    pub about: String,
    pub dir: PathBuf,
}

/// Folders with a skill in the standard SKILL.md layout.
pub fn skills_in(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<Skill> {
    let read = |dir: PathBuf| {
        let (name, about) = front_matter(&std::fs::read_to_string(dir.join("SKILL.md")).ok()?);
        let plain = |c: char| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' };
        let name = name.unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned());
        let about = first_sentence(&about.unwrap_or_default(), 140);
        Some(Skill { name: name.chars().map(plain).take(58).collect(), about, dir })
    };
    dirs.into_iter().filter_map(read).collect()
}

pub fn skills(roots: &[PathBuf]) -> Vec<Item> {
    let dirs = roots.iter().flat_map(|r| std::fs::read_dir(r).into_iter().flatten().flatten().map(|e| e.path()));
    let item = |s: Skill| {
        let def = ToolDef::new(&format!("skill_{}", s.name), &s.about, json!({"type": "object", "properties": {}}));
        Item::new(def, Source::Skill(s.dir.join("SKILL.md")), "")
    };
    let mut out: Vec<Item> = skills_in(dirs).into_iter().map(item).collect();
    out.sort_by(|a, b| a.def.name.cmp(&b.def.name));
    out.dedup_by(|a, b| a.def.name == b.def.name);
    out
}

fn front_matter(text: &str) -> (Option<String>, Option<String>) {
    let Some(body) = text.strip_prefix("---") else {
        return (None, None);
    };
    let head = body.split("\n---").next().unwrap_or("");
    let get = |key: &str| {
        let mut lines = head.lines();
        let first = lines.find_map(|l| l.strip_prefix(&format!("{key}:")))?.trim().to_string();
        if matches!(first.as_str(), ">" | "|" | ">-" | "|-" | "") {
            // A folded block: indented lines that follow.
            let block: Vec<&str> = lines.take_while(|l| l.starts_with(' ')).map(str::trim).collect();
            return Some(block.join(" "));
        }
        Some(first.trim_matches(['"', '\'']).to_string())
    };
    (get("name"), get("description"))
}

pub fn skill_text(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let body = text
        .strip_prefix("---")
        .and_then(|b| b.split_once("\n---").map(|(_, rest)| rest.trim_start_matches('-')))
        .unwrap_or(&text);
    let dir = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
    Ok(format!("(files for this skill are in {dir})\n{}", body.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(server: &str, name: &str, about: &str, params: &[&str]) -> Item {
        let props: serde_json::Map<String, Value> =
            params.iter().map(|p| ((*p).to_string(), json!({"type": "string"}))).collect();
        let def = ToolDef::new(&format!("{server}_{name}"), about, json!({"type": "object", "properties": props}));
        Item::new(def, Source::Mcp { server: server.into(), tool: name.into(), reads: false, closed: false }, "")
    }

    fn kali() -> Vec<Item> {
        let mut v = vec![
            tool(
                "kali",
                "nmap_scan",
                "Execute an Nmap scan against a target.",
                &["target", "scan_type", "ports", "additional_args"],
            ),
            tool(
                "kali",
                "gobuster_scan",
                "Execute Gobuster to find directories, DNS subdomains, or virtual hosts.",
                &["url", "mode", "wordlist"],
            ),
            tool("kali", "sqlmap_scan", "Execute SQLmap SQL injection scanner.", &["url", "data"]),
            tool("kali", "hydra_attack", "Execute Hydra password cracking tool.", &["target", "service", "username"]),
            tool("kali", "john_crack", "Execute John the Ripper password cracker.", &["hash_file", "wordlist"]),
        ];
        v.push(tool("mail", "send", "Send an email message.", &["to", "subject", "body"]));
        v.push(tool("mail", "search", "Search email messages.", &["query"]));
        v
    }

    #[test]
    fn picks_the_port_scanner_for_a_port_scan() {
        let mut items = kali();
        items.push(Item::new(
            ToolDef::new("scan_ports", "Find the open TCP ports of a computer", json!({})),
            Source::Builtin,
            "",
        ));
        let got = pick(&items, "use the kali mcp and scan all open ports", 400);
        assert_eq!(got[0].def.name, "kali_nmap_scan");
        assert!(got.iter().all(|i| i.def.name.starts_with("kali")));
        assert_eq!(pick(&items, "which ports are open on 10.0.0.5?", 400)[0].def.name, "scan_ports");
        assert_eq!(pick(&items, "find emails about the invoice", 400)[0].def.name, "mail_search");
        assert!(pick(&items, "write a poem about the sea", 400).is_empty());
    }

    #[test]
    fn respects_the_budget() {
        let items = kali();
        let few = pick(&items, "kali scan target url password", 60);
        assert!(few.len() <= 2, "{}", few.len());
    }

    #[test]
    fn slims_verbose_schemas() {
        let big = json!({
            "$schema": "http://json-schema.org/draft-07/schema#", "title": "nmap_scanArguments", "type": "object",
            "properties": {
                "target": {"title": "Target", "type": "string", "description": "The IP address or hostname to scan. It can also be a range of addresses given in CIDR form."},
                "ports": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "Ports"},
                "mode": {"type": "string", "enum": ["fast", "full"]}
            },
            "required": ["target"], "additionalProperties": false
        });
        let s = slim(
            &big,
            "Scan.\n\nArgs:\n    target: ignored, the schema says it\n    ports (str): Ports or ranges. More text.\n\nReturns:\n    mode: not an argument",
        );
        assert_eq!(s["properties"]["target"]["description"], "The IP address or hostname to scan");
        assert_eq!(s["properties"]["ports"], json!({"type": "string", "description": "Ports or ranges"}));
        assert_eq!(s["properties"]["mode"]["enum"], json!(["fast", "full"]));
        assert_eq!(s["required"], json!(["target"]));
        assert!(est_tokens(&s.to_string()) * 3 < est_tokens(&big.to_string()) * 2);
    }

    #[test]
    fn reads_skill_headers() {
        assert_eq!(
            front_matter("---\nname: pdf\ndescription: >\n  Work with\n  PDF files.\n---\nBody"),
            (Some("pdf".into()), Some("Work with PDF files.".into()))
        );
        assert_eq!(front_matter("no header"), (None, None));
    }
}
