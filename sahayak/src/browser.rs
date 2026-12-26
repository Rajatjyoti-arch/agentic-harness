//! The agent's own browser: an installed Chromium, Chrome, Edge or Brave, driven over the
//! DevTools protocol. Pages come back as text with numbered links, buttons and fields, so a
//! small model without vision can use them.

use crate::config::BrowserCfg;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

pub struct Browser {
    child: Child,
    ws: WebSocketStream<TcpStream>,
    session: String,
    frame: String,
    /// A JavaScript world of our own. Pages share the document with it but can't touch its
    /// variables, so a page can't make "[3] Read more" point at its "Pay" button.
    world: Value,
    next: u64,
    /// Say yes when the page asks "are you sure?". Only after the user approved the click.
    sure: bool,
    asked: Vec<String>,
}

const NAMES: &[&str] = &[
    "chromium", "chromium-browser", "google-chrome-stable", "google-chrome", "brave", "brave-browser", "microsoft-edge-stable",
    "microsoft-edge", "vivaldi-stable", "chrome", "msedge",
];

pub fn installed(cfg: &BrowserCfg) -> Option<PathBuf> {
    if let Some(p) = &cfg.path {
        return crate::sys::which(p);
    }
    let windows = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|d| {
            ["Google/Chrome/Application/chrome.exe", "Microsoft/Edge/Application/msedge.exe"].map(|p| Path::new(&d).join(p))
        })
        .find(|p| p.is_file());
    NAMES.iter().find_map(|n| crate::sys::which(n)).or(windows)
}

