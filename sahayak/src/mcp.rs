//! MCP servers. They stay asleep until one of their tools is needed.
//!
//! Most servers are Python or Node programs that take 50-150 MB each. Their tool lists rarely
//! change, so the list is saved on disk and the program is started only when a tool is called.

use crate::cancel::Cancel;
use crate::config::ServerSpec;
use crate::msg::ToolDef;
use crate::shelf::{Item, Source, first_sentence, slim};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Servers answer with the newest version they know that is not newer than this.
const PROTOCOL: &str = "2025-06-18";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "inputSchema")]
    pub schema: Value,
    #[serde(default)]
    pub annotations: Value,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    spec: String,
    tools: Vec<Tool>,
}

pub struct Mcp {
    dir: PathBuf,
    servers: BTreeMap<String, Entry>,
}

struct Entry {
    /// Apart from the server, so it can be read while a long call is running.
    tools: RefCell<Option<Vec<Tool>>>,
    server: tokio::sync::Mutex<Server>,
}

struct Server {
    spec: ServerSpec,
    link: Option<Link>,
}

enum Link {
    Stdio(Box<Stdio_>),
    Http(Http),
}

struct Stdio_ {
    _child: Child,
    input: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    errors: Arc<Mutex<VecDeque<String>>>,
    next: u64,
}

struct Http {
    client: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    session: Option<String>,
    version: String,
    next: u64,
}

fn fingerprint(spec: &ServerSpec) -> String {
    crate::receipts::hex(&serde_json::to_vec(spec).unwrap_or_default())
}

impl Mcp {
    pub fn new(home: &Path, specs: &BTreeMap<String, ServerSpec>) -> Self {
        let dir = home.join("mcp");
        let servers = specs
            .iter()
            .filter(|(_, s)| !s.disabled)
            .map(|(name, spec)| {
                let tools = std::fs::read_to_string(dir.join(format!("{name}.json")))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Saved>(&t).ok())
                    .filter(|s| s.spec == fingerprint(spec))
                    .map(|s| s.tools);
                let server = tokio::sync::Mutex::new(Server { spec: spec.clone(), link: None });
                (name.clone(), Entry { tools: RefCell::new(tools), server })
            })
            .collect();
        Self { dir, servers }
    }

    pub fn names(&self) -> Vec<String> {
        self.servers.keys().cloned().collect()
    }

    /// Servers whose tools we have never listed.
    pub fn unknown(&self) -> Vec<String> {
        self.servers.iter().filter(|(_, e)| e.tools.borrow().is_none()).map(|(n, _)| n.clone()).collect()
    }

    /// Starts a server, lists its tools and remembers them. One that can't be started is
    /// remembered without any, or it would hold up every start from now on.
    pub async fn refresh(&self, name: &str, cancel: &Cancel) -> Result<usize, String> {
        let entry = self.entry(name)?;
        let mut s = entry.server.lock().await;
        let got = match s.connect(cancel).await {
            Ok(()) => s.list(cancel).await,
            Err(e) => Err(e),
        };
        let known = entry.tools.borrow().is_some();
        if got.is_ok() || !known && !cancel.is_set() {
            let saved = Saved { spec: fingerprint(&s.spec), tools: got.as_ref().cloned().unwrap_or_default() };
            let _ = crate::config::save_json(&self.dir.join(format!("{name}.json")), &saved);
            *entry.tools.borrow_mut() = Some(saved.tools);
        }
        got.map(|tools| tools.len())
    }

    pub fn shelf(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for (name, e) in &self.servers {
            for t in e.tools.borrow().iter().flatten() {
                let own = t.name.starts_with(&format!("{name}_")) || t.name.starts_with(&format!("{name}-"));
                let shown: String = if own { t.name.clone() } else { format!("{name}_{}", t.name) }
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' })
                    .take(64)
                    .collect();
                let def = ToolDef::new(
                    &shown,
                    &first_sentence(&crate::text::visible(t.description.clone()), 140),
                    slim(&t.schema, &t.description),
                );
                let source = Source::Mcp {
                    server: name.clone(),
                    tool: t.name.clone(),
                    reads: t.annotations["readOnlyHint"] == json!(true),
                    closed: t.annotations["openWorldHint"] == json!(false),
                };
                out.push(Item::new(def, source, ""));
            }
        }
        out
    }

    fn entry(&self, name: &str) -> Result<&Entry, String> {
        self.servers.get(name).ok_or_else(|| format!("there is no MCP server called {name}"))
    }

    /// Calls a tool, starting its server if needed. The error side holds the server's own words.
    pub async fn call(&self, server: &str, tool: &str, args: &Value, limit: Duration, cancel: &Cancel) -> Result<String, String> {
        let mut s = self.entry(server)?.server.lock().await;
        s.connect(cancel).await?;
        let params = json!({"name": tool, "arguments": args});
        let mut got = s.request("tools/call", &params, limit, cancel).await;
        if got.as_ref().is_err_and(|e| e.starts_with(GONE)) {
            // It was no longer there to receive this call, so nothing can have been done twice.
            s.link = None;
            s.connect(cancel).await?;
            got = s.request("tools/call", &params, limit, cancel).await;
        }
        if got.as_ref().is_err_and(|e| e.starts_with(CRASHED)) {
            s.link = None;
        }
        let r = got?;
        let text = content_text(&r);
        if r["isError"] == json!(true) { Err(text) } else { Ok(text) }
    }
}

