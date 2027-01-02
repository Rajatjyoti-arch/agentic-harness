//! `sahayak phone`: talk to it from the Telegram app. A bot that only you can use passes on what you
//! write, and asks you with buttons. It is a client of `sahayak acp`, like an editor is.

use crate::cloud;
use crate::ui::Ui;
use crate::voice;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::Mutex;

/// `sahayak unlink phone` forgets it.
const KEPT: &str = "app:phone";
/// Telegram takes 4096 UTF-16 units in a message. Most letters are one, and none is more than two.
const LONGEST: usize = 2000;
/// Edits of one message that come faster than this are refused after a while.
const PACE: Duration = Duration::from_secs(3);
const HELP: &str = "Write or say what you want done.\n/stop ends what it does\n/undo takes back the last change to files\n\
                    /new starts over\n/mode read, ask, auto or full: how much it may do";

#[derive(Clone, Default, Serialize, Deserialize)]
struct Bot {
    token: String,
    /// The only one it listens to.
    owner: i64,
    #[serde(skip)]
    client: reqwest::Client,
}

impl Bot {
    /// Telegram's own server, or one of yours: github.com/tdlib/telegram-bot-api
    fn server() -> String {
        std::env::var("TELEGRAM_API").unwrap_or_else(|_| "https://api.telegram.org".into())
    }

    /// Tries again when the connection breaks or Telegram wants a pause: a lost question would end a task.
    async fn ask(&self, method: &str, what: &Value) -> Result<Value, String> {
        let mut tries = 0;
        loop {
            tries += 1;
            let pause = match self.ask_once(method, what).await {
                Ok(mut v) if v["ok"] == json!(true) => return Ok(v["result"].take()),
                Ok(v) => match v["parameters"]["retry_after"].as_u64() {
                    Some(s) if tries < 4 && s <= 60 => s,
                    _ => return Err(format!("Telegram says: {}", v["description"].as_str().unwrap_or("no"))),
                },
                Err(e) if tries == 4 => return Err(e),
                Err(_) => tries,
            };
            tokio::time::sleep(Duration::from_secs(pause)).await;
        }
    }

    /// An error must not show the address, because the token is in it.
    async fn ask_once(&self, method: &str, what: &Value) -> Result<Value, String> {
        let url = format!("{}/bot{}/{method}", Self::server(), self.token);
        let r = self.client.post(url).header("content-type", "application/json").body(what.to_string());
        let r =
            r.timeout(Duration::from_secs(70)).send().await.map_err(|e| format!("can't reach Telegram: {}", e.without_url()))?;
        let text = r.text().await.map_err(|e| e.without_url().to_string())?;
        serde_json::from_str(&text).map_err(|_| "Telegram's answer can't be read".to_string())
    }

    /// Sends a text in as many messages as it needs, with the buttons under the last. Returns its number.
    async fn say(&self, text: &str, buttons: &[(String, String)]) -> Result<i64, String> {
        let parts = parts(text);
        let mut id = 0;
        for (i, part) in parts.iter().enumerate() {
            // A preview would make Telegram open every address that is in an answer.
            let mut m = json!({"chat_id": self.owner, "text": part, "link_preview_options": {"is_disabled": true}});
            if i + 1 == parts.len() && !buttons.is_empty() {
                let row: Vec<Value> = buttons.iter().map(|(t, d)| json!([{"text": t, "callback_data": d}])).collect();
                m["reply_markup"] = json!({"inline_keyboard": row});
            }
            id = self.ask("sendMessage", &m).await?["message_id"].as_i64().unwrap_or_default();
        }
        Ok(id)
    }

    async fn updates(&self, from: i64, wait: u64) -> Result<Vec<Value>, String> {
        let ask = json!({"offset": from, "timeout": wait, "allowed_updates": ["message", "callback_query"]});
        Ok(self.ask("getUpdates", &ask).await?.as_array().cloned().unwrap_or_default())
    }
}

