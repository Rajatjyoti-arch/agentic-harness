//! Signing in to a service for its MCP server: a key, or OAuth in the browser as the MCP
//! specification of 2026-07-28 describes it. Each login is bound to the one address it was made for.

use crate::cloud;
use crate::config::ServerSpec;
use crate::ui::Ui;
use crate::web::{client, encode, host, is_nearby};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::net::TcpListener;

/// An app that somebody registers by hand needs an address that stays the same.
pub const PORT: u16 = 11511;
/// It takes any port on this computer from a desktop app.
const GOOGLE: &str = "accounts.google.com";
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Login {
    /// Nothing else ever gets to see it, whatever the settings say later.
    url: String,
    header: String,
    value: String,
    /// In seconds since 1970, or 0 if the service didn't say.
    #[serde(default)]
    until: u64,
    #[serde(default)]
    renew: Option<Renew>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Renew {
    at: String,
    app: App,
    token: String,
    resource: String,
}

/// What a service knows this program as.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    pub secret: String,
    /// The secret goes into a header and not into the form.
    pub basic: bool,
}

fn place(name: &str) -> String {
    format!("link:{name}")
}

fn now() -> u64 {
    crate::sys::unix_ms() / 1000
}

impl Login {
    /// `header` is "Authorization", or whatever the service calls it.
    pub fn with_key(url: &str, header: &str, key: &str) -> Self {
        // Some want another word than Bearer, such as Discord: "Bot abc". Then it is typed with the key.
        let bare = header.eq_ignore_ascii_case("authorization") && !key.contains(' ');
        let value = if bare { format!("Bearer {key}") } else { key.into() };
        Self { url: url.into(), header: header.into(), value, ..Self::default() }
    }

    pub fn load(name: &str, spec: &ServerSpec) -> Option<Self> {
        let l: Self = serde_json::from_str(&cloud::saved_key(&place(name))?).ok()?;
        (Some(&l.url) == spec.url.as_ref()).then_some(l)
    }

    pub fn save(&self, name: &str) -> Result<(), String> {
        cloud::save_key(&place(name), &json!(self).to_string())
    }

    pub fn forget(name: &str) -> Result<(), String> {
        cloud::save_key(&place(name), "")
    }

    pub fn sign(&self, r: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        r.header(&self.header, &self.value)
    }

    pub fn is_old(&self) -> bool {
        self.renew.is_some() && self.until > 0 && self.until < now() + 60
    }

    /// Gets a new one if that is possible without the user.
    pub async fn renewed(&self, name: &str, spec: &ServerSpec) -> Option<Self> {
        // Another window may have done it. A renewal often works only once.
        if let Some(l) = Self::load(name, spec).filter(|l| l != self && !l.is_old()) {
            return Some(l);
        }
        let r = self.renew.as_ref()?;
        let form = [("grant_type", "refresh_token"), ("refresh_token", &r.token), ("resource", &r.resource)];
        let got = token(&r.at, &r.app, &form).await.ok()?;
        let l = Self::from_answer(&self.url, &got, Renew { token: r.token.clone(), ..r.clone() }).ok()?;
        l.save(name).ok()?;
        Some(l)
    }

    fn from_answer(url: &str, got: &Value, mut renew: Renew) -> Result<Self, String> {
        let access = got["access_token"].as_str().filter(|t| !t.is_empty()).ok_or("the service sent no token")?;
        if let Some(t) = got["refresh_token"].as_str() {
            renew.token = t.into();
        }
        Ok(Self {
            until: got["expires_in"].as_u64().map_or(0, |s| now() + s),
            renew: Some(renew).filter(|r| !r.token.is_empty()),
            ..Self::with_key(url, "Authorization", access)
        })
    }
}

/// What a server says about signing in.
#[derive(Debug, Default, PartialEq)]
pub struct Door {
    issuer: String,
    /// The service promises to name itself when it sends the browser back.
    names_itself: bool,
    page: String,
    token: String,
    register: Option<String>,
    resource: String,
    scope: String,
    /// The ways in which an app may show its secret.
    secrets: Vec<String>,
}

