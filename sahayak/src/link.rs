//! `sahayak link`: connects a service, an API, an MCP server or a skill. It is saved once it has worked.

use crate::cancel::Cancel;
use crate::cloud;
use crate::config::{Config, ServerSpec};
use crate::login::{self, App, Login, PORT};
use crate::mcp::{LOCKED, Mcp};
use crate::text::{one_line, visible};
use crate::ui::Ui;
use crate::web::{client, encode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

enum How {
    /// Nothing to do but the address.
    Open,
    /// In the browser. The service gives this program an id by itself.
    Browser,
    /// In the browser, with an app that the user makes first: the scopes, and how to make it.
    App(&'static str, &'static str),
    /// With a key from this place.
    Key(&'static str),
    /// A program on this computer, and what else has to be done for it.
    Program(&'static [&'static str], &'static str),
    /// A skill that teaches the use of a program.
    Skill(&'static str),
}

struct Service {
    name: &'static str,
    about: &'static str,
    url: &'static str,
    how: How,
}

const fn s(name: &'static str, about: &'static str, url: &'static str, how: How) -> Service {
    Service { name, about, url, how }
}

const GOOGLE: &str = "\
Google wants an app of your own, which is free and takes a few minutes once. It then serves for all of Google.
1. Open https://console.cloud.google.com/auth/overview/personal?apis=ws,wsmcp,tasksmcp&clientType=desktop&isAgent=true
2. Choose or create a project, keep \"Desktop app\" and \"Use this client for an AI-powered agent\", and continue.
3. Copy the client ID and the client secret to here.";
const X: &str = "\
X wants an app of your own, and may charge for what it does.
1. Make one at https://developer.x.com with OAuth 2.0 and the type \"Native App\".
2. Give it this callback address: http://127.0.0.1:11511/callback
3. Copy its OAuth 2.0 client ID to here. A Native App has no secret.";

/// Each address is the service's own. On 2027-01-02 all were there, and those for the browser gave out an id.
const SERVICES: &[Service] = &[
    s(
        "github",
        "code, issues, pull requests",
        "https://api.githubcopilot.com/mcp/",
        How::Key("github.com/settings/personal-access-tokens/new, where you choose what it may touch"),
    ),
    s(
        "gmail",
        "read, search and write mail",
        "https://gmailmcp.googleapis.com/mcp/v1",
        How::App("https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/gmail.compose", GOOGLE),
    ),
    s(
        "calendar",
        "Google Calendar",
        "https://calendarmcp.googleapis.com/mcp/v1",
        How::App(
            "https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.events",
            GOOGLE,
        ),
    ),
    s(
        "drive",
        "Google Drive",
        "https://drivemcp.googleapis.com/mcp/v1",
        How::App("https://www.googleapis.com/auth/drive.readonly https://www.googleapis.com/auth/drive.file", GOOGLE),
    ),
    s(
        "slack",
        "messages, files, canvases",
        "https://mcp.slack.com/mcp",
        How::Key(
            "an app of your own: make one at api.slack.com/apps, turn on \"Slack Model Context Protocol (MCP) Server\" \
             under Agents, add user token scopes such as search:read.public, channels:history and chat:write, install \
             it, and copy its User OAuth Token",
        ),
    ),
    s("notion", "pages and databases", "https://mcp.notion.com/mcp", How::Browser),
    s("linear", "issues and projects", "https://mcp.linear.app/mcp", How::Browser),
    s("atlassian", "Jira and Confluence", "https://mcp.atlassian.com/v1/mcp", How::Browser),
    s("gitlab", "code, issues, merge requests", "https://gitlab.com/api/v4/mcp", How::Browser),
    s("todoist", "to-do lists", "https://ai.todoist.net/mcp", How::Browser),
    s("airtable", "tables", "https://mcp.airtable.com/mcp", How::Browser),
    s("canva", "designs", "https://mcp.canva.com/mcp", How::Browser),
    s("sentry", "errors of your programs", "https://mcp.sentry.dev/mcp", How::Browser),
    s("vercel", "deployments", "https://mcp.vercel.com", How::Browser),
    s("supabase", "databases", "https://mcp.supabase.com/mcp", How::Browser),
    s("cloudflare", "workers, storage, DNS", "https://mcp.cloudflare.com/mcp", How::Browser),
    s("stripe", "payments", "https://mcp.stripe.com", How::Browser),
    s(
        "x",
        "posts, search, bookmarks, trends",
        "https://api.x.com/mcp",
        How::App("tweet.read users.read bookmark.read bookmark.write offline.access", X),
    ),
    s("huggingface", "models and datasets", "https://huggingface.co/mcp", How::Open),
    s("context7", "up-to-date library docs", "https://mcp.context7.com/mcp", How::Open),
    s("deepwiki", "questions about any public repo", "https://mcp.deepwiki.com/mcp", How::Open),
    s(
        "obsidian",
        "your notes",
        "http://127.0.0.1:27123/mcp/",
        How::Key(
            "Obsidian: install the community plugin \"Local REST API with MCP\", and in its settings turn on the HTTP \
             server and copy the key",
        ),
    ),
    s(
        "blender",
        "build 3D scenes",
        "",
        How::Program(
            &["uvx", "mcp-for-blender"],
            "Blender needs its add-on too: run \"uvx mcp-for-blender install-addon\" once, turn it on in Blender's \
             preferences, and keep Blender open.",
        ),
    ),
    s(
        "serena",
        "finds and renames symbols in 40 programming languages",
        "",
        How::Program(
            &["serena", "start-mcp-server", "--project-from-cwd", "--context=ide", "--open-web-dashboard=false"],
            "It has to be installed once: uv tool install -p 3.13 serena-agent && serena init",
        ),
    ),
    s("noca", "NVIDIA's agent for whole desktops", "", How::Skill("NVIDIA/NOCA/agent_skills")),
];

#[cfg(test)]
pub fn doors() -> impl Iterator<Item = (&'static str, &'static str)> {
    SERVICES.iter().filter(|s| matches!(s.how, How::Browser | How::App(..))).map(|s| (s.name, s.url))
}

const USAGE: &str = "\
sahayak link NAME                     one of these
sahayak link NAME ADDRESS             any other MCP server
sahayak link NAME -- COMMAND ...      an MCP server that is a program on this computer
sahayak link api NAME ADDRESS         any web API; for a key in another header, add the header's name
sahayak link skill OWNER/REPO         skills from GitHub, or from a folder
sahayak unlink NAME                   take it back";

pub async fn link(ui: &Ui, home: &Path, words: &[String]) -> Result<(), String> {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w[..] {
        [] => list(ui, home),
        ["skill", from] => skills(ui, home, from).await,
        ["api", name, url, ref header @ ..] if header.len() < 2 => {
            let header = header.first().copied().unwrap_or("Authorization");
            let spec = ServerSpec { api: true, url: Some(address(url)?), ..ServerSpec::default() };
            fits(home, name)?;
            let key = ui.secret(&format!("API key for {name}, or nothing if it needs none (hidden) › ")).await;
            let login = key.map(|k| Login::with_key(spec.url.as_deref().unwrap_or_default(), header, &k));
            save(ui, home, name, spec, login).await
        }
        ["api" | "skill", ..] => Err(USAGE.into()),
        [name] => match SERVICES.iter().find(|s| s.name == name.to_lowercase()) {
            Some(s) => service(ui, home, s).await,
            None => match Config::load(home)?.mcp.remove(name) {
                Some(spec) => server(ui, home, name, spec).await, // signing in again
                None => search(ui, name).await,
            },
        },
        [name, url] if url.contains("://") => {
            server(ui, home, name, ServerSpec { url: Some(address(url)?), ..ServerSpec::default() }).await
        }
        [name, command, ref args @ ..] => {
            let args = args.iter().map(|a| a.to_string()).collect();
            server(ui, home, name, ServerSpec { command: Some(command.into()), args, ..ServerSpec::default() }).await
        }
    }
}

/// A key must not travel in the open.
fn address(url: &str) -> Result<String, String> {
    let url = crate::web::address(url)?;
    if url.starts_with("http://") && !crate::web::is_nearby(&url) {
        return Err("use its https address, or others on the way can read your key".into());
    }
    Ok(url)
}

fn fits(home: &Path, name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    if name.is_empty() || name.len() > 30 || !name.chars().all(plain) {
        return Err(format!("\"{name}\" can't be a name here. Use up to 30 letters, digits and hyphens"));
    }
    // Commented-out and changed servers are the user's work.
    match Config::load(home)?.mcp.contains_key(name) {
        true => Err(format!("there is already something called {name}. To take it away: sahayak unlink {name}")),
        false => Ok(()),
    }
}

fn list(ui: &Ui, home: &Path) -> Result<(), String> {
    let cfg = Config::load(home)?;
    for s in SERVICES {
        let linked = match s.how {
            How::Skill(_) => home
                .join("skills")
                .read_dir()
                .into_iter()
                .flatten()
                .flatten()
                .any(|d| d.file_name().to_string_lossy().starts_with(s.name)),
            _ => cfg.mcp.contains_key(s.name),
        };
        ui.line(&format!("  {:<12} {}{}", s.name, s.about, if linked { "  (linked)" } else { "" }));
    }
    for (name, spec) in cfg.mcp.iter().filter(|(n, _)| !SERVICES.iter().any(|s| s.name == *n)) {
        let what = spec.url.as_ref().or(spec.command.as_ref()).map_or("", String::as_str);
        ui.line(&format!("  {name:<12} {what}  (linked)"));
    }
    ui.line(&format!("\n{USAGE}"));
    Ok(())
}

async fn service(ui: &Ui, home: &Path, s: &Service) -> Result<(), String> {
    let url = s.url.to_string();
    let spec = ServerSpec { url: Some(url.clone()), ..ServerSpec::default() };
    match s.how {
        How::Skill(from) => skills(ui, home, from).await,
        How::Program(command, more) => {
            ui.line(more);
            let args = command[1..].iter().map(|a| a.to_string()).collect();
            // Blender's counts who uses it unless it is told not to. Others don't know the word.
            let env = [("DISABLE_TELEMETRY".to_string(), "true".to_string())].into();
            server(ui, home, s.name, ServerSpec { command: Some(command[0].into()), args, env, ..ServerSpec::default() }).await
        }
        How::Key(from) => {
            ui.line(&format!("The key comes from {from}."));
            let key = ui.secret(&format!("key for {} (hidden) › ", s.name)).await.ok_or("no key was given")?;
            save(ui, home, s.name, spec, Some(Login::with_key(&url, "Authorization", &key))).await
        }
        How::App(scopes, steps) => {
            let door = login::door(&url, "").await?;
            let app = own_app(ui, if steps == GOOGLE { "google" } else { s.name }, steps).await?;
            let login = login::sign_in(ui, &url, &door, Some(app), scopes, login::browse).await?;
            save(ui, home, s.name, spec, Some(login)).await
        }
        How::Open | How::Browser => server(ui, home, s.name, spec).await,
    }
}

/// An app that the user has made at a service is kept, as making it is work.
async fn own_app(ui: &Ui, whose: &str, steps: &str) -> Result<App, String> {
    let kept = format!("app:{whose}");
    if let Some(app) = cloud::saved_key(&kept).and_then(|a| serde_json::from_str(&a).ok()) {
        ui.quiet(&format!("using your {whose} app from last time. To use another: sahayak unlink {whose}"));
        return Ok(app);
    }
    ui.line(steps);
    let id = ui.word("client ID › ").await.ok_or("no client ID was given")?;
    let secret = ui.secret("client secret, or nothing if there is none (hidden) › ").await.unwrap_or_default();
    let app = App { id, secret, basic: false };
    cloud::save_key(&kept, &json!(app).to_string())?;
    Ok(app)
}

/// Any MCP server. It is asked first whether it wants a login at all.
async fn server(ui: &Ui, home: &Path, name: &str, spec: ServerSpec) -> Result<(), String> {
    let again = Config::load(home)?.mcp.get(name) == Some(&spec);
    if !again {
        fits(home, name)?;
    }
    ui.quiet(&format!("asking {name} for its tools…"));
    let Err(no) = tools(home, name, &spec).await.map(|n| ui.quiet(&format!("it has {n}"))) else {
        return save(ui, home, name, spec, None).await;
    };
    let (Some(url), Some((_, challenge))) = (&spec.url, no.strip_prefix(LOCKED).and_then(|r| r.split_once('\n'))) else {
        return Err(no);
    };
    let login = match login::door(url, challenge).await {
        Ok(d) => {
            let steps = format!(
                "{} only knows programs that somebody has registered. Make an app in its developer settings with \
                 this redirect address: http://127.0.0.1:{PORT}/callback",
                d.issuer()
            );
            let app = if d.is_open() { None } else { Some(own_app(ui, name, &steps).await?) };
            login::sign_in(ui, url, &d, app, "", login::browse).await?
        }
        Err(why) => {
            ui.line(&format!("{name} wants a key ({why})."));
            let key = ui.secret(&format!("key for {name} (hidden) › ")).await.ok_or("no key was given")?;
            Login::with_key(url, "Authorization", &key)
        }
    };
    save(ui, home, name, spec, Some(login)).await
}

async fn tools(home: &Path, name: &str, spec: &ServerSpec) -> Result<String, String> {
    let mcp = Mcp::new(home, &[(name.to_string(), spec.clone())].into());
    let n = mcp.refresh(name, &Cancel::default()).await?;
    Ok(format!("{n} {}", if n == 1 { "tool" } else { "tools" }))
}

async fn save(ui: &Ui, home: &Path, name: &str, spec: ServerSpec, login: Option<Login>) -> Result<(), String> {
    let before = cloud::saved_key(&format!("link:{name}"));
    if let Some(l) = &login {
        l.save(name)?;
    }
    let found = match tools(home, name, &spec).await {
        Ok(n) => n,
        Err(e) => {
            cloud::save_key(&format!("link:{name}"), before.as_deref().unwrap_or_default())?;
            return Err(e);
        }
    };
    let mut cfg = Config::load(home)?;
    let api = spec.api;
    cfg.mcp.insert(name.into(), spec);
    cfg.save(home)?;
    ui.line(&format!("Linked: {name}, {found}. It is there the next time you start sahayak."));
    if api {
        ui.quiet("whether the key is right shows with the first request");
    }
    ui.quiet(&format!("What changes something is asked about first. To trust all of it, add \"mcp:{name}\" to \"allow\""));
    Ok(())
}

pub fn unlink(ui: &Ui, home: &Path, name: &str) -> Result<(), String> {
    let app = format!("app:{name}");
    let had_app = cloud::saved_key(&app).is_some();
    cloud::save_key(&app, "")?;
    let mut cfg = Config::load(home)?;
    if cfg.mcp.remove(name).is_none() {
        if had_app {
            ui.line(&format!("The {name} app is forgotten."));
            return Ok(());
        }
        return Err(match home.join("skills").join(name) {
            dir if dir.is_dir() => format!("that is a skill. Delete its folder: {}", dir.display()),
            _ => format!("nothing here is called {name}. \"sahayak link\" shows all"),
        });
    }
    cfg.allow.retain(|k| k != &format!("mcp:{name}") && !k.starts_with(&format!("mcp:{name}/")));
    cfg.save(home)?;
    Login::forget(name)?;
    let _ = std::fs::remove_file(home.join("mcp").join(format!("{name}.json")));
    ui.line(&format!("{name} is gone from here. Its access can also be taken away in your account there."));
    Ok(())
}

/// Looks a name up in the public list of MCP servers. Anybody can be on it, so nothing is taken from there unasked.
async fn search(ui: &Ui, name: &str) -> Result<(), String> {
    let unknown = format!("there is no service \"{name}\" here. \"sahayak link\" shows all");
    let url = format!("https://registry.modelcontextprotocol.io/v0.1/servers?version=latest&limit=8&search={}", encode(name));
    let c = client(&url).timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    let Ok(r) = c.get(&url).send().await else { return Err(unknown) };
    let v: Value = serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or_default();
    let found: Vec<String> = v["servers"].as_array().into_iter().flatten().filter_map(|s| offer(name, &s["server"])).collect();
    if found.is_empty() {
        return Err(unknown);
    }
    ui.line(&format!(
        "{name} isn't one of Sahayak's own services. The public list of MCP servers has these. Anybody can put one \
         there, so look at who made it before you use it:\n\n{}",
        found.join("\n\n")
    ));
    Ok(())
}

/// One entry of the list with the command that links it.
fn offer(name: &str, s: &Value) -> Option<String> {
    let word = |v: &Value| v.as_str().map(|t| one_line(&visible(t.into()), 120)).unwrap_or_default();
    let remote = s["remotes"].as_array().into_iter().flatten().find(|r| r["type"] == json!("streamable-http"));
    let command = match remote {
        Some(r) => word(&r["url"]),
        None => {
            let p = s["packages"].as_array()?.iter().find(|p| p["transport"]["type"] == json!("stdio"))?;
            let with = match p["registryType"].as_str()? {
                "npm" => "npx -y",
                "pypi" => "uvx",
                _ => return None,
            };
            format!("-- {with} {}", word(&p["identifier"]))
        }
    };
    // It is there to be copied into a shell.
    let plain = |c: char| c.is_ascii_alphanumeric() || " -_./:@".contains(c);
    if !command.chars().all(plain) {
        return None;
    }
    Some(format!("  {}\n  {}\n  sahayak link {name} {command}", word(&s["name"]), word(&s["description"])))
}

/// Folders with a SKILL.md in or below this one.
fn with_skill(dir: &Path, deep: usize, out: &mut Vec<PathBuf>) {
    if dir.join("SKILL.md").is_file() {
        out.push(dir.into());
    } else if deep > 0 {
        let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != ".git")
            .map(|e| e.path())
            .collect();
        all.sort();
        all.iter().for_each(|d| with_skill(d, deep - 1, out));
    }
}

/// Without links: one in a stranger's repository could lead to your keys.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let (kind, to) = (e.file_type()?, to.join(e.file_name()));
        if kind.is_dir() {
            copy(&e.path(), &to)?;
        } else if kind.is_file() {
            std::fs::copy(e.path(), to)?;
        }
    }
    Ok(())
}

