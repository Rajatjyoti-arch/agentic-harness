//! Finds the hard facts in a piece of text: addresses, paths, links, numbers, hashes.
//!
//! Two things depend on this. Receipts use it to check that every fact in an answer came
//! from somewhere real, and recipes use it to tell the reusable part of a request ("scan the
//! ports of ...") from the part that changes ("... 192.168.1.20").

use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Ip,
    Url,
    Email,
    Path,
    Host,
    Hash,
    Num,
    Quoted,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ip => "ip",
            Kind::Url => "url",
            Kind::Email => "email",
            Kind::Path => "path",
            Kind::Host => "host",
            Kind::Hash => "hash",
            Kind::Num => "num",
            Kind::Quoted => "text",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    pub kind: Kind,
    pub text: String,
    pub start: usize,
    pub end: usize,
}

const EXTS: &[&str] = &[
    "txt", "csv", "tsv", "md", "json", "jsonl", "py", "rs", "js", "mjs", "ts", "tsx", "jsx", "html", "htm", "css", "xml", "yml",
    "yaml", "toml", "ini", "log", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "png", "jpg", "jpeg", "gif", "svg", "webp",
    "mp3", "mp4", "wav", "zip", "tar", "gz", "zst", "xz", "7z", "exe", "msi", "sh", "bat", "ps1", "c", "cc", "cpp", "h", "hpp",
    "java", "go", "rb", "php", "sql", "conf", "cfg", "env", "db", "sqlite", "lock", "service", "desktop", "iso", "img", "pcap",
    "pem", "key", "crt", "bak", "tmp", "out", "ipynb", "tex", "bin", "dat", "deb", "rpm", "pkg", "apk", "jar", "so", "o", "mkv",
    "avi", "flac", "ogg", "epub", "odt", "ods", "lua", "vue", "kt", "patch", "diff", "rst", "gguf", "parquet", "bmp", "tiff",
    "ico",
];

/// Whether a word is the name of a file, as far as its ending tells.
pub fn is_file(word: &str) -> bool {
    word.rsplit_once('.').is_some_and(|(name, ext)| !name.is_empty() && EXTS.contains(&ext))
}

const TLDS: &[&str] = &[
    "com", "org", "net", "in", "io", "dev", "ai", "gov", "edu", "local", "lan", "htb", "thm", "co", "uk", "us", "de", "fr",
    "info", "me", "app", "xyz", "nic", "internal", "home",
];

fn is_ip(w: &str) -> bool {
    let core = w.split(['/', ':']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u16>().is_ok_and(|n| n < 256))
}

fn ext(w: &str) -> Option<&str> {
    let name = w.rsplit(['/', '\\']).next()?;
    let (stem, e) = name.rsplit_once('.')?;
    // ".jpg" is an ending, but ".env" is a file.
    (!stem.is_empty() || e == "env").then_some(e)
}

fn is_path(w: &str) -> bool {
    let b = w.as_bytes();
    let alnum = w.chars().any(char::is_alphanumeric);
    let drive = b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let rooted = ["/", "./", "../", "~/", ".\\", "..\\"].iter().any(|p| w.starts_with(p) && w.len() > p.len());
    let known = ext(w).is_some_and(|e| EXTS.contains(&e.to_lowercase().as_str()));
    alnum && (drive || rooted || known)
}

fn is_host(w: &str) -> bool {
    let labels: Vec<&str> = w.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && TLDS.contains(&labels[labels.len() - 1].to_lowercase().as_str())
        && labels[0].chars().any(|c| c.is_ascii_alphabetic())
}