impl Door {
    /// It gives any program an id of its own.
    pub fn is_open(&self) -> bool {
        self.register.is_some()
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }
}

/// A website must not send us, or the browser, to a computer at home.
fn proper(to: &str, from: &str) -> bool {
    to.starts_with("https://") && !is_nearby(to) || to.starts_with("http") && is_nearby(from) && is_nearby(to)
}

async fn get(from: &str, url: &str) -> Option<Value> {
    if !proper(url, from) {
        return None;
    }
    let c = client(url).redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(20)).build().ok()?;
    let r = c.get(url).header("accept", "application/json").send().await.ok()?;
    serde_json::from_str(&r.text().await.ok()?).ok()
}

/// One value out of `Bearer resource_metadata="https://…", scope="a b"`.
fn told(challenge: &str, key: &str) -> Option<String> {
    let at = challenge.find(&format!("{key}="))?;
    let rest = &challenge[at + key.len() + 1..];
    Some(match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?.to_string(),
        None => rest.split([',', ' ']).next()?.to_string(),
    })
}

/// Where a well-known file can be: the path of the address goes behind it.
fn well_known(address: &str, file: &str) -> Option<[String; 2]> {
    let u = reqwest::Url::parse(address).ok()?;
    let origin = u.origin().ascii_serialization();
    Some([u.path().trim_end_matches('/'), ""].map(|path| format!("{origin}/.well-known/{file}{path}")))
}

