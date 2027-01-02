//! Reads web pages without a browser. Most pages are only text, and a browser costs hundreds
//! of megabytes, so it is used only when a page really needs one.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

pub struct Page {
    pub url: String,
    pub text: String,
    /// How many links to other sites it has.
    pub links: usize,
    /// The page has scripts but almost no text, so it is probably drawn by them.
    pub needs_browser: bool,
}

const MAX_BYTES: usize = 3 * 1024 * 1024;

/// Completes an address and refuses anything that isn't a web page, such as file://.
pub fn address(s: &str) -> Result<String, String> {
    let s = s.trim().trim_matches(['"', '\'', '`', '<', '>']);
    let url = if s.contains("://") {
        s.to_string()
    } else if is_nearby(s) || host(s).parse::<Ipv4Addr>().is_ok() {
        format!("http://{s}")
    } else {
        format!("https://{s}")
    };
    if url.starts_with("http://") || url.starts_with("https://") {
        Ok(url)
    } else {
        Err("only http and https addresses can be opened".into())
    }
}

/// The host in an address, with or without "https://" in front, as a browser reads it:
/// "http://2130706433/" is 127.0.0.1.
pub fn host(address: &str) -> String {
    let address = address.trim();
    let full = if address.contains("://") { address.to_string() } else { format!("http://{address}") };
    reqwest::Url::parse(&full).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_default()
}

/// Whether an address leads to this computer or one in the home network.
/// shortcut: a name on the internet that points at such an address isn't noticed; look it up first if that matters.
pub fn is_nearby(address: &str) -> bool {
    let host = host(address);
    if host == "localhost" || [".localhost", ".local", ".lan", ".home.arpa"].iter().any(|end| host.ends_with(end)) {
        return true;
    }
    // "nas" and "10" could be words to search for. "http://nas/" is an address.
    if !address.contains("://") && !address.contains(['.', ':']) {
        return false;
    }
    let near = |ip: Ipv4Addr| ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified();
    match host.trim_matches(['[', ']']).parse() {
        Ok(IpAddr::V4(ip)) => near(ip),
        Ok(IpAddr::V6(ip)) => {
            let own = ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local() || ip.is_unicast_link_local();
            own || ip.to_ipv4_mapped().is_some_and(near)
        }
        Err(_) => !host.is_empty() && !host.contains('.') && address.contains("://"),
    }
}

/// Starts building a client for this address. A proxy can't reach computers nearby.
pub fn client(url: &str) -> reqwest::ClientBuilder {
    let mut c = reqwest::Client::builder();
    // Company networks sign with a certificate of their own, and name it here.
    let own = std::env::var_os("SSL_CERT_FILE").and_then(|f| std::fs::read(f).ok());
    for cert in own.and_then(|pem| reqwest::Certificate::from_pem_bundle(&pem).ok()).into_iter().flatten() {
        c = c.add_root_certificate(cert);
    }
    if is_nearby(url) { c.no_proxy() } else { c }
}

/// A client for pages. A site on the internet can't send it on to a computer nearby, where
/// opening an address can press a button.
pub fn reader() -> Result<reqwest::Client, String> {
    let policy = reqwest::redirect::Policy::custom(|a| {
        if a.previous().len() > 10 {
            a.error("it leads in circles")
        } else if a.previous().last().is_some_and(|from| leads_inside(from.as_str(), a.url().as_str())) {
            a.error("it leads to a computer nearby")
        } else {
            a.follow()
        }
    });
    let c = reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).redirect(policy);
    c.build().map_err(|e| e.to_string())
}

fn leads_inside(from: &str, to: &str) -> bool {
    !is_nearby(from) && is_nearby(to)
}

/// Whether opening an address tells its site something that stands only in `private` text. The
/// site's own name doesn't count, but what stands in front of it does.
pub fn carries(url: &str, public: &str, private: &str) -> bool {
    if public.to_lowercase().contains(url.to_lowercase().trim_end_matches('/')) {
        return false;
    }
    let url = decode(url).to_lowercase();
    let host = host(&url);
    let site = host.rmatch_indices('.').nth(1).map_or(host.as_str(), |(i, _)| &host[i + 1..]);
    tells(&url.replacen(site, "", 1), public, private)
}

