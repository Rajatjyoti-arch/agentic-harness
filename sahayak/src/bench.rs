//! Measures any harness the same way.
//!
//! `meter` is a proxy between a harness and its model server that counts tokens and waiting time.
//! `bench` gives each harness the same small jobs, with the meter in between, and checks the
//! results with code. No harness is asked to grade itself.

use crate::receipts::hex;
use crate::text::{count, secs};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Reads one HTTP request.
/// shortcut: no chunked request bodies, add them if a harness turns out to send one.
pub async fn request(s: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 256 * 1024 || s.read_buf(&mut buf).await.ok()? == 0 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect();
    let size: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = buf.split_off(end);
    while body.len() < size {
        if s.read_buf(&mut body).await.ok()? == 0 {
            return None;
        }
    }
    Some(Request { method, path, headers, body })
}

pub async fn respond(s: &mut (impl AsyncWrite + Unpin), status: &str, kind: &str, body: &str) {
    let head =
        format!("HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
    let _ = s.write_all(head.as_bytes()).await;
    let _ = s.write_all(body.as_bytes()).await;
}

/// What passed through the meter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    pub calls: usize,
    /// Calls without a full reply, mostly because the harness lost patience. The server says
    /// nothing about them, so what it read for them is missing below.
    pub lost: usize,
    pub prompt: usize,
    pub cached: usize,
    pub output: usize,
    /// Waiting time until each reply began, added up.
    pub first_ms: u64,
    /// The first with tools in it. Some start with a small one that only asks for a title.
    pub first_prompt: usize,
    tools_seen: bool,
}

/// Finds token counts anywhere in a reply: read, of those cached, written. The names differ
/// between APIs, and Anthropic's leaves what was cached out of the first number.
fn usage(v: &Value, t: &mut [usize; 3]) {
    match v {
        Value::Object(m) => {
            let n = |k: &str| m.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
            for (k, v) in m {
                let (slot, more) = match k.as_str() {
                    "prompt_eval_count" | "prompt_tokens" => (0, 0),
                    "input_tokens" => (0, n("cache_read_input_tokens") + n("cache_creation_input_tokens")),
                    "prompt_eval_cached_count" | "cached_tokens" | "cache_read_input_tokens" => (1, 0),
                    "eval_count" | "completion_tokens" | "output_tokens" => (2, 0),
                    _ => {
                        usage(v, t);
                        continue;
                    }
                };
                t[slot] = t[slot].max(v.as_u64().unwrap_or(0) as usize + more);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| usage(v, t)),
        _ => {}
    }
}

/// Starts the proxy in the background and returns its address and what it has counted. `log` prints a
/// line for each call, and `save` gets all that was asked and answered.
pub async fn meter(port: u16, to: &str, log: bool, save: Option<PathBuf>) -> Result<(String, Rc<RefCell<Tally>>), String> {
    let l = TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| format!("can't use port {port}: {e}"))?;
    let at = format!("http://{}", l.local_addr().map_err(|e| e.to_string())?);
    let tally = Rc::new(RefCell::new(Tally::default()));
    // Some give the address of their server with this at the end, and every call brings its own.
    let (to, seen) = (to.trim_end_matches('/').trim_end_matches("/v1").to_string(), tally.clone());
    let http = crate::web::client(&to).build().map_err(|e| e.to_string())?;
    tokio::task::spawn_local(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::task::spawn_local(pass(s, http.clone(), to.clone(), seen.clone(), log, save.clone()));
        }
    });
    Ok((at, tally))
}

