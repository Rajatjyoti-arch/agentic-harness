//! Models behind an API key: who offers them, where the key is, and how Anthropic and OpenAI want to
//! be talked to. All others take OpenAI's older chat format, which is in llm.rs.

use crate::llm::{Api, Ask, Endpoint, Piece, Reply};
use crate::msg::{Call, Msg};
use crate::picture::load;
use crate::{repair, sys, web};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct Provider {
    pub name: &'static str,
    /// What people call its models.
    pub makes: &'static str,
    pub url: &'static str,
    pub api: Api,
    /// The environment variable that usually holds the key.
    pub key: &'static str,
}

const fn by(name: &'static str, makes: &'static str, url: &'static str, api: Api, key: &'static str) -> Provider {
    Provider { name, makes, url, api, key }
}

pub const PROVIDERS: &[Provider] = &[
    by("anthropic", "Claude", "https://api.anthropic.com/v1", Api::Anthropic, "ANTHROPIC_API_KEY"),
    by("openai", "GPT", "https://api.openai.com/v1", Api::Responses, "OPENAI_API_KEY"),
    by("google", "Gemini", "https://generativelanguage.googleapis.com/v1beta/openai", Api::OpenAi, "GEMINI_API_KEY"),
    by("deepseek", "DeepSeek", "https://api.deepseek.com/v1", Api::OpenAi, "DEEPSEEK_API_KEY"),
    by("openrouter", "models of all makers with one key", "https://openrouter.ai/api/v1", Api::OpenAi, "OPENROUTER_API_KEY"),
    by("xai", "Grok", "https://api.x.ai/v1", Api::OpenAi, "XAI_API_KEY"),
    by("mistral", "Mistral", "https://api.mistral.ai/v1", Api::OpenAi, "MISTRAL_API_KEY"),
    by("groq", "open models, fast", "https://api.groq.com/openai/v1", Api::OpenAi, "GROQ_API_KEY"),
];

impl Provider {
    pub fn endpoint(&self, model: &Offer) -> Endpoint {
        Endpoint {
            url: self.url.into(),
            model: model.id.clone(),
            api: self.api,
            key_env: Some(self.key.into()),
            ctx: model.ctx,
            parallel: 4,
            effort: None,
        }
    }
}

/// What a model is taken to hold if its provider doesn't say.
const USUAL: usize = 128_000;

fn provider(name: &str) -> Option<&'static Provider> {
    let low = name.trim().to_lowercase();
    let name = match low.as_str() {
        "claude" => "anthropic",
        "gemini" => "google",
        "grok" => "xai",
        n => n,
    };
    PROVIDERS.iter().find(|p| p.name == name)
}

/// A provider by its name, or any other server by its address.
pub fn named(who: &str) -> Option<Provider> {
    if let Some(p) = provider(who) {
        return Some(*p);
    }
    let who = who.trim().trim_end_matches('/');
    let host = who.split_once("://")?.1.split(['/', ':']).next()?;
    let var: String = host.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    // These live until the program ends anyway.
    let keep = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    Some(by(keep(who.into()), "", keep(who.into()), Api::OpenAi, keep(var + "_API_KEY")))
}

/// The model that `said` means: "openai/gpt-…", or only a name at the provider that is in use.
pub async fn find(said: &str, now: Option<&Endpoint>) -> Result<Option<Endpoint>, String> {
    let used = now.and_then(|m| PROVIDERS.iter().find(|p| p.url == m.url));
    // At OpenRouter, Groq and in LM Studio "openai/…" is the name of a model.
    match (used, now) {
        (Some(p), _) if said.contains('/') => {
            let offers = models(p, &key(p.key).unwrap_or_default()).await.unwrap_or_default();
            if let Some(o) = offers.iter().find(|o| o.id == said) {
                return Ok(Some(p.endpoint(o)));
            }
        }
        (None, Some(m)) if crate::config::offered(&m.url).await.iter().any(|id| id == said) => return Ok(None),
        _ => {}
    }
    let named = split(said).filter(|(p, _)| used.is_none() || key(p.key).is_some());
    let Some((p, name)) = named.or(used.map(|p| (p, said))) else { return Ok(None) };
    let key = key(p.key).ok_or(format!("there is no key for {0}. Give it with: sahayak connect {0}", p.name))?;
    let known = models(p, &key).await?.into_iter().find(|o| o.id == name);
    // Some have short names that aren't in the list. The provider will say if this isn't one.
    Ok(Some(p.endpoint(&known.unwrap_or(Offer { id: name.into(), ctx: USUAL }))))
}