fn is_hash(w: &str) -> bool {
    w.len() >= 7
        && w.chars().all(|c| c.is_ascii_hexdigit())
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

/// The numeric part of a word such as `₹1,234.50`, `48%`, `22/tcp` or `1.5GB`.
fn number_in(w: &str) -> Option<&str> {
    let start = w.find(|c: char| c.is_ascii_digit())?;
    if w[..start].chars().any(char::is_alphanumeric) {
        return None;
    }
    let rest = &w[start..];
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(rest.len());
    let num = rest[..end].trim_end_matches(['.', ',']);
    let unit = &rest[end..];
    // "3rd", "2nd" and "10x" describe order or scale, not measured values.
    if matches!(unit, "st" | "nd" | "rd" | "th" | "x") {
        return None;
    }
    // Letters glued to digits ("4b", "v2beta") are names unless they are a known unit.
    let unit_ok = unit.is_empty()
        || !unit.starts_with(|c: char| c.is_alphabetic())
        || [
            "kb", "mb", "gb", "tb", "kib", "mib", "gib", "ms", "s", "m", "h", "k", "hz", "mhz", "ghz", "px", "mm", "cm", "km",
            "kg", "g", "c", "f", "tcp", "udp",
        ]
        .contains(&unit.trim_end_matches("/s").to_lowercase().as_str());
    (unit_ok && !num.is_empty()).then_some(num)
}

fn trim_word(w: &str) -> &str {
    let w = w.trim_start_matches(|c: char| {
        matches!(c, '"' | '\'' | '`' | '(' | '[' | '{' | '<' | '*' | '_' | '“' | '‘' | ',' | ';' | ':' | '|' | '#' | '=')
    });
    w.trim_end_matches(|c: char| {
        matches!(c, '"' | '\'' | '`' | ')' | ']' | '}' | '>' | '*' | '_' | '”' | '’' | ',' | ';' | ':' | '|' | '!' | '?' | '.')
    })
}

/// Names of products that only look like files or hosts.
const NAMES: &[&str] =
    &["node.js", "next.js", "nuxt.js", "vue.js", "react.js", "express.js", "three.js", "d3.js", "asp.net", "socket.io"];

fn classify(w: &str) -> Option<(Kind, &str)> {
    let low = w.to_lowercase();
    if NAMES.contains(&low.as_str()) {
        return None;
    }
    if low.starts_with("http://") || low.starts_with("https://") {
        return Some((Kind::Url, w));
    }
    if let Some((user, host)) = w.split_once('@')
        && !user.is_empty()
        && user.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        && is_host(host)
    {
        return Some((Kind::Email, w));
    }
    if is_ip(w) {
        return Some((Kind::Ip, w));
    }
    if is_path(w) && !w.chars().all(|c| c.is_ascii_digit() || c == '/' || c == '.') {
        return Some((Kind::Path, w));
    }
    if is_host(w) {
        return Some((Kind::Host, w));
    }
    if is_hash(w) {
        return Some((Kind::Hash, w));
    }
    number_in(w).map(|n| (Kind::Num, n))
}

/// Every fact in reading order. Quoted text is reported whole, and also scanned inside.
pub fn facts(s: &str) -> Vec<Fact> {
    let mut out = Vec::new();
    for (open, close) in [('"', '"'), ('“', '”'), ('`', '`')] {
        let mut from = 0;
        while let Some(i) = s[from..].find(open) {
            let a = from + i + open.len_utf8();
            let Some(j) = s[a..].find(close) else { break };
            let inner = &s[a..a + j];
            if (2..=120).contains(&inner.len()) && !inner.contains('\n') {
                out.push(Fact { kind: Kind::Quoted, text: inner.to_string(), start: a, end: a + j });
            }
            from = a + j + close.len_utf8();
        }
    }
    let mut pos = 0;
    for raw in s.split(|c: char| c.is_whitespace()) {
        let at = pos;
        pos += raw.len();
        // `split` drops exactly one separator each time; step over it.
        pos += s[pos..].chars().next().map_or(0, char::len_utf8);
        let word = trim_word(raw);
        if word.is_empty() {
            continue;
        }
        // "80,443" and "Host:Port" style lists: try whole first, then the pieces.
        let whole = classify(word);
        let pieces: Vec<&str> = if whole.is_none() {
            word.split([',', '|', '=', '(', ')', ';', '"', '\'', '`', '[', ']']).collect()
        } else {
            vec![word]
        };
        for piece in pieces {
            let piece = trim_word(piece);
            if let Some((kind, text)) = classify(piece) {
                // Pointer arithmetic is safe here: `text` is always a slice of `raw`.
                let start = at + (text.as_ptr() as usize - raw.as_ptr() as usize);
                // "</div>" ends a tag and is no path.
                if s[..start].ends_with('<') && text.starts_with('/') && s[start + text.len()..].starts_with('>') {
                    continue;
                }
                out.push(Fact { kind, text: text.to_string(), start, end: start + text.len() });
            }
        }
    }
    out.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end)));
    out
}

/// The same number written the ways people write it: `1,234.50` is also `1234.5`.
pub fn number_forms(raw: &str) -> Vec<String> {
    let mut out = vec![canonical(&raw.replace(',', ""))];
    if raw.contains(',') {
        out.extend(raw.split(',').map(canonical));
    }
    out.retain(|s| !s.is_empty());
    out
}