fn words(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

/// Finds out how to sign in to a server. `challenge` is what it said when it refused us.
pub async fn door(url: &str, challenge: &str) -> Result<Door, String> {
    const CANT: &str = "it doesn't say how to sign in";
    let mut about = Value::Null;
    for at in told(challenge, "resource_metadata").into_iter().chain(well_known(url, "oauth-protected-resource").ok_or(CANT)?) {
        // It has to be about this server, or a stranger's token could be fetched with it.
        let same = |v: &Value| v["resource"].as_str().is_some_and(|r| covers(r, url));
        if let Some(v) = get(url, &at).await.filter(same) {
            about = v;
            break;
        }
    }
    // Servers from before mid-2025 are their own sign-in service and have no such file.
    let origin = reqwest::Url::parse(url).map_err(|e| e.to_string())?.origin().ascii_serialization();
    let issuer = about["authorization_servers"][0].as_str().unwrap_or(&origin).to_string();
    let mut places: Vec<String> =
        ["oauth-authorization-server", "openid-configuration"].iter().filter_map(|f| well_known(&issuer, f)).flatten().collect();
    places.push(format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/')));
    for at in places {
        let Some(v) = get(url, &at).await else { continue };
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        if s("issuer").trim_end_matches('/') != issuer.trim_end_matches('/') {
            continue;
        }
        let (page, token) = (s("authorization_endpoint"), s("token_endpoint"));
        if ![&page, &token].iter().all(|u| proper(u, url)) {
            continue;
        }
        if !words(&v["code_challenge_methods_supported"]).iter().any(|m| m == "S256") {
            return Err(format!("{issuer} can't protect a sign-in against being intercepted (PKCE)"));
        }
        let mut scope = told(challenge, "scope").unwrap_or_else(|| words(&about["scopes_supported"]).join(" "));
        if words(&v["scopes_supported"]).iter().any(|s| s == "offline_access") && !scope.contains("offline_access") {
            scope = format!("{scope} offline_access").trim().into();
        }
        return Ok(Door {
            issuer: s("issuer"),
            names_itself: v["authorization_response_iss_parameter_supported"] == json!(true),
            page,
            token,
            register: v["registration_endpoint"].as_str().filter(|u| proper(u, url)).map(str::to_string),
            resource: about["resource"].as_str().unwrap_or(url).to_string(),
            scope,
            secrets: words(&v["token_endpoint_auth_methods_supported"]),
        });
    }
    Err(CANT.into())
}

/// Whether what a server calls itself stands for this address.
fn covers(resource: &str, url: &str) -> bool {
    let (Ok(r), Ok(u)) = (reqwest::Url::parse(resource), reqwest::Url::parse(url)) else { return false };
    let (a, b) = (r.path().trim_end_matches('/'), u.path().trim_end_matches('/'));
    r.origin() == u.origin() && b.strip_prefix(a).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

async fn register(d: &Door, back: &str) -> Result<App, String> {
    let at = d.register.as_deref().ok_or("this service wants an app of your own")?;
    // shortcut: services that want a web page about this program instead (Client ID Metadata Documents) also take
    // this older way today. Publish such a page when one doesn't.
    let way = ["none", "client_secret_post"].into_iter().find(|w| d.secrets.iter().any(|s| s == w));
    let ask = json!({
        "client_name": "Sahayak",
        "redirect_uris": [back],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": way.unwrap_or("client_secret_basic"),
        "application_type": "native",
    });
    let r = sender(at)?.post(at).header("content-type", "application/json").body(ask.to_string());
    let v = answer(r).await?;
    let id = v["client_id"].as_str().ok_or("the service gave this program no id")?.to_string();
    let basic = v["token_endpoint_auth_method"].as_str().or(way).unwrap_or("client_secret_basic") == "client_secret_basic";
    Ok(App { id, secret: v["client_secret"].as_str().unwrap_or_default().into(), basic })
}

fn sender(url: &str) -> Result<reqwest::Client, String> {
    let c = client(url).redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30));
    c.build().map_err(|e| e.to_string())
}

async fn answer(r: reqwest::RequestBuilder) -> Result<Value, String> {
    let r = r.header("accept", "application/json").send().await.map_err(|e| e.without_url().to_string())?;
    let (status, text) = (r.status(), r.text().await.map_err(|e| e.without_url().to_string())?);
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    if status.is_success() && v["error"].is_null() {
        return Ok(v);
    }
    let why = ["error_description", "error", "message"].iter().find_map(|k| v[k].as_str()).unwrap_or(&text);
    Err(format!("the service refused ({}): {}", status.as_u16(), crate::text::one_line(&crate::text::visible(why.into()), 200)))
}

fn form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect::<Vec<_>>().join("&")
}

async fn token(at: &str, app: &App, fields: &[(&str, &str)]) -> Result<Value, String> {
    let mut fields = fields.to_vec();
    let mut r = sender(at)?.post(at).header("content-type", "application/x-www-form-urlencoded");
    if app.basic && !app.secret.is_empty() {
        r = r.basic_auth(encode(&app.id), Some(encode(&app.secret)));
    } else {
        fields.push(("client_id", &app.id));
        if !app.secret.is_empty() {
            fields.push(("client_secret", &app.secret));
        }
    }
    answer(r.body(form(&fields))).await
}

/// 43 letters nobody can guess. The standard library seeds its hash maps from the system's
/// source of randomness, which saves a dependency.
pub fn secret() -> String {
    use std::hash::{BuildHasher, RandomState};
    let mut h = Sha256::new();
    for n in 0..8 {
        h.update(RandomState::new().hash_one(n).to_le_bytes());
    }
    base64url(&h.finalize())
}

fn base64url(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let letters = |c: &[u8]| {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        (0..=c.len()).map(|i| ABC[(n >> (18 - 6 * i)) as usize & 63] as char).collect::<String>()
    };
    data.chunks(3).map(letters).collect()
}

