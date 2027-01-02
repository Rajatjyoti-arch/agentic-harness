//! Sahayak inside of other programs: T3 Code, Zed, JetBrains and others that speak the Agent Client
//! Protocol (agentclientprotocol.com). One JSON message a line, requests in both directions.

use crate::agent::{Agent, Shared};
use crate::cancel::Cancel;
use crate::config::{self, Config, ServerSpec};
use crate::files;
use crate::llm::Llm;
use crate::msg::Msg;
use crate::policy::Mode;
use crate::session::{self, Session};
use crate::text::{from_base64, head, one_line};
use crate::ui::{Answer, Ui, out};
use crate::{exec, web};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, oneshot};

/// More of an output than this is only in the receipt.
const SHOWN: usize = 20_000;

/// What the client was asked and has not answered yet.
#[derive(Default)]
pub struct Link {
    next: Cell<u64>,
    waiting: RefCell<HashMap<u64, oneshot::Sender<Value>>>,
}

fn send(mut message: Value) {
    message["jsonrpc"] = json!("2.0");
    out(&format!("{message}\n"));
}

/// One conversation, as its `Ui` sees it.
pub struct App {
    link: Rc<Link>,
    session: String,
    cwd: PathBuf,
    cancel: Cancel,
}

impl App {
    fn update(&self, kind: &str, mut update: Value) {
        update["sessionUpdate"] = json!(kind);
        send(json!({"method": "session/update", "params": {"sessionId": self.session, "update": update}}));
    }

    pub fn say(&self, text: &str) {
        self.update("agent_message_chunk", json!({"content": {"type": "text", "text": text}}));
    }

    pub fn think(&self, text: &str) {
        self.update("agent_thought_chunk", json!({"content": {"type": "text", "text": text}}));
    }

    /// Announces a tool call and returns its id.
    pub fn step(&self, tool: &str, title: &str, args: &Value) -> String {
        let id = crate::sys::new_id();
        let path = args["path"].as_str().map(|p| files::resolve(&self.cwd, p));
        let kind = match tool {
            "read" | "table" => "read",
            "write" | "edit" => "edit",
            "run" => "execute",
            "web" | "browser" => "fetch",
            _ => "other",
        };
        let places: Vec<Value> = path.iter().map(|p| json!({"path": p})).collect();
        self.update(
            "tool_call",
            json!({"toolCallId": id, "title": title, "kind": kind, "status": "in_progress", "locations": places, "rawInput": args}),
        );
        id
    }

    pub fn plan(&self, steps: &[(String, &str)]) {
        let status = |state: &str| match state {
            "done" => "completed",
            "doing" => "in_progress",
            _ => "pending",
        };
        let entries: Vec<Value> =
            steps.iter().map(|(s, state)| json!({"content": s, "priority": "medium", "status": status(state)})).collect();
        self.update("plan", json!({"entries": entries}));
    }

    pub fn done(&self, id: &str, ok: bool, receipt: u32, output: &str, change: Option<(&Path, Option<&str>, &str)>) {
        let content = match change {
            Some((path, old, new)) => json!({"type": "diff", "path": path, "oldText": old, "newText": new}),
            None => json!({"type": "content", "content": {"type": "text", "text": head(output, SHOWN)}}),
        };
        let status = if ok { "completed" } else { "failed" };
        self.update(
            "tool_call_update",
            json!({"toolCallId": id, "status": status, "content": [content], "rawOutput": {"receipt": format!("r{receipt}")}}),
        );
    }

