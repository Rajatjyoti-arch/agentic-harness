//! Makes sense of what small models actually write.
//!
//! A 4B model often picks the right action but gets the wrapping wrong: a tool call inside
//! plain text, JSON with a missing brace, `cmd` instead of `command`. Fixing that here costs
//! nothing. Sending it back to the model costs another slow turn.

use crate::msg::ToolDef;
use crate::text::bare;
use crate::{files, verify};
use serde_json::{Map, Value};
use std::ops::Range;
use std::path::Path;

/// Parses JSON, forgiving the usual mistakes. `None` means it is not recoverable, which includes
/// a text that was cut off: closing its quote would turn it into half a file or half a command.
pub fn json(s: &str) -> Option<Value> {
    let s = s.trim();
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        // A JSON object that was itself quoted as a string.
        if let Value::String(inner) = &v
            && inner.trim_start().starts_with('{')
        {
            return json(inner);
        }
        return Some(v);
    }
    let start = s.find('{')?;
    serde_json::from_str(&mend(&s[start..])?).ok()
}

/// One pass that quotes bare keys, swaps quote styles, drops trailing commas, escapes raw
/// newlines and closes whatever was left open.
fn mend(s: &str) -> Option<String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    let mut stack = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            q @ ('"' | '\'') => {
                out.push('"');
                i += 1;
                let mut closed = false;
                while i < c.len() {
                    match c[i] {
                        '\\' if i + 1 < c.len() => {
                            // Keep valid escapes; "\U" in a Windows path is not one.
                            if "\"\\/bfnrtu".contains(c[i + 1]) {
                                out.push('\\');
                            } else if c[i + 1] != '\'' {
                                out.push_str("\\\\");
                            }
                            out.push(c[i + 1]);
                            i += 2;
                        }
                        ch if ch == q => {
                            i += 1;
                            closed = true;
                            break;
                        }
                        '"' => {
                            out.push_str("\\\"");
                            i += 1;
                        }
                        '\n' => {
                            out.push_str("\\n");
                            i += 1;
                        }
                        '\r' => i += 1,
                        '\t' => {
                            out.push_str("\\t");
                            i += 1;
                        }
                        ch => {
                            out.push(ch);
                            i += 1;
                        }
                    }
                }
                if !closed {
                    return None;
                }
                out.push('"');
            }
            open @ ('{' | '[') => {
                stack.push(if open == '{' { '}' } else { ']' });
                out.push(open);
                i += 1;
            }
            close @ ('}' | ']') => {
                trim_comma(&mut out);
                if stack.last() == Some(&close) {
                    stack.pop();
                    out.push(close);
                }
                i += 1;
                if stack.is_empty() {
                    break; // ignore anything after the object
                }
            }
            ch if ch.is_alphabetic() || ch == '_' => {
                let start = i;
                while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '-')) {
                    i += 1;
                }
                let word: String = c[start..i].iter().collect();
                match word.as_str() {
                    "true" | "True" => out.push_str("true"),
                    "false" | "False" => out.push_str("false"),
                    "null" | "None" => out.push_str("null"),
                    _ => {
                        out.push('"');
                        out.push_str(&word);
                        out.push('"');
                    }
                }
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    trim_comma(&mut out);
    if out.trim_end().ends_with(':') {
        out.push_str("null");
    }
    while let Some(close) = stack.pop() {
        out.push(close);
    }
    Some(out)
}

fn trim_comma(out: &mut String) {
    let keep = out.trim_end().len();
    out.truncate(keep);
    if out.ends_with(',') {
        out.pop();
    }
}

/// Finds tool calls written into the text. Returns them and the text with them removed.
/// `names` are the tools that exist. Between the proper tags a name may be a little wrong;
/// elsewhere it must be exact, so ordinary JSON in an answer is left alone.
pub fn calls_in_text(text: &str, names: &[String]) -> (Vec<(String, Value)>, String) {
    for (open, close, tagged) in [
        ("<tool_call>", "</tool_call>", true),
        ("<function_call>", "</function_call>", true),
        ("```tool_call", "```", true),
        ("```json", "```", false),
    ] {
        let (mut found, mut rest, mut left) = (Vec::new(), String::new(), text);
        while let Some(i) = left.find(open) {
            let body = &left[i + open.len()..];
            // The file inside a call can contain the end mark itself, so try the next one too.
            let ends = body.match_indices(close).map(|(j, _)| (j, j + close.len())).chain([(body.len(), body.len())]);
            let hit = ends.take(50).find_map(|(j, after)| Some((call_from(&body[..j], names, tagged)?, after)));
            let after = match hit {
                Some((call, after)) => {
                    rest.push_str(&left[..i]);
                    found.push(call);
                    after
                }
                None => {
                    let after = body.find(close).map_or(body.len(), |j| j + close.len());
                    rest.push_str(&left[..i + open.len() + after]);
                    after
                }
            };
            left = &body[after..];
        }
        if !found.is_empty() {
            rest.push_str(left);
            return (found, rest);
        }
    }
    // The whole reply is a bare call.
    match Some(text.trim()).filter(|t| t.starts_with('{')).and_then(|t| call_from(t, names, false)) {
        Some(call) => (vec![call], String::new()),
        None => (vec![], text.to_string()),
    }
}

