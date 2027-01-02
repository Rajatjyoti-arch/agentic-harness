//! Talks to the model server. Everything here serves one goal: on a slow machine, never
//! make the model read something twice, and never leave the user staring at a blank screen.

use crate::cancel::Cancel;
use crate::msg::{Call, Msg, ToolDef, spaced};
use crate::{cloud, repair, web};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    Ollama,
    OpenAi,
    /// OpenAI's own newer one.
    Responses,
    Anthropic,
}

/// One model on one server. A swarm can use several.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Endpoint {
    pub url: String,
    pub model: String,
    pub api: Api,
    /// Name of the key: an environment variable, or one that `sahayak connect` has saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// Context window in tokens.
    #[serde(default = "default_ctx")]
    pub ctx: usize,
    /// How many agents may use this server at once. 1 keeps a single cache slot warm.
    #[serde(default = "one")]
    pub parallel: usize,
    /// How much a big model thinks: low, medium, high, or what else its provider knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

fn default_ctx() -> usize {
    8192
}
fn one() -> usize {
    1
}

impl Endpoint {
    pub fn is_local(&self) -> bool {
        // A proxy on this computer that wants a key passes it all on to a big model.
        self.key_env.is_none() && web::is_nearby(&self.url)
    }
}

pub struct Ask<'a> {
    pub msgs: &'a [Msg],
    pub tools: &'a [ToolDef],
    /// Every tool that can be called, also those not listed in `tools`.
    pub names: &'a [String],
    pub think: bool,
    pub max_tokens: usize,
    pub temperature: f64,
    /// Looks at the text whenever a code block in it ends. Nothing after that is needed if it says so.
    pub enough: &'a dyn Fn(&str) -> bool,
}

/// What the user can be shown while the model works.
#[derive(Clone, Debug, PartialEq)]
pub enum Live<'a> {
    /// Nothing has come back yet. `done` and `total` are prompt tokens, when the server says.
    Waiting {
        ms: u64,
        done: usize,
        total: usize,
    },
    Thinking(&'a str),
    Text(&'a str),
    /// A tool call as far as it is written.
    Call(&'a str),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Prompt tokens in total, and how many of those were already in the cache.
    pub prompt: usize,
    pub cached: usize,
    pub output: usize,
    pub first_ms: u64,
    pub total_ms: u64,
    pub load_ms: u64,
    pub prompt_ms: u64,
    pub output_ms: u64,
    /// In dollars, if the provider says so.
    pub cost: f64,
}

impl Stats {
    /// About as many tokens read for the first time cost the same: providers take a tenth for what
    /// they have read before, and five times as much for what they write.
    pub fn worth(&self) -> usize {
        self.prompt.saturating_sub(self.cached) + self.cached / 10 + self.output * 5
    }

    pub fn add(&mut self, o: &Stats) {
        self.prompt += o.prompt;
        self.cached += o.cached;
        self.output += o.output;
        self.first_ms += o.first_ms;
        self.total_ms += o.total_ms;
        self.load_ms += o.load_ms;
        self.prompt_ms += o.prompt_ms;
        self.output_ms += o.output_ms;
        self.cost += o.cost;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub thought: String,
    pub text: String,
    pub calls: Vec<Call>,
    pub stats: Stats,
    /// The reply hit the output limit, so a tool call may be incomplete.
    pub cut: bool,
    /// What the provider wants back with the next request, see cloud.rs.
    pub echo: Value,
}

#[derive(Debug, PartialEq)]
pub enum LlmError {
    Cancelled,
    Unreachable(String),
    MissingModel(String),
    Auth(String),
    TooLong(String),
    /// The connection broke in the middle of a reply.
    Lost(String),
    /// The model wrote a tool call that the server could not read.
    BadCall(String),
    Other(String),
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LlmError::Cancelled => write!(f, "stopped"),
            LlmError::Unreachable(url) => {
                write!(f, "can't reach the model server at {url}. If you use Ollama, start it with: ollama serve")
            }
            LlmError::Lost(s) => f.write_str(s),
            LlmError::MissingModel(m) => {
                write!(f, "the model \"{m}\" isn't installed. Get it with: ollama pull {m}")
            }
            LlmError::Auth(s) => write!(f, "the server refused the API key: {s}"),
            LlmError::TooLong(s) => write!(f, "the conversation is too long for this model: {s}"),
            LlmError::BadCall(s) | LlmError::Other(s) => write!(f, "{s}"),
        }
    }
}

/// Things a server or model turned out not to support, learned from its own errors.
#[derive(Clone, Copy, Default)]
struct Without {
    tools: bool,
    think: bool,
    extras: bool,
    pictures: bool,
}

/// What a model does when it is told not to think first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Thoughts {
    None,
    /// It thinks all the same, but can be interrupted.
    Short,
    Long,
}

/// What Qwen and Hermes models have learned about tools, before and after the list, for servers that
/// don't tell them. Others understand it too.
const TOOLS: [&str; 2] = [
    "\n\n# Tools\n\nYou may call one or more functions to assist with the user query.\n\nYou are provided with function \
     signatures within <tools></tools> XML tags:\n<tools>\n",
    "\n</tools>\n\nFor each function call, return a json object with function name and arguments within \
     <tool_call></tool_call> XML tags:\n<tool_call>\n{\"name\": <function-name>, \"arguments\": \
     <args-json-object>}\n</tool_call>",
];
const CALL: &str = "<tool_call>";