    pub async fn ask(&self, id: &str, what: &str, why: &str, always: Option<&str>) -> Answer {
        let option = |id: &str, name: &str| json!({"optionId": id, "name": name, "kind": id});
        let mut options = vec![option("allow_once", "Allow")];
        options.extend(always.map(|a| option("allow_always", &format!("Always allow {a}"))));
        options.push(option("reject_once", "Don't allow"));
        let text = if why.is_empty() { what.to_string() } else { format!("{what}\n\n{why}") };
        // Before the first step there is no call yet.
        let call = json!({
            "toolCallId": if id.is_empty() { crate::sys::new_id() } else { id.to_string() },
            "title": one_line(what, 110),
            "content": [{"type": "content", "content": {"type": "text", "text": text}}],
        });
        let (tx, rx) = oneshot::channel();
        let n = self.link.next.get();
        self.link.next.set(n + 1);
        self.link.waiting.borrow_mut().insert(n, tx);
        send(json!({"id": n, "method": "session/request_permission", "params":
            {"sessionId": self.session, "toolCall": call, "options": options}}));
        let reply = tokio::select! {
            r = rx => r.unwrap_or_default(),
            () = self.cancel.wait() => Value::Null,
        };
        self.link.waiting.borrow_mut().remove(&n);
        match (reply["outcome"]["outcome"].as_str(), reply["outcome"]["optionId"].as_str()) {
            (Some("selected"), Some("allow_once")) => Answer::Yes,
            (Some("selected"), Some("allow_always")) if always.is_some() => Answer::Always,
            (Some("selected"), _) => Answer::No(String::new()),
            _ => Answer::Stop,
        }
    }
}

/// What the command line said. It goes before the settings.
#[derive(Clone, Default)]
pub struct Wishes {
    pub url: Option<String>,
    pub model: Option<String>,
    pub ctx: Option<usize>,
    pub mode: Option<Mode>,
    pub think: bool,
    pub offline: bool,
}

struct Talk {
    shared: Rc<Shared>,
    app: Rc<App>,
    agent: Mutex<Agent>,
    /// How often it was told to stop. So a request can tell that this happened before it began.
    stops: Cell<usize>,
}

impl Talk {
    fn stop(&self) {
        self.stops.set(self.stops.get() + 1);
        self.shared.cancel.cancel();
    }

    /// Ends what it does, and its browser.
    async fn close(&self) {
        self.stop();
        self.agent.lock().await.close().await;
    }
}

struct Server {
    home: PathBuf,
    wishes: Wishes,
    link: Rc<Link>,
    talks: RefCell<HashMap<String, Rc<Talk>>>,
    warmed: Cell<bool>,
}

type Reply = Result<Value, (i32, String)>;

const BAD_PARAMS: i32 = -32602;
const FAILED: i32 = -32603;

fn respond(id: &Value, reply: Reply) {
    send(match reply {
        Ok(result) => json!({"id": id, "result": result}),
        Err((code, message)) => json!({"id": id, "error": {"code": code, "message": message}}),
    });
}

/// Serves the program at the other end until it closes the connection, or `end` is over.
pub async fn serve(home: PathBuf, wishes: Wishes, end: impl Future<Output = ()>) {
    let server = Rc::new(Server { home, wishes, link: Rc::default(), talks: RefCell::default(), warmed: Cell::default() });
    let (tx, mut lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let (mut stdin, mut line) = (std::io::stdin().lock(), Vec::new());
        while stdin.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                break;
            }
            line.clear();
        }
    });
    tokio::pin!(end);
    loop {
        let line = tokio::select! {
            l = lines.recv() => l,
            () = &mut end => None,
        };
        match line {
            None => break,
            Some(l) if l.trim().is_empty() => {}
            Some(l) => match serde_json::from_str(&l) {
                Ok(message) => server.clone().take(message),
                Err(e) => respond(&Value::Null, Err((-32700, e.to_string()))),
            },
        }
    }
    let talks: Vec<_> = server.talks.take().into_values().collect();
    talks.iter().for_each(|t| t.stop());
    let close = async {
        for t in &talks {
            t.close().await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), close).await;
}