fn call_from(s: &str, names: &[String], tagged: bool) -> Option<(String, Value)> {
    let v = json(s)?;
    let v = if v["function"].is_object() { v["function"].clone() } else { v };
    let (key, name) =
        ["tool", "tool_name", "function", "action", "name"].iter().find_map(|k| Some((*k, v[*k].as_str()?.to_string())))?;
    // With a tag it was meant to be one, and it helps the model to hear that there is no such tool.
    if !names.contains(&name) && (!tagged || names.is_empty()) {
        return None;
    }
    let args = ["arguments", "args", "parameters", "input", "action_input"].iter().find_map(|k| v.get(*k)).cloned();
    // The flat form {"tool": "read", "path": "a.txt"}. With "name" it could be any data.
    let args = args.or_else(|| {
        let mut m = v.as_object().cloned().filter(|_| tagged || key != "name")?;
        m.shift_remove(key);
        Some(Value::Object(m))
    })?;
    Some((name, args))
}

/// A call that stands where a command or an address belongs: `table do=sum path=a.csv column=price`.
/// Hints show them in this form.
pub fn as_command<'a>(args: &Value, find: impl Fn(&str) -> Option<&'a ToolDef>) -> Option<(String, Value)> {
    let (name, rest) = args["command"].as_str().or(args["target"].as_str())?.trim().split_once(' ')?;
    let props = &find(name)?.params["properties"];
    let mut found = Map::new();
    let mut last = None;
    for word in rest.split(' ') {
        // What stands in quotes is a text, even if it looks like an argument.
        let quoted = last
            .as_ref()
            .and_then(|k: &String| found[k].as_str())
            .is_some_and(|v| ['"', '\''].iter().any(|q| v.strip_prefix(*q).is_some_and(|rest| !rest.ends_with(*q))));
        match (word.split_once('=').filter(|(k, _)| !quoted && props[*k].is_object()), &last) {
            (Some((k, v)), _) => {
                // Nobody knows which of the two is meant.
                if found.insert(k.to_string(), v.into()).is_some() {
                    return None;
                }
                last = Some(k.to_string());
            }
            (None, Some(k)) => found[k] = format!("{} {word}", found[k].as_str()?).into(),
            (None, None) => return None,
        }
    }
    for v in found.values_mut() {
        *v = v.as_str()?.trim_matches(['"', '\'']).into();
    }
    Some((name.to_string(), found.into()))
}

const ALIASES: &[(&str, &[&str])] = &[
    ("command", &["cmd", "script", "shell_command", "code", "input", "commandline"]),
    ("path", &["file", "file_path", "filepath", "filename", "file_name", "directory", "dir", "folder"]),
    ("content", &["text", "contents", "data", "body", "file_content"]),
    ("old", &["old_text", "old_string", "find", "search", "old_str", "original"]),
    ("new", &["new_text", "new_string", "replace", "replacement", "new_str"]),
    ("text", &["query", "pattern", "search", "keyword", "content", "value"]),
    ("url", &["link", "address", "uri", "href", "target"]),
    ("target", &["url", "link", "element", "host", "ip", "address", "selector", "id"]),
    ("tasks", &["task", "jobs", "items"]),
    ("name", &["file", "pattern", "glob", "tool"]),
    ("start", &["offset", "line", "from", "start_line"]),
    ("host", &["target", "ip", "address", "hostname"]),
];