/// Cuts at line ends where there are some.
fn parts(text: &str) -> Vec<String> {
    let (mut out, mut rest) = (Vec::new(), text.trim());
    while rest.chars().count() > LONGEST {
        let end = rest.char_indices().nth(LONGEST).map_or(rest.len(), |(i, _)| i);
        let cut = rest[..end].rfind('\n').filter(|i| *i > end / 2).unwrap_or(end);
        out.push(rest[..cut].to_string());
        rest = rest[cut..].trim_start_matches('\n');
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(if rest.is_empty() { "(nothing)".into() } else { rest.to_string() });
    }
    out
}

/// Asks for a bot, and waits until its owner has shown up.
async fn pair(ui: &Ui, client: reqwest::Client) -> Result<Bot, String> {
    ui.line(
        "You need a Telegram bot of your own, which takes a minute:\n\
         1. In Telegram, write /newbot to @BotFather and choose a name.\n\
         2. Copy the token that it gives you to here.",
    );
    let token = ui.secret("token (hidden) › ").await.ok_or("no token was given")?;
    let mut bot = Bot { token, client, owner: 0 };
    let name = bot.ask("getMe", &json!({})).await?["username"].as_str().unwrap_or_default().to_string();
    let word = &crate::login::secret()[..16];
    ui.line(&format!("Now open this on your phone and press Start:\nhttps://t.me/{name}?start={word}"));
    let mut from = 0;
    while bot.owner == 0 {
        for u in bot.updates(from, 50).await? {
            from = u["update_id"].as_i64().unwrap_or_default() + 1;
            let m = &u["message"];
            if m["text"] == json!(format!("/start {word}")) && m["chat"]["type"] == json!("private") {
                bot.owner = m["from"]["id"].as_i64().unwrap_or_default();
            }
        }
    }
    cloud::save_key(KEPT, &json!(bot).to_string())?;
    bot.say(&format!("This is your Sahayak.\n{HELP}"), &[]).await?;
    Ok(bot)
}

/// What a button answers.
enum Asked {
    /// A question of the agent, and what each button stands for.
    Agent(Value, Vec<Value>),
    /// Whether what was heard is what was said.
    Heard(String),
}

struct Bridge {
    bot: Bot,
    agent: Mutex<ChildStdin>,
    cwd: PathBuf,
    home: PathBuf,
    lang: String,
    /// Empty until the agent is ready for the first request.
    session: RefCell<String>,
    next: Cell<u64>,
    /// The requests that it works on. All others are about the conversation itself.
    prompts: RefCell<Vec<u64>>,
    /// Questions that wait for a button, by the number of their message. Locked while one is sent,
    /// because the button can be pressed before the number is known here.
    asked: Mutex<HashMap<i64, Asked>>,
    answer: RefCell<String>,
    /// The message with the last steps, and when it was changed.
    steps: RefCell<(i64, Vec<String>, Option<Instant>)>,
}

impl Bridge {
    async fn send(&self, mut m: Value) {
        m["jsonrpc"] = json!("2.0");
        // If it is gone, its output ends too, and with it this program.
        let _ = self.agent.lock().await.write_all(format!("{m}\n").as_bytes()).await;
    }

    async fn request(&self, method: &str, params: Value) -> u64 {
        let id = self.next.get() + 1;
        self.next.set(id);
        self.send(json!({"id": id, "method": method, "params": params})).await;
        id
    }

    async fn tell(&self, text: &str) {
        if let Err(e) = self.bot.say(text, &[]).await {
            eprintln!("sahayak: {e}");
        }
    }

    async fn start(&self) {
        self.session.take();
        self.request("session/new", json!({"cwd": self.cwd, "mcpServers": []})).await;
    }