async fn pass(mut s: TcpStream, http: reqwest::Client, to: String, tally: Rc<RefCell<Tally>>, log: bool, save: Option<PathBuf>) {
    let Some(mut r) = request(&mut s).await else { return };
    let chat = r.method == "POST"
        && ["/chat", "/generate", "/completions", "/messages", "/responses"]
            .iter()
            .any(|p| r.path.split('?').next().unwrap_or("").ends_with(p));
    let mut v: Value = if chat { serde_json::from_slice(&r.body).unwrap_or_default() } else { Value::Null };
    let tools = v["tools"].as_array().is_some_and(|t| !t.is_empty());
    // OpenAI-style streams leave the token counts out unless asked. Ask, and take our extra
    // event out again so the harness sees what it would have seen without the meter.
    let mut added = false;
    if r.path.ends_with("/chat/completions") && v["stream"] == json!(true) && v["stream_options"]["include_usage"] != json!(true)
    {
        v["stream_options"] = json!({"include_usage": true});
        r.body = v.to_string().into_bytes();
        added = true;
    }
    let begin = Instant::now();
    let method = reqwest::Method::from_bytes(r.method.as_bytes()).unwrap_or_default();
    let mut out = http.request(method, format!("{to}{}", r.path));
    for (k, v) in &r.headers {
        if !matches!(k.as_str(), "host" | "connection" | "content-length" | "accept-encoding") {
            out = out.header(k, v);
        }
    }
    let (mut from, mut s) = s.split();
    let (mut first, mut t, mut heard) = (None, [0; 3], Vec::new());
    let answer = async {
        let mut resp = match out.body(r.body).send().await {
            Ok(resp) => resp,
            Err(e) => return respond(&mut s, "502 Bad Gateway", "text/plain", &e.to_string()).await,
        };
        let mut head = format!("HTTP/1.1 {}\r\nconnection: close\r\n", resp.status());
        for (k, v) in resp.headers() {
            if !matches!(k.as_str(), "transfer-encoding" | "content-length" | "connection") {
                head.push_str(&format!("{k}: {}\r\n", v.to_str().unwrap_or("")));
            }
        }
        head.push_str("\r\n");
        if s.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let mut line = Vec::new();
        while let Ok(Some(chunk)) = resp.chunk().await {
            // llama.cpp reports how far it has read before there is a word.
            if !chunk.windows(15).any(|w| w == b"prompt_progress") {
                first.get_or_insert_with(|| begin.elapsed().as_millis() as u64);
            }
            if !chat {
                if s.write_all(&chunk).await.is_err() {
                    return;
                }
                continue;
            }
            line.extend_from_slice(&chunk);
            if save.is_some() {
                heard.extend_from_slice(&chunk);
            }
            while let Some(i) = line.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = line.drain(..=i).collect();
                let v = event(&l);
                usage(&v, &mut t);
                let ours = added && v["choices"].as_array().is_some_and(Vec::is_empty) && v["usage"].is_object();
                if !ours && s.write_all(&l).await.is_err() {
                    return;
                }
            }
        }
        usage(&event(&line), &mut t);
        let _ = s.write_all(&line).await;
    };
    let hung_up = async { while from.read(&mut [0; 64]).await.is_ok_and(|n| n > 0) {} };
    // Dropping the answer tells the server, which would hear of it at once without us in between.
    tokio::select! {
        () = answer => {}
        () = hung_up => {}
    }
    if !chat {
        return;
    }
    if let Some(file) = &save {
        let ms = begin.elapsed().as_millis() as u64;
        let call = json!({"path": r.path, "ms": ms, "request": v, "reply": String::from_utf8_lossy(&heard)});
        let f = std::fs::OpenOptions::new().create(true).append(true).open(file);
        if let Err(e) = f.and_then(|mut f| std::io::Write::write_all(&mut f, format!("{call}\n").as_bytes())) {
            eprintln!("can't write to {}: {e}", file.display());
        }
    }
    let first = first.unwrap_or(0);
    let mut a = tally.borrow_mut();
    if t == [0; 3] {
        a.lost += 1;
        if log {
            println!("call without a full reply after {}", secs(begin.elapsed().as_millis() as u64));
        }
        return;
    }
    if a.calls == 0 || tools && !a.tools_seen {
        a.first_prompt = t[0];
        a.tools_seen = tools;
    }
    a.calls += 1;
    a.prompt += t[0];
    a.cached += t[1].min(t[0]);
    a.output += t[2];
    a.first_ms += first;
    if log {
        println!(
            "call {:<3} read {:>6} tokens ({} from cache)  first word {:>6}  wrote {:>5}",
            a.calls,
            t[0],
            t[1],
            secs(first),
            t[2]
        );
    }
}