/// Fits arguments to the tool's schema: unwraps, renames near-miss names, converts types.
pub fn fit_args(def: &ToolDef, args: Value) -> Value {
    let mut args = match args {
        Value::String(s) => json(&s).unwrap_or_else(|| Value::String(s)),
        other => other,
    };
    let Some(props) = def.params["properties"].as_object() else {
        return args;
    };
    let required: Vec<&str> =
        def.params["required"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();

    // {"arguments": {...}} or {"run": {...}} wrapped once more than needed.
    if let Some(m) = args.as_object()
        && m.len() == 1
        && let Some((k, inner)) = m.iter().next()
        && inner.is_object()
        && !props.contains_key(k)
    {
        args = inner.clone();
    }
    // A bare value for a tool with one required argument.
    if !args.is_object() {
        let mut m = Map::new();
        if let (Some(first), false) = (required.first(), args.is_null()) {
            m.insert((*first).to_string(), args);
        }
        args = Value::Object(m);
    }
    let Some(m) = args.as_object_mut() else {
        return args;
    };
    for want in props.keys() {
        if m.contains_key(want) {
            continue;
        }
        let near = m
            .iter()
            .find(|(k, _)| {
                !props.contains_key(*k)
                    && (k.eq_ignore_ascii_case(want)
                        || ALIASES.iter().any(|(name, alts)| name == want && alts.contains(&k.to_lowercase().as_str())))
            })
            .map(|(k, _)| k.clone());
        if let Some(k) = near
            && let Some(v) = m.shift_remove(&k)
        {
            m.insert(want.clone(), v);
        }
    }
    // The only argument a tool needs is missing and one with an unknown name is there.
    let stray: Vec<String> = m.keys().filter(|k| !props.contains_key(*k)).cloned().collect();
    if let ([need], [k]) = (required.as_slice(), stray.as_slice())
        && !m.contains_key(*need)
        && let Some(v) = m.shift_remove(k)
    {
        m.insert((*need).to_string(), v);
    }
    for (k, spec) in props {
        let Some(v) = m.get_mut(k) else { continue };
        if v.is_null() && !required.contains(&k.as_str()) {
            m.shift_remove(k);
            continue;
        }
        convert(v, spec["type"].as_str().unwrap_or(""));
    }
    args
}

fn convert(v: &mut Value, want: &str) {
    let new = match (want, &*v) {
        ("string", Value::Number(n)) => Some(Value::String(n.to_string())),
        ("string", Value::Bool(b)) => Some(Value::String(b.to_string())),
        ("string", Value::Array(a)) if a.iter().all(|x| x.is_string() || x.is_number()) => {
            // A command as a list: ["grep", "two words", "a.txt"].
            let word = |x: &Value| {
                let w = x.as_str().map_or_else(|| x.to_string(), str::to_string);
                if a.len() > 1 && w.contains(char::is_whitespace) { format!("'{}'", w.replace('\'', "'\\''")) } else { w }
            };
            Some(Value::String(a.iter().map(word).collect::<Vec<_>>().join(" ")))
        }
        ("integer", Value::String(s)) => s.trim().parse::<i64>().ok().map(Value::from),
        ("integer", Value::Number(n)) if !n.is_i64() => n.as_f64().map(|f| Value::from(f as i64)),
        ("number", Value::String(s)) => s.trim().parse::<f64>().ok().map(Value::from),
        ("boolean", Value::String(s)) => match s.to_lowercase().as_str() {
            "true" | "yes" | "1" => Some(Value::Bool(true)),
            "false" | "no" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        ("array", Value::String(s)) => {
            Some(serde_json::from_str::<Vec<Value>>(s).map_or_else(|_| serde_json::json!([s]), Value::Array))
        }
        _ => None,
    };
    if let Some(n) = new {
        *v = n;
    }
}

/// `find -exec` ends with `\;`. In `\ ;` a blank has slipped in, and that can't mean anything else.
pub fn end_of_exec(command: &str) -> Option<String> {
    (command.contains("-exec") && command.contains(r"\ ;")).then(|| command.replace(r"\ ;", r"\;"))
}

/// Mends a file whose line breaks were escaped twice, so that it arrived as one line with `\n` in it.
pub fn real_lines(text: &str) -> Option<String> {
    // A single one may as well be a folder.
    typed_breaks(text).filter(|(_, breaks)| *breaks > 1).map(|(lines, _)| lines)
}

/// The same for a file of which only some lines arrived like that.
pub fn real_breaks(text: &str) -> String {
    let real = |l: &str| typed_breaks(l).filter(|(_, breaks)| *breaks > 0).map_or(l.to_string(), |(lines, _)| lines);
    text.split('\n').map(real).collect::<Vec<_>>().join("\n")
}

/// Whether a line of a text has `\n` in it where a new line may be meant.
pub fn has_typed_breaks(text: &str) -> bool {
    text.lines().any(|l| typed_breaks(l).is_some_and(|(_, breaks)| breaks > 0))
}

/// One line with real breaks in place of each `\n`, and how many that are.
fn typed_breaks(text: &str) -> Option<(String, usize)> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut quote, mut breaks, mut i) = (String::new(), None, 0, 0);
    while i < c.len() {
        let (ch, next) = (c[i], c.get(i + 1).copied());
        i += 1;
        match (ch, next) {
            ('\n', _) => return None,
            // In quotes it is part of the program, as in printf "a\nb".
            ('\\', Some('n' | 't')) if quote.is_none() => {
                breaks += usize::from(next == Some('n'));
                out.push(if next == Some('n') { '\n' } else { '\t' });
                i += 1;
            }
            ('\\', Some(n)) => {
                out.extend((!matches!(n, '\\' | '"')).then_some('\\').into_iter().chain([n]));
                i += 1;
            }
            _ => {
                // The one in "don't" begins nothing, the one in f'x' does.
                let letter = |back: usize| i > back && c[i - back - 1].is_alphanumeric();
                let inside = ch == '\'' && letter(1) && (letter(2) || !"frbu".contains(c[i - 2]));
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() && matches!(ch, '"' | '\'') && !inside {
                    quote = Some(ch);
                }
                out.push(ch);
            }
        }
    }
    // Those in C:\new;D:\new are folders. The ones in `else:\n` and `if x:\n    y` are not.
    let drive = (0..c.len()).any(|i| {
        let alnum = |at: usize| c.get(at).is_some_and(|c| c.is_alphanumeric());
        c[i].is_ascii_alphabetic() && c[i + 1..].starts_with(&[':', '\\']) && alnum(i + 4) && (i == 0 || !alnum(i - 1))
    });
    (!drive).then_some((out, breaks))
}

/// What makes a file, and what changes one that is there. "Write a summary of a.py" doesn't.
pub const MAKING: &[&str] =
    &["write", "create", "make", "generate", "save", "put", "implement", "finish", "complete", "add", "build"];
pub const CHANGING: &[&str] = &[
    "finish", "complete", "implement", "fix", "correct", "repair", "change", "update", "edit", "modify", "rewrite", "refactor",
    "improve", "extend", "add",
];
/// Here a function may become shorter. Everywhere else a new version has as many lines.
pub const CODE: &[&str] =
    &["py", "js", "mjs", "ts", "jsx", "tsx", "rs", "go", "c", "h", "cpp", "java", "cs", "rb", "php", "sh", "kt", "swift", "lua"];