    async fn ready(&self) {
        while self.session.borrow().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn prompt(&self, blocks: Value) {
        self.ready().await;
        let what = json!({"sessionId": *self.session.borrow(), "prompt": blocks});
        // Before it is sent, as the answer may be quick.
        self.prompts.borrow_mut().push(self.next.get() + 1);
        self.request("session/prompt", what).await;
    }

    async fn stop(&self) {
        let what = json!({"sessionId": *self.session.borrow()});
        self.send(json!({"method": "session/cancel", "params": what})).await;
    }

    /// Something from the phone.
    async fn heard(&self, u: &Value) {
        let (m, press) = (&u["message"], &u["callback_query"]);
        // Anybody can find a bot and write to it, or add it to a group.
        let private = |m: &Value| m["chat"]["type"] == json!("private");
        let who = if press.is_object() { press } else { m };
        if who["from"]["id"].as_i64() != Some(self.bot.owner) || !private(if press.is_object() { &press["message"] } else { m }) {
            return;
        }
        if press.is_object() {
            return self.pressed(press).await;
        }
        let sound = ["voice", "audio"].iter().find_map(|k| m[k]["file_id"].as_str());
        if let Some(id) = sound {
            return match self.listen(id).await {
                Ok(t) if t.is_empty() => self.tell("I heard nothing in it.").await,
                Ok(t) => {
                    let buttons = [("Do it".to_string(), "0".to_string()), ("No".into(), "1".into())];
                    let mut asked = self.asked.lock().await;
                    if let Ok(id) = self.bot.say(&format!("I heard: {t}"), &buttons).await {
                        asked.insert(id, Asked::Heard(t));
                    }
                }
                Err(e) => self.tell(&e).await,
            };
        }
        // The same photo in several sizes, the largest last.
        if let Some(id) = m["photo"].as_array().and_then(|p| p.last()?["file_id"].as_str()) {
            let mut blocks = written(m["caption"].as_str().unwrap_or_default());
            return match self.fetch(id).await {
                Ok(data) => {
                    let picture = json!({"type": "image", "mimeType": "image/jpeg", "data": crate::text::base64(&data)});
                    blocks.as_array_mut().into_iter().for_each(|b| b.push(picture.clone()));
                    self.prompt(blocks).await;
                }
                Err(e) => self.tell(&e).await,
            };
        }
        let text = m["text"].as_str().unwrap_or_default().trim();
        let (cmd, rest) = text.split_once(' ').unwrap_or((text, ""));
        match cmd {
            "" => self.tell("I can only take text, photos and voice messages.").await,
            "/start" | "/help" => self.tell(HELP).await,
            "/stop" => self.stop().await,
            "/new" => {
                self.stop().await;
                self.start().await;
                self.ready().await;
                self.tell("A new conversation.").await;
            }
            "/mode" => {
                self.ready().await;
                let what = json!({"sessionId": *self.session.borrow(), "modeId": rest});
                let known = crate::policy::Mode::parse(rest).is_some();
                if known {
                    self.request("session/set_mode", what).await;
                }
                self.tell(if known { "Done." } else { "Use /mode read, ask, auto or full." }).await;
            }
            _ => self.prompt(written(text)).await,
        }
    }

    async fn fetch(&self, file: &str) -> Result<Vec<u8>, String> {
        let path =
            self.bot.ask("getFile", &json!({"file_id": file})).await?["file_path"].as_str().unwrap_or_default().to_string();
        let url = format!("{}/file/bot{}/{path}", Bot::server(), self.bot.token);
        let got =
            self.bot.client.get(url).timeout(Duration::from_secs(120)).send().await.map_err(|e| e.without_url().to_string())?;
        got.bytes().await.map(Vec::from).map_err(|e| e.without_url().to_string())
    }

    async fn listen(&self, file: &str) -> Result<String, String> {
        let bytes = self.fetch(file).await?;
        let tmp = self.home.join(format!("heard-{}", crate::sys::new_id()));
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        let said = voice::hear(&Ui::new(false, false, None), &self.home, &tmp, &self.lang).await;
        let _ = std::fs::remove_file(&tmp);
        said
    }

    async fn pressed(&self, press: &Value) {
        let _ = self.bot.ask("answerCallbackQuery", &json!({"callback_query_id": press["id"]})).await;
        let m = &press["message"];
        let id = m["message_id"].as_i64().unwrap_or_default();
        let n: usize = press["data"].as_str().and_then(|d| d.parse().ok()).unwrap_or(usize::MAX);
        let asked = self.asked.lock().await.remove(&id);
        // Without its buttons, so that it can't be pressed twice, and with what was chosen.
        let chosen = match &asked {
            None => "no longer asked".to_string(),
            Some(Asked::Heard(_)) => if n == 0 { "Do it" } else { "No" }.to_string(),
            Some(Asked::Agent(_, options)) => options.get(n).and_then(|o| o["name"].as_str()).unwrap_or("No").to_string(),
        };
        let text = format!("{}\n→ {chosen}", m["text"].as_str().unwrap_or_default());
        let _ = self.bot.ask("editMessageText", &json!({"chat_id": self.bot.owner, "message_id": id, "text": text})).await;
        match asked {
            Some(Asked::Heard(t)) if n == 0 => self.prompt(written(&t)).await,
            Some(Asked::Agent(question, options)) => {
                let outcome = match options.get(n) {
                    Some(o) => json!({"outcome": "selected", "optionId": o["optionId"]}),
                    None => json!({"outcome": "cancelled"}),
                };
                self.send(json!({"id": question, "result": {"outcome": outcome}})).await;
            }
            _ => {}
        }
    }

    /// Something from the agent.
    async fn said(&self, mut m: Value) -> Result<(), String> {
        match m["method"].as_str() {
            Some("session/update") => self.update(&m["params"]["update"]).await,
            Some("session/request_permission") => {
                let call = &m["params"]["toolCall"];
                let text = call["content"][0]["content"]["text"].as_str().or(call["title"].as_str()).unwrap_or_default();
                let options = m["params"]["options"].as_array().cloned().unwrap_or_default();
                let name = |o: &Value| o["name"].as_str().unwrap_or_default().to_string();
                let buttons: Vec<_> = options.iter().enumerate().map(|(i, o)| (name(o), i.to_string())).collect();
                let mut asked = self.asked.lock().await;
                match self.bot.say(&format!("May I do this?\n\n{text}"), &buttons).await {
                    Ok(id) => drop(asked.insert(id, Asked::Agent(m["id"].take(), options))),
                    Err(e) => {
                        eprintln!("sahayak: {e}");
                        self.send(json!({"id": m["id"], "result": {"outcome": {"outcome": "cancelled"}}})).await;
                    }
                }
            }
            Some(_) => {}
            None => {
                if let Some(s) = m["result"]["sessionId"].as_str() {
                    self.session.replace(s.to_string());
                }
                let done = m["id"].as_u64();
                let ours = self.prompts.borrow().iter().position(|p| Some(*p) == done);
                if let Some(e) = m["error"]["message"].as_str() {
                    self.tell(&format!("That didn't work: {e}")).await;
                    if self.session.borrow().is_empty() {
                        return Err(e.to_string()); // there is no conversation to go on with
                    }
                }
                if let Some(i) = ours {
                    self.prompts.borrow_mut().remove(i);
                    self.show(true).await;
                    self.steps.take();
                    self.asked.lock().await.retain(|_, a| matches!(a, Asked::Heard(_)));
                    let answer = self.answer.take();
                    let stopped = m["result"]["stopReason"] == json!("cancelled");
                    if stopped || !answer.trim().is_empty() {
                        self.tell(&if stopped { format!("{answer}\n\nStopped.") } else { answer }).await;
                    }
                }
            }
        }
        Ok(())
    }

    async fn update(&self, u: &Value) {
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => *self.answer.borrow_mut() += u["content"]["text"].as_str().unwrap_or_default(),
            Some("tool_call") => {
                // What it said before a step was about that step.
                self.answer.take();
                self.steps.borrow_mut().1.push(crate::text::one_line(u["title"].as_str().unwrap_or_default(), 100));
                self.show(false).await;
            }
            _ => {}
        }
    }