const GONE: &str = "the server is gone";
const CRASHED: &str = "the server stopped before it answered, so this may or may not have been done";

fn content_text(r: &Value) -> String {
    let mut parts = Vec::new();
    for c in r["content"].as_array().into_iter().flatten() {
        match c["type"].as_str() {
            Some("text") => parts.push(c["text"].as_str().unwrap_or("").to_string()),
            Some("resource") => parts.push(
                c["resource"]["text"].as_str().map_or_else(|| format!("[resource {}]", c["resource"]["uri"]), str::to_string),
            ),
            Some(kind) => parts.push(format!("[{kind} left out]")),
            None => {}
        }
    }
    if parts.iter().all(|p| p.trim().is_empty()) && !r["structuredContent"].is_null() {
        return r["structuredContent"].to_string();
    }
    parts.join("\n")
}

impl Server {
    async fn connect(&mut self, cancel: &Cancel) -> Result<(), String> {
        if self.link.is_some() {
            return Ok(());
        }
        self.link = Some(match (&self.spec.url, &self.spec.command) {
            (Some(url), _) => Link::Http(Http {
                client: crate::web::client(url).connect_timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?,
                url: url.clone(),
                headers: self.spec.headers.iter().map(|(k, v)| (k.clone(), from_env(v))).collect(),
                session: None,
                version: String::new(),
                next: 0,
            }),
            (None, Some(cmd)) => Link::Stdio(Box::new(start(cmd, &self.spec)?)),
            (None, None) => return Err("this MCP server has neither a command nor a url".into()),
        });
        let hello = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "sahayak", "version": env!("CARGO_PKG_VERSION")},
        });
        let r = match self.request("initialize", &hello, Duration::from_secs(90), cancel).await {
            Ok(r) => r,
            Err(e) => {
                self.link = None;
                return Err(e);
            }
        };
        if let Some(Link::Http(h)) = &mut self.link {
            h.version = r["protocolVersion"].as_str().unwrap_or(PROTOCOL).to_string();
        }
        self.notify("notifications/initialized", json!({})).await
    }

    async fn list(&mut self, cancel: &Cancel) -> Result<Vec<Tool>, String> {
        let mut out = Vec::new();
        let mut params = json!({});
        for _ in 0..50 {
            let r = self.request("tools/list", &params, Duration::from_secs(60), cancel).await?;
            for t in r["tools"].as_array().into_iter().flatten() {
                out.extend(serde_json::from_value::<Tool>(t.clone()));
            }
            match r["nextCursor"].as_str().filter(|c| !c.is_empty()) {
                Some(c) => params = json!({"cursor": c}),
                None => break,
            }
        }
        Ok(out)
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let send = async {
            match &mut self.link {
                Some(Link::Stdio(s)) => s.send(&msg).await,
                Some(Link::Http(h)) => h.post(&msg).await.map(|_| ()),
                None => Ok(()),
            }
        };
        // Nothing depends on the answer, so a slow server must not hold us up.
        tokio::time::timeout(Duration::from_secs(2), send).await.unwrap_or(Ok(()))
    }

    async fn request(&mut self, method: &str, params: &Value, limit: Duration, cancel: &Cancel) -> Result<Value, String> {
        let Some(link) = &mut self.link else {
            return Err(GONE.into());
        };
        let id = match link {
            Link::Stdio(s) => {
                s.next += 1;
                s.next
            }
            Link::Http(h) => {
                h.next += 1;
                h.next
            }
        };
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let work = async {
            match link {
                Link::Stdio(s) => {
                    s.send(&msg).await?;
                    s.wait_for(id).await
                }
                Link::Http(h) => {
                    let body = h.post(&msg).await?;
                    find_reply(&body, id).ok_or_else(|| format!("no answer to {method}"))?
                }
            }
        };
        let got = tokio::select! {
            biased;
            () = cancel.wait() => Err("stopped by the user".to_string()),
            r = tokio::time::timeout(limit, work) => {
                r.unwrap_or_else(|_| Err(format!("no answer within {} seconds", limit.as_secs())))
            }
        };
        if got.is_err() && (cancel.is_set() || got.as_ref().is_err_and(|e| e.starts_with("no answer within"))) {
            let _ = self.notify("notifications/cancelled", json!({"requestId": id})).await;
        }
        got
    }
}