/// A request can be made in two parts, so that a thought ends when we want it to.
enum Part<'a> {
    All,
    Thought,
    /// What comes after the thought. If it is the `last` part, all of it is the answer.
    Rest {
        thought: &'a str,
        last: bool,
    },
}

/// How many tokens of thought a model gets that can't do without. On a slow computer every hundred
/// take 10 to 20 seconds, and `qwen3:4b` would use thousands for "how many files are here?".
const THOUGHT: usize = 150;
/// Ends an interrupted thought. Without it the model goes on thinking aloud in its answer.
const ENOUGH: &str = "… Enough. Now the next tool call, or the short answer.";

pub struct Llm {
    pub ep: Endpoint,
    http: reqwest::Client,
    without: Mutex<Without>,
    thoughts: tokio::sync::OnceCell<(Thoughts, bool)>,
}

const RETRIES: u32 = 3;
/// Reading a long prompt on an old CPU can take many minutes, so the limit is generous.
const SILENCE: Duration = Duration::from_secs(30 * 60);

impl Llm {
    pub fn new(ep: Endpoint) -> Self {
        let http = web::client(&ep.url)
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(if ep.is_local() { SILENCE } else { SILENCE / 3 })
            .user_agent(concat!("sahayak/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self { ep, http, without: Mutex::new(Without::default()), thoughts: tokio::sync::OnceCell::new() }
    }

    pub async fn chat(&self, ask: &Ask<'_>, cancel: &Cancel, live: &dyn Fn(Live<'_>)) -> Result<Reply, LlmError> {
        if ask.think || self.thoughts().await != Thoughts::Short {
            return self.send(ask, &Part::All, cancel, live).await;
        }
        // The thought comes back as a finished one, and the model goes on from there. This costs
        // next to nothing, because the server still has all of it in its cache.
        let mut t = self.send(ask, &Part::Thought, cancel, live).await?;
        if t.cut {
            t.thought.push_str(ENOUGH);
        }
        let mut r = self.send(ask, &Part::Rest { thought: &t.thought, last: false }, cancel, live).await?;
        for last in [false, true] {
            if r.thought.is_empty() || !r.text.is_empty() || !r.calls.is_empty() {
                break;
            }
            // It went on thinking in its answer, so that belongs to the thought too.
            live(Live::Thinking(&r.thought));
            t.thought = format!("{} {}{ENOUGH}", t.thought.trim_end_matches(ENOUGH), r.thought);
            t.stats.output += r.stats.output;
            t.stats.total_ms += r.stats.total_ms;
            r = self.send(ask, &Part::Rest { thought: &t.thought, last }, cancel, live).await?;
        }
        if r.text.is_empty() && r.calls.is_empty() {
            r.text = std::mem::take(&mut r.thought);
        }
        // To everybody else it was one request.
        let again = r.stats.prompt.saturating_sub(r.stats.cached);
        let (prompt, first_ms) = (t.stats.prompt, t.stats.first_ms);
        r.stats.add(&t.stats);
        (r.stats.prompt, r.stats.first_ms) = (prompt, first_ms);
        r.stats.cached = t.stats.cached.saturating_sub(again);
        Ok(r)
    }

    async fn send(&self, ask: &Ask<'_>, part: &Part<'_>, cancel: &Cancel, live: &dyn Fn(Live<'_>)) -> Result<Reply, LlmError> {
        let mut attempt = 0;
        // Limits are often for a minute.
        let tries = if self.ep.is_local() { RETRIES } else { 6 };
        loop {
            let without = *self.without.lock().unwrap_or_else(|e| e.into_inner());
            let started = std::cell::Cell::new(false);
            let watch = |l: Live<'_>| {
                if !matches!(l, Live::Waiting { .. }) {
                    started.set(true);
                }
                live(l);
            };
            match self.once(ask, part, without, cancel, &watch).await {
                Err(Fail::Unsupported(change)) => {
                    let mut w = self.without.lock().unwrap_or_else(|e| e.into_inner());
                    change(&mut w);
                }
                // Safe to repeat only while the user has seen nothing of this reply.
                Err(Fail::Retry(_, pause)) if attempt < tries && !started.get() => {
                    attempt += 1;
                    let usual = if self.ep.is_local() { 400 } else { 2000 };
                    let pause = pause.unwrap_or(Duration::from_millis((usual * 3u64.pow(attempt - 1)).min(30_000)));
                    tokio::select! {
                        () = tokio::time::sleep(pause) => {}
                        () = cancel.wait() => return Err(LlmError::Cancelled),
                    }
                }
                Err(Fail::Retry(why, _)) if started.get() => return Err(LlmError::Lost(why.to_string())),
                Err(Fail::Retry(why, _)) => return Err(why),
                Err(Fail::Final(why)) => return Err(why),
                Ok(reply) => return Ok(reply),
            }
        }
    }

    fn body(&self, ask: &Ask<'_>, part: &Part<'_>, without: Without) -> Value {
        if without.pictures {
            let msgs: Vec<Msg> = ask.msgs.iter().map(Msg::blind).collect();
            return self.body(&Ask { msgs: &msgs, ..*ask }, part, Without { pictures: false, ..without });
        }
        let effort = self.ep.effort.as_deref();
        match self.ep.api {
            Api::Anthropic => return cloud::to_anthropic(&self.ep.model, effort, ask, !without.think),
            Api::Responses => return cloud::to_responses(&self.ep.model, effort, ask, !without.think),
            _ => {}
        }
        let plain = without.tools;
        let mut msgs: Vec<Value> = ask
            .msgs
            .iter()
            .map(|m| match self.ep.api {
                // In this format a server that isn't Ollama wouldn't find the pictures.
                _ if plain && (m.pictures().is_empty() || self.ep.api == Api::Ollama) => m.to_plain(),
                Api::Ollama => m.to_ollama(),
                _ => cloud::to_chat(m, &self.ep.model, &self.ep.url),
            })
            .collect();
        if plain && !ask.tools.is_empty() {
            let list: Vec<String> = ask.tools.iter().map(|t| spaced(&t.to_json())).collect();
            let how = TOOLS.join(&list.join("\n"));
            if let Some(Value::String(s)) = msgs.first_mut().and_then(|m| m.get_mut("content")) {
                s.push_str(&how);
            }
        }
        if let Part::Rest { thought, .. } = part {
            msgs.push(json!({"role": "assistant", "content": "", "thinking": format!("\n{thought}\n")}));
        }
        let mut body = json!({"model": self.ep.model, "messages": msgs, "stream": true});
        if !plain && !ask.tools.is_empty() {
            body["tools"] = ask.tools.iter().map(ToolDef::to_json).collect();
        }
        match self.ep.api {
            Api::Ollama => {
                // Always sent: Ollama's own default window is small, and it drops the start of a
                // longer prompt without saying so. We want to hear about it and shorten it better.
                body["truncate"] = json!(false);
                body["shift"] = json!(false);
                body["options"] = json!({
                    "num_ctx": self.ep.ctx,
                    "num_predict": ask.max_tokens,
                    "temperature": ask.temperature,
                });
                if let Part::Thought = part {
                    body["options"]["num_predict"] = json!(ask.max_tokens.min(THOUGHT));
                    body["options"]["stop"] = json!(["</think>"]);
                }
                body["keep_alive"] = json!("30m");
                if !without.think {
                    body["think"] = json!(ask.think || !matches!(part, Part::All));
                }
            }
            _ => {
                body["stream_options"] = json!({"include_usage": true});
                if self.ep.is_local() {
                    body["max_tokens"] = json!(ask.max_tokens);
                    body["temperature"] = json!(ask.temperature);
                // Each provider has its own limit, and refuses more than that.
                } else if without.think && self.ep.url.contains("deepseek.com") {
                    body["thinking"] = json!({"type": "disabled"});
                } else if let Some(e) = effort.filter(|_| !without.think) {
                    body["reasoning_effort"] = json!(e);
                }
                if self.ep.is_local() && !without.extras {
                    body["cache_prompt"] = json!(true);
                    body["return_progress"] = json!(true);
                    body["chat_template_kwargs"] = json!({"enable_thinking": ask.think});
                }
            }
        }
        body
    }

    async fn once(
        &self,
        ask: &Ask<'_>,
        part: &Part<'_>,
        without: Without,
        cancel: &Cancel,
        live: &dyn Fn(Live<'_>),
    ) -> Result<Reply, Fail> {
        let begin = Instant::now();
        let base = self.ep.url.trim_end_matches('/');
        let url = match self.ep.api {
            Api::Ollama => format!("{base}/api/chat"),
            Api::Anthropic => format!("{base}/messages"),
            Api::Responses => format!("{base}/responses"),
            Api::OpenAi if base.ends_with("/v1") || base.contains("/v1") || base.contains("/openai") => {
                format!("{base}/chat/completions")
            }
            Api::OpenAi => format!("{base}/v1/chat/completions"),
        };
        let mut req =
            self.http.post(&url).header("content-type", "application/json").body(self.body(ask, part, without).to_string());
        if let Some(var) = &self.ep.key_env {
            let Some(key) = cloud::key(var) else {
                let how = format!("there is none. Give it with \"sahayak connect\", or set {var}");
                return Err(Fail::Final(LlmError::Auth(how)));
            };
            req = cloud::sign(self.ep.api, req, &key);
        }

        let (mut done, mut total) = (0usize, 0usize);
        let wait = |ms: Instant, done, total| {
            live(Live::Waiting { ms: ms.elapsed().as_millis() as u64, done, total });
        };
        let sent = ticking(req.send(), cancel, || wait(begin, 0, 0)).await.ok_or(Fail::Final(LlmError::Cancelled))?;
        let mut resp = sent.map_err(|e| self.transport(&e))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let pause = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok());
            let text = resp.text().await.unwrap_or_default();
            let pause = pause.or(cloud::wait(&text));
            return Err(match self.refused(status, &text, without, ask) {
                // Too many requests for now, or too busy. What is paid for by the month comes back later than this.
                Fail::Retry(why, _) if [429, 503, 529].contains(&status) && !self.ep.is_local() => match pause {
                    Some(s) if s > 120 => Fail::Final(why),
                    s => Fail::Retry(why, s.map(Duration::from_secs)),
                },
                other => other,
            });
        }

        let mut parse = Parser::new(self.ep.api);
        let mut buf: Vec<u8> = Vec::new();
        let mut reply = Reply::default();
        let mut first = None;
        let (mut said, mut circles) = (0, false);
        'reply: loop {
            let quiet = first.is_none();
            let chunk = ticking(resp.chunk(), cancel, || {
                if quiet {
                    wait(begin, done, total);
                }
            })
            .await
            .ok_or(Fail::Final(LlmError::Cancelled))?;
            let Some(bytes) = chunk.map_err(|e| self.transport(&e))? else {
                break;
            };
            buf.extend_from_slice(&bytes);
            while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let line = String::from_utf8_lossy(&line);
                for ev in parse.line(line.trim(), &mut reply).map_err(|e| self.broke(e))? {
                    said += usize::from(!matches!(ev, Piece::Progress(..)));
                    match ev {
                        Piece::Progress(d, t) => (done, total) = (d, t),
                        Piece::Think(s) => {
                            first.get_or_insert_with(|| begin.elapsed());
                            live(Live::Thinking(&s));
                            reply.thought.push_str(&s);
                        }
                        Piece::Call(s) => {
                            first.get_or_insert_with(|| begin.elapsed());
                            live(Live::Call(&s));
                        }
                        Piece::Text(s) => {
                            first.get_or_insert_with(|| begin.elapsed());
                            live(reply.text.find(CALL).map_or(Live::Text(&s), |i| Live::Call(&reply.text[i..])));
                        }
                    }
                }
                let told = reply.text.trim_end_matches('\n');
                if told.len() < reply.text.len()
                    && told.ends_with("\n```")
                    && told.matches("```").count() % 2 == 0
                    && reply.calls.is_empty()
                    && (ask.enough)(told)
                {
                    break 'reply;
                }
                if let (Part::Rest { last: false, .. }, Some(end)) = (part, doubts(&reply.text)) {
                    reply.thought = reply.text[..end].trim().to_string();
                    reply.text.clear();
                    break 'reply;
                }
                // Small models can go round in circles until the output limit, which takes minutes.
                // Leaving stops the server too.
                for s in [&mut reply.text, &mut reply.thought] {
                    if let Some(end) = crate::text::repeats(s) {
                        s.truncate(end);
                        circles = true;
                        break 'reply;
                    }
                }
            }
        }
        if !buf.is_empty() {
            let line = String::from_utf8_lossy(&buf).to_string();
            parse.line(line.trim(), &mut reply).map_err(|e| self.broke(e))?;
        }
        parse.finish(&self.ep.model, &mut reply);
        if self.ep.is_local() {
            // In a small window there is no room for old thoughts.
            reply.echo = Value::Null;
        }
        // Or it notices by itself that it was still thinking.
        if let (Part::Rest { .. }, Some((thought, answer))) = (part, reply.text.rsplit_once("\n</think>")) {
            (reply.thought, reply.text) = (thought.to_string(), answer.trim_start().to_string());
        }
        reply.cut |= circles && reply.text.rfind(CALL) > reply.text.rfind("</tool_call>");
        if reply.stats.output == 0 {
            reply.stats.output = said;
        }

        reply.stats.total_ms = begin.elapsed().as_millis() as u64;
        reply.stats.first_ms = first.map_or(reply.stats.total_ms, |d| d.as_millis() as u64);

        if reply.calls.is_empty() {
            let (mut calls, rest) = repair::calls_in_text(&reply.text, ask.names);
            if !calls.is_empty() {
                reply.text = rest;
            } else if let Some(i) = reply.text.find(CALL).filter(|_| reply.cut) {
                // Whatever this was going to be, it is no answer.
                reply.text.truncate(i);
                calls.push((String::new(), Value::Null));
            }
            reply.calls = calls.into_iter().map(|(name, args)| Call { id: String::new(), name, args }).collect();
        }
        // In front of a call it stays as it is, but for the line break that is always added there. If
        // the server finds just what the model wrote, it needn't read the call again.
        let whole = if reply.calls.is_empty() { reply.text.trim() } else { reply.text.strip_suffix('\n').unwrap_or(&reply.text) };
        reply.text = whole.to_string();
        Ok(reply)
    }

    /// An error in the middle of a reply. With a provider it means that it is too busy.
    fn broke(&self, e: LlmError) -> Fail {
        if matches!(e, LlmError::Other(_)) && !self.ep.is_local() { Fail::Retry(e, None) } else { Fail::Final(e) }
    }

    fn transport(&self, e: &reqwest::Error) -> Fail {
        if e.is_connect() {
            Fail::Retry(LlmError::Unreachable(self.ep.url.clone()), None)
        } else {
            Fail::Retry(LlmError::Other(format!("the model server stopped answering: {e}")), None)
        }
    }

    fn refused(&self, status: u16, text: &str, without: Without, ask: &Ask<'_>) -> Fail {
        let why = cloud::reason(text);
        let low = why.to_lowercase();
        if is_bad_call(&low) {
            return Fail::Final(LlmError::BadCall(why));
        }
        let about_pictures = ["image", "vision", "multimodal"].iter().any(|w| low.contains(w));
        if about_pictures && !without.pictures && ask.msgs.iter().any(|m| !m.pictures().is_empty()) {
            return Fail::Unsupported(|w| w.pictures = true);
        }
        if status == 400 || status == 422 || status == 501 {
            if !without.tools && !ask.tools.is_empty() && low.contains("support tools") {
                return Fail::Unsupported(|w| w.tools = true);
            }
            if !without.think && ["think", "reasoning", "output_config"].iter().any(|w| low.contains(w)) {
                return Fail::Unsupported(|w| w.think = true);
            }
            if !without.extras
                && self.ep.api == Api::OpenAi
                && self.ep.is_local()
                && ["unrecognized", "unknown", "extra", "unexpected", "not permitted"].iter().any(|w| low.contains(w))
            {
                return Fail::Unsupported(|w| w.extras = true);
            }
        }
        match status {
            404 if !self.ep.is_local() => Fail::Final(LlmError::Other(format!(
                "{} doesn't offer \"{}\" ({why}). To choose another: sahayak connect",
                self.ep.url, self.ep.model
            ))),
            404 if low.contains("model") || low.contains("not found") => {
                Fail::Final(LlmError::MissingModel(self.ep.model.clone()))
            }
            429 if text.contains("insufficient_quota") || low.contains("credit") => Fail::Final(LlmError::Other(why)),
            401 | 403 => Fail::Final(LlmError::Auth(why)),
            _ if is_too_long(&low) => Fail::Final(LlmError::TooLong(why)),
            408 | 429 | 500..=599 => Fail::Retry(LlmError::Other(format!("the model server said: {why} ({status})")), None),
            _ => Fail::Final(LlmError::Other(format!("the model server said: {why} ({status})"))),
        }
    }

    /// Some models always reason first, whatever they are told. Ollama's `qwen3:4b` is one. The
    /// reasoning then has to be asked for, or it comes back mixed into the answer.
    pub async fn thoughts(&self) -> Thoughts {
        self.about().await.0
    }

    /// Whether it can see pictures. Most servers only say so when they get one.
    pub async fn sees(&self) -> bool {
        self.about().await.1 && !self.without.lock().unwrap_or_else(|e| e.into_inner()).pictures
    }

    /// Both, as Ollama tells them.
    async fn about(&self) -> (Thoughts, bool) {
        if self.ep.api != Api::Ollama {
            return (Thoughts::None, true);
        }
        let look = || async {
            let url = format!("{}/api/show", self.ep.url.trim_end_matches('/'));
            let body = json!({"model": self.ep.model}).to_string();
            let r = self.http.post(url).timeout(Duration::from_secs(10)).body(body).send().await?;
            let v: Value = serde_json::from_str(&r.text().await?).unwrap_or_default();
            let always = v["model_info"]["general.finetune"].as_str().is_some_and(|f| f.contains("Thinking"));
            let template = v["template"].as_str().unwrap_or("");
            // Whether its replies start inside a thought and may go on after a given one.
            let open = template.contains("<think>\n{{") && template.contains("{{ .Thinking }}</think>");
            let sees = v["capabilities"].as_array().is_none_or(|c| c.contains(&json!("vision")));
            let thoughts = match (always, open) {
                (false, _) => Thoughts::None,
                (true, true) => Thoughts::Short,
                (true, false) => Thoughts::Long,
            };
            Ok::<_, reqwest::Error>((thoughts, sees))
        };
        // Asked again next time if the server didn't answer.
        self.thoughts.get_or_try_init(look).await.copied().unwrap_or((Thoughts::None, true))
    }

    /// Asks Ollama to load the model and the fixed prompt now, so the first question is quick.
    pub async fn warm(&self, msgs: &[Msg], tools: &[ToolDef], cancel: &Cancel) -> Option<Stats> {
        let ask = Ask { msgs, tools, names: &[], think: false, max_tokens: 1, temperature: 0.2, enough: &|_| false };
        self.chat(&ask, cancel, &|_| {}).await.ok().map(|r| r.stats)
    }
}