impl Server {
    /// Takes care of one message. What needs time goes on in a task of its own, so that a cancel gets
    /// through.
    fn take(self: Rc<Self>, mut m: Value) {
        if !m.is_object() {
            return respond(&Value::Null, Err((-32600, "a message is one object".into())));
        }
        let (id, mut params) = (m.get("id").cloned(), m["params"].take());
        let Some(method) = m["method"].as_str() else {
            let number = |i: Value| i.as_u64().or_else(|| i.as_str()?.parse().ok());
            let asked = id.and_then(number).and_then(|i| self.link.waiting.borrow_mut().remove(&i));
            if let Some(asked) = asked {
                let _ = asked.send(m["result"].take());
            }
            return;
        };
        let talk = params["sessionId"].as_str().and_then(|s| self.talks.borrow().get(s).cloned());
        let Some(id) = id else {
            if let ("session/cancel", Some(t)) = (method, talk) {
                t.stop();
            }
            return;
        };
        let unknown = || Err((BAD_PARAMS, "there is no such session".to_string()));
        let reply = match method {
            "initialize" => Ok(json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true, "promptCapabilities": {"image": true}, "mcpCapabilities": {"http": true}},
                "agentInfo": {"name": "sahayak", "title": "Sahayak", "version": env!("CARGO_PKG_VERSION")},
                "authMethods": [],
            })),
            "authenticate" => Ok(json!({})),
            "session/new" | "session/load" => {
                let old = method == "session/load";
                tokio::task::spawn_local(async move {
                    if let Err(e) = self.open(&id, old, &params).await {
                        respond(&id, Err(e));
                    }
                });
                return;
            }
            "session/set_mode" => match (talk, params["modeId"].as_str().and_then(Mode::parse)) {
                (Some(t), Some(mode)) => {
                    t.shared.cfg.borrow_mut().mode = mode;
                    Ok(json!({}))
                }
                (None, _) => unknown(),
                _ => Err((BAD_PARAMS, "there is no such mode".into())),
            },
            "session/prompt" => match talk {
                Some(t) => {
                    let (stops, blocks) = (t.stops.get(), params["prompt"].take());
                    tokio::task::spawn_local(async move { respond(&id, t.prompt(&blocks, stops).await) });
                    return;
                }
                None => unknown(),
            },
            _ => Err((-32601, format!("{method} is not supported"))),
        };
        respond(&id, reply);
    }

    /// Starts a conversation, or goes on with an old one.
    async fn open(&self, id: &Value, old: bool, params: &Value) -> Result<(), (i32, String)> {
        let bad = |s: &str| (BAD_PARAMS, s.to_string());
        let failed = |e: String| (FAILED, e);
        let cwd = params["cwd"].as_str().map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir());
        let cwd = cwd.ok_or_else(|| bad("cwd has to be a folder, with its whole path"))?;
        // Read again each time, because the user may have changed it, or said "always" to something.
        let mut cfg = Config::load(&self.home).map_err(failed)?;
        let w = &self.wishes;
        cfg.mode = w.mode.unwrap_or(cfg.mode);
        cfg.think |= w.think;
        cfg.offline |= w.offline;
        cfg.mcp.extend(servers(&params["mcpServers"]));
        let ep = config::endpoint(&cfg, w.url.as_deref(), w.model.as_deref(), w.ctx).await.map_err(failed)?;
        let llm = Rc::new(Llm::new(ep));
        let session = if old {
            // Only a name that is in the list, because this is a path.
            let name = params["sessionId"].as_str().unwrap_or_default();
            let dir = session::list(&self.home).into_iter().find(|d| d.file_name().is_some_and(|n| n == name));
            Session { dir: dir.ok_or_else(|| bad("there is no such session"))? }
        } else {
            Session::start(&self.home, &cwd, false).map_err(failed)?
        };
        let name = session.dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let open = self.talks.borrow_mut().remove(&name);
        if let Some(t) = open {
            t.close().await;
        }

        let shared = Rc::new(Shared::new(&self.home, cfg, &llm).map_err(failed)?);
        let mut notes = Vec::new();
        for server in shared.mcp.unknown() {
            if let Err(e) = shared.mcp.refresh(&server, &shared.cancel).await {
                notes.push(format!("MCP server {server}: {e}"));
            }
        }
        if exec::Shell::here() == exec::Shell::Sh && !exec::sandbox_available() {
            notes.push("commands are not sandboxed. Install bubblewrap".into());
        }
        let app =
            Rc::new(App { link: self.link.clone(), session: name.clone(), cwd: cwd.clone(), cancel: shared.cancel.clone() });
        for m in if old { session.load() } else { vec![] } {
            let kind = if m.request().is_some() { "user_message_chunk" } else { "agent_message_chunk" };
            let text = match &m {
                Msg::Assistant { text, .. } => text,
                m => m.request().unwrap_or_default(),
            };
            if !text.is_empty() {
                app.update(kind, json!({"content": {"type": "text", "text": text}}));
            }
        }
        let agent = Agent::new(shared.clone(), llm, Ui::app(app.clone()), cwd, session, false);
        // Reading the fixed prompt now means the first question starts at once. It is the same for all.
        if !self.warmed.replace(true) {
            tokio::task::spawn_local(agent.warm());
        }
        let modes: Vec<Value> = [
            (Mode::Read, "Look only", "Nothing on the computer changes"),
            (Mode::Ask, "Ask first", "Asks before anything that could change something"),
            (Mode::Auto, "Work in the folder", "Asks before leaving it or doing something risky"),
            (Mode::Full, "Full access", "Asks only before the few things that can wreck a computer"),
        ]
        .iter()
        .map(|(m, name, about)| json!({"id": m.name(), "name": name, "description": about}))
        .collect();
        let mut reply = json!({"modes": {"currentModeId": shared.cfg.borrow().mode.name(), "availableModes": modes}});
        if !old {
            reply["sessionId"] = json!(name);
        }
        let talk = Rc::new(Talk { shared, app: app.clone(), agent: Mutex::new(agent), stops: Cell::default() });
        self.talks.borrow_mut().insert(name, talk);
        respond(id, Ok(reply));
        let command = |name: &str, about: &str, hint: Option<&str>| json!({"name": name, "description": about, "input": hint.map(|h| json!({"hint": h}))});
        app.update(
            "available_commands_update",
            json!({"availableCommands": [
                command("undo", "Take back the last change to files", None),
                command("compact", "Shorten what the model has to read of this conversation", None),
                command("remember", "Note something for all later conversations", Some("what to remember")),
            ]}),
        );
        notes.iter().for_each(|n| app.think(&format!("{n}\n")));
        Ok(())
    }
}