fn result_of(v: &Value) -> Result<Value, String> {
    if v["error"].is_object() {
        return Err(v["error"]["message"].as_str().unwrap_or("unknown error").to_string());
    }
    Ok(v["result"].clone())
}

/// `${NAME}` in a header is replaced from the environment, so keys stay out of the file.
fn from_env(v: &str) -> String {
    let (mut out, mut rest) = (String::new(), v);
    while let Some((before, name, after)) = rest.split_once("${").and_then(|(a, r)| r.split_once('}').map(|(n, r)| (a, n, r))) {
        out.push_str(before);
        out.push_str(&std::env::var(name).unwrap_or_default());
        rest = after;
    }
    out + rest
}

fn start(cmd: &str, spec: &ServerSpec) -> Result<Stdio_, String> {
    let program = crate::sys::which(cmd).ok_or_else(|| format!("can't find the program \"{cmd}\""))?;
    let mut c = Command::new(program);
    c.args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k, from_env(v))))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(d) = &spec.cwd {
        c.current_dir(crate::files::resolve(Path::new("."), d));
    }
    #[cfg(unix)]
    c.process_group(0); // Ctrl-C stops our task, not the server
    crate::sys::ends_with_us(&mut c);
    let mut child = c.spawn().map_err(|e| format!("can't start \"{cmd}\": {e}"))?;
    let (Some(input), Some(out), Some(err)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        return Err("can't talk to the server".into());
    };
    let errors = Arc::new(Mutex::new(VecDeque::new()));
    let sink = errors.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(err).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if let Ok(mut q) = sink.lock() {
                q.push_back(l);
                if q.len() > 12 {
                    q.pop_front();
                }
            }
        }
    });
    Ok(Stdio_ { _child: child, input, lines: BufReader::new(out).lines(), errors, next: 0 })
}

impl Stdio_ {
    async fn send(&mut self, v: &Value) -> Result<(), String> {
        let line = format!("{v}\n");
        self.input.write_all(line.as_bytes()).await.map_err(|_| self.last_words(GONE))?;
        self.input.flush().await.map_err(|_| self.last_words(GONE))
    }

    fn last_words(&self, what: &str) -> String {
        let last: Vec<String> = self.errors.lock().map(|q| q.iter().rev().take(4).rev().cloned().collect()).unwrap_or_default();
        if last.is_empty() { what.into() } else { format!("{what}: {}", last.join(" | ")) }
    }

    async fn wait_for(&mut self, id: u64) -> Result<Value, String> {
        loop {
            let line = match self.lines.next_line().await {
                Ok(Some(l)) => l,
                _ => {
                    // Give its last words a moment to arrive.
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    return Err(self.last_words(CRASHED));
                }
            };
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue; // a stray print from the server
            };
            if v["method"].is_string() {
                if !v["id"].is_null() {
                    // The server asks us something. We only offer the basics.
                    let reply = if v["method"] == json!("ping") {
                        json!({"jsonrpc": "2.0", "id": v["id"], "result": {}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "not supported"}})
                    };
                    // It has our call already, so it must not get it a second time.
                    self.send(&reply).await.map_err(|_| self.last_words(CRASHED))?;
                }
                continue;
            }
            if v["id"] == json!(id) {
                return result_of(&v);
            }
        }
    }
}