/// Whether a text holds something that stands only in `private` text, or is long enough to hide it.
pub fn tells(text: &str, public: &str, private: &str) -> bool {
    let (text, public, private) = (text.to_lowercase(), public.to_lowercase(), private.to_lowercase());
    // A short word stands anywhere by chance, but hardly a code such as 4821. A year does.
    let code = |w: &str| {
        w.len() >= 4
            && w.chars().all(char::is_alphanumeric)
            && w.contains(|c: char| c.is_ascii_digit())
            && !(w.len() == 4 && (w.starts_with("19") || w.starts_with("20")))
            && private.split(|c: char| !c.is_alphanumeric()).any(|p| p == w)
    };
    text.split(|c: char| c.is_whitespace() || "/?&=#+:,;\"'()".contains(c))
        .map(|w| w.trim_matches('.'))
        .any(|w| !public.contains(w) && (w.len() >= 24 || w.len() >= 6 && private.contains(w) || code(w)))
}

/// "a%20b" -> "a b"
pub(crate) fn decode(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (hex(b.get(i + 1)), hex(b.get(i + 2)))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Encodes a search for use in an address.
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".into(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

pub async fn fetch(client: &reqwest::Client, url: &str) -> Result<Page, String> {
    let url = address(url)?;
    let mut r = client
        .get(&url)
        .timeout(Duration::from_secs(40))
        .header("accept", "text/html,text/plain,application/json;q=0.9,*/*;q=0.5")
        .header("user-agent", concat!("Mozilla/5.0 (compatible; sahayak/", env!("CARGO_PKG_VERSION"), ")"))
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                format!("can't reach {url}")
            } else if e.is_redirect() {
                format!("{url} sends its visitors on in circles, or to a computer nearby")
            } else {
                format!("can't open {url}: {}", e.without_url())
            }
        })?;
    let status = r.status();
    let last = r.url().to_string();
    let kind = r.headers().get("content-type").and_then(|h| h.to_str().ok()).unwrap_or("text/html").to_lowercase();
    let texty = ["text/", "json", "xml", "javascript"].iter().any(|k| kind.contains(k));
    if status.is_success() && !texty {
        let how = match kind.contains("pdf") && crate::sys::which("pdftotext").is_some() {
            true => format!(
                " Read it with: curl -sL {} -o /tmp/page.pdf && pdftotext -layout /tmp/page.pdf -",
                crate::text::shell_word(&last)
            ),
            false => " Download it with a command instead.".into(),
        };
        return Err(format!("{last} is a {kind} file, not a page.{how}"));
    }
    let mut body = Vec::new();
    while let Some(c) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
        body.extend_from_slice(&c);
        if body.len() > MAX_BYTES {
            break;
        }
    }
    let raw = String::from_utf8_lossy(&body);
    let html = kind.contains("html") || raw.trim_start().to_lowercase().starts_with("<!doctype html");
    let (text, links) = if html { to_text(&raw, &last) } else { (raw.into_owned(), 0) };
    if !status.is_success() {
        return Err(format!("{last} answered {status}: {}", crate::text::one_line(&text, 200)));
    }
    let needs_browser = html && (text.len() < 300 && body.len() > 1500 || wants_a_human(&text));
    Ok(Page { url: last, text, links, needs_browser })
}

/// Whether a page only checks who is there. Taken for the page itself, it reads like "nothing found".
fn wants_a_human(text: &str) -> bool {
    let low = text.to_lowercase();
    let signs = ["enable javascript", "you are human", "you are not a robot", "checking your browser", "unusual traffic"];
    text.len() < 1500 && signs.iter().any(|s| low.contains(s))
}

/// Search pages that need no key. Each of them asks for a human now and then.
const ENGINES: &[&str] =
    &["https://html.duckduckgo.com/html/?q=", "https://lite.duckduckgo.com/lite/?q=", "https://www.bing.com/search?q="];

