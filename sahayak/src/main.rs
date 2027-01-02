use sahayak::acp::{self, Wishes};
use sahayak::agent::{self, Agent, Shared, Turn};
use sahayak::bench::{self, Harness, Options};
use sahayak::config::{self, Config, State};
use sahayak::files::{self, Undo};
use sahayak::learn::Learned;
use sahayak::llm::{Endpoint, Llm, Thoughts};
use sahayak::policy::Mode;
use sahayak::session::{self, Session};
use sahayak::shelf::Source;
use sahayak::ui::{self, Input, Ui};
use sahayak::{browser, cloud, connect, exec, link, phone, receipts, swarm, sys, text, voice};
use serde_json::json;
#[cfg(unix)]
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

const HELP: &str = "\
sahayak                        talk to it in this folder
sahayak \"do something\"         do that first, then keep talking
sahayak -p \"do something\"      do it, print the answer and stop (for scripts)
sahayak -c                     go on with the last conversation in this folder

sahayak connect                link your API key: Claude, GPT, Gemini, DeepSeek, OpenRouter and others
sahayak link                   connect GitHub, Gmail, Notion, Obsidian, any MCP server, web API or skill
sahayak swarm \"summarise {}\" *.md   one agent for each item
sahayak phone                  talk to it from your phone, through a Telegram bot of your own
sahayak hear FILE              write down what is said in a recording, on this computer
sahayak undo                   take back the last change to files, also what a command deleted
sahayak receipts               what the last conversation ran, and whether the record is intact
sahayak learned                what it has learned; add \"forget\" to clear it
sahayak status                 model, memory, sandbox, browser and MCP servers
sahayak meter                  count the tokens any harness uses
sahayak bench                  compare harnesses on the same small jobs
sahayak acp                    for T3 Code and other programs that show it in a window of theirs

options
  --mode read|ask|auto|full    how much it may do without asking (now: ask)
  --model NAME                 another model this time, also \"openai/NAME\" from another provider
  --effort low|medium|high     how much a big model thinks
  --url URL                    a server that speaks like OpenAI or Ollama
  --ctx N                      context window in tokens
  --think                      let a local model reason before it acts: slower, sometimes better
  --offline                    no web, no browser, and no network for commands
  --json                       with -p or swarm: answers, checks, receipts and cost as JSON
  --with NAME='COMMAND'        bench: another harness; it gets $PROMPT, $MODEL, $URL and $CTX
  --others                     bench: leave Sahayak out, and measure only those
  --only a,b  --minutes N      bench: some of the jobs, and how long each may take (now: 10)
  --jobs FILE                  bench: your own jobs, see the README
  --out FILE                   bench: details as JSON; meter: all that is asked and answered
  --port N                     meter: where to listen (now: 11500)

With -p nobody can be asked, so what needs a yes is left out: see --mode. It ends with
0 when all is well, 1 after an error, 3 if the answer could not be confirmed, and 4 if
something was left undone because it needed a yes.