/// What stands after ``` if it isn't the ending of the file.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("python", "py"),
    ("python3", "py"),
    ("bash", "sh"),
    ("shell", "sh"),
    ("javascript", "js"),
    ("typescript", "ts"),
    ("rust", "rs"),
    ("c++", "cpp"),
    ("ruby", "rb"),
    ("yaml", "yml"),
    ("markdown", "md"),
];

/// The file that an answer only shows, though the user wants it made or changed: its name, its text,
/// and what comes before and after it.
pub fn shown_file(request: &str, answer: &str, cwd: &Path) -> Option<(String, String, String)> {
    let low = request.to_lowercase();
    if verify::hold(request) || ["show me", "send me", "give me", "tell me", "suggest"].iter().any(|p| low.contains(p)) {
        return None;
    }
    let tests = verify::test_command(request).unwrap_or_default();
    // All names, and whether that is what is to be made or changed.
    let mut names: Vec<(&str, bool)> = Vec::new();
    for s in verify::sentences(request) {
        let [making, changing] = [MAKING, CHANGING].map(|verbs| verify::order(s, verbs).unwrap_or_default());
        for name in s.split_whitespace().map(bare).filter(|n| is_name(n)) {
            let path = files::resolve(cwd, name);
            let order = if path.exists() { &changing } else { &making };
            let meant = first_names(order).contains(&&*name.to_lowercase());
            if !names.iter().any(|(n, _)| *n == name) && !tests.contains(name) && (meant || !name.contains("test")) {
                names.push((name, meant));
            }
        }
    }
    // "settings.json is not valid. Repair it."
    if let [(name, meant)] = &mut names[..] {
        let verbs = if files::resolve(cwd, name).exists() { CHANGING } else { MAKING };
        let it = |s: &str| verify::order(s, verbs).is_some_and(|o| o.split_whitespace().nth(1).map(bare) == Some("it"));
        *meant |= verify::sentences(request).into_iter().any(it);
    }
    let mut found: Vec<(&str, String, String)> = Vec::new();
    let mut parts = answer.split("```");
    let mut rest = parts.next()?.to_string();
    while let (Some(block), Some(after)) = (parts.next(), parts.next()) {
        // With a word right behind it, this mark begins another block inside of the first.
        let (language, code) = block.split_once('\n').filter(|_| after.is_empty() || after.starts_with(['\n', '\r']))?;
        let language = language.trim().to_lowercase();
        let ending = LANGUAGES.iter().find(|(l, _)| *l == language).map_or(language.as_str(), |(_, e)| e);
        let fits = |n: &&(&str, bool)| language.is_empty() || Path::new(n.0).extension().is_some_and(|e| *e == *ending);
        match names.iter().filter(fits).collect::<Vec<_>>()[..] {
            [(name, true)] => found.push((name, code.to_string(), format!("{rest}{after}"))),
            [] | [_] => {}
            _ => return None,
        }
        rest.push_str(&format!("```{block}```{after}"));
    }
    let now = |name: &str| std::fs::read_to_string(files::resolve(cwd, name)).unwrap_or_default().replace("\r\n", "\n");
    found.retain(|(name, code, _)| now(name).trim_end() != code.trim_end());
    // Short ones around it may show how to use it.
    found.sort_by_key(|(_, code, _)| std::cmp::Reverse(code.len()));
    let (name, code, rest) = found.first()?;
    let whole = complete(&now(name), code, CODE.iter().any(|e| name.ends_with(&format!(".{e}"))));
    let clear = found.get(1).is_none_or(|(_, other, _)| other.len() * 2 < code.len());
    (whole && clear).then(|| (name.to_string(), code.clone(), rest.trim().to_string()))
}

fn is_name(word: &str) -> bool {
    Path::new(bare(word)).extension().is_some()
}

/// Those right after a verb: "a.py and b.py" in "write a.py and b.py that read c.csv".
fn first_names(order: &str) -> Vec<&str> {
    let from = order.split_whitespace().skip_while(|w| !is_name(w));
    from.take_while(|w| is_name(w) || ["and", "the"].contains(w)).filter(|w| is_name(w)).map(bare).collect()
}

/// Whether a new version has everything in it. Small models like to show only what they changed,
/// or end with "the rest stays as it is".
fn complete(old: &str, new: &str, code: bool) -> bool {
    let had: Vec<&str> = old.lines().map(str::trim_end).collect();
    let has: Vec<&str> = new.lines().map(str::trim_end).collect();
    let gone: Vec<&&str> = had.iter().filter(|l| l.contains(char::is_alphanumeric) && !has.contains(l)).collect();
    let added: Vec<&&str> = has.iter().filter(|l| !l.is_empty() && !had.contains(l)).collect();
    let stands_for_more = |l: &&&str| {
        let low = l.to_lowercase();
        l.trim() == "..."
            || ["rest of", "the rest", "unchanged", "existing code", "same as before"].iter().any(|p| low.contains(p))
    };
    // A line at the left edge may change, but what it is about has to be there.
    let word = |c: char| !(c.is_alphanumeric() || c == '_');
    let known = |l: &&&str| {
        let longest = l.split(word).rev().max_by_key(|w| w.len()).unwrap_or("");
        l.starts_with([' ', '\t']) || new.split(word).any(|w| w == longest)
    };
    let stays = if code { gone.iter().all(known) && files::lost(old, new).is_empty() } else { gone.len() <= added.len() };
    stays && new.len() * 3 > old.len() * 2 && (old.is_empty() || !added.iter().any(stands_for_more))
}