/// "anthropic/claude-…" as the provider and its model.
fn split(model: &str) -> Option<(&'static Provider, &str)> {
    let (name, rest) = model.split_once('/')?;
    provider(name).map(|p| (p, rest))
}

fn store() -> PathBuf {
    sys::home().join("keys.json")
}

fn saved() -> BTreeMap<String, String> {
    std::fs::read_to_string(store()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// A key by the name of its variable. One in the environment goes before a saved one.
pub fn key(var: &str) -> Option<String> {
    let full = |k: String| Some(k.trim().to_string()).filter(|k| !k.is_empty());
    std::env::var(var).ok().and_then(full).or_else(|| saved().remove(var).and_then(full))
}

pub fn any_key() -> bool {
    PROVIDERS.iter().any(|p| key(p.key).is_some())
}

/// One that was saved here, whatever the environment says.
pub fn saved_key(name: &str) -> Option<String> {
    saved().remove(name)
}

/// Saves a key where only this user can read it. An empty one is forgotten.
pub fn save_key(var: &str, key: &str) -> Result<(), String> {
    let mut all = saved();
    match key.trim() {
        "" => drop(all.remove(var)),
        key => drop(all.insert(var.to_string(), key.to_string())),
    }
    let path = store();
    std::fs::create_dir_all(sys::home()).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut how = std::fs::OpenOptions::new();
    how.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    let mut f = how.open(&tmp).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut f, &all).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// Puts the key where this API looks for it.
pub fn sign(api: Api, req: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
    match api {
        Api::Anthropic => {
            let req = req.header("x-api-key", key).header("anthropic-version", "2023-06-01");
            req.header("anthropic-beta", "thinking-binding-controls-2026-08-01")
        }
        _ => req.bearer_auth(key),
    }
}

/// A model that a provider offers, and how many tokens it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub id: String,
    pub ctx: usize,
}

/// The models that can be talked to.
fn offers(list: &Value) -> Vec<Offer> {
    const OTHER: &[&str] = &[
        "embed", "whisper", "tts", "image", "audio", "moderation", "realtime", "transcribe", "dall-e", "sora", "veo", "ocr",
        "guard",
    ];
    let one = |m: &Value| {
        let id = m["id"].as_str()?.trim_start_matches("models/").to_string();
        let ctx =
            ["max_input_tokens", "context_length", "context_window", "max_context_length"].iter().find_map(|k| m[k].as_u64());
        let talks = !OTHER.iter().any(|o| id.to_lowercase().contains(o));
        talks.then(|| Offer { id, ctx: ctx.map_or(USUAL, |n| n as usize) })
    };
    let mut all: Vec<&Value> = list["data"].as_array().into_iter().flatten().collect();
    // The newest first, as far as the list says.
    all.sort_by_key(|m| std::cmp::Reverse(m["created"].as_u64().unwrap_or(0)));
    all.into_iter().filter_map(one).collect()
}

/// How long to wait, as Google says it: "Please retry in 12.5s".
pub fn wait(answer: &str) -> Option<u64> {
    let rest = answer.split_once("retry in ")?.1;
    let (n, unit) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit() && c != '.')?);
    let n: f64 = n.trim_end_matches('.').parse().ok()?;
    unit.starts_with('s').then_some(n.ceil() as u64)
}