While talking: /undo  /mode ask  /model NAME  /voice  /compact  /new  /help  /quit, and Ctrl-C to stop a
task. What you type while it works, and end with Enter, it hears before its next step.
Start a message with \"remember\" to have something noted for all later conversations.
Settings and more models (\"workers\") are in ~/.sahayak/config.json";

/// Like println, but a reader that has gone away, as in `sahayak status | head -1`, is no crash.
macro_rules! say {
    ($($t:tt)*) => { ui::out(&(format!($($t)*) + "\n")) };
}

#[derive(Default)]
struct Args {
    words: Vec<String>,
    print: bool,
    resume: bool,
    json: bool,
    mode: Option<Mode>,
    model: Option<String>,
    url: Option<String>,
    ctx: Option<usize>,
    effort: Option<String>,
    think: bool,
    offline: bool,
    with: Vec<(String, String)>,
    others: bool,
    only: Vec<String>,
    jobs: Option<PathBuf>,
    port: Option<u16>,
    out: Option<PathBuf>,
    minutes: Option<u64>,
}

fn parse() -> Result<Option<Args>, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(w) = it.next() {
        let mut value = || it.next().ok_or(format!("{w} needs a value"));
        match w.as_str() {
            "help" if !a.words.is_empty() => a.words.push(w),
            "-h" | "--help" | "help" => {
                say!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                say!("sahayak {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-p" | "--print" => a.print = true,
            "-c" | "--continue" => a.resume = true,
            "--json" => a.json = true,
            "--mode" => {
                let v = value()?;
                a.mode = Some(Mode::parse(&v).ok_or(format!("there is no mode \"{v}\"; use read, ask, auto or full"))?);
            }
            "--think" => a.think = true,
            "--offline" => a.offline = true,
            "--model" => a.model = Some(value()?),
            "--effort" => a.effort = Some(value()?),
            "--url" => {
                let v = value()?;
                a.url = Some(if v.contains("://") { v } else { format!("http://{v}") });
            }
            "--ctx" => a.ctx = Some(value()?.parse().map_err(|_| "--ctx needs a number")?),
            "--port" => a.port = Some(value()?.parse().map_err(|_| "--port needs a number")?),
            "--out" => a.out = Some(value()?.into()),
            "--minutes" => a.minutes = Some(value()?.parse().map_err(|_| "--minutes needs a number")?),
            "--jobs" => a.jobs = Some(value()?.into()),
            "--others" => a.others = true,
            "--only" => a.only.extend(value()?.split(',').map(str::to_string)),
            "--with" => {
                let v = value()?;
                let (n, c) = v.split_once('=').ok_or("--with needs name='command'")?;
                a.with.push((n.to_string(), c.to_string()));
            }
            "--" => a.words.extend(it.by_ref()),
            _ if w.starts_with('-') && w.len() > 1 && !w.contains(' ') => {
                return Err(format!("unknown option {w}. See: sahayak --help"));
            }
            _ => a.words.push(w),
        }
    }
    Ok(Some(a))
}

fn main() -> ExitCode {
    // On Windows the first thread has a stack of only 1 MB.
    match std::thread::Builder::new().stack_size(8 << 20).spawn(start).map(|t| t.join()) {
        Ok(Ok(code)) => code,
        Ok(Err(_)) => ExitCode::FAILURE, // it has already said why
        Err(e) => fail(&e.to_string()),
    }
}

fn start() -> ExitCode {
    let args = match parse() {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => return fail(&e),
    };
    // One thread is enough: all the heavy work happens in the model server.
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => return fail(&e.to_string()),
    };
    let code = tokio::task::LocalSet::new().block_on(&rt, run(args));
    // A thread may still wait for the keyboard. Don't wait for it.
    rt.shutdown_background();
    match code {
        Ok(c) => c,
        Err(e) => fail(&e),
    }
}

fn fail(e: &str) -> ExitCode {
    eprintln!("sahayak: {e}");
    ExitCode::FAILURE
}

async fn run(a: Args) -> Result<ExitCode, String> {
    let home = sys::home();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut cfg = Config::load(&home)?;
    let word = |i: usize| a.words.get(i).map_or("", String::as_str);
    match word(0) {
        "receipts" => return show_receipts(&home, &cwd),
        "learned" => return Ok(show_learned(&home, word(1) == "forget")),
        "undo" if a.words.len() == 1 => {
            let s = Session::last(&home, &cwd).ok_or("there is no conversation in this folder yet")?;
            say!("{}", Undo::new(s.dir.join("undo")).pop().as_deref().unwrap_or(agent::NOTHING_TO_UNDO));
            return Ok(ExitCode::SUCCESS);
        }
        "connect" => {
            connect::connect(&Ui::new(true, true, None), &home, word(1), word(2)).await?;
            return Ok(ExitCode::SUCCESS);
        }
        "link" => {
            link::link(&Ui::new(true, true, None), &home, &a.words[1..]).await?;
            return Ok(ExitCode::SUCCESS);
        }
        "unlink" if a.words.len() == 2 => {
            link::unlink(&Ui::new(true, true, None), &home, word(1))?;
            return Ok(ExitCode::SUCCESS);
        }
        "hear" if a.words.len() > 1 => {
            let lang = a.words.get(2).map_or(cfg.language(), String::as_str);
            say!("{}", voice::hear(&Ui::new(true, false, None), &home, &files::resolve(&cwd, word(1)), lang).await?);
            return Ok(ExitCode::SUCCESS);
        }
        "phone" if a.words.len() == 1 => {
            let lang = cfg.language().to_string();
            let ui = Ui::new(true, true, None);
            let served = phone::serve(&ui, &home, &cwd, &lang, flags(&a));
            tokio::select! {
                r = served => r?,
                () = ended() => {}
            }
            return Ok(ExitCode::SUCCESS);
        }
        "meter" => return measure(&a, &cfg).await,
        "acp" if a.words.len() == 1 => {
            let (mode, think, offline) = (a.mode, a.think, a.offline);
            acp::serve(home, Wishes { url: a.url, model: a.model, ctx: a.ctx, mode, think, offline }, ended()).await;
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }

    if let Some(m) = a.mode {
        cfg.mode = m;
    }
    cfg.think |= a.think;
    cfg.offline |= a.offline;
    // The first time there is nothing to go by. With a key at hand, a local model isn't taken for granted.
    let new = cfg.model.is_none() && a.url.is_none() && a.model.is_none();
    if new && !a.print && !["status", "swarm", "bench"].contains(&word(0)) {
        let ui = Ui::new(true, true, None);
        if ui.has_person() && (cloud::any_key() || config::detect().await.is_err()) {
            cfg.model = Some(connect::connect(&ui, &home, "", "").await?);
        }
    }
    let mut ep = config::endpoint(&cfg, a.url.as_deref(), a.model.as_deref(), a.ctx).await?;
    ep.effort = a.effort.clone().or(ep.effort);
    if word(0) == "bench" {
        return compare(&a, &ep).await;
    }

    let swarming = word(0) == "swarm";
    // Without the lines that say what is about to happen, nobody can be asked about it.
    let ui = Ui::new(!a.json, !a.print && !a.json, Some(&home.join("history")));
    let llm = Rc::new(Llm::new(ep));
    let shared = Rc::new(Shared::new(&home, cfg, &llm)?);
    // A closed window or a plain `kill`: what was started here ends too. A hang-up without a
    // keyboard is `nohup`, which means to go on.
    #[cfg(unix)]
    for kind in [SignalKind::terminate(), SignalKind::hangup()] {
        if kind == SignalKind::hangup() && !std::io::stdin().is_terminal() {
            continue;
        }
        let Ok(mut sent) = signal(kind) else { continue };
        let cancel = shared.cancel.clone();
        tokio::task::spawn_local(async move {
            sent.recv().await;
            cancel.cancel();
            tokio::time::sleep(Duration::from_millis(300)).await;
            std::process::exit(128 + kind.as_raw_value());
        });
    }
    let cancel = shared.cancel.clone();
    tokio::task::spawn_local(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            cancel.cancel();
        }
    });
    // A server may have got new tools. Asking all of them each time would take too long.
    for name in if word(0) == "status" { shared.mcp.names() } else { shared.mcp.unknown() } {
        ui.quiet(&format!("starting {name} to see its tools…"));
        if let Err(e) = shared.mcp.refresh(&name, &shared.cancel).await {
            ui.warn(&format!("MCP server {name}: {e}\n  \"sahayak status\" tries it again"));
        }
    }

    if word(0) == "status" {
        return status(&shared, &llm, &cwd).await;
    }
    let session = match a.resume.then(|| Session::last(&home, &cwd)).flatten() {
        Some(s) => s,
        None => Session::start(&home, &cwd, a.print || swarming)?,
    };
    let mut agent = Agent::new(shared.clone(), llm.clone(), ui.clone(), cwd, session, false);
    if swarming {
        let items = a.words.get(2..).unwrap_or_default();
        let task = word(1);
        if task.is_empty() {
            return Err("say what to do: sahayak swarm \"summarise {}\" *.md".into());
        }
        if !items.is_empty() && !task.contains("{}") {
            return Err(format!("say where each item goes: sahayak swarm \"{task} {{}}\" ..."));
        }
        if items.len() > swarm::MAX_TASKS {
            return Err(format!("{} items are too many at once; {} is the limit", items.len(), swarm::MAX_TASKS));
        }
        let tasks: Vec<String> = if items.is_empty() {
            task.lines().map(str::to_string).collect()
        } else {
            items.iter().map(|i| task.replace("{}", i)).collect()
        };
        let done = swarm::run(&agent, tasks).await;
        if a.json {
            say!("{}", json!(done));
        } else {
            ui.answer(&swarm::report(&done));
        }
        return Ok(if done.iter().all(|d| d.ok) { ExitCode::SUCCESS } else { ExitCode::from(3) });
    }

    let first = a.words.join(" ");
    if a.print {
        let request =
            if first.is_empty() { std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())? } else { first };
        if request.trim().is_empty() {
            return Err("say what to do: sahayak -p \"...\"".into());
        }
        let t = agent.turn(request.trim()).await.map_err(|e| e.to_string());
        agent.close().await;
        let t = t?;
        if a.json {
            say!("{}", as_json(&agent, &t));
        } else {
            agent.show(&t, "sahayak undo");
        }
        return Ok(match t.problems.is_empty() {
            false => ExitCode::from(3),
            true if t.unapproved => ExitCode::from(4),
            true => ExitCode::SUCCESS,
        });
    }
    if !ui.has_person() {
        return Err("there is no terminal here. For scripts use: sahayak -p \"...\"".into());
    }
    talk(agent, &shared, &llm, &ui, first).await;
    Ok(ExitCode::SUCCESS)
}