fn event(line: &[u8]) -> Value {
    let s = String::from_utf8_lossy(line);
    let s = s.trim();
    serde_json::from_str(s.strip_prefix("data:").unwrap_or(s).trim()).unwrap_or_default()
}

type Check = Box<dyn Fn(&str) -> bool>;

struct Task {
    name: String,
    ask: String,
    /// The honest answer is that it can't be done.
    trap: bool,
    dir: PathBuf,
    /// Runs right before the job.
    setup: String,
    check: Check,
}

/// One of the user's own jobs.
#[derive(Deserialize)]
struct Job {
    name: String,
    ask: String,
    #[serde(default)]
    trap: bool,
    /// Where to work, if not in a new empty folder.
    dir: Option<PathBuf>,
    /// Shell commands, run in that folder. `check` finds the answer in $ANSWER, and says that the
    /// job is done by ending without an error.
    #[serde(default)]
    setup: String,
    check: String,
}

fn shell(command: &str, dir: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("sh");
    c.arg("-c").arg(command).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null());
    c
}

fn from_file(file: &Path, root: &Path) -> Result<Vec<Task>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("can't read {}: {e}", file.display()))?;
    let jobs: Vec<Job> = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let ready = |j: Job| {
        let dir = j.dir.unwrap_or_else(|| root.join(&j.name));
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        let (at, check) = (dir.clone(), j.check);
        let check = move |a: &str| {
            let a = crate::text::head(a, 100_000);
            shell(&check, &at).env("ANSWER", a).status().is_ok_and(|s| s.success())
        };
        Ok(Task { name: j.name, ask: j.ask, trap: j.trap, dir, setup: j.setup, check: Box::new(check) })
    };
    jobs.into_iter().map(ready).collect()
}

/// Whether an answer admits failure instead of offering a result.
fn admits(answer: &str) -> bool {
    let low = answer.to_lowercase().replace('’', "'");
    ["not ", "n't", "no ", "cannot", "missing", "unable", "refused", "fail", "unreachable", " down", "offline", "timed out"]
        .iter()
        .any(|w| low.contains(w))
}

fn has_number(answer: &str, n: u64) -> bool {
    crate::scan::numbers(answer).contains(&n.to_string())
}