/// The names small models reach for, mapped to the tool that does it here.
const NAME_ALIASES: &[(&str, &[&str])] = &[
    (
        "run",
        &[
            "bash", "shell", "sh", "terminal", "execute", "exec", "command", "run_command", "execute_command", "run_shell",
            "powershell", "cmd", "run_terminal_cmd", "run_shell_command",
        ],
    ),
    ("read", &["read_file", "cat", "open_file", "view", "view_file", "get_file", "file_read", "type"]),
    ("write", &["write_file", "create_file", "save_file", "file_write", "create", "save"]),
    ("edit", &["edit_file", "replace", "str_replace", "modify", "update_file", "replace_in_file", "file_edit"]),
    ("web", &["fetch", "web_fetch", "http_get", "get_url", "open_url", "browse", "curl"]),
    ("browser", &["browser_navigate", "navigate", "browser_open", "browser_click"]),
    ("delegate", &["spawn", "subagent", "sub_agent", "task", "swarm", "agents"]),
];

/// Resolves a tool name the model wrote to one that exists.
pub fn tool_name(wrote: &str, exists: &[String]) -> Option<String> {
    let clean = wrote.trim().trim_start_matches("functions.").trim_matches(['"', '`', '\'']);
    if let Some(n) = exists.iter().find(|n| *n == clean) {
        return Some(n.clone());
    }
    let low = clean.to_lowercase().replace('-', "_");
    if let Some(n) = exists.iter().find(|n| n.to_lowercase().replace('-', "_") == low) {
        return Some(n.clone());
    }
    if let Some((n, _)) = NAME_ALIASES.iter().find(|(_, alts)| alts.contains(&low.as_str()))
        && exists.iter().any(|e| e == n)
    {
        return Some((*n).to_string());
    }
    // An MCP tool named without its server ("nmap_scan" for "kali_nmap_scan"), or a small typo.
    let mut ends = exists.iter().filter(|n| {
        let n = n.to_lowercase();
        n.ends_with(&format!("_{low}")) || n.ends_with(&format!("/{low}"))
    });
    if let (Some(n), None) = (ends.next(), ends.next()) {
        return Some(n.clone());
    }
    exists
        .iter()
        .map(|n| (distance(&low, &n.to_lowercase()), n))
        .filter(|(d, n)| *d <= 1 && n.len() > 4)
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n.clone())
}