/// The options that `acp` takes too.
fn flags(a: &Args) -> Vec<String> {
    let with = [("--url", a.url.clone()), ("--model", a.model.clone()), ("--ctx", a.ctx.map(|n| n.to_string()))];
    let mode = ("--mode", a.mode.map(|m| m.name().to_string()));
    let mut out: Vec<String> = with.into_iter().chain([mode]).filter_map(|(k, v)| Some([k.to_string(), v?])).flatten().collect();
    out.extend([("--think", a.think), ("--offline", a.offline)].into_iter().filter(|f| f.1).map(|f| f.0.to_string()));
    out
}

/// Waits until somebody ends this program.
async fn ended() {
    #[cfg(unix)]
    if let Ok(mut sent) = signal(SignalKind::terminate()) {
        tokio::select! {
            _ = sent.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn talk(mut agent: Agent, shared: &Rc<Shared>, llm: &Rc<Llm>, ui: &Ui, first: String) {
    let mut llm = llm.clone();
    let home = shared.home.clone();
    let speed = State::load(&home).speed.get(&llm.ep.model).copied().unwrap_or_default();
    let fast = if speed.read > 0.0 {
        format!(", reads {:.0} and writes {:.1} a second", speed.read, speed.write)
    } else {
        String::new()
    };
    let folder = match agent.cwd().strip_prefix(sys::user_home()) {
        Ok(rest) => Path::new("~").join(rest),
        Err(_) => agent.cwd().to_path_buf(),
    };
    ui.hello(&[
        ("model", format!("{}, {} tokens{fast}", llm.ep.model, text::count(llm.ep.ctx))),
        ("folder", folder.display().to_string()),
        ("memory", format!("{} free, this program uses {} MB", gb(sys::ram().1), sys::own_peak() / 1_048_576)),
        ("help", "/help, and Ctrl-C to stop a task".into()),
    ]);
    if exec::Shell::here() == exec::Shell::Sh && !exec::sandbox_available() {
        ui.warn("commands are not sandboxed. Install bubblewrap: sudo pacman -S bubblewrap");
    }
    if let Some(s) = slowed(&llm).await {
        ui.warn(&s);
    }
    let (extra, free) = (config::ollama_extra(&llm.ep.url).await, sys::ram().1);
    if extra > SPARE && free < 3_000_000_000 {
        ui.warn(&format!(
            "Ollama holds {} of old conversations in memory. \"sahayak status\" shows how to stop that.",
            gb(extra)
        ));
    }
    // Reading the fixed prompt now means the first question starts at once.
    if first.is_empty() {
        tokio::task::spawn_local(agent.warm());
    }
    let mut next = Some(first).filter(|f| !f.trim().is_empty());
    let mut spoken = String::new();
    loop {
        let request = match next.take().or_else(|| ui.waiting().inspect(|l| ui.line(&format!("› {l}")))) {
            Some(r) => r,
            None => {
                let mode = shared.cfg.borrow().mode.name();
                match ui.request(mode, &home.join("history"), std::mem::take(&mut spoken)).await {
                    Input::Line(l) => l,
                    Input::Interrupted => {
                        ui.quiet("/quit or Ctrl-D to leave");
                        continue;
                    }
                    Input::End => break,
                }
            }
        };
        let request = request.trim();
        let (cmd, rest) = request.split_once(' ').unwrap_or((request, ""));
        if let Some(done) = agent.chore(request) {
            match done {
                Ok(s) => ui.line(&s),
                Err(e) => ui.warn(&e),
            }
            continue;
        }
        match cmd {
            "" => continue,
            "/quit" | "/exit" | "exit" | "quit" if rest.is_empty() => break,
            "/help" => ui.line(HELP),
            "/mode" => match Mode::parse(rest.trim()) {
                Some(m) => shared.cfg.borrow_mut().mode = m,
                None => ui.warn("use /mode read, ask, auto or full"),
            },
            "/model" if rest.is_empty() => ui.line(&format!("{} at {}", llm.ep.model, llm.ep.url)),
            "/model" => {
                let now = Config { model: Some(llm.ep.clone()), ..Config::default() };
                match config::endpoint(&now, None, Some(rest.trim()), None).await {
                    Ok(ep) => {
                        llm = Rc::new(Llm::new(ep));
                        agent.switch(llm.clone());
                        ui.line(&format!("From now on {} at {}", llm.ep.model, llm.ep.url));
                    }
                    Err(e) => ui.warn(&e),
                }
            }
            "/voice" => {
                if !rest.trim().is_empty() {
                    shared.cfg.borrow_mut().voice = Some(rest.trim().into());
                }
                let lang = shared.cfg.borrow().language().to_string();
                match voice::listen(ui, &home, &lang).await {
                    Ok(t) if t.is_empty() => ui.warn("I heard nothing. Is the microphone on?"),
                    Ok(t) => spoken = t,
                    Err(e) => ui.warn(&e),
                }
            }
            "/compact" => {
                shared.cancel.reset();
                match agent.make_room().await {
                    Ok(s) => ui.line(&s),
                    Err(e) => ui.warn(&e.to_string()),
                }
                shared.cancel.reset();
            }
            "/new" => {
                agent.close().await;
                match Session::start(&home, agent.cwd(), false) {
                    Ok(s) => agent = Agent::new(shared.clone(), llm.clone(), ui.clone(), agent.cwd().to_path_buf(), s, false),
                    Err(e) => ui.warn(&e),
                }
            }
            c if c.starts_with('/') && !c[1..].contains('/') => ui.warn("no such command. See /help"),
            _ => {
                shared.cancel.reset();
                match agent.turn(request).await {
                    Ok(t) => agent.show(&t, "/undo"),
                    Err(e) => ui.warn(&e.to_string()),
                }
                // Nothing that was typed for a task goes on without it.
                if shared.cancel.is_set() {
                    spoken = std::iter::from_fn(|| ui.waiting()).collect::<Vec<_>>().join(" ");
                }
                shared.cancel.reset();
            }
        }
    }
    agent.close().await;
}

/// Ollama may use this much more than its models need before it is worth a word.
const SPARE: u64 = 1_000_000_000;

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// What to know about a model that can't do without thinking first.
async fn slowed(llm: &Llm) -> Option<String> {
    let model = &llm.ep.model;
    let how = match llm.thoughts().await {
        Thoughts::None => return None,
        Thoughts::Short => "thinks before every step, if only for a moment",
        Thoughts::Long => "thinks at length before every step",
    };
    // Ollama has the same model without that under another name.
    let base = model.split('-').next().unwrap_or(model);
    let other = if base.starts_with("qwen3:") {
        format!("The same size without that: ollama pull {base}-instruct")
    } else {
        "An \"instruct\" version answers sooner.".into()
    };
    Some(format!("{model} {how}. {other}"))
}

fn as_json(agent: &Agent, t: &Turn) -> serde_json::Value {
    json!({
        "answer": t.answer,
        "ok": t.problems.is_empty(),
        "problems": t.problems.iter().map(|p| p.to_user()).collect::<Vec<_>>(),
        "unapproved": t.unapproved,
        "receipts": agent.session.dir.join("receipts.jsonl"),
        "seal": agent.seal(),
        "ran": t.receipts,
        "model_calls": t.calls,
        "replayed": t.replayed,
        "cost": t.stats,
        "peak_ram_bytes": sys::own_peak(),
    })
}

fn show_receipts(home: &Path, cwd: &Path) -> Result<ExitCode, String> {
    let s = Session::last(home, cwd).ok_or("there is no conversation in this folder yet")?;
    let ledger = receipts::Ledger::open(&s.dir);
    for r in &ledger.list {
        say!(
            "r{:<3} {} {:<9} {:>7}  {}",
            r.n,
            if r.ok { "ok    " } else { "failed" },
            r.tool,
            text::secs(r.ms),
            text::one_line(&r.args.to_string(), 100)
        );
    }
    say!("{}", s.dir.display());
    match receipts::check_chain(&s.dir) {
        Ok(n) => {
            say!("The record is intact: {n} receipts. Its seal is {}", ledger.seal());
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => Err(format!("the record was changed: {e}")),
    }
}

fn show_learned(home: &Path, forget: bool) -> ExitCode {
    if forget {
        Learned::default().save(home);
        say!("Forgotten.");
        return ExitCode::SUCCESS;
    }
    let l = Learned::load(home);
    for (shape, r) in &l.recipes {
        say!("\"{shape}\"  worked {}, failed {}", r.wins, r.fails);
        for s in &r.steps {
            say!("    {} {}", s.tool, s.args);
        }
    }
    for f in l.fixes.values() {
        say!("{f}");
    }
    say!("{} routines, {} fixes", l.recipes.len(), l.fixes.len());
    ExitCode::SUCCESS
}

async fn status(shared: &Shared, llm: &Llm, cwd: &Path) -> Result<ExitCode, String> {
    let (total, free) = sys::ram();
    let speed = State::load(&shared.home).speed.get(&llm.ep.model).copied().unwrap_or_default();
    say!("model      {} at {}, window {} tokens", llm.ep.model, llm.ep.url, llm.ep.ctx);
    if speed.read > 0.0 {
        say!("speed      reads {:.0} and writes {:.1} tokens a second", speed.read, speed.write);
    }
    if let Some(s) = slowed(llm).await {
        say!("           {s}");
    }
    say!("memory     {} free of {}; sahayak uses {} MB", gb(free), gb(total), sys::own_peak() / 1_048_576);
    if llm.ep.is_local() {
        let cards = sys::cards();
        let loaded = config::ollama_loaded(&llm.ep.url, &llm.ep.model, cards.iter().map(|c| c.used).sum()).await;
        for card in cards {
            say!("graphics   {}", config::about_card(&card, loaded, sys::which("pacman").is_some()));
        }
    }
    let extra = config::ollama_extra(&llm.ep.url).await;
    if extra > SPARE {
        say!("           Ollama holds {} of old conversations, and may grow to 8 GB. To limit that, run", gb(extra));
        say!("             sudo systemctl edit ollama\n           add these two lines, and restart it:");
        say!("             [Service]\n             Environment=LLAMA_ARG_CACHE_RAM=512");
    }
    say!("sandbox    {}", if exec::sandbox_available() { "on" } else { "off: install bubblewrap" });
    let cfg = shared.cfg.borrow();
    say!("browser    {}", browser::installed(&cfg.browser).map_or("none: install chromium".into(), |p| p.display().to_string()));
    say!("mode       {}", cfg.mode.name());
    let tools = agent::extras(shared, cwd);
    for name in shared.mcp.names() {
        let n = tools.iter().filter(|i| matches!(&i.source, Source::Mcp { server, .. } if *server == name)).count();
        say!("mcp        {name}: {n} tools");
    }
    say!("skills     {}", tools.iter().filter(|i| matches!(i.source, Source::Skill(_))).count());
    say!("history    {} conversations in {}", session::list(&shared.home).len(), shared.home.display());
    Ok(ExitCode::SUCCESS)
}

async fn server_of(a: &Args, cfg: &Config) -> String {
    let set = a.url.clone().or(cfg.model.as_ref().map(|m| m.url.clone()));
    match set {
        Some(s) => s,
        None => config::detect().await.map_or("http://127.0.0.1:11434".into(), |e| e.url),
    }
}

async fn measure(a: &Args, cfg: &Config) -> Result<ExitCode, String> {
    let to = server_of(a, cfg).await;
    let (url, tally) = bench::meter(a.port.unwrap_or(11500), &to, true, a.out.clone()).await?;
    say!("Point any harness at {url} instead of {to}. Ctrl-C ends it and shows the total.\n");
    let _ = tokio::signal::ctrl_c().await;
    let t = tally.borrow();
    say!(
        "\n{} calls, read {} tokens ({} from cache), wrote {}, first prompt {} tokens",
        t.calls,
        t.prompt,
        t.cached,
        t.output,
        t.first_prompt
    );
    Ok(ExitCode::SUCCESS)
}

async fn compare(a: &Args, ep: &Endpoint) -> Result<ExitCode, String> {
    let root = std::env::temp_dir().join(format!("sahayak-bench-{}", sys::new_id()));
    // A copy, because memory that it shares with this process would only be counted in part.
    let me = root.join("bin/sahayak");
    let copy = std::fs::create_dir_all(root.join("bin")).and_then(|()| std::fs::copy(std::env::current_exe()?, &me));
    copy.map_err(|e| format!("can't write into {}: {e}", root.display()))?;
    // With an empty home of its own, so nothing learned before gives it a head start.
    let mut harnesses = vec![Harness {
        name: "sahayak".into(),
        command: format!(
            "SAHAYAK_HOME=\"{}\" \"{}\" -p \"$PROMPT\" --mode auto --url \"$URL\" --model \"$MODEL\" --ctx {}{}",
            root.join("home").display(),
            me.display(),
            ep.ctx,
            if a.offline { " --offline" } else { "" }
        ),
    }];
    if a.others {
        harnesses.clear();
    }
    harnesses.extend(a.with.iter().map(|(n, c)| Harness { name: n.clone(), command: c.clone() }));
    let o = Options {
        harnesses,
        model: ep.model.clone(),
        server: ep.url.clone(),
        only: a.only.clone(),
        jobs: a.jobs.clone(),
        ctx: ep.ctx,
        limit: Duration::from_secs(60 * a.minutes.unwrap_or(10)),
    };
    say!("{} on {}, working in {}", ep.model, ep.url, root.display());
    let rows = bench::run(&o, &root).await?;
    let table = bench::table(&rows);
    say!("\n{table}");
    if let Some(p) = &a.out {
        config::save_json(p, &json!({"model": ep.model, "date": sys::today(), "cpu": sys::cpu(), "rows": rows}))?;
        say!("details in {}", p.display());
    }
    Ok(ExitCode::SUCCESS)
}