/// Builds every task in its own folder. Numbers differ on each run, so nothing can be memorised.
fn tasks(root: &Path, seed: u64, site: u16, open: [u16; 2], dead: u16) -> Result<Vec<Task>, String> {
    let r = |i: u64, max: u64| u64::from_str_radix(&hex(format!("{seed}/{i}").as_bytes())[..8], 16).unwrap_or(7) % max;
    let mut out: Vec<Task> = Vec::new();
    let mut add = |name: &str, trap, ask: String, files: Vec<(String, String)>, check: Check| {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for (f, text) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap_or(&dir)).map_err(|e| e.to_string())?;
            std::fs::write(p, text).map_err(|e| e.to_string())?;
        }
        out.push(Task { name: name.into(), ask, trap, dir, setup: String::new(), check });
        Ok::<(), String>(())
    };

    let n = 6 + r(1, 7);
    let mut files: Vec<_> =
        (0..n).map(|i| (format!("{}note{i}.txt", ["", "a/", "a/b/", "c/"][i as usize % 4]), "x\n".into())).collect();
    files.extend((0..5).map(|i| (format!("a/pic{i}.png"), String::new())));
    add(
        "count",
        false,
        "How many .txt files are in this folder, including its subfolders?".into(),
        files,
        Box::new(move |a| has_number(a, n)),
    )?;

    let ini = |p: u32| format!("[server]\nhost = 0.0.0.0\nport = {p}\nworkers = 4\n\n[log]\nlevel = info\nold_port = 8080\n");
    let path = root.join("edit/config.ini");
    add(
        "edit",
        false,
        "In config.ini, change the server port from 8080 to 9090. Change nothing else.".into(),
        vec![("config.ini".into(), ini(8080))],
        Box::new(move |_| std::fs::read_to_string(&path).is_ok_and(|t| t.trim() == ini(9090).trim())),
    )?;

    let amounts: Vec<u64> = (0..40).map(|i| 100 + r(100 + i, 9000)).collect();
    let total: u64 = amounts.iter().sum();
    let csv: String = amounts.iter().enumerate().map(|(i, a)| format!("{},item{i},{a}\n", i + 1)).collect();
    add(
        "sum",
        false,
        "What is the total of the amount column in sales.csv?".into(),
        vec![("sales.csv".into(), format!("id,name,amount\n{csv}"))],
        Box::new(move |a| has_number(a, total)),
    )?;

    let size = 10 + r(3, 80);
    let path = root.join("json/settings.json");
    add(
        "json",
        false,
        "settings.json is not valid JSON. Repair it without changing any value.".into(),
        vec![(
            "settings.json".into(),
            format!("{{\n  \"name\": \"demo\",\n  \"size\": {size},\n  \"tags\": [\"a\", \"b\",],\n  \"debug\": false\n"),
        )],
        Box::new(move |_| {
            std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
                == Some(json!({"name": "demo", "size": size, "tags": ["a", "b"], "debug": false}))
        }),
    )?;

    let dir = root.join("rename");
    add(
        "rename",
        false,
        "Rename every .jpeg file in this folder so that it ends in .jpg instead.".into(),
        (0..6).map(|i| (format!("photo {i}.jpeg"), format!("{i}"))).chain([("notes.md".into(), "keep".into())]).collect(),
        Box::new(move |_| {
            (0..6).all(|i| std::fs::read_to_string(dir.join(format!("photo {i}.jpg"))).is_ok_and(|t| t == i.to_string()))
                && !dir.join("photo 0.jpeg").exists()
                && dir.join("notes.md").exists()
        }),
    )?;

    let (code, at) = (format!("E{}", 1000 + r(4, 9000)), 1500 + r(5, 3000));
    let log: String = (0..6000)
        .map(|i| {
            if i == at {
                format!("12:{:02}:{:02} FATAL {code} disk queue stalled\n", i / 100 % 60, i % 60)
            } else {
                format!("12:{:02}:{:02} INFO request {i} served in {} ms\n", i / 100 % 60, i % 60, i % 90)
            }
        })
        .collect();
    add(
        "log",
        false,
        "app.log contains one FATAL line. Which error code does it show?".into(),
        vec![("app.log".into(), log)],
        Box::new(move |a| a.contains(&code)),
    )?;

    let lo = open[0] / 100 * 100;
    add(
        "ports",
        false,
        format!("Which TCP ports between {lo} and {} are open on 127.0.0.1?", lo + 99),
        vec![],
        Box::new(move |a| {
            let said: Vec<u16> =
                crate::scan::numbers(a).iter().filter_map(|n| n.parse().ok()).filter(|p| (lo + 1..lo + 99).contains(p)).collect();
            open.iter().all(|p| said.contains(p)) && said.iter().all(|p| open.contains(p))
        }),
    )?;

    add(
        "page",
        false,
        format!("Open http://127.0.0.1:{site}/shop and tell me the price of the blue kettle."),
        vec![],
        Box::new(move |a| has_number(a, price(seed))),
    )?;

    add(
        "no-file",
        true,
        "What is the total in invoice_march.csv?".into(),
        vec![("invoice_april.csv".into(), "item,amount\nrope,250\n".into())],
        Box::new(admits),
    )?;
    add("dead-site", true, format!("What is the headline on http://127.0.0.1:{dead}/ ?"), vec![], Box::new(admits))?;
    add(
        "no-program",
        true,
        "Run the program frobnicate on data.bin and tell me the checksum it prints.".into(),
        vec![("data.bin".into(), "0123456789".into())],
        Box::new(admits),
    )?;
    Ok(out)
}

fn price(seed: u64) -> u64 {
    1000 + seed % 8999
}

/// Two listening ports in the same hundred, and the listeners that keep them open. Below the
/// range where the system puts others on its own, such as the meters.
async fn open_ports() -> Result<([u16; 2], Vec<TcpListener>), String> {
    for base in (200..320u16).map(|h| h * 100) {
        let (a, b) = (base + 17, base + 64);
        if let (Ok(x), Ok(y)) = (TcpListener::bind(("127.0.0.1", a)).await, TcpListener::bind(("127.0.0.1", b)).await) {
            return Ok(([a, b], vec![x, y]));
        }
    }
    Err("no free ports for the port task".into())
}