impl Talk {
    /// `stops` is how often it had been told to stop when this request came.
    async fn prompt(&self, blocks: &Value, stops: usize) -> Reply {
        let cancelled = || Ok(json!({"stopReason": "cancelled"}));
        let (request, pictures) =
            written(blocks).ok_or((BAD_PARAMS, "only text, pictures and links to files can be read".to_string()))?;
        let mut agent = self.agent.lock().await;
        if self.stops.get() != stops {
            return cancelled();
        }
        self.shared.cancel.reset();
        let request = request.trim();
        // Here it is a command like the others.
        let request = request.strip_prefix("/remember ").map_or(request.to_string(), |r| format!("remember {r}"));
        if let Some(done) = agent.chore(&request) {
            self.app.say(&done.map_err(|e| (FAILED, e))?);
            return Ok(json!({"stopReason": "end_turn"}));
        }
        if request == "/compact" {
            let done = agent.make_room().await.map_err(|e| (FAILED, e.to_string()))?;
            self.app.say(&done);
            return Ok(json!({"stopReason": "end_turn"}));
        }
        if !pictures.is_empty() && !agent.llm.sees().await {
            return Err((FAILED, format!("{} can't see pictures", agent.llm.ep.model)));
        }
        for p in &pictures {
            agent.attach(p).map_err(|e| (FAILED, e))?;
        }
        let request = if request.is_empty() { "What is in this picture?" } else { &request };
        let turn = agent.turn(request).await;
        if self.stops.get() != stops || self.shared.cancel.is_set() {
            return cancelled();
        }
        let turn = turn.map_err(|e| (FAILED, e.to_string()))?;
        agent.show(&turn, "/undo");
        let s = &turn.stats;
        Ok(json!({"stopReason": "end_turn", "usage": {
            "inputTokens": s.prompt, "cachedReadTokens": s.cached, "outputTokens": s.output, "totalTokens": s.prompt + s.output,
        }}))
    }
}