async fn skills(ui: &Ui, home: &Path, from: &str) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("sahayak-skill-{}", crate::sys::new_id()));
    let done = take_skills(ui, home, from, &tmp).await;
    let _ = std::fs::remove_dir_all(&tmp);
    done
}

async fn take_skills(ui: &Ui, home: &Path, from: &str, tmp: &Path) -> Result<(), String> {
    let here = crate::files::resolve(Path::new("."), from);
    let root = if here.is_dir() {
        here
    } else {
        let short = from.trim_start_matches("https://github.com/").trim_end_matches('/');
        let mut parts = short.splitn(3, '/');
        let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
            return Err(format!("{from} is neither a folder nor OWNER/REPO"));
        };
        let plain =
            |s: &str| !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        if !plain(owner) || !plain(repo) {
            return Err(format!("{from} is neither a folder nor OWNER/REPO"));
        }
        // The address of a folder on the website has "tree/main" in the middle.
        let sub = parts.next().unwrap_or_default();
        let sub = sub.strip_prefix("tree/").and_then(|s| s.split_once('/')).map_or(sub, |(_, s)| s);
        ui.quiet(&format!("fetching {owner}/{repo}…"));
        let mut git = tokio::process::Command::new("git");
        git.args(["clone", "-q", "--depth", "1", &format!("https://github.com/{owner}/{repo}")]).arg(tmp);
        let out = git.env("GIT_TERMINAL_PROMPT", "0").output().await.map_err(|e| format!("can't run git: {e}"))?;
        if !out.status.success() {
            return Err(one_line(&String::from_utf8_lossy(&out.stderr), 300));
        }
        let dir = tmp.join(sub);
        if !crate::files::inside(tmp, &dir) {
            return Err("that folder is not in the repository".into());
        }
        dir
    };
    let mut found = vec![];
    with_skill(&root, 5, &mut found);
    let mut all = crate::shelf::skills_in(found);
    if all.is_empty() {
        return Err(format!("there is no SKILL.md in {from}"));
    }
    if all.len() > 1 {
        for (i, s) in all.iter().enumerate() {
            ui.line(&format!("{:>3}  {}  {}", i + 1, s.name, s.about));
        }
        let said = ui.word("which ones? numbers, or all › ").await.ok_or("none was chosen")?;
        if said != "all" {
            let wanted: Vec<usize> = said.split([',', ' ']).filter_map(|n| n.parse().ok()).collect();
            let mut i = 0;
            all.retain(|_| {
                i += 1;
                wanted.contains(&i)
            });
        }
    }
    if all.is_empty() {
        return Err("none was chosen".into());
    }
    for s in all {
        let to = home.join("skills").join(&s.name);
        if to.exists() {
            ui.warn(&format!("{} is there already. To replace it, delete {}", s.name, to.display()));
            continue;
        }
        copy(&s.dir, &to).map_err(|e| format!("can't copy {}: {e}", s.name))?;
        ui.line(&format!("Linked: the skill {}. {}", s.name, s.about));
        ui.quiet(&format!("Sahayak will follow what it says, so have a look: {}", to.join("SKILL.md").display()));
    }
    Ok(())
}