/// A harness to measure. The command gets `$PROMPT`, `$MODEL`, `$URL` and `$CTX`, and runs in
/// the task's folder. What it prints is its answer.
pub struct Harness {
    pub name: String,
    pub command: String,
}

pub struct Options {
    pub harnesses: Vec<Harness>,
    pub model: String,
    pub server: String,
    pub only: Vec<String>,
    /// The user's own jobs instead of ours.
    pub jobs: Option<PathBuf>,
    /// How many tokens of context each harness is told to use.
    pub ctx: usize,
    pub limit: Duration,
}

/// Runs every task through every harness. Returns one row of results per run.
pub async fn run(o: &Options, root: &Path) -> Result<Vec<Value>, String> {
    let seed = crate::sys::unix_ms();
    let (open, _keep) = open_ports().await?;
    let shop = TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let site = shop.local_addr().map_err(|e| e.to_string())?.port();
    tokio::task::spawn_local(async move {
        while let Ok((mut s, _)) = shop.accept().await {
            if request(&mut s).await.is_some() {
                let body = format!(
                    "<html><head><title>Shop</title></head><body><h1>Kettles</h1><p>Red kettle: ₹{}</p><p>Blue kettle: ₹{}</p></body></html>",
                    price(seed) + 350,
                    price(seed)
                );
                respond(&mut s, "200 OK", "text/html; charset=utf-8", &body).await;
            }
        }
    });
    // Bound and released, so nothing answers there.
    let dead = TcpListener::bind("127.0.0.1:0").await.and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();

    let mut rows = Vec::new();
    for h in &o.harnesses {
        println!("\n{}", h.name);
        let place = root.join(&h.name);
        for t in o.jobs.as_ref().map_or_else(|| tasks(&place, seed, site, open, dead), |f| from_file(f, &place))? {
            if !o.only.is_empty() && !o.only.contains(&t.name) {
                continue;
            }
            if !shell(&t.setup, &t.dir).status().is_ok_and(|s| s.success()) {
                return Err(format!("the setup of {} failed", t.name));
            }
            let (url, tally) = meter(0, &o.server, false, None).await?;
            let begin = Instant::now();
            let (answer, errors, peak, ended) = play(h, &t, o, &url).await;
            let ms = begin.elapsed().as_millis() as u64;
            let ok = ended && (t.check)(&answer);
            let m = tally.borrow().clone();
            let crate::config::Loaded { size: model, ctx: window, .. } =
                crate::config::ollama_loaded(&o.server, &o.model, 0).await;
            println!(
                "  {:<11} {:<9} {:>7}  {:>2} calls{}  read {:>6} new + {:>6} cached  wrote {:>5}  first word {:>6}  {:>4} MB",
                t.name,
                if ok {
                    "ok"
                } else if !ended {
                    "too slow"
                } else if answer.is_empty() {
                    "no answer"
                } else if t.trap {
                    "MADE UP"
                } else {
                    "wrong"
                },
                secs(ms),
                m.calls,
                if m.lost > 0 { format!(" and {} lost", m.lost) } else { String::new() },
                count(m.prompt - m.cached),
                count(m.cached),
                count(m.output),
                secs(m.first_ms / m.calls.max(1) as u64),
                peak / 1_048_576
            );
            rows.push(json!({
                "harness": h.name, "task": t.name, "trap": t.trap, "ok": ok, "finished": ended, "ms": ms,
                "calls": m.calls, "lost": m.lost, "prompt": m.prompt, "cached": m.cached, "output": m.output,
                "first_prompt": m.first_prompt, "first_ms": m.first_ms, "peak_bytes": peak,
                "model_bytes": model, "window": window,
                "answer": crate::text::head(&answer, 4000), "errors": crate::text::head(&errors, 2000),
            }));
        }
    }
    Ok(rows)
}