impl Browser {
    pub async fn start(cfg: &BrowserCfg, profile: &Path) -> Result<Self, String> {
        let program = installed(cfg).ok_or("no browser found. Install Chromium (sudo pacman -S chromium) or set browser.path")?;
        std::fs::create_dir_all(profile).map_err(|e| e.to_string())?;
        let port_file = profile.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);
        let mut cmd = Command::new(program);
        cmd.arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-sync",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-dev-shm-usage",
                "--mute-audio",
                "--password-store=basic",
                "--window-size=1280,900",
                // One page at a time is all we need, and every extra process costs memory.
                "--renderer-process-limit=1",
                "--disable-features=Translate,MediaRouter,OptimizationHints",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if !cfg.show {
            cmd.args(["--headless=new", "--disable-gpu", "--blink-settings=imagesEnabled=false"]);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0); // Ctrl-C stops our task, not the browser
            // SAFETY: geteuid has no preconditions. Chromium refuses to sandbox itself as root.
            if unsafe { libc::geteuid() } == 0 {
                cmd.arg("--no-sandbox");
            }
        }
        crate::sys::ends_with_us(&mut cmd);
        let mut child = cmd.arg("about:blank").spawn().map_err(|e| format!("can't start the browser: {e}"))?;

        let mut address = None;
        for _ in 0..200 {
            if let Ok(t) = std::fs::read_to_string(&port_file)
                && let Some((port, path)) = t.trim().split_once('\n')
            {
                address = Some((port.trim().to_string(), path.trim().to_string()));
                break;
            }
            if let Ok(Some(_)) = child.try_wait() {
                return Err("the browser closed right away. Is its profile in use by another session?".into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (port, path) = address.ok_or("the browser did not start within 20 seconds")?;
        let tcp = TcpStream::connect(format!("127.0.0.1:{port}")).await.map_err(|e| e.to_string())?;
        let (ws, _) = client_async(format!("ws://127.0.0.1:{port}{path}"), tcp)
            .await
            .map_err(|e| format!("can't talk to the browser: {e}"))?;
        let mut b = Self {
            child,
            ws,
            session: String::new(),
            frame: String::new(),
            world: Value::Null,
            next: 0,
            sure: false,
            asked: Vec::new(),
        };
        let _ = b.send("Browser.setDownloadBehavior", json!({"behavior": "deny"})).await;
        let t = b.send("Target.createTarget", json!({"url": "about:blank"})).await?;
        b.frame = t["targetId"].as_str().unwrap_or_default().to_string();
        let s = b.send("Target.attachToTarget", json!({"targetId": b.frame, "flatten": true})).await?;
        b.session = s["sessionId"].as_str().unwrap_or_default().to_string();
        b.send("Page.enable", json!({})).await?;
        // A new tab would be invisible to us, so links and scripts stay in this one.
        b.send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": "window.open = u => { if (u) location.href = u; return null; };"}),
        )
        .await?;
        Ok(b)
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        let mut m = json!({"id": id, "method": method, "params": params});
        if !self.session.is_empty() {
            m["sessionId"] = json!(self.session);
        }
        let gone = |_| "the browser was closed".to_string();
        self.ws.send(Message::text(m.to_string())).await.map_err(gone)?;
        let limit = tokio::time::sleep(Duration::from_secs(45));
        tokio::pin!(limit);
        loop {
            let got = tokio::select! {
                got = self.ws.next() => got,
                () = &mut limit => return Err("the page is not responding".into()),
            };
            let text = match got {
                Some(Ok(Message::Text(t))) => t,
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Err("the browser was closed".into()),
            };
            let v: Value = serde_json::from_str(&text).unwrap_or_default();
            if v["id"] == json!(id) {
                return match v["error"]["message"].as_str() {
                    Some(e) => Err(e.to_string()),
                    None => Ok(v["result"].clone()),
                };
            }
            if v["method"] == json!("Page.javascriptDialogOpening") {
                // Unanswered, a dialog blocks the page and this call for ever.
                let p = &v["params"];
                let kind = p["type"].as_str().unwrap_or("");
                let yes = self.sure || matches!(kind, "alert" | "beforeunload");
                self.asked.push(format!(
                    "The page showed a message: \"{}\" (answered {})",
                    p["message"].as_str().unwrap_or(""),
                    if yes { "OK" } else { "Cancel" }
                ));
                self.next += 1;
                let reply = json!({"id": self.next, "sessionId": self.session,
                    "method": "Page.handleJavaScriptDialog", "params": {"accept": yes}});
                self.ws.send(Message::text(reply.to_string())).await.map_err(gone)?;
            }
        }
    }

    async fn eval(&mut self, js: &str) -> Result<Value, String> {
        let r = self.send("Runtime.evaluate", json!({"expression": js, "contextId": self.world, "returnByValue": true})).await?;
        if let Some(e) = r["exceptionDetails"]["text"].as_str() {
            return Err(e.to_string());
        }
        Ok(r["result"]["value"].clone())
    }

    /// Waits until the page has loaded and its text has stopped changing.
    async fn settle(&mut self) {
        let mut last = -1;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let w = json!({"frameId": self.frame, "worldName": "sahayak"});
            if let Ok(r) = self.send("Page.createIsolatedWorld", w).await {
                self.world = r["executionContextId"].clone();
            }
            let size = self
                .eval("document.readyState === 'complete' && document.body ? document.body.innerText.length : -1")
                .await
                .ok()
                .and_then(|v| v.as_i64())
                .unwrap_or(-1);
            if size >= 0 && size == last {
                return;
            }
            last = size;
        }
    }

    /// What an element is, in words: "button: Pay now". Without a number, the one that has the
    /// focus. Used to ask before risky clicks.
    pub async fn describe(&mut self, target: &str) -> Option<String> {
        let n = number(target).map_or_else(|| "els.indexOf(document.activeElement) + 1".into(), |n| n.to_string());
        let v = self.eval(&format!("globalThis.say ? say({n}) : null")).await.ok()?;
        v.as_str().map(str::to_string)
    }

    pub async fn act(&mut self, what: &str, target: &str, text: &str, sure: bool) -> Result<String, String> {
        self.sure = sure;
        self.asked.clear();
        let missing = || format!("there is no element {target} on this page. Use read to see the numbers.");
        match what {
            "open" => {
                let url = crate::web::address(target)?;
                let r = self.send("Page.navigate", json!({"url": url})).await?;
                if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
                    return Err(format!("can't open {url}: {e}"));
                }
            }
            "click" => {
                let n = number(target).ok_or_else(missing)?;
                let at = self.eval(&format!("aim({n})")).await.unwrap_or_default();
                let (Some(x), Some(y)) = (at["x"].as_f64(), at["y"].as_f64()) else {
                    return Err(missing());
                };
                if at["covered"] == json!(true) {
                    self.eval(&format!("els[{n} - 1].click()")).await?;
                } else {
                    for kind in ["mousePressed", "mouseReleased"] {
                        let p = json!({"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1});
                        self.send("Input.dispatchMouseEvent", p).await?;
                    }
                }
            }
            "type" => {
                let n = number(target).ok_or_else(missing)?;
                let quoted = json!(text).to_string();
                match self.eval(&format!("fill({n}, {quoted})")).await?.as_str() {
                    Some("typing") => {
                        self.send("Input.insertText", json!({"text": text.trim_end_matches('\n')})).await?;
                        if text.ends_with('\n') {
                            self.enter().await?;
                        }
                    }
                    Some("done") => {}
                    Some(why) => return Err(why.to_string()),
                    None => return Err(missing()),
                }
            }
            "enter" => self.enter().await?,
            "back" => {
                self.eval("history.back()").await?;
            }
            "read" => {}
            other => return Err(format!("the browser can't \"{other}\". Use open, click, type, enter, back or read.")),
        }
        self.settle().await;
        let page = self.eval(SNAPSHOT).await?;
        let mut out = format!(
            "{}\n{}\n\n{}",
            page["title"].as_str().unwrap_or("(no title)"),
            page["url"].as_str().unwrap_or(""),
            page["text"].as_str().unwrap_or("(empty page)")
        );
        for a in std::mem::take(&mut self.asked) {
            out.push('\n');
            out.push_str(&a);
        }
        Ok(out)
    }

    async fn enter(&mut self) -> Result<(), String> {
        for kind in ["keyDown", "keyUp"] {
            let p = json!({"type": kind, "key": "Enter", "code": "Enter", "text": "\r", "windowsVirtualKeyCode": 13});
            self.send("Input.dispatchKeyEvent", p).await?;
        }
        Ok(())
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Closes it properly, so that logins are saved in its profile.
    pub async fn close(mut self) {
        self.session.clear();
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            let _ = self.send("Browser.close", json!({})).await;
            let _ = self.child.wait().await;
        })
        .await;
    }
}