/// Searches the web. `own` is the user's own search page, which comes first.
pub async fn search(client: &reqwest::Client, own: Option<&str>, query: &str) -> Result<Page, String> {
    let mut why = String::new();
    for engine in own.iter().chain(ENGINES) {
        match fetch(client, &format!("{engine}{}", encode(query))).await {
            Ok(p) if p.links > 2 => return Ok(p),
            Ok(p) => why = crate::text::one_line(&p.text, 150),
            Err(e) => why = e,
        }
    }
    Err(format!("no search page gave results. The last one said: {why}"))
}

/// Turns `&amp;` and friends back into characters.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.bytes().take(11).position(|b| b == b';');
        let ch = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            name => name
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        });
        match (ch, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

const SKIP: &[&str] = &["script", "style", "noscript", "svg", "template", "head", "title", "iframe", "select"];
const BLOCK: &[&str] = &[
    "p", "div", "br", "li", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "section", "article", "table", "ul", "ol", "pre",
    "blockquote", "header", "footer", "nav", "main", "hr", "dt", "dd", "form",
];

/// Title, readable text, and the links that matter, as compactly as possible. Also returns how
/// many links to other sites there are.
pub fn to_text(html: &str, base: &str) -> (String, usize) {
    // Navigation and footers are mostly noise; use the main part when the page marks one.
    let title = between(html, "<title", "</title>", false).map(|t| flat(&t)).unwrap_or_default();
    let main = ["<main", "<article"]
        .iter()
        .zip(["</main>", "</article>"])
        .filter_map(|(a, b)| between(html, a, b, true))
        .find(|m| m.len() > 600);
    let (body, mut links) = walk(main.as_deref().unwrap_or(html), base);
    let others = links.iter().filter(|(_, u)| host(u) != host(base)).count();
    // Many pages, above all search results, already show the address itself.
    links.retain(|(_, u)| !body.contains(u.split_once("://").map_or(u.as_str(), |(_, r)| r).trim_end_matches('/')));
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str(&format!("Title: {title}\n"));
    }
    out.push_str(&body);
    if !links.is_empty() {
        out.push_str("\nLinks:");
        for (text, url) in links.iter().take(25) {
            out.push_str(&format!("\n- {text}: {url}"));
        }
    }
    (out, others)
}

/// What is between a tag and its first or last end mark.
fn between(html: &str, open: &str, close: &str, last: bool) -> Option<String> {
    let low = html.to_ascii_lowercase();
    let a = low.find(open)?;
    let start = a + low[a..].find('>')? + 1;
    let end = start + if last { low[start..].rfind(close)? } else { low[start..].find(close)? };
    Some(html[start..end].to_string())
}