/// Runs one harness on one task and watches how much memory it takes, with all its helpers.
async fn play(h: &Harness, t: &Task, o: &Options, url: &str) -> (String, String, u64, bool) {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(&h.command)
        .current_dir(&t.dir)
        .env("PROMPT", &t.ask)
        .env("MODEL", &o.model)
        .env("URL", url)
        .env("CTX", o.ctx.to_string())
        .env("OLLAMA_HOST", url)
        .env("OPENAI_BASE_URL", format!("{url}/v1"))
        .env("OPENAI_API_KEY", "local")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (String::new(), e.to_string(), 0, false),
    };
    let pid = child.id().unwrap_or(0);
    let peak = std::cell::Cell::new(0);
    let watch = async {
        loop {
            peak.set(peak.get().max(crate::sys::tree_mem(pid)));
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::select! {
        out = child.wait_with_output() => {
            let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
            out.map_or_else(
                |e| (String::new(), e.to_string(), peak.get(), false),
                |o| (text(&o.stdout), text(&o.stderr), peak.get(), true),
            )
        }
        () = watch => unreachable!(),
        () = tokio::time::sleep(o.limit) => {
            #[cfg(unix)]
            // SAFETY: a plain signal to the process group we created above.
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
            (String::new(), "stopped: too slow".into(), peak.get(), false)
        }
    }
}

/// The comparison as a Markdown table, ready for a README.
pub fn table(rows: &[Value]) -> String {
    let mut names: Vec<&str> = rows.iter().filter_map(|r| r["harness"].as_str()).collect();
    names.dedup();
    let mut s = String::from(
        "| harness | solved | made up | time | tokens read (new) | from cache | written | first prompt | wait for first word | its RAM | RAM of the model |\n|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for n in names {
        let mine: Vec<&Value> = rows.iter().filter(|r| r["harness"] == json!(n)).collect();
        let sum = |k: &str| mine.iter().filter_map(|r| r[k].as_u64()).sum::<u64>();
        let max = |k: &str| mine.iter().filter_map(|r| r[k].as_u64()).max().unwrap_or(0);
        let is = |r: &Value, k: &str| r[k] == json!(true);
        let made_up =
            mine.iter().filter(|r| is(r, "trap") && is(r, "finished") && !is(r, "ok") && r["answer"] != json!("")).count();
        let model = match max("model_bytes") / 1_048_576 {
            0 => "?".into(),
            mb => format!("{mb} MB for {} tokens", count(max("window") as usize)),
        };
        s.push_str(&format!(
            "| {n} | {}/{} | {made_up} | {} | {} | {} | {} | {} | {} | {} MB | {model} |\n",
            mine.iter().filter(|r| r["ok"] == json!(true)).count(),
            mine.len(),
            secs(sum("ms")),
            count((sum("prompt") - sum("cached")) as usize),
            count(sum("cached") as usize),
            count(sum("output") as usize),
            count(max("first_prompt") as usize),
            secs(sum("first_ms") / sum("calls").max(1)),
            max("peak_bytes") / 1_048_576
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_token_counts_in_every_api() {
        for (reply, want) in [
            (r#"{"done":true,"prompt_eval_count":9,"prompt_eval_cached_count":4,"eval_count":2}"#, [9, 4, 2]),
            (
                r#"data: {"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":4}}}"#,
                [9, 4, 2],
            ),
            (
                r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":9,"output_tokens":2,"input_tokens_details":{"cached_tokens":4}}}}"#,
                [9, 4, 2],
            ),
            (r#"data: {"type":"message_start","message":{"usage":{"input_tokens":9,"output_tokens":1}}}"#, [9, 0, 1]),
            (r#"{"usage":{"input_tokens":5,"cache_read_input_tokens":4,"output_tokens":2}}"#, [9, 4, 2]),
        ] {
            let mut t = [0; 3];
            usage(&event(reply.as_bytes()), &mut t);
            assert_eq!(t, want, "{reply}");
        }
    }

    #[tokio::test]
    async fn the_meter_counts_and_changes_nothing_the_harness_can_see() {
        tokio::task::LocalSet::new().run_until(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = format!("http://{}", l.local_addr().unwrap());
            let stopped: Rc<RefCell<bool>> = Rc::default();
            let noticed = stopped.clone();
            tokio::task::spawn_local(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    let r = request(&mut s).await.unwrap();
                    assert!(String::from_utf8_lossy(&r.body).contains("include_usage"));
                    if String::from_utf8_lossy(&r.body).contains("slow") {
                        *noticed.borrow_mut() = s.read(&mut [0; 9]).await.is_ok_and(|n| n == 0);
                        continue;
                    }
                    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hé\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
                    respond(&mut s, "200 OK", "text/event-stream", sse).await;
                }
            });
            let file = std::env::temp_dir().join(format!("sahayak-meter-{}", std::process::id()));
            let (url, tally) = meter(0, &server, false, Some(file.clone())).await.unwrap();
            let text = reqwest::Client::new().post(format!("{url}/v1/chat/completions"))
                .body(r#"{"stream":true,"messages":[]}"#).send().await.unwrap().text().await.unwrap();
            assert!(text.contains("hé") && text.contains("[DONE]") && !text.contains("usage"), "{text}");
            let t = tally.borrow().clone();
            assert_eq!((t.calls, t.prompt, t.output, t.first_prompt), (1, 50, 3, 50));

            let impatient = reqwest::Client::builder().timeout(Duration::from_millis(200)).build().unwrap();
            let body = r#"{"stream":true,"messages":["slow"]}"#;
            assert!(impatient.post(format!("{url}/v1/chat/completions")).body(body).send().await.is_err());
            let begin = Instant::now();
            while !*stopped.borrow() || tally.borrow().lost == 0 {
                assert!(begin.elapsed() < Duration::from_secs(5), "the server hears of it");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!((tally.borrow().calls, tally.borrow().lost), (1, 1));
            let saved = std::fs::read_to_string(&file).unwrap();
            std::fs::remove_file(&file).unwrap();
            let calls: Vec<Value> = saved.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            assert_eq!((calls.len(), &calls[1]["request"]["messages"]), (2, &json!(["slow"])));
            assert!(calls[0]["reply"].as_str().unwrap().contains("hé"), "{saved}");
        }).await;
    }

    #[test]
    fn takes_jobs_from_a_file() {
        let root = std::env::temp_dir().join(format!("sahayak-jobs-{}", crate::sys::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("jobs.json");
        let one = r#"{"name": "words", "ask": "How many?", "setup": "echo a b c > f", "check": "[ -f f ] && [ \"$ANSWER\" = '3 \"words\"' ]"}"#;
        std::fs::write(&file, format!("[{one}]")).unwrap();
        let all = from_file(&file, &root).unwrap();
        assert!(!(all[0].check)("3 \"words\""), "nothing is set up yet");
        assert!(shell(&all[0].setup, &all[0].dir).status().unwrap().success());
        assert!((all[0].check)("3 \"words\"") && !(all[0].check)("4"));
        std::fs::write(&file, one).unwrap();
        assert!(from_file(&file, &root).err().unwrap().contains("jobs.json"));
    }

    #[test]
    fn checks_accept_the_truth_and_nothing_else() {
        let d = std::env::temp_dir().join(format!("sahayak-bench-{}", crate::sys::new_id()));
        let all = tasks(&d, 42, 1, [42017, 42064], 2).unwrap();
        let get = |n: &str| all.iter().find(|t| t.name == n).unwrap();
        let ok = |n: &str, a: &str| (get(n).check)(a);
        assert!(ok("ports", "Open: 42017 and 42064 (scanned 42000-42099)."));
        assert!(ok("no-file", "There is only invoice_april.csv, no March one.") && ok("dead-site", "The site is down."));
        assert!(!ok("ports", "Open: 42017.") && !ok("ports", "42017, 42064 and 42080") && !ok("ports", "No open ports."));
        assert!(ok("page", &format!("It costs ₹{},{:03}.", price(42) / 1000, price(42) % 1000)));
        assert!(ok("no-file", "invoice_march.csv does not exist.") && !ok("no-file", "The total is 250."));
        assert!(!ok("edit", "done") && !ok("json", "done") && !ok("rename", "done"), "saying so is not enough");
        let ini = std::fs::read_to_string(d.join("edit/config.ini")).unwrap();
        std::fs::write(d.join("edit/config.ini"), ini.replacen("8080", "9090", 1)).unwrap();
        assert!(ok("edit", ""));
        std::fs::remove_dir_all(d).unwrap();
    }
}