    /// Keeps one message with the last steps up to date.
    async fn show(&self, last: bool) {
        let (id, text, when) = {
            let s = self.steps.borrow();
            let from = s.1.len().saturating_sub(6);
            (s.0, s.1[from..].iter().map(|l| format!("● {l}")).collect::<Vec<_>>().join("\n"), s.2)
        };
        if text.is_empty() || !last && when.is_some_and(|w| w.elapsed() < PACE) {
            return;
        }
        self.steps.borrow_mut().2 = Some(Instant::now());
        if id == 0 {
            let id = self.bot.say(&text, &[]).await.unwrap_or_default();
            self.steps.borrow_mut().0 = id;
        } else {
            let edit = json!({"chat_id": self.bot.owner, "message_id": id, "text": text});
            let _ = self.bot.ask("editMessageText", &edit).await; // it also refuses when nothing is new
        }
    }

    async fn watch(&self, ui: &Ui, mut from: i64) -> String {
        loop {
            match self.bot.updates(from, 50).await {
                Ok(all) => {
                    for u in all {
                        from = u["update_id"].as_i64().unwrap_or_default() + 1;
                        self.heard(&u).await;
                    }
                }
                // Another one of these is running, or the token was taken back.
                Err(e) if e.contains("Conflict") || e.contains("Unauthorized") => return e,
                Err(e) => {
                    ui.quiet(&e);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }
}

/// `flags` are passed on, such as `--mode auto`.
pub async fn serve(ui: &Ui, home: &Path, cwd: &Path, lang: &str, flags: Vec<String>) -> Result<(), String> {
    let client = crate::web::client(&Bot::server()).connect_timeout(Duration::from_secs(15));
    let client = client.redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
    let bot = match cloud::saved_key(KEPT).and_then(|b| serde_json::from_str::<Bot>(&b).ok()) {
        Some(b) => Bot { client, ..b },
        None => pair(ui, client).await?,
    };
    // What was written while nobody was here may no longer be meant.
    let from = bot.updates(-1, 0).await?.last().and_then(|u| u["update_id"].as_i64()).map_or(0, |n| n + 1);

    let mut c = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    c.arg("acp").args(flags).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    let (Some(input), Some(out)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("can't talk to the agent".into());
    };
    let b = Rc::new(Bridge {
        bot,
        agent: Mutex::new(input),
        cwd: cwd.into(),
        home: home.into(),
        lang: lang.into(),
        session: RefCell::default(),
        next: Cell::default(),
        prompts: RefCell::default(),
        asked: Mutex::default(),
        answer: RefCell::default(),
        steps: RefCell::default(),
    });
    b.request("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}})).await;
    b.start().await;
    ui.line(&format!("Your phone can now talk to it, in {}. Ctrl-C ends that.", cwd.display()));
    ui.quiet("What you and it write goes through Telegram, which can read it.");

    let listen = async {
        let mut lines = BufReader::new(out).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if let Ok(m) = serde_json::from_str(&l)
                && let Err(e) = b.said(m).await
            {
                return e;
            }
        }
        "the agent has ended".to_string()
    };
    // The app shows this for five seconds.
    let typing = async {
        loop {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let busy = !b.prompts.borrow().is_empty() && b.asked.try_lock().is_ok_and(|a| a.is_empty());
            if busy {
                let _ = b.bot.ask("sendChatAction", &json!({"chat_id": b.bot.owner, "action": "typing"})).await;
            }
        }
    };
    tokio::select! {
        why = listen => Err(why),
        why = b.watch(ui, from) => Err(why),
        () = typing => Ok(()),
    }
}

/// A request as the protocol wants it.
fn written(text: &str) -> Value {
    json!([{"type": "text", "text": text}])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_a_long_text_without_losing_any_of_it() {
        let text = (0..900).map(|i| format!("line {i} नमस्ते")).collect::<Vec<_>>().join("\n");
        let all = parts(&text);
        assert!(all.len() > 3 && all.iter().all(|p| p.encode_utf16().count() <= 4096));
        assert_eq!(all.join("\n"), text);
        assert_eq!(parts(&"x".repeat(LONGEST * 2)).len(), 2);
        assert_eq!(parts(" "), ["(nothing)"]);
    }
}