fn canonical(s: &str) -> String {
    let s = s.trim_matches('.');
    if s.matches('.').count() > 1 {
        return s.to_string(); // a version such as 8.9.1
    }
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let int = int.trim_start_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let frac = frac.trim_end_matches('0');
    if s.is_empty() {
        String::new()
    } else if frac.is_empty() {
        int.to_string()
    } else {
        format!("{int}.{frac}")
    }
}

/// Runs of digits, with the dots and commas inside them.
fn digit_runs(s: &str) -> impl Iterator<Item = &str> {
    let b = s.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() && !b[i].is_ascii_digit() {
            i += 1;
        }
        let start = i;
        while i < b.len()
            && (b[i].is_ascii_digit() || (matches!(b[i], b'.' | b',') && b.get(i + 1).is_some_and(u8::is_ascii_digit)))
        {
            i += 1;
        }
        (i > start).then(|| &s[start..i])
    })
}

/// Every number that appears anywhere in the text, however it is embedded.
pub fn numbers(s: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for raw in digit_runs(s) {
        out.extend(number_forms(raw));
        // 192.168.1.5 or 10.5.3: keep each part findable too.
        if raw.matches('.').count() > 1 {
            out.extend(raw.split(['.', ',']).map(canonical).filter(|x| !x.is_empty()));
        }
    }
    out
}

/// The numbers of one line in order. A comma may separate columns or group digits.
pub fn row(line: &str, commas_separate: bool) -> Vec<f64> {
    digit_runs(line)
        .flat_map(|raw| if commas_separate { raw.split(',').map(str::to_string).collect() } else { vec![raw.replace(',', "")] })
        .filter_map(|n| n.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Vec<(Kind, String)> {
        facts(s).into_iter().map(|f| (f.kind, f.text)).collect()
    }

    #[test]
    fn finds_addresses_paths_and_links() {
        assert_eq!(
            kinds("Scan 192.168.1.20 and save to ~/out/scan.txt."),
            vec![(Kind::Ip, "192.168.1.20".into()), (Kind::Path, "~/out/scan.txt".into())]
        );
        assert_eq!(
            kinds("see (https://a.dev/x?y=1), mail me@site.com"),
            vec![(Kind::Url, "https://a.dev/x?y=1".into()), (Kind::Email, "me@site.com".into())]
        );
        assert_eq!(kinds(r"open C:\Users\me\a.txt")[0].0, Kind::Path);
        assert_eq!(kinds("10.0.0.0/24")[0].0, Kind::Ip);
        assert_eq!(kinds("scanme.nmap.org")[0].0, Kind::Host);
        assert_eq!(kinds("a Node.js project"), vec![]);
        assert_eq!(kinds("why is there a </div> in <b>this</b>, and </p>?"), vec![]);
        assert_eq!(kinds("sort </tmp/a.txt"), vec![(Kind::Path, "/tmp/a.txt".into())]);
    }

    #[test]
    fn finds_numbers_but_not_names_with_digits() {
        assert_eq!(kinds("22/tcp open"), vec![(Kind::Num, "22".into())]);
        assert_eq!(kinds("₹1,234.50"), vec![(Kind::Num, "1,234.50".into())]);
        assert_eq!(kinds("used 48% of 1.5GB").len(), 2);
        assert!(kinds("qwen3 4b utf8 x86_64 the 3rd").is_empty());
        assert_eq!(kinds("ports 22,80,443"), vec![(Kind::Num, "22,80,443".into())]);
    }

    #[test]
    fn positions_point_at_the_fact() {
        let s = "héllo “wörld”  copy  /etc/hosts, now";
        for f in facts(s) {
            assert_eq!(&s[f.start..f.end], f.text);
        }
    }

    #[test]
    fn numbers_match_across_formats() {
        let n = numbers("total 1,234.50 at 192.168.1.5, port8080 and 007");
        for want in ["1234.5", "8080", "7", "168", "192.168.1.5"] {
            assert!(n.contains(want), "{want} missing from {n:?}");
        }
        assert!(number_forms("56,00,050").contains(&"5600050".to_string()));
        assert_eq!(row("rent,12000,5", true), [12000.0, 5.0]);
        assert_eq!(row("₹1,250 for 2", false), [1250.0, 2.0]);
    }
}
