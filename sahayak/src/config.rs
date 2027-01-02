//! Settings the user controls (`config.json`) and things the harness measured (`state.json`).

use crate::llm::{Api, Endpoint};
use crate::policy::Mode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserCfg {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Show the browser window instead of running it hidden.
    pub show: bool,
}

/// An MCP server, in the same format other apps use, so a block can be pasted in as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// The url is an ordinary web API and not an MCP server.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub api: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Endpoint>,
    /// More model servers for the swarm: another PC on the network, or a cloud model.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<Endpoint>,
    pub mode: Mode,
    /// Let the model reason before each step. Slower, sometimes better.
    pub think: bool,
    /// Remembered "always allow" answers.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub allow: BTreeSet<String>,
    pub sandbox: bool,
    /// No web, no browser, and no network for commands.
    pub offline: bool,
    pub max_steps: usize,
    pub max_tokens: usize,
    /// What one task may cost with a model behind a key, in new tokens read.
    pub task_tokens: usize,
    pub command_minutes: u64,
    pub learn: bool,
    pub browser: BrowserCfg,
    /// The language that is spoken to it, such as "hi". English if it isn't set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// A search page to try first, such as your own SearXNG: "http://nas.local/search?q="
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_url: Option<String>,
    #[serde(rename = "mcpServers", skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp: BTreeMap<String, ServerSpec>,
    /// Anything else in the file is kept when we save.
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: None,
            workers: vec![],
            mode: Mode::Ask,
            think: false,
            allow: BTreeSet::new(),
            sandbox: true,
            offline: false,
            max_steps: 25,
            max_tokens: 1500,
            task_tokens: 2_000_000,
            command_minutes: 15,
            learn: true,
            browser: BrowserCfg::default(),
            voice: None,
            search_url: None,
            mcp: BTreeMap::new(),
            other: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn load(home: &Path) -> Result<Self, String> {
        let path = home.join("config.json");
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{} has a mistake: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("can't read {}: {e}", path.display())),
        }
    }

    pub fn language(&self) -> &str {
        self.voice.as_deref().unwrap_or("en")
    }

    pub fn save(&self, home: &Path) -> Result<(), String> {
        save_json(&home.join("config.json"), self)
    }
}

pub fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// How fast this machine runs a model, learned from real replies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Speed {
    /// Prompt tokens read per second.
    pub read: f64,
    /// Tokens written per second.
    pub write: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub speed: BTreeMap<String, Speed>,
}