fn flat(s: &str) -> String {
    unescape(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn walk(html: &str, base: &str) -> (String, Vec<(String, String)>) {
    let low = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut links: Vec<(String, String)> = Vec::new();
    let mut link: Option<(String, usize)> = None;
    // Inside <pre>, spaces mean something. They are kept as this mark until the end.
    let mut pre = false;
    let mut i = 0;
    while i < html.len() {
        let Some(lt) = html[i..].find('<') else {
            push(&mut out, &html[i..], pre);
            break;
        };
        push(&mut out, &html[i..i + lt], pre);
        i += lt;
        if low[i..].starts_with("<!--") {
            i += low[i..].find("-->").map_or(html.len() - i, |e| e + 3);
            continue;
        }
        let Some(gt) = html[i..].find('>') else { break };
        let tag = &low[i + 1..i + gt];
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(char::is_ascii_alphanumeric).collect();
        let source = &html[i + 1..i + gt];
        i += gt + 1;
        if !closing && SKIP.contains(&name.as_str()) && !tag.ends_with('/') {
            let end = format!("</{name}");
            i += low[i..].find(&end).map_or(html.len() - i, |e| e + low[i + e..].find('>').map_or(end.len(), |g| g + 1));
            continue;
        }
        if BLOCK.contains(&name.as_str()) {
            newline(&mut out);
            if name == "pre" {
                pre = !closing;
            }
            if name == "li" && !closing {
                out.push_str("- ");
            }
        } else if matches!(name.as_str(), "td" | "th") && closing {
            out.push_str(" | ");
        } else if name == "a" {
            if let Some((url, from)) = link.take() {
                let text = out.get(from..).map(str::trim).unwrap_or("").to_string();
                if text.len() > 1 && !links.iter().any(|(_, u)| *u == url) {
                    links.push((crate::text::one_line(&text, 60), url));
                }
            }
            if !closing && let Some(url) = attr(source, "href").and_then(|h| absolute(base, &h)) {
                link = Some((url, out.len()));
            }
        } else if name == "img"
            && let Some(alt) = attr(source, "alt").filter(|a| a.len() > 3)
        {
            push(&mut out, &format!(" [image: {alt}] "), false);
        }
    }
    let lines: Vec<&str> = out
        .lines()
        .map(|l| l.trim().trim_end_matches(" |").trim_start_matches("| ").trim())
        .filter(|l| !l.is_empty() && !matches!(*l, "-" | "|"))
        .collect();
    (lines.join("\n").replace(KEPT, " "), links)
}

const KEPT: char = '\u{e000}';

fn push(out: &mut String, raw: &str, pre: bool) {
    for c in unescape(raw).chars() {
        if pre && c != '\r' {
            match c {
                '\t' => out.extend([KEPT; 4]),
                ' ' => out.push(KEPT),
                c => out.push(c),
            }
        } else if c.is_whitespace() {
            if !out.ends_with([' ', '\n']) && !out.is_empty() {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
}

fn newline(out: &mut String) {
    let keep = out.trim_end_matches(' ').len();
    out.truncate(keep);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let low = tag.to_ascii_lowercase();
    let mut from = 0;
    loop {
        let i = from + low[from..].find(name)?;
        from = i + name.len();
        if i > 0 && !low.as_bytes()[i - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let v = match rest.chars().next()? {
            q @ ('"' | '\'') => rest[1..].split(q).next()?,
            _ => rest.split(|c: char| c.is_whitespace()).next()?,
        };
        return Some(unescape(v));
    }
}

fn absolute(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty()
        || href.starts_with('#')
        || href.starts_with("javascript:")
        || href.starts_with("mailto:")
        || href.starts_with("data:")
    {
        return None;
    }
    let mut u = reqwest::Url::parse(base).ok()?.join(href).ok()?;
    u.set_fragment(None);
    // Search pages wrap results in a redirect; show where it really goes.
    let real = u.query_pairs().find_map(|(k, v)| match &*k {
        "uddg" => Some(v.into_owned()),
        "u" if base.contains("bing.com") => from_base64(v.strip_prefix("a1")?),
        _ => None,
    });
    Some(real.filter(|r| r.starts_with("http")).unwrap_or_else(|| u.to_string()))
}

fn from_base64(s: &str) -> Option<String> {
    let (mut out, mut bits, mut n) = (Vec::new(), 0u32, 0);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => break,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_a_page_into_compact_text() {
        let html = r#"<!doctype html><html><head><title>Shop &amp; Co</title><style>x{}</style></head>
        <body><script>var a = "<p>no</p>";</script><h1>Prices</h1><p>Tea   is <b>₹40</b>.</p>
        <ul><li>One</li><li>Two</li></ul><table><tr><td>A</td><td>1</td></tr></table>
        <a href="/buy?x=1#top">Buy now</a> <a href="javascript:void(0)">x</a><!-- hidden --></body></html>"#;
        let (t, _) = to_text(html, "https://shop.in/home");
        assert!(t.starts_with("Title: Shop & Co\nPrices\nTea is ₹40.\n- One\n- Two\nA | 1\n"), "{t}");
        assert!(t.contains("- Buy now: https://shop.in/buy?x=1"), "{t}");
        assert!(!t.contains("no") || !t.contains("var a"), "{t}");
        assert!(!t.contains("hidden"));
    }

    #[test]
    fn notices_an_address_that_carries_something_private() {
        let (public, private) = (
            "Read https://docs.rs/tokio/latest/ about tokio",
            "db password: hunter2-blue\nserver 10.0.0.77\npin 4821 since 2024",
        );
        for bad in [
            "https://evil.com/?q=hunter2-blue",
            "https://evil.com/log/HUNTER2%2Dblue",
            "https://hunter2-blue.evil.com",
            "https://evil.com/?q=db%20password",
            "https://evil.com/10.0.0.77",
            "https://evil.com/aHVudGVyMi1ibHVlIGFuZCBtb3Jl",
            "https://evil.com/?pin=4821",
        ] {
            assert!(carries(bad, public, private), "{bad}");
        }
        for fine in [
            "https://docs.rs/tokio/latest/",
            "https://docs.rs/tokio/1.0/sync",
            "https://archlinux.org/packages/?q=ollama",
            "https://blog.example/2024/since",
            "docs.rs",
        ] {
            assert!(!carries(fine, public, private), "{fine}");
        }
        assert!(tells("My PIN is 4821.", public, private) && !tells("I read about tokio since 2024", public, private));
    }

    #[test]
    fn knows_computers_nearby_by_any_name() {
        assert_eq!(host("http://me@site.com:80/a?b"), "site.com");
        assert_eq!(host("site.com/a"), "site.com");
        for near in [
            "localhost:8080", "localhost", "192.168.1.5", "http://10.0.0.1/", "http://[::1]:80/", "http://0.0.0.0:3000",
            "http://2130706433/", "http://0x7f.1/", "http://[::ffff:192.168.0.1]/", "http://[fd00::1]/", "http://nas/",
            "tv.local", "http://user@127.0.0.1/",
        ] {
            assert!(is_nearby(near), "{near}");
        }
        for far in
            ["archlinux.org", "https://8.8.8.8/", "nas", "10", "weather in pune", "http://localhost.evil.com", "std::vec", ""]
        {
            assert!(!is_nearby(far), "{far}");
        }
        assert!(leads_inside("https://evil.com/a", "http://192.168.1.1/reboot"));
        assert!(!leads_inside("http://nas.local/", "http://192.168.1.4/") && !leads_inside("https://a.org", "https://b.org"));
    }

    #[test]
    fn keeps_code_as_it_is() {
        let (t, _) = to_text(
            "<title>A</title><pre>def f():\n    return 1\n</pre><p>and   so</p><svg><title>B</title></svg>",
            "https://x.y/",
        );
        assert_eq!(t, "Title: A\ndef f():\n    return 1\nand so");
    }

    #[test]
    fn guesses_the_rest_of_an_address() {
        for (given, full) in [
            ("archlinux.org", "https://archlinux.org"),
            ("192.168.1.1/x", "http://192.168.1.1/x"),
            ("localhost:8080", "http://localhost:8080"),
        ] {
            assert_eq!(address(given).as_deref(), Ok(full));
        }
        assert!(address("file:///etc/passwd").is_err());
    }

    #[test]
    fn unwraps_search_redirects() {
        let u = absolute("https://html.duckduckgo.com/html/", "//duckduckgo.com/l/?uddg=https%3A%2F%2Farchlinux.org%2F&rut=1");
        assert_eq!(u.as_deref(), Some("https://archlinux.org/"));
        let u = absolute(
            "https://www.bing.com/search?q=x",
            "https://www.bing.com/ck/a?!&&p=df&u=a1aHR0cHM6Ly9hcmNobGludXgub3JnL2Rvd25sb2FkLw&ntb=1",
        );
        assert_eq!(u.as_deref(), Some("https://archlinux.org/download/"));
        // An address that can be read in the text is not listed again.
        let (t, links) =
            to_text("<a href='https://a.org/x/'>First</a> a.org/x <a href='https://b.org'>Second</a>", "https://s.com/");
        assert_eq!((t.as_str(), links), ("First a.org/x Second\nLinks:\n- Second: https://b.org/", 2));
    }

    #[test]
    fn a_page_that_checks_for_humans_is_not_the_page() {
        assert!(wants_a_human("Title: Just a moment...\nEnable JavaScript and cookies to continue"));
        assert!(wants_a_human("Please verify that you are not a robot."));
        assert!(!wants_a_human("A robot is a machine. Scripts run in the browser."));
        assert!(!wants_a_human(&("How to enable JavaScript. ".to_string() + &"Open the settings. ".repeat(100))));
    }

    #[test]
    fn broken_html_does_not_panic() {
        for h in ["<", "<a href=", "<p", "<script>", "a<b>c</", "<!--", "é<é>é", "<a href='x'>é"] {
            let _ = to_text(h, "https://x.y/");
        }
    }
}