/// Where a model that had to stop thinking goes on with it in its answer: "8 files. Wait, let me count".
fn doubts(text: &str) -> Option<usize> {
    let starts = |i: &usize| text[..*i].trim_end_matches(' ').ends_with(['.', '!', '?', ':', '\n']);
    ["Wait, ", "But wait, ", "Hmm, "].iter().filter_map(|w| text.match_indices(w).map(|(i, _)| i).find(starts)).min()
}

/// Ollama reads tool calls itself, and gives up on the whole reply if one is malformed.
fn is_bad_call(error: &str) -> bool {
    error.contains("tool call") && ["pars", "invalid", "unmarshal"].iter().any(|w| error.contains(w))
}

fn is_too_long(error: &str) -> bool {
    error.contains("context") && (error.contains("exceed") || error.contains("length"))
        || error.contains("prompt is too long")
        || error.contains("token count") && error.contains("exceeds")
}

enum Fail {
    Unsupported(fn(&mut Without)),
    /// With how long the server wants to be left alone, if it said so.
    Retry(LlmError, Option<Duration>),
    Final(LlmError),
}

/// Runs a future while calling `tick` twice a second. `None` means it was cancelled; dropping
/// the future closes the connection, so the server stops working too.
async fn ticking<F: Future>(fut: F, cancel: &Cancel, tick: impl Fn()) -> Option<F::Output> {
    tokio::pin!(fut);
    let mut clock = tokio::time::interval(Duration::from_millis(500));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = cancel.wait() => return None,
            out = &mut fut => return Some(out),
            _ = clock.tick() => tick(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Piece {
    Progress(usize, usize),
    Think(String),
    Text(String),
    /// The arguments of a call as far as they are written.
    Call(String),
}

struct Parser {
    api: Api,
    tags: ThinkTags,
    /// OpenAI sends tool calls in fragments, keyed by index.
    partial: Vec<(String, String, String)>,
    /// A call that came with the number of another one, and where it is now.
    moved: Option<(usize, usize)>,
    parts: cloud::Parts,
    extras: cloud::Extras,
}

impl Parser {
    fn new(api: Api) -> Self {
        Self {
            api,
            tags: ThinkTags::default(),
            partial: vec![],
            moved: None,
            parts: Default::default(),
            extras: Default::default(),
        }
    }

    fn line(&mut self, line: &str, r: &mut Reply) -> Result<Vec<Piece>, LlmError> {
        let data = match self.api {
            Api::Ollama => line,
            _ => match line.strip_prefix("data:") {
                Some(d) => d.trim(),
                // Some servers answer with one plain JSON object even when asked to stream.
                None if line.starts_with('{') => line,
                None => return Ok(vec![]),
            },
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(vec![]);
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return Ok(vec![]),
        };
        let failed = v["response"]["error"]["message"].as_str().or(v["message"].as_str().filter(|_| v["type"] == "error"));
        if let Some(e) = v["error"].as_str().or(v["error"]["message"].as_str()).or(failed) {
            let low = e.to_lowercase();
            let kind = if is_bad_call(&low) {
                LlmError::BadCall
            } else if is_too_long(&low) {
                LlmError::TooLong
            } else {
                LlmError::Other
            };
            return Err(kind(format!("the model server said: {e}")));
        }
        Ok(match self.api {
            Api::Ollama => self.ollama(&v, r),
            Api::OpenAi => self.openai(&v, r),
            Api::Responses => self.parts.responses(&v, r),
            Api::Anthropic => self.parts.anthropic(&v, r),
        })
    }

    fn content(&mut self, s: &str, r: &mut Reply, out: &mut Vec<Piece>) {
        for (thinking, part) in self.tags.push(s) {
            if thinking {
                out.push(Piece::Think(part));
            } else {
                r.text.push_str(&part);
                out.push(Piece::Text(part));
            }
        }
    }

    fn ollama(&mut self, v: &Value, r: &mut Reply) -> Vec<Piece> {
        let mut out = vec![];
        let m = &v["message"];
        if let Some(s) = m["thinking"].as_str().filter(|s| !s.is_empty()) {
            out.push(Piece::Think(s.to_string()));
        }
        if let Some(s) = m["content"].as_str().filter(|s| !s.is_empty()) {
            self.content(s, r, &mut out);
        }
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            r.calls.push(Call {
                id: c["id"].as_str().unwrap_or("").to_string(),
                name: c["function"]["name"].as_str().unwrap_or("").to_string(),
                args: c["function"]["arguments"].clone(),
            });
        }
        if v["done"] == json!(true) {
            let n = |k: &str| v[k].as_u64().unwrap_or(0);
            r.stats.prompt = n("prompt_eval_count") as usize;
            r.stats.cached = n("prompt_eval_cached_count") as usize;
            r.stats.output = n("eval_count") as usize;
            r.stats.load_ms = n("load_duration") / 1_000_000;
            r.stats.prompt_ms = n("prompt_eval_duration") / 1_000_000;
            r.stats.output_ms = n("eval_duration") / 1_000_000;
            r.cut = v["done_reason"] == json!("length");
        }
        out
    }

    fn openai(&mut self, v: &Value, r: &mut Reply) -> Vec<Piece> {
        let mut out = vec![];
        let p = &v["prompt_progress"];
        if let Some(total) = p["total"].as_u64() {
            out.push(Piece::Progress(p["processed"].as_u64().unwrap_or(0) as usize, total as usize));
        }
        let choice = &v["choices"][0];
        let d = if choice["delta"].is_object() { &choice["delta"] } else { &choice["message"] };
        self.extras.add(d);
        for k in ["reasoning_content", "reasoning"] {
            if let Some(s) = d[k].as_str().filter(|s| !s.is_empty()) {
                out.push(Piece::Think(s.to_string()));
                break;
            }
        }
        if let Some(s) = d["content"].as_str().filter(|s| !s.is_empty()) {
            self.content(s, r, &mut out);
        }
        for c in d["tool_calls"].as_array().into_iter().flatten() {
            let mut i = c["index"].as_u64().map_or(self.partial.len(), |i| i as usize);
            // Google has given all calls the same number.
            let id = c["id"].as_str().unwrap_or("");
            if !id.is_empty() && self.partial.get(i).is_some_and(|p| !p.0.is_empty() && p.0 != id) {
                let free = self.partial.iter().position(|p| p.0 == id).unwrap_or(self.partial.len());
                self.moved = Some((i, free));
            }
            if let Some((from, to)) = self.moved
                && from == i
            {
                i = to;
            }
            if i > 64 {
                continue;
            }
            while self.partial.len() <= i {
                self.partial.push(Default::default());
            }
            self.extras.call(i, c);
            let slot = &mut self.partial[i];
            if let Some(s) = c["id"].as_str().filter(|s| !s.is_empty()) {
                slot.0 = s.to_string();
            }
            if let Some(s) = c["function"]["name"].as_str() {
                slot.1.push_str(s);
            }
            match &c["function"]["arguments"] {
                Value::String(s) => slot.2.push_str(s),
                o @ Value::Object(_) => slot.2 = o.to_string(),
                _ => {}
            }
            out.push(Piece::Call(slot.2.clone()));
        }
        if choice["finish_reason"] == json!("length") {
            r.cut = true;
        }
        let u = &v["usage"];
        r.stats.cost = u["cost"].as_f64().unwrap_or(r.stats.cost);
        if let Some(n) = u["prompt_tokens"].as_u64() {
            r.stats.prompt = n as usize;
            r.stats.output = u["completion_tokens"].as_u64().unwrap_or(0) as usize;
            if let Some(c) = u["prompt_tokens_details"]["cached_tokens"].as_u64() {
                r.stats.cached = c as usize;
            } else if let Some(c) = u["prompt_cache_hit_tokens"].as_u64() {
                r.stats.cached = c as usize;
            }
        }
        let t = &v["timings"];
        if t.is_object() {
            let n = |k: &str| t[k].as_f64().unwrap_or(0.0) as u64;
            r.stats.cached = n("cache_n") as usize;
            r.stats.prompt = (n("prompt_n") + n("cache_n")) as usize;
            r.stats.prompt_ms = n("prompt_ms");
            r.stats.output_ms = n("predicted_ms");
            r.stats.output = n("predicted_n") as usize;
        }
        out
    }

    fn finish(mut self, model: &str, r: &mut Reply) {
        if let Some((thinking, rest)) = self.tags.flush()
            && !thinking
        {
            r.text.push_str(&rest);
        }
        for (id, name, args) in self.partial.drain(..) {
            if name.is_empty() {
                continue;
            }
            let args = if args.trim().is_empty() { json!({}) } else { repair::json(&args).unwrap_or(Value::String(args)) };
            r.calls.push(Call { id, name, args });
        }
        match self.api {
            Api::Ollama => {}
            Api::OpenAi => self.extras.finish(model, r),
            _ => self.parts.finish(model, r),
        }
    }
}

/// Splits `<think>...</think>` out of streamed text, even when a tag arrives in two chunks.
#[derive(Default)]
struct ThinkTags {
    inside: bool,
    held: String,
}

impl ThinkTags {
    fn push(&mut self, s: &str) -> Vec<(bool, String)> {
        self.held.push_str(s);
        let mut out = Vec::new();
        loop {
            let tag = if self.inside { "</think>" } else { "<think>" };
            if let Some(i) = self.held.find(tag) {
                if i > 0 {
                    out.push((self.inside, self.held[..i].to_string()));
                }
                self.held.drain(..i + tag.len());
                self.inside = !self.inside;
                continue;
            }
            // Hold back a tail that could be the start of a tag.
            let keep = (1..tag.len()).rev().find(|n| self.held.ends_with(&tag[..*n])).unwrap_or(0);
            let ready = self.held.len() - keep;
            if ready > 0 {
                out.push((self.inside, self.held.drain(..ready).collect()));
            }
            return out;
        }
    }

    fn flush(&mut self) -> Option<(bool, String)> {
        (!self.held.is_empty()).then(|| (self.inside, std::mem::take(&mut self.held)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(api: Api, lines: &[&str]) -> (Reply, String) {
        let (mut p, mut r, mut thought) = (Parser::new(api), Reply::default(), String::new());
        for l in lines {
            for piece in p.line(l, &mut r).unwrap() {
                if let Piece::Think(s) = piece {
                    thought.push_str(&s);
                }
            }
        }
        p.finish("m", &mut r);
        (r, thought)
    }

    #[test]
    fn reads_an_ollama_stream() {
        let (r, _) = run(
            Api::Ollama,
            &[
                r#"{"message":{"role":"assistant","content":"Looking"},"done":false}"#,
                r#"{"message":{"content":"","tool_calls":[{"function":{"name":"run","arguments":{"command":"ls"}}}]},"done":false}"#,
                r#"{"message":{"content":""},"done":true,"done_reason":"stop","prompt_eval_count":500,"prompt_eval_cached_count":420,"eval_count":12,"prompt_eval_duration":2000000}"#,
            ],
        );
        assert_eq!(r.text, "Looking");
        assert_eq!(r.calls[0].name, "run");
        assert_eq!((r.stats.prompt, r.stats.cached, r.stats.output), (500, 420, 12));
        assert_eq!(r.stats.prompt_ms, 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cuts_the_thoughts_of_a_model_that_cannot_do_without() {
        use crate::bench::{request, respond};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let server = async {
            let mut seen = Vec::new();
            while seen.len() < 5 {
                let (mut s, _) = l.accept().await.unwrap();
                let r = request(&mut s).await.unwrap();
                let body: Value = serde_json::from_slice(&r.body).unwrap();
                let show = json!({"model_info": {"general.finetune": "Thinking"},
                    "template": "{{ if .Thinking }}<think>{{ .Thinking }}</think>{{ end }}<|im_start|>assistant\n<think>\n{{ end }}"});
                let end = |why: &str, prompt: u32, cached: u32, out: u32| {
                    json!({"message": {"content": ""}, "done": true, "done_reason": why,
                        "prompt_eval_count": prompt, "prompt_eval_cached_count": cached, "eval_count": out})
                };
                let reply = match seen.len() {
                    0 => show.to_string(),
                    1 => format!("{}\n{}\n", json!({"message": {"thinking": "Let me see"}}), end("length", 500, 400, 150)),
                    2 => format!("{}\n", json!({"message": {"content": "It is 8. Wait, let me count"}})),
                    3 => format!("{}\n", json!({"message": {"content": "Still 8. Wait, let me see"}})),
                    // By now, it is a part of the answer.
                    _ => format!(
                        "{}\n{}\n",
                        json!({"message": {"content": "So 7.\n</think>\n\nSeven. Wait, let me add: it's seven."}}),
                        end("stop", 660, 650, 3)
                    ),
                };
                respond(&mut s, "200 OK", "application/json", &reply).await;
                seen.push(body);
            }
            seen
        };
        let llm =
            Llm::new(Endpoint { url, model: "m".into(), api: Api::Ollama, key_env: None, ctx: 8192, parallel: 1, effort: None });
        let msgs = [Msg::User { text: "How many?".into(), skip: 0, pictures: vec![] }];
        let ask =
            Ask { msgs: &msgs, tools: &[], names: &[], think: false, max_tokens: 900, temperature: 0.2, enough: &|_| false };
        let cancel = Cancel::default();
        let (seen, r) = tokio::join!(server, llm.chat(&ask, &cancel, &|_| {}));
        let r = r.unwrap();
        assert_eq!((&seen[1]["options"]["num_predict"], &seen[1]["options"]["stop"]), (&json!(THOUGHT), &json!(["</think>"])));
        assert_eq!(seen[2]["options"]["num_predict"], 900);
        let given = seen[2]["messages"].as_array().unwrap().last().unwrap();
        assert_eq!((&given["role"], &given["thinking"]), (&json!("assistant"), &json!(format!("\nLet me see{ENOUGH}\n"))));
        // Thinking on in the answer, it is stopped, and that counts as thought.
        let given = seen[3]["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(given["thinking"], json!(format!("\nLet me see It is 8.{ENOUGH}\n")));
        let given = seen[4]["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(given["thinking"], json!(format!("\nLet me see It is 8. Still 8.{ENOUGH}\n")));
        // It read 100 and 10 new tokens, and looks like one request.
        let answer = "Seven. Wait, let me add: it's seven.";
        assert_eq!((r.text.as_str(), r.stats.prompt, r.stats.cached, r.stats.output), (answer, 500, 390, 155));
    }

    #[test]
    fn knows_thinking_aloud() {
        assert_eq!(doubts("Total: 8.\n\nWait, let me count again."), Some(11));
        assert_eq!(doubts("It is valid. But wait, the user says"), Some(13));
        // Of one that begins with it, nothing would be left.
        assert_eq!(doubts("Wait, is it? Hmm, no."), Some(13));
        for s in ["2. Wait for the server.", "He said: \"Wait, I'm coming.\"", "Please wait, it takes a minute.", "Wait, no."] {
            assert_eq!(doubts(s), None, "{s}");
        }
    }

    #[test]
    fn joins_openai_tool_call_fragments() {
        let (r, thought) = run(
            Api::OpenAi,
            &[
                r#"data: {"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#,
                r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read","arguments":"{\"pa"}}]}}]}"#,
                r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]}}]}"#,
                r#"data: {"choices":[],"usage":{"prompt_tokens":90,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":64}}}"#,
                "data: [DONE]",
            ],
        );
        assert_eq!(thought, "hmm");
        assert_eq!(r.calls[0], Call { id: "c1".into(), name: "read".into(), args: json!({"path": "a"}) });
        assert_eq!((r.stats.prompt, r.stats.cached), (90, 64));
    }

    #[test]
    fn think_tags_split_across_chunks_stay_out_of_the_answer() {
        let mut t = ThinkTags::default();
        let mut got = Vec::new();
        for s in ["<thi", "nk>plan", " more</th", "ink>\nHi <b", ">x"] {
            got.extend(t.push(s));
        }
        got.extend(t.flush());
        let join = |want: bool| -> String { got.iter().filter(|(i, _)| *i == want).map(|(_, s)| s.as_str()).collect() };
        assert_eq!(join(true), "plan more");
        assert_eq!(join(false), "\nHi <b>x");
    }

    #[test]
    fn knows_which_servers_are_local() {
        let ep = |url: &str| Endpoint {
            url: url.into(),
            model: "m".into(),
            api: Api::OpenAi,
            key_env: None,
            ctx: 8192,
            parallel: 1,
            effort: None,
        };
        for u in ["http://localhost:11434", "http://127.0.0.1:8080/v1", "http://192.168.1.9:1234", "http://172.20.0.2"] {
            assert!(ep(u).is_local(), "{u}");
        }
        for u in ["https://api.deepseek.com", "http://172.40.0.2", "https://10gb.example.com"] {
            assert!(!ep(u).is_local(), "{u}");
        }
    }
}