impl State {
    pub fn load(home: &Path) -> Self {
        std::fs::read_to_string(home.join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, home: &Path) {
        let _ = save_json(&home.join("state.json"), self);
    }

    /// Folds one reply into the running average. Tiny samples are too noisy to use.
    pub fn learn(&mut self, model: &str, s: &crate::llm::Stats) {
        let sp = self.speed.entry(model.to_string()).or_default();
        let mix = |old: f64, new: f64| if old == 0.0 { new } else { old * 0.7 + new * 0.3 };
        let read = s.prompt.saturating_sub(s.cached);
        if read >= 100 && s.prompt_ms > 50 {
            sp.read = mix(sp.read, read as f64 * 1000.0 / s.prompt_ms as f64);
        }
        if s.output >= 10 && s.output_ms > 50 {
            sp.write = mix(sp.write, s.output as f64 * 1000.0 / s.output_ms as f64);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub name: String,
    pub bytes: u64,
    pub tools: Option<bool>,
}

async fn get(url: &str) -> Option<Value> {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(700))
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .ok()?;
    let text = http.get(url).send().await.ok()?.error_for_status().ok()?.text().await.ok()?;
    serde_json::from_str(&text).ok()
}

pub async fn ollama_models(url: &str) -> Option<Vec<Installed>> {
    let v = get(&format!("{url}/api/tags")).await?;
    Some(
        v["models"]
            .as_array()?
            .iter()
            .filter_map(|m| {
                Some(Installed {
                    name: m["name"].as_str()?.to_string(),
                    bytes: m["size"].as_u64().unwrap_or(0),
                    tools: m["capabilities"].as_array().map(|c| c.iter().any(|x| x == "tools")),
                })
            })
            .collect(),
    )
}

/// Memory that Ollama on this computer uses beyond what its loaded models need. It keeps old
/// conversations there, up to 8 GB of them, which a small computer can't spare.
pub async fn ollama_extra(url: &str) -> u64 {
    if !matches!(crate::web::host(url).as_str(), "localhost" | "127.0.0.1") {
        return 0;
    }
    let loaded = get(&format!("{url}/api/ps")).await.unwrap_or_default();
    let used = crate::sys::cards().iter().map(|c| c.used).sum();
    let need = (loaded["models"].as_array().into_iter().flatten())
        .map(|m| Loaded::read(m, used))
        .map(|m| m.size.saturating_sub(m.on_card))
        .reduce(|a, b| a + b);
    need.map_or(0, |n| crate::sys::mem_of("llama-server").saturating_sub(n))
}

/// A model that Ollama has in memory now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Loaded {
    /// Bytes with its conversation. A harness that asks for a longer one costs that memory too.
    pub size: u64,
    /// How many of them are on a graphics card.
    pub on_card: u64,
    pub ctx: u64,
}

impl Loaded {
    /// `used` is what is in use on all cards. Ollama 0.40 takes some of the processor's own buffers for
    /// a card's memory, also where there is no card.
    fn read(m: &Value, used: u64) -> Self {
        let n = |k: &str| m[k].as_u64().unwrap_or(0);
        Self { size: n("size"), on_card: n("size_vram").min(used), ctx: n("context_length") }
    }
}

pub async fn ollama_loaded(url: &str, model: &str, used: u64) -> Loaded {
    let v = get(&format!("{url}/api/ps")).await.unwrap_or_default();
    let m = v["models"].as_array().into_iter().flatten().find(|m| m["name"] == model);
    m.map_or(Loaded::default(), |m| Loaded::read(m, used))
}

/// What a graphics card does for the model. A plain Ollama leaves it idle and doesn't say so.
pub fn about_card(card: &crate::sys::Card, model: Loaded, arch: bool) -> String {
    let nvidia = card.name.starts_with("NVIDIA");
    if card.memory == 0 {
        return format!("{}, but its driver doesn't answer, so no model can use it", card.name);
    }
    let on_it = match model {
        Loaded { size: 0, .. } => "no model is loaded now. Ask something, then look here again".into(),
        // The screen takes a little of it too.
        Loaded { size, on_card, .. } if on_card < size / 10 && arch => {
            let package = if nvidia { "ollama-cuda" } else { "ollama-rocm" };
            format!("not used! To change that: sudo pacman -S {package} && sudo systemctl restart ollama")
        }
        Loaded { size, on_card, .. } if on_card < size / 10 => "not used! Ollama's log says why".into(),
        Loaded { size, on_card, .. } if on_card >= size => "holds the whole model".into(),
        Loaded { size, on_card, ctx } => {
            let part = on_card * 100 / size;
            format!("holds {part} % of the model, and the rest is slow. Take a smaller one, or a window below {ctx}: --ctx N")
        }
    };
    format!("{}, {:.1} GB: {on_it}", card.name, card.memory as f64 / 1e9)
}

/// How big a model may be: what fits into the graphics card with its conversation, or else what leaves
/// the computer usable.
pub fn room(ram: u64, card: u64) -> u64 {
    match ram {
        0 => u64::MAX,
        // A model on the card answers several times faster than a bigger one that isn't. If the server
        // can't use the card, the computer's own memory still has to hold it.
        _ if card >= 4_000_000_000 => (card * 4 / 5).min(ram * 4 / 5),
        _ => ram * 2 / 5,
    }
}

fn room_here() -> u64 {
    room(crate::sys::ram().0, crate::sys::cards().iter().map(|c| c.memory).max().unwrap_or(0))
}

/// The biggest tool-using model that is no bigger than `limit`.
pub fn choose(models: &[Installed], limit: u64) -> Option<&Installed> {
    let usable = |m: &&Installed| {
        m.tools != Some(false) && !m.name.contains("embed") && !m.name.ends_with("-cloud") && !m.name.ends_with(":cloud")
    };
    models
        .iter()
        .filter(usable)
        .filter(|m| m.bytes <= limit)
        // Of two about the same size, the one that answers without long reasoning is faster.
        .max_by_key(|m| (m.bytes / 500_000_000, m.name.contains("instruct"), m.bytes))
        .or_else(|| models.iter().filter(usable).min_by_key(|m| m.bytes))
}

/// Where Ollama listens, from the setting that Ollama reads itself.
fn ollama_address(set: &str) -> String {
    let set = set.trim().trim_end_matches('/').replace("0.0.0.0", "127.0.0.1");
    match set.as_str() {
        "" => "http://127.0.0.1:11434".into(),
        s if s.contains("://") => set,
        s if s.starts_with(':') => format!("http://127.0.0.1{s}"),
        s if s.contains(':') => format!("http://{s}"),
        s => format!("http://{s}:11434"),
    }
}

/// Looks for a model server on this computer: Ollama, then llama.cpp, then LM Studio.
pub async fn detect() -> Result<Endpoint, String> {
    let ollama = ollama_address(&std::env::var("OLLAMA_HOST").unwrap_or_default());
    if let Some(models) = ollama_models(&ollama).await {
        let pick = choose(&models, room_here())
            .ok_or("Ollama is running but has no model that can use tools. Get one with: ollama pull qwen3.5:4b")?;
        return Ok(Endpoint {
            url: ollama,
            model: pick.name.clone(),
            api: Api::Ollama,
            key_env: None,
            ctx: 8192,
            parallel: 1,
            effort: None,
        });
    }
    for port in [8080, 1234, 8000] {
        let url = format!("http://127.0.0.1:{port}");
        let Some(v) = get(&format!("{url}/v1/models")).await else { continue };
        let Some(id) = v["data"][0]["id"].as_str() else { continue };
        let ctx = get(&format!("{url}/props"))
            .await
            .and_then(|p| p["default_generation_settings"]["n_ctx"].as_u64())
            .map_or(8192, |n| n as usize);
        return Ok(Endpoint { url, model: id.to_string(), api: Api::OpenAi, key_env: None, ctx, parallel: 1, effort: None });
    }
    Err("No model is set. Link an API key with: sahayak connect".into())
}

/// The models that a server nearby has, by their names.
pub async fn offered(url: &str) -> Vec<String> {
    let v = get(&format!("{}/v1/models", url.trim_end_matches('/').trim_end_matches("/v1"))).await.unwrap_or_default();
    v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_string)).collect()
}