/// The MCP servers that come with a conversation, as they would be in the settings.
fn servers(list: &Value) -> BTreeMap<String, ServerSpec> {
    let pairs = |v: &Value| {
        let pair = |p: &Value| Some((p["name"].as_str()?.to_string(), p["value"].as_str()?.to_string()));
        v.as_array().into_iter().flatten().filter_map(pair).collect()
    };
    let text = |v: &Value| v.as_str().map(str::to_string);
    let server = |s: &Value| {
        // The name becomes the name of a file.
        let name = s["name"].as_str()?.replace(|c: char| !c.is_ascii_alphanumeric() && !"-_".contains(c), "_");
        let spec = ServerSpec {
            command: text(&s["command"]),
            args: s["args"].as_array().into_iter().flatten().filter_map(text).collect(),
            env: pairs(&s["env"]),
            url: text(&s["url"]),
            headers: pairs(&s["headers"]),
            ..ServerSpec::default()
        };
        Some((name, spec))
    };
    list.as_array().into_iter().flatten().filter_map(server).collect()
}

/// The parts of a request as one text, and its pictures. None if there is something else in it, such as sound.
fn written(blocks: &Value) -> Option<(String, Vec<Vec<u8>>)> {
    let (mut all, mut pictures) = (String::new(), vec![]);
    for b in blocks.as_array()? {
        match b["type"].as_str()? {
            "text" => all.push_str(b["text"].as_str()?),
            "resource_link" => {
                let uri = b["uri"].as_str()?;
                let path = uri.strip_prefix("file://").map(web::decode);
                if !all.is_empty() && !all.ends_with(char::is_whitespace) {
                    all.push(' ');
                }
                all.push_str(path.as_deref().unwrap_or(uri));
                all.push(' ');
            }
            "image" => pictures.push(from_base64(b["data"].as_str()?)),
            _ => return None,
        }
    }
    Some((asked(&all).to_string(), pictures))
}

/// T3 Code puts 8 KB of its own instructions around a request. They are for big models: here they
/// would take a quarter of the window, and name tools that a small model then wants to use.
fn asked(text: &str) -> &str {
    let wrapped = text.starts_with("<user_request>") || text.starts_with("<t3_code_");
    let inside = || {
        // The request may quote such a text itself, so this takes the outermost.
        let rest = text.split_once("<user_request>")?.1;
        rest.rsplit_once("</user_request>").map(|(request, _)| request)
    };
    Some(text).filter(|t| wrapped && t.contains("</t3_code_")).and_then(|_| inside()).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_may_link_to_files() {
        let text = |t: &str| json!({"type": "text", "text": t});
        let link = json!({"type": "resource_link", "name": "a b.txt", "uri": "file:///tmp/a%20b.txt"});
        assert_eq!(written(&json!([text("Explain"), link, text("in short")])).unwrap().0, "Explain /tmp/a b.txt in short");
        assert_eq!(written(&json!([text("Look"), {"type": "image", "data": "Zm8="}])).unwrap().1, [b"fo"]);
        assert_eq!(written(&json!([text("Listen"), {"type": "audio", "data": ""}])), None);
    }

    #[test]
    fn instructions_of_the_client_are_not_from_the_user() {
        let (ask, rules) = ("<user_request>\nFix it\n</user_request>", "<t3_code_instructions>\nUse x\n</t3_code_instructions>");
        for both in [format!("{ask}\n\n{rules}"), format!("{rules}\n\n{ask}\n\n<runtime_info>y</runtime_info>")] {
            assert_eq!(asked(&both).trim(), "Fix it");
        }
        for own in ["Fix it", ask, rules, "What does <user_request> mean, and </t3_code_instructions>?"] {
            assert_eq!(asked(own), own);
        }
    }

    #[test]
    fn servers_of_the_client_are_like_those_of_the_settings() {
        let got = servers(&json!([
            {"name": "../x y", "command": "/bin/srv", "args": ["-v"], "env": [{"name": "KEY", "value": "1"}]},
            {"type": "http", "name": "web", "url": "http://127.0.0.1:1/mcp", "headers": [{"name": "A", "value": "b"}]},
        ]));
        let settings = json!({
            "___x_y": {"command": "/bin/srv", "args": ["-v"], "env": {"KEY": "1"}},
            "web": {"url": "http://127.0.0.1:1/mcp", "headers": {"A": "b"}},
        });
        assert_eq!(got, serde_json::from_value(settings).unwrap());
    }
}