/// What a server says is wrong. Each has its own place for that.
pub fn reason(answer: &str) -> String {
    let v: Value = serde_json::from_str(answer).unwrap_or_default();
    let v = if v.is_array() { &v[0] } else { &v };
    let said = [&v["error"]["message"], &v["error"], &v["message"], &v["detail"]].into_iter().find_map(Value::as_str);
    said.map_or_else(|| crate::text::one_line(answer, 300), str::to_string)
}

/// Asks a provider for its models, which also shows whether the key works.
pub async fn models(p: &Provider, key: &str) -> Result<Vec<Offer>, String> {
    let more = match p.name {
        "anthropic" => "?limit=1000",
        // Anybody gets the whole list there, also with a wrong key.
        "openrouter" => "/user",
        _ => "",
    };
    let http = web::client(p.url).timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let resp = sign(p.api, http.get(format!("{}/models{more}", p.url)), key).send().await;
    let resp = resp.map_err(|e| format!("can't reach {}: {}", p.name, e.without_url()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("{} refused the request ({}): {}", p.name, status.as_u16(), reason(&text)));
    }
    Ok(offers(&serde_json::from_str(&text).map_err(|_| format!("{} sent no list of models", p.name))?))
}

/// What the model wrote, just as it came, if it came from this model and still has the same calls.
/// Providers want it back unchanged, or the model loses what it has thought.
fn echo<'a>(m: &'a Msg, by: &str) -> Option<&'a Value> {
    let Msg::Assistant { calls, echo, .. } = m else { return None };
    let ids: Vec<&str> = match &echo["is"] {
        Value::Array(parts) => parts
            .iter()
            .filter(|b| b["type"] == "tool_use" || b["type"] == "function_call")
            .filter_map(|b| b["call_id"].as_str().or(b["id"].as_str()))
            .collect(),
        Value::Object(o) => o["ids"].as_array().into_iter().flatten().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    (echo["by"] == by && ids.iter().eq(calls.iter().map(|c| &c.id))).then_some(&echo["is"])
}

/// The id of a call as Mistral wants it: nine letters or digits. Others may have given it another.
fn nine(id: &Value) -> Value {
    let id = id.as_str().unwrap_or("");
    if id.len() == 9 && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return id.into();
    }
    crate::receipts::hex(id.as_bytes())[..9].into()
}