/// What the browser brought back, or nothing if it isn't the answer to our question.
fn came_back(query: &str, state: &str, d: &Door) -> Option<Result<String, String>> {
    let u = reqwest::Url::parse(&format!("http://x/?{query}")).ok()?;
    let get = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    if get("state")? != state {
        return None;
    }
    // Someone else's answer must not reach this service, nor its words the user.
    let other = || Some(Err("the answer came from another service than the one that was asked".into()));
    match get("iss") {
        Some(iss) if iss != d.issuer => return other(),
        None if d.names_itself => return other(),
        _ => {}
    }
    Some(match (get("code"), get("error")) {
        (Some(code), None) => Ok(code),
        (_, why) => Err(format!(
            "the service said no: {}",
            crate::text::one_line(&crate::text::visible(get("error_description").or(why).unwrap_or_default()), 200)
        )),
    })
}

/// Waits for the browser, or for its last address to be pasted if it runs on another computer.
async fn wait(l: TcpListener, ui: &Ui, state: &str, d: &Door) -> Result<String, String> {
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel::<(String, Option<tokio::net::TcpStream>)>();
    if ui.has_keyboard() {
        let tell = tell.clone();
        // It can't be stopped, so nothing may be asked after this. The program ends soon.
        std::thread::spawn(move || {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                let query = line.trim().split_once('?').map_or("", |(_, q)| q).to_string();
                let _ = tell.send((query, None));
            }
        });
    }
    let listen = async {
        loop {
            let Ok((mut s, _)) = l.accept().await else { continue };
            let tell = tell.clone();
            // Browsers also open connections that they never use.
            tokio::spawn(async move {
                let Some(r) = crate::bench::request(&mut s).await else { return };
                if let Some(("/callback", query)) = r.path.split_once('?') {
                    let _ = tell.send((query.to_string(), Some(s)));
                }
            });
        }
    };
    let answered = async {
        while let Some((query, browser)) = told.recv().await {
            let Some(got) = came_back(&query, state, d) else {
                ui.warn("that isn't the address the browser ended at");
                continue;
            };
            if let Some(mut s) = browser {
                let say = if got.is_ok() { "Signed in. You can close this page." } else { "That didn't work. See the terminal." };
                crate::bench::respond(&mut s, "200 OK", "text/plain; charset=utf-8", say).await;
            }
            return got;
        }
        Err("nothing came back".into())
    };
    tokio::select! {
        r = answered => r,
        () = listen => unreachable!(),
        () = tokio::time::sleep(PATIENCE) => Err("nobody signed in within ten minutes".into()),
    }
}

pub fn browse(url: &str) {
    let (program, first): (&str, &[&str]) = match std::env::consts::OS {
        "macos" => ("open", &[]),
        "windows" => ("rundll32", &["url.dll,FileProtocolHandler"]),
        _ => ("xdg-open", &[]),
    };
    let quiet = std::process::Stdio::null;
    let _ = std::process::Command::new(program).args(first).arg(url).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn();
}