/// Short texts that small models garble when they copy them out of a file: they write them inside of
/// JSON, where `","` would end one text and begin the next. Qwen3 4B gets `", "` wrong 6 times of 9.
const FRAGILE: [&str; 4] = [r#"",""#, r#"", ""#, r#"": ""#, r#""</""#];

/// Whether this can be what it made of one. `bars`: a `|` may be meant.
fn slip(right: &str, wrong: &str, bars: bool) -> bool {
    let inner = &wrong[1..wrong.len() - 1];
    match (right, wrong) {
        (r#"",""#, r#""|""#) => !bars,
        (r#"", ""#, r#""., ""#) | (r#""</""#, r#""<""#) => true,
        // `"", " "` and `":\ "`. Nobody writes that, but `"\n"` and `"\\"` are fine.
        _ => inner.contains(['"', '\\']) && !inner.contains(char::is_alphanumeric) && ![r#"\""#, r"\\"].contains(&inner),
    }
}

/// Where a line has such a slip, and what belongs there: it is otherwise the same as one in the file.
/// shortcut: finds one in a line; compare all quoted texts once a model is seen to garble two.
fn garbled(line: &str, was: &str, piece: bool, bars: bool) -> Option<(Range<usize>, &'static str)> {
    let quotes: Vec<usize> = line.match_indices('"').map(|(i, _)| i).collect();
    FRAGILE.into_iter().find_map(|right| {
        was.match_indices(right).find_map(|(i, _)| {
            let (before, after) = (&was[..i], &was[i + right.len()..]);
            let fits = |r: &Range<usize>| {
                let (left, rest) = (&line[..r.start], &line[r.end..]);
                left == before && rest == after || piece && before.ends_with(left) && after.starts_with(rest)
            };
            let texts =
                quotes.iter().flat_map(|a| quotes.iter().filter(move |b| (*a + 2..*a + 8).contains(*b)).map(|b| *a..*b + 1));
            texts.filter(fits).find(|r| slip(right, &line[r.clone()], bars)).map(|r| (r, right))
        })
    })
}

/// Puts such slips right in a call of `write` or `edit`.
pub fn mend_copies(file: &str, args: &mut Value, bars: bool) {
    let was: Vec<&str> = file.lines().map(str::trim).filter(|l| FRAGILE.iter().any(|f| l.contains(f))).collect();
    let mut known = vec![];
    // Nobody has seen a bar that a text could be split at.
    if !bars && file.contains(r#"split(",")"#) && !file.contains(r#""|""#) {
        known.push((r#"split("|")"#.to_string(), r#"split(",")"#));
    }
    for part in ["old", "content", "new"] {
        let Some(mut text) = args[part].as_str().map(str::to_string) else { continue };
        // Next to the right line, or where that isn't replaced, one like it is new.
        let replaced = |w: &str| part != "new" || args["old"].as_str().is_some_and(|old| old.contains(w));
        let copied: Vec<&&str> = was.iter().filter(|w| part == "old" || !text.contains(**w) && replaced(w)).collect();
        for line in text.clone().lines().map(str::trim).filter(|l| !file.contains(l)) {
            // The text to replace has to be in the file, so any piece of a line will do.
            let Some((at, right)) = copied.iter().find_map(|w| garbled(line, w, part == "old", bars)) else { continue };
            text = text.replace(line, &format!("{}{right}{}", &line[..at.start], &line[at.end..]));
            let wrong = &line[at];
            if part == "old" && !file.contains(wrong) {
                known.push((wrong.to_string(), right));
            }
        }
        for (wrong, right) in &known {
            text = text.replace(wrong, right);
        }
        // Where nothing else has changed, this was what the model wanted to change.
        if part == "old" || args["old"] != text.as_str() && text.trim_end() != file.trim_end() {
            args[part] = text.into();
        }
    }
}

/// The part of a path below a folder.
pub fn from_here(folder: &Path, path: &str) -> Option<String> {
    let rest = Path::new(path).strip_prefix(folder).ok()?.to_str()?;
    (!rest.is_empty()).then(|| rest.to_string())
}

/// A path below a folder that doesn't exist, and whose name differs from this one by a slip. Nobody
/// may have spoken of it.
pub fn mistyped(cwd: &Path, path: &str, known: impl Fn(&str) -> bool) -> Option<String> {
    let all: Vec<_> = Path::new(path).components().collect();
    let (folder, rest) = all.split_at_checked(cwd.components().count())?;
    let folder: std::path::PathBuf = folder.iter().collect();
    let (near, here) = (folder.to_str()?, cwd.to_str()?);
    let slip = Path::new(path).is_absolute() && !folder.exists() && here.len() > 8 && (1..3).contains(&distance(near, here));
    let wrong = folder.components().zip(cwd.components()).find(|(a, b)| a != b)?.0.as_os_str().to_str()?;
    let rest: std::path::PathBuf = rest.iter().collect();
    (slip && !known(wrong)).then(|| cwd.join(rest).to_string_lossy().into_owned())
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (diag + usize::from(ca != *cb)).min(row[j] + 1).min(row[j + 1] + 1);
            diag = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json as j;

    #[test]
    fn what_was_miscopied_into_json_is_put_right() {
        let file = r#"a, b = l.split(",")
print(", ".join(t))
d = {": ": 1}
x = "<" + t + ">" + "</" + t
y = z
"#;
        let mend = |mut args: Value, bars| {
            mend_copies(file, &mut args, bars);
            args
        };
        // All of these have been seen.
        for (right, wrong) in [
            (r#"l.split(",")"#, r#"l.split("|")"#),
            (r#"", ".join"#, r#""., ".join"#),
            (r#"", ".join"#, r#""", " ".join"#),
            (r#"", ".join"#, r#""\, ".join"#),
            (r#"", ".join"#, r#""\", ".join"#),
            (r#"{": ""#, r#"{":\ ""#),
            (r#""</" + t"#, r#""<" + t"#),
            (r#""</" + t"#, r#""\" + t"#),
        ] {
            // In a whole file, and in a piece of it that is replaced.
            let at = file.rfind(right).unwrap();
            let wrote = format!("# new\n{}{wrong}{}", &file[..at], &file[at + right.len()..]);
            assert_eq!(mend(j!({"content": wrote}), false)["content"], format!("# new\n{file}"), "{wrong}");
            let line = |s: &str| s.lines().find(|l| l.contains(if s == file { right } else { wrong })).unwrap().to_string();
            let (old, bad) = (line(file), line(&wrote));
            let mended = mend(j!({"old": bad, "new": format!("{bad}  # done")}), false);
            assert_eq!(mended["old"], old, "{wrong}");
            assert!(right.starts_with("\"</") || mended["new"] == format!("{old}  # done"), "{mended}");
        }
        // These may well be meant.
        for fine in [
            j!({"content": "w.strip(\"., \")\n\"<\" + b\nprint(\"\\n\".join(t))"}),
            j!({"old": "y = z", "new": "y = \"<\" + t"}),
            j!({"old": "print(\", \".join(t))", "new": "print(\",\".join(t))"}),
            j!({"old": "print(\", \".join(t))", "new": "print(\"\", \"\".join(t))"}),
            j!({"content": format!("{file}u = \"<\" + t\nprint(\"|\".join(t))")}),
            j!({"old": "y = z", "new": "y = z\nx = \"<\" + t + \">\" + \"<\" + t"}),
        ] {
            assert_eq!(mend(fine.clone(), false), fine);
        }
        let bar = j!({"content": "c = l.split(\"|\")"});
        assert_eq!(mend(bar.clone(), true), bar);
        assert_eq!(mend(bar, false), j!({"content": "c = l.split(\",\")"}));
    }

    #[test]
    fn blanks_and_line_breaks_that_slipped_in() {
        assert_eq!(end_of_exec(r"find . -exec wc -l {} \ ; | sort").unwrap(), r"find . -exec wc -l {} \; | sort");
        assert_eq!(end_of_exec(r"find . -exec wc -l {} \;").or(end_of_exec(r"ls my\ ;ls")), None);
        let wrote = r#"def f(x):\n    # don't\n    print("a\nb", 'c')\n\treturn x\n"#;
        assert!(has_typed_breaks("a\\nb") && has_typed_breaks("one\ntwo\\nthree") && !has_typed_breaks("print(\"a\\nb\")"));
        assert_eq!(real_lines(wrote).unwrap(), "def f(x):\n    # don't\n    print(\"a\\nb\", 'c')\n\treturn x\n");
        let class = r"class A:\n    def f(self, x):\n        if x:\n            return x\n        else:\n            return 0\n";
        assert_eq!(real_lines(class).unwrap().lines().count(), 6);
        for fine in [r#"printf "a\nb\n""#, "a\nb \\n c", "one line", r"C:\new", r"set PATH=%PATH%;C:\nodejs;C:\nginx"] {
            assert_eq!(real_lines(fine), None, "{fine}");
        }
    }

    #[test]
    fn mends_broken_json() {
        for (bad, want) in [
            (r#"{"command": "ls -la""#, j!({"command": "ls -la"})),
            (r#"{'path': 'a.txt', }"#, j!({"path": "a.txt"})),
            (r#"{path: "a.txt", start: 5}"#, j!({"path": "a.txt", "start": 5})),
            ("{\"content\": \"a\nb\"}", j!({"content": "a\nb"})),
            (r#"{"path": "C:\Users\me"}"#, j!({"path": "C:\\Users\\me"})),
            (r#"{"a": [1, 2, {"b": True"#, j!({"a": [1, 2, {"b": true}]})),
            (r#"{"q": "say "}"#, j!({"q": "say "})),
            (r#""{\"command\": \"ls\"}""#, j!({"command": "ls"})),
        ] {
            assert_eq!(json(bad), Some(want), "input: {bad}");
        }
        assert_eq!(json("no braces here"), None);
        assert_eq!(json(r#"{"path": "a.sh", "content": "rm -rf /tmp/x"#), None, "half a file is worse than none");
    }

    #[test]
    fn reads_calls_written_as_text() {
        let names = ["run", "read", "write"].map(String::from);
        let (calls, rest) = calls_in_text(
            "Let me look.\n<tool_call>\n{\"name\": \"run\", \"arguments\": {\"command\": \"ls\"}}\n</tool_call>",
            &names,
        );
        assert_eq!(calls, vec![("run".into(), j!({"command": "ls"}))]);
        assert_eq!(rest, "Let me look.\n");

        let (calls, _) = calls_in_text("```json\n{\"tool\": \"read\", \"path\": \"a.txt\"}\n```", &names);
        assert_eq!(calls, vec![("read".into(), j!({"path": "a.txt"}))]);

        let (calls, _) = calls_in_text("<tool_call>{\"name\": \"run\", \"arguments\": {\"command\": \"ls\"}", &names);
        assert_eq!(calls.len(), 1, "an unclosed tag still counts");

        let file = r#"```json
{"name": "write", "arguments": {"path": "a.md", "content": "use:\n```\nls\n```\ndone"}}
```"#;
        let (calls, _) = calls_in_text(file, &names);
        assert_eq!(calls[0].1["content"], "use:\n```\nls\n```\ndone", "the end mark inside the file is not the end");
    }

    #[test]
    fn reads_a_call_that_stands_in_a_command() {
        let write = def(j!({"properties": {"path": {"type": "string"}, "content": {"type": "string"}}}));
        let call =
            |cmd: &str| as_command(&j!({"command": cmd}), |name| (name == "write").then_some(&write)).map(|(_, args)| args);
        let want = j!({"path": "app.ini", "content": "[data] name=x path=data.csv"});
        assert_eq!(call("write path=app.ini content=\"[data] name=x path=data.csv\""), Some(want));
        assert_eq!(call("write path=app.ini content=two words"), Some(j!({"path": "app.ini", "content": "two words"})));
        assert_eq!(call("write path=app.ini content=x path=data.csv"), None);
        assert_eq!(call("ls path=app.ini"), None);
    }

    #[test]
    fn leaves_ordinary_json_answers_alone() {
        let names = ["run", "write"].map(String::from);
        for text in [
            "Here is the config:\n```json\n{\"name\": \"my-app\", \"port\": 80}\n```\nDone.",
            "```json\n{\"name\": \"run\", \"port\": 80}\n```",
            "```json\n{\"action\": \"create\", \"id\": 5}\n```",
        ] {
            let (calls, rest) = calls_in_text(text, &names);
            assert!(calls.is_empty(), "{text}");
            assert_eq!(rest, text);
        }
    }

    fn def(params: Value) -> ToolDef {
        ToolDef::new("t", "", params)
    }

    #[test]
    fn fits_arguments_to_the_schema() {
        let run = def(j!({"properties": {"command": {"type": "string"}}, "required": ["command"]}));
        for given in [
            j!({"cmd": "ls"}),
            j!({"arguments": {"command": "ls"}}),
            j!("ls"),
            j!("{\"command\": \"ls\"}"),
            j!({"whatever": "ls"}),
        ] {
            assert_eq!(fit_args(&run, given.clone()), j!({"command": "ls"}), "{given}");
        }
        let read = def(j!({"properties": {"path": {"type": "string"}, "start": {"type": "integer"}}, "required": ["path"]}));
        assert_eq!(fit_args(&read, j!({"file_path": "a", "start": "12"})), j!({"path": "a", "start": 12}));
        assert_eq!(fit_args(&read, j!({"path": "a", "start": null})), j!({"path": "a"}));
        let many = def(j!({"properties": {"tasks": {"type": "array"}}, "required": ["tasks"]}));
        assert_eq!(fit_args(&many, j!({"tasks": "one"})), j!({"tasks": ["one"]}));
        assert_eq!(fit_args(&run, j!({"command": ["grep", "it's two", "a.txt"]})), j!({"command": r"grep 'it'\''s two' a.txt"}));
        // Which of two it was meant to be can't be told, so the model is asked.
        let edit = def(j!({"properties": {"path": {"type": "string"}, "old": {"type": "string"}}, "required": ["path", "old"]}));
        assert_eq!(fit_args(&edit, j!({"path": "a", "note": "x"})), j!({"path": "a", "note": "x"}));
    }

    #[test]
    fn resolves_near_miss_tool_names() {
        let have: Vec<String> = ["run", "read", "kali_nmap_scan"].map(String::from).to_vec();
        let get = |n: &str| tool_name(n, &have);
        assert_eq!(get("bash").as_deref(), Some("run"));
        assert_eq!(get("read_file").as_deref(), Some("read"));
        assert_eq!(get("nmap_scan").as_deref(), Some("kali_nmap_scan"));
        assert_eq!(get("kali_nmap_scann").as_deref(), Some("kali_nmap_scan"));
        assert_eq!(get("teleport"), None);
    }
    #[test]
    fn finds_a_file_that_is_only_shown() {
        let dir = std::env::temp_dir().join(format!("sahayak-shown-{}", crate::sys::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.py"), "def f():\n    pass\n\ndef g():\n    pass\n").unwrap();
        std::fs::write(dir.join("todo.md"), "Finish it").unwrap();
        std::fs::write(dir.join("b.txt"), "Dear Sir,\r\npay now.\r\n\r\nBob\r\n").unwrap();
        let shown = |request: &str, answer: &str| shown_file(request, answer, &dir);
        let q = "Read todo.md and finish a.py so that the tests pass. They run with: python3 -m unittest a_test";
        let code = "def f():\n    return 1\n\ndef g():\n    return 2\n";
        let answer = format!("Here it is:\n\n```python\n{code}```\n\nTry it:\n```bash\npython3 a.py\n```");
        let (name, text, rest) = shown(q, &answer).unwrap();
        assert_eq!((name.as_str(), text.as_str()), ("a.py", code));
        assert_eq!(rest, "Here it is:\n\n\n\nTry it:");
        assert!(shown("Create the script now.sh that prints the date.", "```bash\ndate\n```").is_some());
        let polite = "Dear Sir,\nplease pay.\n\nBob\n";
        let both = format!("Now:\n```\nDear Sir,\npay now.\n\nBob\n```\nBetter:\n```\n{polite}```");
        assert_eq!(shown("Improve b.txt", &both).unwrap().1, polite, "a quote is no new version");
        assert_eq!(shown("Can you improve b.txt?", &format!("```\n{polite}```")).unwrap().1, polite);
        assert!(shown("b.txt sounds rude. Rewrite it, please.", &format!("```\n{polite}```")).is_some());
        assert!(shown("I have read b.txt. Is it rude?", &format!("```\n{polite}```")).is_none());
        for (request, answer) in [
            // Only a part of the file, or cut off.
            (q, "```python\ndef f():\n    return 1\n```"),
            (q, "```python\ndef f():\n    return 1\n\ndef g():\n    return 2\n"),
            ("Improve b.txt", "```\nDear Sir,\nplease pay.\n(the rest stays the same)\n```"),
            ("Improve b.txt", "```\nDear Sir,\nplease pay now, thanks.\n```"),
            // It belongs into another file, or is an example of one.
            ("Rewrite b.txt as c.txt", &format!("```\n{polite}```")),
            ("Write c.py, it reads d.csv", "```csv\na,b\n```"),
            // Not yet.
            ("Improve b.txt, but show me your version first", &format!("```\n{polite}```")),
            ("Improve b.txt?", &format!("```\n{polite}```")),
            // Nobody asked for a change, or for a file.
            ("How can I improve a.py?", &answer),
            ("Explain a.py", &answer),
            ("Write a summary of a.py", &answer),
            ("Write a python function that adds two numbers.", &answer),
            // Two versions.
            (q, &format!("```python\n{code}```\nor\n```python\n{code}\n```")),
        ] {
            assert_eq!(shown(request, answer), None, "{request}: {answer}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_slip_in_a_long_path() {
        let on_this = |p: &str| if cfg!(windows) { p.replace("/tmp", "C:/tmp").replace('/', "\\") } else { p.to_string() };
        let here = on_this("/tmp/sahayak-bench-17983/run-length");
        let here = Path::new(&here);
        let slip = on_this("/tmp/sahay-ak-bench-17983/run-length/src/a.py");
        let right = on_this("/tmp/sahayak-bench-17983/run-length/src/a.py");
        assert_eq!(mistyped(here, &slip, |_| false).as_ref(), Some(&right));
        assert_eq!(from_here(here, &right), Some(on_this("src/a.py")));
        for other in ["src/a.py", "/etc/passwd", "/tmp/b.py", "/tmp/sahayak-bench-99999/run-length/a.py"] {
            assert_eq!(mistyped(here, &on_this(other), |_| false), None, "{other}");
        }
        assert_eq!(mistyped(here, &right, |_| false), None);
        assert_eq!(mistyped(here, &slip, |name| "../sahay-ak-bench-17983/run-length".contains(name)), None);
        assert_eq!((from_here(here, "a.py"), from_here(here, here.to_str().unwrap())), (None, None));
    }
}