/// The model to use. What was asked for goes before the settings, and those before what is installed.
pub async fn endpoint(cfg: &Config, url: Option<&str>, model: Option<&str>, ctx: Option<usize>) -> Result<Endpoint, String> {
    let cloud = match (url, model) {
        (None, Some(m)) => {
            // Without settings, the server on this computer may have it.
            let here = if cfg.model.is_none() && m.contains('/') { detect().await.ok() } else { None };
            crate::cloud::find(m, cfg.model.as_ref().or(here.as_ref())).await?
        }
        _ => None,
    };
    let (model, chosen) = (model.filter(|_| cloud.is_none()), cloud.as_ref().or(cfg.model.as_ref()));
    let mut ep = match (url, chosen) {
        (Some(url), _) => {
            let url = url.trim_end_matches('/').to_string();
            let models = ollama_models(&url).await;
            let api = if models.is_some() { Api::Ollama } else { Api::OpenAi };
            let model = match (model, &models) {
                (Some(m), _) => m.to_string(),
                (None, Some(m)) => choose(m, room_here()).ok_or("that server has no model that can use tools")?.name.clone(),
                (None, None) => {
                    cfg.model.as_ref().filter(|m| m.url == url).map(|m| m.model.clone()).ok_or("say which model: --model NAME")?
                }
            };
            let known = cfg.model.as_ref().filter(|m| m.url == url);
            Endpoint {
                url,
                model,
                api,
                key_env: known.and_then(|m| m.key_env.clone()),
                ctx: known.map_or(8192, |m| m.ctx),
                parallel: 1,
                effort: None,
            }
        }
        (None, Some(m)) => m.clone(),
        (None, None) => detect().await?,
    };
    if let Some(m) = model {
        ep.model = m.to_string();
    }
    ep.effort = ep.effort.or(cfg.model.as_ref().and_then(|m| m.effort.clone()));
    if let Some(c) = ctx {
        ep.ctx = c;
    }
    if ep.ctx < 3000 {
        return Err("the context window has to be at least 3000 tokens".into());
    }
    Ok(ep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_pasted_mcp_block_and_keeps_unknown_settings() {
        let text =
            r#"{"mcpServers": {"kali": {"command": "python3", "args": ["mcp_server.py"], "timeout": 300}}, "theme": "dark"}"#;
        let c: Config = serde_json::from_str(text).unwrap();
        assert_eq!(c.mcp["kali"].args, vec!["mcp_server.py"]);
        assert_eq!(c.mode, Mode::Ask);
        let back = serde_json::to_string(&c).unwrap();
        assert!(back.contains("\"theme\":\"dark\"") && back.contains("mcpServers"));
        let again: Config = serde_json::from_str(&back).unwrap();
        assert_eq!(again, c);
    }

    #[test]
    fn finds_ollama_where_its_own_setting_says() {
        for (set, at) in [
            ("", "http://127.0.0.1:11434"),
            ("192.168.1.5", "http://192.168.1.5:11434"),
            ("0.0.0.0:11500", "http://127.0.0.1:11500"),
            (":11500", "http://127.0.0.1:11500"),
            ("https://box.example/", "https://box.example"),
        ] {
            assert_eq!(ollama_address(set), at);
        }
    }

    #[test]
    fn picks_a_model_that_fits() {
        let m = |name: &str, gb: f64, tools| Installed { name: name.into(), bytes: (gb * 1e9) as u64, tools };
        let all = [
            m("big:70b", 40.0, Some(true)),
            m("qwen3:4b", 2.5, Some(true)),
            m("qwen3:1.7b", 1.4, None),
            m("nomic-embed", 0.3, Some(false)),
        ];
        assert_eq!(choose(&all, room(8_000_000_000, 0)).unwrap().name, "qwen3:4b");
        assert_eq!(choose(&all, room(128_000_000_000, 0)).unwrap().name, "big:70b");
        assert_eq!(choose(&all, room(3_000_000_000, 0)).unwrap().name, "qwen3:1.7b", "nothing fits, so take the smallest");
        assert_eq!(choose(&all, room(16_000_000_000, 4 << 30)).unwrap().name, "qwen3:4b");
        assert_eq!(room(16_000_000_000, 2 << 30), room(16_000_000_000, 0), "such a small card holds no useful model");
        assert!(room(16_000_000_000, 24 << 30) < 16_000_000_000, "the server may not use the card");
        assert!(choose(&all[3..], room(8_000_000_000, 0)).is_none());
        let twins = [m("qwen3:4b-instruct", 2.5, Some(true)), m("qwen3:4b", 2.5, Some(true))];
        assert_eq!(choose(&twins, room(8_000_000_000, 0)).unwrap().name, "qwen3:4b-instruct");
    }

    #[test]
    fn says_what_a_graphics_card_does() {
        let card = |name: &str, memory| crate::sys::Card { name: name.into(), memory, used: 0 };
        let on = |size: u64, on_card: u64| Loaded { size: size << 30, on_card: on_card << 30, ctx: 8192 };
        let rtx = card("NVIDIA GeForce RTX 3050", 4_000_000_000);
        assert!(about_card(&rtx, on(3, 0), true).contains("pacman -S ollama-cuda"));
        let told = serde_json::json!({"size": 6_895_635_002u64, "size_vram": 5_130_734_796u64, "context_length": 8192});
        assert!(about_card(&rtx, Loaded::read(&told, 300 << 20), true).contains("not used"), "only the screen is on it");
        assert!(about_card(&card("AMD card", 8_000_000_000), on(3, 0), true).contains("ollama-rocm"));
        assert!(!about_card(&rtx, on(3, 0), false).contains("pacman"));
        assert!(about_card(&rtx, on(4, 3), true).contains("75 % of the model"));
        assert!(about_card(&rtx, on(4, 4), true).contains("the whole model"));
        assert!(about_card(&rtx, on(0, 0), true).contains("Ask something"));
        assert!(about_card(&card("NVIDIA card", 0), on(3, 0), true).contains("driver"));
    }

    #[test]
    fn learns_speed_from_real_replies() {
        let mut s = State::default();
        let r =
            crate::llm::Stats { prompt: 600, cached: 100, prompt_ms: 10_000, output: 50, output_ms: 5000, ..Default::default() };
        s.learn("m", &r);
        assert_eq!(s.speed["m"], Speed { read: 50.0, write: 10.0 });
        s.learn("m", &crate::llm::Stats { prompt: 600, cached: 590, prompt_ms: 400, ..Default::default() });
        assert_eq!(s.speed["m"].read, 50.0, "a mostly cached prompt says nothing about speed");
    }
}