/// Signs in with the browser. Without an `app`, the service is asked for one.
pub async fn sign_in(ui: &Ui, url: &str, d: &Door, app: Option<App>, scope: &str, open: impl Fn(&str)) -> Result<Login, String> {
    let l = match TcpListener::bind(("127.0.0.1", PORT)).await {
        Ok(l) => l,
        Err(e) if app.is_some() && host(&d.issuer) != GOOGLE => {
            return Err(format!("port {PORT} is in use, and your app there knows no other ({e})"));
        }
        Err(_) => TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?,
    };
    let back = format!("http://127.0.0.1:{}/callback", l.local_addr().map_err(|e| e.to_string())?.port());
    let form_too = d.secrets.iter().any(|s| s == "client_secret_post");
    let app = match app {
        Some(a) => App { basic: !form_too, ..a },
        None => register(d, &back).await?,
    };
    let (state, proof) = (secret(), secret());
    let challenge = base64url(&Sha256::digest(&proof));
    let scope = if scope.is_empty() { &d.scope } else { scope };
    let mut fields = vec![
        ("response_type", "code"),
        ("client_id", &app.id),
        ("redirect_uri", &back),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("resource", &d.resource),
    ];
    if !scope.is_empty() {
        fields.push(("scope", scope));
    }
    if host(&d.issuer) == GOOGLE {
        // Google's own words for "so that it can be renewed".
        fields.extend([("access_type", "offline"), ("prompt", "consent")]);
    }
    let page = format!("{}{}{}", d.page, if d.page.contains('?') { '&' } else { '?' }, form(&fields));
    ui.line(&format!("Sign in at {} in your browser. If none opens, use this address:\n{page}", host(&d.page)));
    if ui.has_keyboard() {
        ui.quiet("If the browser is on another computer, paste the address here that it ends at.");
    }
    open(&page);
    let code = wait(l, ui, &state, d).await?;
    let fields = [
        ("grant_type", "authorization_code"),
        ("code", &*code),
        ("redirect_uri", &back),
        ("code_verifier", &proof),
        ("resource", &d.resource),
    ];
    let got = token(&d.token, &app, &fields).await?;
    Login::from_answer(url, &got, Renew { at: d.token.clone(), app, resource: d.resource.clone(), ..Renew::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn writes_what_the_standards_give_as_examples() {
        assert_eq!(base64url(b"fo"), "Zm8");
        // RFC 7636, appendix B
        let proof = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(base64url(&Sha256::digest(proof)), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(secret().len(), 43);
        assert_ne!(secret(), secret());
        let c = r#"Bearer error="x", resource_metadata="https://a.b/c", scope="read write""#;
        assert_eq!((told(c, "resource_metadata"), told(c, "scope")), (Some("https://a.b/c".into()), Some("read write".into())));
        assert!(covers("https://a.b", "https://a.b/mcp") && covers("https://a.b/mcp/", "https://a.b/mcp"));
        assert!(!covers("https://a.b/mc", "https://a.b/mcp") && !covers("https://evil.b", "https://a.b/mcp"));
        assert!(!proper("http://192.168.0.1/press", "https://a.b") && !proper("https://localhost/x", "https://a.b"));
    }

    #[test]
    fn believes_only_the_answer_to_its_own_question() {
        let d = Door { issuer: "https://a.b".into(), names_itself: true, ..Door::default() };
        assert_eq!(came_back("code=1&state=other&iss=https%3A%2F%2Fa.b", "s", &d), None);
        assert_eq!(came_back("code=1&state=s&iss=https%3A%2F%2Fa.b", "s", &d), Some(Ok("1".into())));
        assert!(came_back("code=1&state=s", "s", &d).unwrap().is_err(), "it promised to say who it is");
        let e = came_back("error=x&error_description=call+me&state=s&iss=https%3A%2F%2Fevil.b", "s", &d).unwrap();
        assert!(!e.unwrap_err().contains("call me"));
    }

    /// A service that lets people in, for one test. It notes what it was asked.
    async fn service(seen: Rc<RefCell<Vec<String>>>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let me = format!("http://{}", l.local_addr().unwrap());
        let at = me.clone();
        tokio::task::spawn_local(async move {
            let mut challenge = String::new();
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let Some(r) = crate::bench::request(&mut s).await else { continue };
                let body = String::from_utf8(r.body).unwrap();
                let u = reqwest::Url::parse(&format!("http://x{}", r.path)).unwrap();
                let form = reqwest::Url::parse(&format!("http://x/?{body}")).unwrap();
                let of = |u: &reqwest::Url, k: &str| u.query_pairs().find(|(n, _)| n == k).unwrap().1.into_owned();
                let (mut status, mut more) = ("200 OK", String::new());
                let say = match u.path() {
                    "/mcp" => {
                        let auth = r.headers.iter().find(|(k, _)| k == "authorization").map_or("", |(_, v)| v);
                        seen.borrow_mut().push(format!("mcp {auth}"));
                        let v: Value = serde_json::from_str(&body).unwrap();
                        if auth != "Bearer two" {
                            status = "401 Unauthorized";
                            more = format!("www-authenticate: Bearer resource_metadata=\"{at}/about\", scope=\"notes\"\r\n");
                            json!({})
                        } else {
                            json!({"id": v["id"], "result": {"tools": [{"name": "look"}]}})
                        }
                    }
                    "/about" => json!({"resource": format!("{at}/mcp"), "authorization_servers": [&at]}),
                    "/.well-known/oauth-authorization-server" => json!({
                        "issuer": &at, "authorization_endpoint": format!("{at}/page"), "token_endpoint": format!("{at}/token"),
                        "registration_endpoint": format!("{at}/register"), "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["none"],
                    }),
                    "/register" => json!({"client_id": "me", "token_endpoint_auth_method": "none"}),
                    "/page" => {
                        assert_eq!((of(&u, "scope"), of(&u, "client_id")), ("notes".into(), "me".into()));
                        assert_eq!(of(&u, "resource"), format!("{at}/mcp"));
                        challenge = of(&u, "code_challenge");
                        status = "302 Found";
                        more = format!("location: {}?code=c1&state={}\r\n", of(&u, "redirect_uri"), of(&u, "state"));
                        json!({})
                    }
                    "/token" if of(&form, "grant_type") == "refresh_token" => {
                        seen.borrow_mut().push(format!("renew {}", of(&form, "refresh_token")));
                        json!({"access_token": "two", "expires_in": 3600, "refresh_token": "r2"})
                    }
                    "/token" => {
                        assert_eq!(base64url(&Sha256::digest(of(&form, "code_verifier"))), challenge);
                        assert_eq!(of(&form, "code"), "c1");
                        json!({"access_token": "one", "expires_in": 3600, "refresh_token": "r1"})
                    }
                    _ => {
                        status = "404 Not Found";
                        json!({})
                    }
                };
                let say = say.to_string();
                let head = format!("HTTP/1.1 {status}\r\n{more}content-type: application/json\r\n");
                let all = format!("{head}content-length: {}\r\nconnection: close\r\n\r\n{say}", say.len());
                tokio::io::AsyncWriteExt::write_all(&mut s, all.as_bytes()).await.unwrap();
            }
        });
        me
    }

    #[tokio::test]
    async fn signs_in_with_the_browser_and_finds_the_way_by_itself() {
        let work = async {
            let url = service(Rc::default()).await + "/mcp";
            let about = url.replace("/mcp", "/about");
            let told = format!("Bearer resource_metadata=\"{about}\", scope=\"notes\"");
            let d = door(&url, &told).await.unwrap();
            assert!(d.is_open());
            // The browser: it opens the page and goes where that sends it.
            let open = |page: &str| {
                let page = page.to_string();
                tokio::task::spawn_local(async move { client(&page).build().unwrap().get(&page).send().await.unwrap() });
            };
            let l = sign_in(&Ui::new(false, false, None), &url, &d, None, "", open).await.unwrap();
            assert_eq!((&*l.value, &*l.url, l.is_old()), ("Bearer one", &*url, false));
            assert_eq!(l.renew.as_ref().unwrap().token, "r1");
            let spec = ServerSpec { url: Some("http://127.0.0.1/other".into()), ..ServerSpec::default() };
            assert_eq!(Login::load("no-such-link", &spec), None);
        };
        tokio::task::LocalSet::new().run_until(work).await;
    }

    #[tokio::test]
    #[ignore = "asks the real services"]
    async fn live_doors() {
        let all = crate::link::doors().map(async |(name, url)| (name, door(url, "").await));
        for (name, d) in futures_util::future::join_all(all).await {
            match d {
                Ok(d) => println!(
                    "{name:<12} open {:<5} {} | {} | {}",
                    d.is_open(),
                    d.issuer,
                    d.resource,
                    crate::text::one_line(&d.scope, 60)
                ),
                Err(e) => println!("{name:<12} FAILED {e}"),
            }
        }
    }
}