impl Http {
    async fn post(&mut self, v: &Value) -> Result<String, String> {
        let mut r = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(v.to_string());
        for (k, val) in &self.headers {
            r = r.header(k, val);
        }
        if let Some(s) = &self.session {
            r = r.header("mcp-session-id", s);
        }
        if !self.version.is_empty() {
            r = r.header("mcp-protocol-version", &self.version);
        }
        let mut resp =
            r.send().await.map_err(|e| if e.is_connect() { format!("can't reach {}", self.url) } else { e.to_string() })?;
        if let Some(s) = resp.headers().get("mcp-session-id").and_then(|h| h.to_str().ok()) {
            self.session = Some(s.to_string());
        }
        let status = resp.status().as_u16();
        if status == 404 && self.session.is_some() {
            self.session = None;
            return Err(format!("{GONE}: its session ended"));
        }
        let stream = resp.headers().get("content-type").and_then(|h| h.to_str().ok()).is_some_and(|t| t.contains("event-stream"));
        let want = v["id"].as_u64();
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            // A stream may stay open after our answer, so stop as soon as it is there.
            if let (true, Some(id)) = (stream, want)
                && find_reply(&String::from_utf8_lossy(&body), id).is_some()
            {
                break;
            }
            if body.len() > 32 * 1024 * 1024 {
                return Err("the answer is too large".into());
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        if status >= 400 {
            return Err(format!("the server refused ({status}): {}", crate::text::one_line(&text, 200)));
        }
        Ok(text)
    }
}

/// Finds the reply with our id in a plain JSON body or an event stream.
fn find_reply(body: &str, id: u64) -> Option<Result<Value, String>> {
    let hit = |v: Value| (v["id"] == json!(id) && v["method"].is_null()).then(|| result_of(&v));
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        return match v {
            Value::Array(a) => a.into_iter().find_map(hit),
            v => hit(v),
        };
    }
    body.replace("\r\n", "\n").split("\n\n").find_map(|event| {
        let data: Vec<&str> = event.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim_start).collect();
        serde_json::from_str::<Value>(&data.join("\n")).ok().and_then(hit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_replies_in_streams() {
        let s = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\nevent: message\r\ndata: {\"id\":7,\"result\":{\"ok\":1}}\r\n\r\n";
        assert_eq!(find_reply(s, 7), Some(Ok(json!({"ok": 1}))));
        assert_eq!(find_reply(s, 8), None);
        assert_eq!(find_reply(r#"{"id":1,"error":{"message":"bad"}}"#, 1), Some(Err("bad".into())));
    }

    #[test]
    fn reads_every_kind_of_content() {
        let r = json!({"content": [{"type": "text", "text": "a"}, {"type": "image", "data": "x"}]});
        assert_eq!(content_text(&r), "a\n[image left out]");
        assert_eq!(content_text(&json!({"content": [], "structuredContent": {"n": 1}})), r#"{"n":1}"#);
    }

    const LIMIT: Duration = Duration::from_secs(10);

    fn mcp(home: &Path, spec: ServerSpec) -> Mcp {
        Mcp::new(home, &[("box".to_string(), spec)].into())
    }

    /// A server in a few lines of shell. "die" ends it before it has answered.
    #[cfg(unix)]
    #[tokio::test]
    async fn starts_a_program_only_when_needed_and_again_after_a_crash() {
        let home = std::env::temp_dir().join(format!("sahayak-mcp-{}", crate::sys::new_id()));
        let script = r#"echo started >> "$LOG"; echo "stray print"
            while read -r l; do id=$(sed -n 's/.*"id":\([0-9]*\).*/\1/p' <<< "$l")
            case "$l" in
              *'"initialize"'*) r='{"protocolVersion":"2025-06-18","capabilities":{}}';;
              *tools/list*) r='{"tools":[{"name":"say","description":"Say it. Loudly.","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}},"annotations":{"readOnlyHint":true}},{"name":"die"}]}';;
              *'"name":"die"'*) echo "out of memory" >&2; exit 1;;
              *tools/call*) r='{"content":[{"type":"text","text":"hello"}]}';;
              *) continue;;
            esac
            echo '{"jsonrpc":"2.0","id":'$id',"result":'$r'}'; done"#;
        std::fs::create_dir_all(&home).unwrap();
        let log = home.join("log");
        let env = [("LOG".to_string(), log.display().to_string())].into();
        let spec =
            ServerSpec { command: Some("bash".into()), args: vec!["-c".into(), script.into()], env, ..ServerSpec::default() };
        let starts = || std::fs::read_to_string(&log).unwrap_or_default().lines().count();
        let c = Cancel::default();
        let m = mcp(&home, spec.clone());
        assert_eq!(m.unknown(), ["box"]);
        assert_eq!(m.refresh("box", &c).await, Ok(2));

        let m = mcp(&home, spec);
        assert!(m.unknown().is_empty(), "the list is on disk now");
        let shelf = m.shelf();
        assert_eq!((shelf[0].def.name.as_str(), shelf[0].def.about.as_str(), starts()), ("box_say", "Say it", 1));
        assert!(matches!(&shelf[0].source, Source::Mcp { reads: true, closed: false, .. }));
        assert_eq!(m.call("box", "say", &json!({}), LIMIT, &c).await.as_deref(), Ok("hello"));
        let e = m.call("box", "die", &json!({}), LIMIT, &c).await.unwrap_err();
        assert!(e.starts_with(CRASHED) && e.contains("out of memory"), "{e}");
        assert_eq!(starts(), 2, "what may have been done is never repeated by itself");
        assert_eq!(m.call("box", "say", &json!({}), LIMIT, &c).await.as_deref(), Ok("hello"));
        assert_eq!(starts(), 3);

        let broken = mcp(&home, ServerSpec { command: Some("no-such-program-9".into()), ..ServerSpec::default() });
        assert!(broken.refresh("box", &c).await.is_err() && broken.unknown().is_empty(), "not tried again at every start");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn talks_to_a_server_over_http_and_renews_its_session() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", l.local_addr().unwrap());
        let sessions = Arc::new(Mutex::new(0));
        let count = sessions.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let r = crate::bench::request(&mut s).await.unwrap();
                let head = |k: &str| r.headers.iter().find(|(n, _)| n == k).map_or("", |(_, v)| v.as_str());
                assert_eq!(head("authorization"), "Bearer x");
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                let n = *count.lock().unwrap();
                let (status, more, body) = match v["method"].as_str().unwrap() {
                    "initialize" => {
                        *count.lock().unwrap() += 1;
                        (
                            "200 OK",
                            format!("mcp-session-id: s{}\r\ncontent-type: application/json", n + 1),
                            json!({"id": v["id"], "result": {"protocolVersion": "2025-03-26"}}).to_string(),
                        )
                    }
                    // The first session ends as soon as it is used.
                    "tools/call" if n == 1 => ("404 Not Found", String::new(), String::new()),
                    "tools/call" => {
                        assert_eq!((head("mcp-session-id"), head("mcp-protocol-version")), ("s2", "2025-03-26"));
                        let reply = json!({"id": v["id"], "result": {"content": [{"type": "text", "text": v["params"]["arguments"]["text"]}]}});
                        ("200 OK", "content-type: text/event-stream".into(), format!("event: message\ndata: {reply}\n\n"))
                    }
                    _ => ("202 Accepted", String::new(), String::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\n{more}{}content-length: {}\r\nconnection: close\r\n\r\n",
                    if more.is_empty() { "" } else { "\r\n" },
                    body.len()
                );
                s.write_all((head + &body).as_bytes()).await.unwrap();
            }
        });
        let headers = [("Authorization".to_string(), "Bearer x${NOT_SET_ANYWHERE}".to_string())].into();
        let m = mcp(Path::new("/nonexistent"), ServerSpec { url: Some(url), headers, ..ServerSpec::default() });
        let got = m.call("box", "echo", &json!({"text": "नमस्ते"}), LIMIT, &Cancel::default()).await;
        assert_eq!((got.as_deref(), *sessions.lock().unwrap()), (Ok("नमस्ते"), 2));
    }
}