/// The same for Anthropic, which takes no dots and colons.
fn plain(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// A message for OpenAI's older format, with what this model's provider has added to it.
pub fn to_chat(m: &Msg, by: &str, url: &str) -> Value {
    let mut v = m.to_openai();
    if url.contains("mistral.ai") {
        v["tool_calls"].as_array_mut().into_iter().flatten().for_each(|c| c["id"] = nine(&c["id"]));
        if v["tool_call_id"].is_string() {
            v["tool_call_id"] = nine(&v["tool_call_id"]);
        }
    }
    // Some refuse an empty one.
    if v["role"] == "assistant" && v["tool_calls"].is_null() && v["content"].as_str().is_some_and(|t| t.trim().is_empty()) {
        v["content"] = "(nothing)".into();
    }
    let Some(Value::Object(extra)) = echo(m, by) else {
        // A call that Sahayak or another model has made. These two refuse one without their own sign.
        if v["tool_calls"].is_array() && url.contains("googleapis.com") {
            v["tool_calls"][0]["extra_content"] = json!({"google": {"thought_signature": "skip_thought_signature_validator"}});
        } else if v["role"] == "assistant" && url.contains("deepseek.com") {
            v["reasoning_content"] = "".into();
        }
        return v;
    };
    for (k, x) in extra {
        match k.as_str() {
            "ids" => {}
            "extra_content" => {
                for (call, x) in v["tool_calls"].as_array_mut().into_iter().flatten().zip(x.as_array().into_iter().flatten()) {
                    if !x.is_null() {
                        call["extra_content"] = x.clone();
                    }
                }
            }
            _ => v[k] = x.clone(),
        }
    }
    v
}

/// A request in Anthropic's format.
pub fn to_anthropic(model: &str, effort: Option<&str>, ask: &Ask<'_>, think: bool) -> Value {
    let cached = json!({"type": "ephemeral"});
    let (mut system, mut msgs) = (vec![], Vec::<Value>::new());
    let mut add = |role: &str, parts: Vec<Value>| match msgs.last_mut() {
        // All results of one reply belong into one message, and so does what the user says after them.
        Some(last) if last["role"] == role => last["content"].as_array_mut().into_iter().for_each(|c| c.extend(parts.clone())),
        _ => msgs.push(json!({"role": role, "content": parts})),
    };
    let text = |t: &str| json!({"type": "text", "text": if t.trim().is_empty() { "(nothing)" } else { t.trim_end() }});
    for m in ask.msgs {
        match m {
            Msg::System { text } => system.push(json!({"type": "text", "text": text, "cache_control": cached})),
            Msg::User { text: t, pictures, .. } => {
                let source = |(kind, data)| json!({"type": "base64", "media_type": kind, "data": data});
                let seen = pictures.iter().filter_map(|p| load(p)).map(|p| json!({"type": "image", "source": source(p)}));
                add("user", [text(t)].into_iter().chain(seen).collect());
            }
            Msg::Tool { id, text, .. } => {
                let text = if text.is_empty() { "(nothing)" } else { text };
                add("user", vec![json!({"type": "tool_result", "tool_use_id": plain(id), "content": text})]);
            }
            Msg::Assistant { text: t, calls, .. } => add(
                "assistant",
                match echo(m, model) {
                    Some(Value::Array(parts)) if !parts.is_empty() => parts.clone(),
                    _ => {
                        let calls = calls
                            .iter()
                            .map(|c| json!({"type": "tool_use", "id": plain(&c.id), "name": c.name, "input": c.args}));
                        let said = (!t.trim().is_empty() || calls.len() == 0).then(|| text(t));
                        said.into_iter().chain(calls).collect()
                    }
                },
            ),
        }
    }
    let tools: Vec<Value> =
        ask.tools.iter().map(|t| json!({"name": t.name, "description": t.about, "input_schema": t.params})).collect();
    let mut body = json!({
        "model": model, "max_tokens": ask.max_tokens, "stream": true, "system": system, "messages": msgs,
        // What is the same in the next request costs a tenth then.
        "cache_control": cached,
    });
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    if think {
        // Old thoughts are left out if the conversation before them was shortened.
        let old = json!({"prefix_mismatch_behavior": "drop_block"});
        body["thinking"] = json!({"type": "adaptive", "display": "summarized", "block_binding": old});
        if let Some(e) = effort {
            body["output_config"] = json!({"effort": e});
        }
    }
    body
}

/// A request in OpenAI's newer format. Its latest models take tools only there.
pub fn to_responses(model: &str, effort: Option<&str>, ask: &Ask<'_>, think: bool) -> Value {
    let (mut system, mut input) = (String::new(), Vec::<Value>::new());
    for m in ask.msgs {
        match m {
            Msg::System { text } => system.push_str(text),
            Msg::User { text, pictures, .. } => {
                let url = |(kind, data)| json!({"type": "input_image", "image_url": format!("data:{kind};base64,{data}")});
                let seen = pictures.iter().filter_map(|p| load(p)).map(url);
                let all: Vec<Value> = [json!({"type": "input_text", "text": text})].into_iter().chain(seen).collect();
                input.push(json!({"role": "user", "content": if all.len() > 1 { all.into() } else { json!(text) }}));
            }
            Msg::Tool { id, text, .. } => input.push(json!({"type": "function_call_output", "call_id": id, "output": text})),
            Msg::Assistant { text, calls, .. } => match echo(m, model) {
                Some(Value::Array(items)) if !items.is_empty() => input.extend(items.iter().cloned()),
                _ => {
                    if !text.is_empty() {
                        input.push(json!({"role": "assistant", "content": text}));
                    }
                    input.extend(calls.iter().map(
                        |c| json!({"type": "function_call", "call_id": c.id, "name": c.name, "arguments": c.args.to_string()}),
                    ));
                }
            },
        }
    }
    let tools: Vec<Value> = ask
        .tools
        .iter()
        .map(|t| json!({"type": "function", "name": t.name, "description": t.about, "parameters": t.params, "strict": false}))
        .collect();
    let mut body = json!({
        "model": model, "instructions": system, "input": input, "tools": tools, "stream": true,
        // OpenAI doesn't keep the conversation.
        "store": false,
    });
    if think {
        body["reasoning"] = json!({"summary": "auto"});
        body["include"] = json!(["reasoning.encrypted_content"]);
        if let Some(e) = effort {
            body["reasoning"]["effort"] = json!(e);
        }
    }
    body
}

/// Collects what the model writes, in the form in which it goes back.
#[derive(Default)]
pub struct Parts {
    parts: Vec<Value>,
    /// The arguments of a call, which come in pieces that are no JSON yet.
    args: String,
}

fn arguments(text: &str) -> Value {
    if text.trim().is_empty() { json!({}) } else { repair::json(text).unwrap_or_else(|| text.into()) }
}

fn grow(v: &mut Value, more: &str) {
    match v {
        Value::String(s) => s.push_str(more),
        other => *other = more.into(),
    }
}

impl Parts {
    pub fn anthropic(&mut self, v: &Value, r: &mut Reply) -> Vec<Piece> {
        let n = |u: &Value, k: &str| u[k].as_u64().unwrap_or(0) as usize;
        match v["type"].as_str().unwrap_or("") {
            "message_start" => {
                let u = &v["message"]["usage"];
                r.stats.cached = n(u, "cache_read_input_tokens");
                r.stats.prompt = n(u, "input_tokens") + r.stats.cached + n(u, "cache_creation_input_tokens");
            }
            "content_block_start" => {
                self.parts.push(v["content_block"].clone());
                self.args.clear();
            }
            "content_block_delta" => {
                let Some(part) = self.parts.last_mut() else { return vec![] };
                let d = &v["delta"];
                let s = |k: &str| d[k].as_str().unwrap_or("").to_string();
                match d["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        grow(&mut part["text"], &s("text"));
                        r.text.push_str(&s("text"));
                        return vec![Piece::Text(s("text"))];
                    }
                    "thinking_delta" => {
                        grow(&mut part["thinking"], &s("thinking"));
                        return vec![Piece::Think(s("thinking"))];
                    }
                    "signature_delta" => grow(&mut part["signature"], &s("signature")),
                    "input_json_delta" => {
                        self.args.push_str(&s("partial_json"));
                        return vec![Piece::Call(self.args.clone())];
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(part) = self.parts.last_mut().filter(|p| p["type"] == "tool_use") {
                    let args = if self.args.is_empty() { part["input"].clone() } else { arguments(&self.args) };
                    part["input"] = if args.is_object() { args.clone() } else { json!({}) };
                    let s = |k: &str| part[k].as_str().unwrap_or("").to_string();
                    r.calls.push(Call { id: s("id"), name: s("name"), args });
                }
            }
            "message_delta" => {
                r.stats.output = n(&v["usage"], "output_tokens");
                match v["delta"]["stop_reason"].as_str() {
                    Some("max_tokens" | "model_context_window_exceeded") => r.cut = true,
                    Some("refusal") => {
                        // Nothing of it may be used.
                        r.calls.clear();
                        self.parts.clear();
                        r.text = "The model declined to go on with this request.".into();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        vec![]
    }

    pub fn responses(&mut self, v: &Value, r: &mut Reply) -> Vec<Piece> {
        let delta = || v["delta"].as_str().unwrap_or("").to_string();
        match v["type"].as_str().unwrap_or("") {
            "response.output_text.delta" | "response.refusal.delta" => {
                r.text.push_str(&delta());
                return vec![Piece::Text(delta())];
            }
            "response.reasoning_summary_text.delta" => return vec![Piece::Think(delta())],
            "response.reasoning_summary_text.done" => return vec![Piece::Think("\n".into())],
            "response.function_call_arguments.delta" => {
                self.args.push_str(&delta());
                return vec![Piece::Call(self.args.clone())];
            }
            "response.output_item.done" => {
                self.args.clear();
                let item = &v["item"];
                if item["type"] == "function_call" {
                    let s = |k: &str| item[k].as_str().unwrap_or("").to_string();
                    r.calls.push(Call { id: s("call_id"), name: s("name"), args: arguments(&s("arguments")) });
                }
                self.parts.push(item.clone());
            }
            "response.completed" | "response.incomplete" => {
                let u = &v["response"]["usage"];
                let n = |v: &Value| v.as_u64().unwrap_or(0) as usize;
                r.stats.prompt = n(&u["input_tokens"]);
                r.stats.cached = n(&u["input_tokens_details"]["cached_tokens"]);
                r.stats.output = n(&u["output_tokens"]);
                r.cut = v["type"] == "response.incomplete";
            }
            _ => {}
        }
        vec![]
    }

    pub fn finish(mut self, model: &str, r: &mut Reply) {
        // An empty text is refused when it comes back.
        self.parts.retain(|p| p["type"] != "text" || p["text"].as_str().is_some_and(|t| !t.trim().is_empty()));
        // A thought without what follows from it is refused too.
        let whole = self.parts.iter().any(|p| !["thinking", "redacted_thinking", "reasoning"].iter().any(|t| p["type"] == *t));
        if whole && !r.cut {
            r.echo = json!({"by": model, "is": self.parts});
        }
    }
}

/// What providers add to OpenAI's older format and want back: DeepSeek its `reasoning_content`, OpenRouter
/// its `reasoning_details`, and Google an `extra_content` at each call.
#[derive(Default)]
pub struct Extras {
    fields: Map<String, Value>,
    calls: Vec<Value>,
}

impl Extras {
    pub fn add(&mut self, delta: &Value) {
        if let Some(s) = delta["reasoning_content"].as_str() {
            let old = self.fields.entry("reasoning_content").or_insert_with(|| "".into());
            grow(old, s);
        }
        if let Some(more) = delta["reasoning_details"].as_array() {
            let old = self.fields.entry("reasoning_details").or_insert_with(|| json!([]));
            old.as_array_mut().into_iter().for_each(|o| o.extend(more.iter().cloned()));
        }
    }

    /// `i` counts the calls of the reply.
    pub fn call(&mut self, i: usize, call: &Value) {
        if !call["extra_content"].is_null() {
            self.calls.resize(self.calls.len().max(i + 1), Value::Null);
            self.calls[i] = call["extra_content"].clone();
        }
    }

    pub fn finish(mut self, model: &str, r: &mut Reply) {
        if self.fields.is_empty() && self.calls.is_empty() {
            return;
        }
        self.fields.insert("ids".into(), r.calls.iter().map(|c| c.id.clone()).collect());
        if !self.calls.is_empty() {
            self.fields.insert("extra_content".into(), self.calls.into());
        }
        r.echo = json!({"by": model, "is": self.fields});
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_in_the_formats_of_anthropic_and_openai() {
        let dir = std::env::temp_dir().join(format!("sahayak-cloud-pic-{}", sys::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pictures = vec![crate::picture::keep(b"\x89PNG\r\n\x1a\n", &dir).unwrap()];
        let msgs = [Msg::User { text: "Look".into(), skip: 0, pictures }];
        let ask = Ask { msgs: &msgs, tools: &[], names: &[], think: false, max_tokens: 9, temperature: 0.0, enough: &|_| false };
        let data = "iVBORw0KGgo=";
        let given = &to_anthropic("m", None, &ask, false)["messages"][0]["content"][1];
        assert_eq!(given, &json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}}));
        let given = &to_responses("m", None, &ask, false)["input"][0]["content"][1];
        assert_eq!(given, &json!({"type": "input_image", "image_url": format!("data:image/png;base64,{data}")}));
        assert_eq!(msgs[0].to_ollama()["images"], json!([data]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn said(echo: Value) -> Msg {
        let call = Call { id: "c1".into(), name: "read".into(), args: json!({"path": "a"}) };
        Msg::Assistant { text: String::new(), calls: vec![call], echo }
    }

    #[test]
    fn a_call_of_another_model_goes_without_its_thoughts() {
        let ask = |msgs: &[Msg]| {
            let ask = Ask { msgs, tools: &[], names: &[], think: false, max_tokens: 9, temperature: 0.0, enough: &|_| false };
            (to_anthropic("a", None, &ask, true), to_responses("a", None, &ask, true))
        };
        let signed = said(json!({"by": "a", "is": [{"type": "thinking"}, {"type": "tool_use", "id": "c1"}]}));
        let other = said(json!({"by": "b", "is": [{"type": "thinking"}, {"type": "tool_use", "id": "c1"}]}));
        // The call was left out, so what belongs to it has to go too.
        let changed = said(json!({"by": "a", "is": [{"type": "thinking"}, {"type": "tool_use", "id": "c2"}]}));
        let parts = |m| ask(&[m]).0["messages"][0]["content"].as_array().unwrap().len();
        assert_eq!([parts(signed), parts(other.clone()), parts(changed)], [2, 1, 1]);
        assert_eq!(ask(std::slice::from_ref(&other)).1["input"][0]["type"], "function_call");

        let mistral = to_chat(&other, "a", "https://api.mistral.ai/v1");
        let id = mistral["tool_calls"][0]["id"].as_str().unwrap();
        let result = Msg::Tool { id: "c1".into(), name: "read".into(), text: "x".into(), receipt: 1 };
        assert!(id.len() == 9 && to_chat(&result, "a", "https://api.mistral.ai/v1")["tool_call_id"] == id);

        let google = to_chat(&other, "a", "https://generativelanguage.googleapis.com/v1beta/openai");
        assert!(google["tool_calls"][0]["extra_content"]["google"]["thought_signature"].is_string());
        assert_eq!(to_chat(&other, "a", "https://api.deepseek.com/v1")["reasoning_content"], "");
        assert!(to_chat(&other, "a", "https://openrouter.ai/api/v1")["reasoning_content"].is_null());
    }

    #[test]
    fn waits_as_long_as_the_server_says() {
        assert_eq!(wait("Please check your plan and billing details. Please retry in 12.345s."), Some(13));
        assert_eq!(wait("retry in 2h3m"), None);
        assert_eq!(wait("busy"), None);
    }

    #[test]
    fn lists_only_models_that_can_be_talked_to() {
        let list = json!({"data": [{"id": "old", "created": 1}, {"id": "x-embed"}, {"id": "models/new", "created": 2, "context_window": 32_000}, {"id": "big", "max_input_tokens": 1_000_000}]});
        let all: Vec<_> = offers(&list).into_iter().map(|o| (o.id, o.ctx)).collect();
        assert_eq!(all, [("new".into(), 32_000), ("old".into(), USUAL), ("big".into(), 1_000_000)]);
        assert_eq!(split("openrouter/deepseek/x").map(|(p, m)| (p.name, m)), Some(("openrouter", "deepseek/x")));
        assert!(split("qwen3:4b").is_none() && named("nothing").is_none());
        assert_eq!(named("https://api.example.com/v1/").unwrap().key, "API_EXAMPLE_COM_API_KEY");
    }
}