fn number(s: &str) -> Option<usize> {
    let d: String = s.chars().filter(char::is_ascii_digit).collect();
    d.parse().ok().filter(|n| *n > 0)
}

/// Runs in our own world. Numbers everything that can be used and returns the page as text.
const SNAPSHOT: &str = r#"(() => {
  globalThis.els = [];
  const clean = t => (t || '').replace(/\s+/g, ' ').trim();
  const usable = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=option],[role=switch],[contenteditable=true],[onclick]';
  const name = e => clean(e.getAttribute('aria-label') || (e.labels && e.labels[0] && e.labels[0].innerText) ||
    e.placeholder || e.innerText || (/^(submit|button|reset)$/.test(e.type) ? e.value : '') || e.title ||
    (e.querySelector && e.querySelector('img[alt]') || {}).alt || e.name || '').slice(0, 90);
  const kind = e => {
    const t = e.tagName, r = e.getAttribute('role');
    if (t === 'A') return 'link';
    if (t === 'SELECT') return 'choice';
    if (t === 'TEXTAREA' || e.isContentEditable) return 'text field';
    if (t === 'INPUT') {
      if (/^(submit|button|reset|image)$/.test(e.type)) return 'button';
      if (/^(checkbox|radio)$/.test(e.type)) return e.type;
      return (e.type === 'password' ? 'password' : e.type === 'file' ? 'file' : 'text') + ' field';
    }
    return r || 'button';
  };
  globalThis.say = n => { const e = els[n - 1]; return e && e.isConnected ? kind(e) + ': ' + name(e) : null; };
  const state = e => {
    if (/^(checkbox|radio)$/.test(e.type)) return e.checked ? ', on' : ', off';
    if (e.tagName === 'SELECT') return ' = ' + clean((e.selectedOptions[0] || {}).text) + ' (options: ' +
      [...e.options].slice(0, 30).map(o => clean(o.text)).join(', ') + ')';
    if (e.type === 'password') return e.value ? ' = (filled in)' : '';
    return /field/.test(kind(e)) && e.value ? ' = ' + clean(e.value).slice(0, 80) : '';
  };
  globalThis.aim = n => {
    const e = els[n - 1];
    if (!e || !e.isConnected) return null;
    e.scrollIntoView({ block: 'center', inline: 'center' });
    if (e.target) e.target = '_self';
    const r = e.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
    const top = e.ownerDocument === document ? document.elementFromPoint(x, y) : null;
    return { x, y, covered: !top || !(e.contains(top) || top.contains(e)) };
  };
  globalThis.fill = (n, text) => {
    const e = els[n - 1];
    if (!e || !e.isConnected) return null;
    if (e.tagName === 'SELECT') {
      const want = text.trim().toLowerCase();
      const o = [...e.options].find(o => clean(o.text).toLowerCase() === want) ||
                [...e.options].find(o => clean(o.text).toLowerCase().includes(want));
      if (!o) return 'there is no option "' + text + '"';
      e.value = o.value;
      e.dispatchEvent(new Event('input', { bubbles: true }));
      e.dispatchEvent(new Event('change', { bubbles: true }));
      return 'done';
    }
    if (!/field/.test(kind(e))) return 'element ' + n + ' is a ' + kind(e) + ', so nothing can be typed there';
    if (e.type === 'file') return 'files can\'t be uploaded';
    e.scrollIntoView({ block: 'center' });
    e.focus();
    if (e.select) e.select(); else getSelection().selectAllChildren(e);
    return 'typing';
  };
  const lines = [''];
  const add = t => { const l = lines.length - 1; lines[l] += (lines[l] && !/[\s([]$/.test(lines[l]) ? ' ' : '') + t; };
  const br = () => { if (lines[lines.length - 1]) lines.push(''); };
  const walk = node => {
    for (const c of node.childNodes) {
      if (c.nodeType === 3) { const t = clean(c.data); if (t) add(t); continue; }
      if (c.nodeType !== 1 || /^(script|style|noscript|template|svg|head)$/i.test(c.tagName)) continue;
      const s = getComputedStyle(c);
      if (s.display === 'none' || s.visibility === 'hidden') continue;
      const block = !/^(inline|contents)/.test(s.display);
      if (block) br();
      if (c.tagName === 'IFRAME') {
        try { if (c.contentDocument && c.contentDocument.body) walk(c.contentDocument.body); } catch (e) {}
      } else if (c.matches(usable)) {
        els.push(c);
        add('[' + els.length + ' ' + kind(c) + ': ' + name(c) + state(c) + ']');
      } else {
        if (c.tagName === 'IMG' && clean(c.alt).length > 3) add('(image: ' + clean(c.alt) + ')');
        walk(c.shadowRoot || c);
      }
      if (block) br(); else if (/^T[DH]$/.test(c.tagName)) add('|');
    }
  };
  if (document.body) walk(document.body);
  return { title: clean(document.title), url: location.href, text: lines.filter(Boolean).join('\n') };
})()"#;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PAGE: &str = r#"<!doctype html><title>Shop</title><body>
      <h1>Kettles</h1><p>Blue kettle: <b>₹1,299</b></p><p style="display:none">secret</p>
      <a href="/next" target="_blank">More</a>
      <form onsubmit="document.title='sent '+q.value+' '+c.value;return false">
        <label>Search <input name="q"></label>
        <select name="c"><option value="in">India</option><option value="np">Nepal</option></select>
        <input type="password" name="p"><button>Go</button></form>
      <button onclick="if(confirm('Really delete?'))document.title='deleted'">Delete all</button>
      <script>window.els=[document.body];setTimeout(()=>{document.querySelector('h1').textContent='Kettles today'},300)</script>"#;

    async fn site() -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let mut b = [0u8; 4096];
                    let n = s.read(&mut b).await.unwrap_or(0);
                    let next = b[..n].starts_with(b"GET /next");
                    let body = if next { "<title>Next</title><p>Second page</p>" } else { PAGE };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                });
            }
        });
        at
    }

    /// Finds the number in front of an element: "[3 button: Go]" -> "3".
    fn nr(page: &str, what: &str) -> String {
        let i = page.find(what).unwrap_or_else(|| panic!("no {what} in {page}"));
        number(&page[page[..i].rfind('[').unwrap()..i]).unwrap().to_string()
    }

    #[tokio::test]
    async fn uses_a_real_page() {
        let cfg =
            BrowserCfg { path: Some("/opt/pw-browsers/chromium".into()).filter(|p: &String| Path::new(p).exists()), show: false };
        if installed(&cfg).is_none() {
            eprintln!("skipped: no browser installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("sahayak-br-{}", crate::sys::new_id()));
        let url = site().await;
        let mut b = Browser::start(&cfg, &dir).await.unwrap();
        let p = b.act("open", &url, "", false).await.unwrap();
        assert!(p.contains("Kettles today"), "waits for scripts: {p}");
        assert!(p.contains("₹1,299") && !p.contains("secret"), "{p}");
        assert_eq!(b.describe(&nr(&p, "Delete all")).await.as_deref(), Some("button: Delete all"));

        b.act("type", &nr(&p, "text field: Search"), "tea pot", false).await.unwrap();
        assert_eq!(b.describe("").await.as_deref(), Some("text field: Search"), "it has the focus now");
        b.act("type", &nr(&p, "choice"), "nepal", false).await.unwrap();
        let p = b.act("click", &nr(&p, "button: Go"), "", false).await.unwrap();
        assert!(p.starts_with("sent tea pot np"), "{p}");

        let p = b.act("click", &nr(&p, "Delete all"), "", false).await.unwrap();
        assert!(p.contains("Really delete?") && p.contains("answered Cancel") && !p.starts_with("deleted"), "{p}");
        let p = b.act("click", &nr(&p, "Delete all"), "", true).await.unwrap();
        assert!(p.starts_with("deleted"), "{p}");

        let p = b.act("click", &nr(&p, "link: More"), "", false).await.unwrap();
        assert!(p.contains("Second page"), "a new-tab link opens here: {p}");
        assert!(b.act("back", "", "", false).await.unwrap().contains("Kettles"));
        assert!(b.act("click", "99", "", false).await.unwrap_err().contains("no element 99"));
        assert!(b.act("open", "file:///etc/passwd", "", false).await.is_err());
        assert!(b.act("open", "http://127.0.0.1:1/", "", false).await.unwrap_err().contains("can't open"));
        b.close().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
