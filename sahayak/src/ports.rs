//! Finds open TCP ports by connecting to them. That needs neither root rights nor nmap.

use futures_util::stream::{self, StreamExt};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::net::TcpStream;

/// The usual limit on open files is 1024. Windows has none, but tries a closed port for two seconds
/// before it says so.
const AT_ONCE: usize = if cfg!(windows) { 4000 } else { 500 };
const WAIT: Duration = Duration::from_millis(if cfg!(windows) { 3000 } else { 1000 });

/// Above 1024, but often in use. If none of these and none below answers, the rest won't either.
const COMMON: &[u16] = &[
    1433, 1521, 1723, 1883, 2049, 2375, 3000, 3128, 3306, 3389, 4443, 5000, 5060, 5173, 5432, 5672, 5900, 5985, 6379, 6443, 7860,
    8000, 8008, 8080, 8081, 8443, 8888, 9000, 9090, 9200, 10000, 11434, 27017, 32400,
];

pub async fn scan(target: &str, ports: &str) -> Result<String, String> {
    let ports = parse(ports)?;
    let host = if target.contains('/') && !target.contains("://") { String::new() } else { crate::web::host(target) };
    // Windows takes an empty name for this computer.
    let found = tokio::net::lookup_host((host.as_str(), 0)).await.ok().filter(|_| !host.is_empty());
    let found = found.and_then(|mut all| all.next());
    let ip = found.ok_or(format!("can't find a computer called \"{target}\". Give one name or address, not a network"))?.ip();
    let no_way = &Cell::new(false);
    let try_one = |port: u16| async move {
        match tokio::time::timeout(WAIT, TcpStream::connect((ip, port))).await {
            // Without a listener, Linux may connect a port of this computer to itself.
            Ok(Ok(s)) => (port, Some(s.local_addr().ok() != s.peer_addr().ok())),
            Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused => (port, Some(false)),
            Ok(Err(e)) if e.kind() == ErrorKind::NetworkUnreachable => {
                no_way.set(true);
                (port, None)
            }
            _ => (port, None),
        }
    };
    let (first, rest): (Vec<u16>, Vec<u16>) = ports.iter().partition(|p| **p <= 1024 || COMMON.contains(p));
    let (mut open, mut closed, mut tried) = (BTreeSet::new(), 0, 0);
    for some in [first, rest].into_iter().filter(|some| !some.is_empty()) {
        if tried > 1000 && open.is_empty() && closed == 0 {
            break;
        }
        tried += some.len();
        let mut answers = stream::iter(some).map(try_one).buffer_unordered(AT_ONCE);
        while let Some((port, answer)) = answers.next().await {
            match answer {
                Some(true) => _ = open.insert(port),
                Some(false) => closed += 1,
                None => {}
            }
        }
    }
    if open.is_empty() && closed == 0 && no_way.get() {
        return Err(format!("this computer is not connected to the network of {host}, so its ports are not known"));
    }
    if open.is_empty() && closed == 0 {
        return Err(format!(
            "{host} gave no answer on any of the {tried} TCP ports tried. That doesn't mean that they are closed: the computer may be off, the address wrong, or a firewall in the way."
        ));
    }
    let services =
        std::fs::read_to_string(if cfg!(windows) { r"C:\Windows\System32\drivers\etc\services" } else { "/etc/services" });
    let services = services.unwrap_or_default();
    let name = |port: u16| {
        let mut rows = services.lines().map(|l| l.split_whitespace());
        rows.find(|r| r.clone().nth(1) == Some(&format!("{port}/tcp"))).and_then(|mut r| r.next()).unwrap_or("")
    };
    let list: Vec<String> = open.iter().map(|p| format!("{p} {}", name(*p)).trim().to_string()).collect();
    let silent = tried - open.len() - closed;
    Ok(format!(
        "{} of {tried} TCP ports on {host} are open\n{}\n({closed} closed, {silent} without an answer)",
        open.len(),
        list.join("\n")
    )
    .replace("\n\n", "\n"))
}

/// "22,80,8000-8100", or nothing for all of them.
fn parse(ports: &str) -> Result<BTreeSet<u16>, String> {
    let text = ports.to_lowercase().replace(" to ", "-").replace("..", "-").replace(" - ", "-");
    let mut all = BTreeSet::new();
    for part in text.split([',', ' ', ';']).filter(|p| !p.is_empty()) {
        let (from, to) = match part {
            "all" | "*" | "-" => (1, u16::MAX),
            _ => {
                let (from, to) = part.split_once('-').unwrap_or((part, part));
                let number = |s: &str| s.parse::<u16>().ok().filter(|n| *n > 0);
                number(from)
                    .zip(number(to))
                    .ok_or(format!("\"{part}\" is not a port. Write 22,80 or 1-1000, or leave it out for all"))?
            }
        };
        all.extend(from.min(to)..=from.max(to));
    }
    Ok(if all.is_empty() { (1..=u16::MAX).collect() } else { all })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_listens() {
        assert_eq!(parse("22, 80,8000-8002").unwrap().into_iter().collect::<Vec<_>>(), [22, 80, 8000, 8001, 8002]);
        assert_eq!((parse("20000 to 20099").unwrap().len(), parse("80-20").unwrap().len()), (100, 61));
        assert_eq!((parse("").unwrap().len(), parse("all").unwrap().len()), (65535, 65535));
        assert!(parse("ssh").is_err() && parse("0").is_err() && parse("1-70000").is_err());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let here = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = here.local_addr().unwrap().port();
            let said = scan("127.0.0.1", "").await.unwrap();
            assert!(said.lines().any(|l| l.split(' ').next() == Some(&port.to_string())), "{said}");
            drop(here);
            let said = scan("http://localhost/", &port.to_string()).await.unwrap();
            assert_eq!(said, "0 of 1 TCP ports on localhost are open\n(1 closed, 0 without an answer)");
            assert!(scan("127.0.0.0/24", "80").await.unwrap_err().contains("not a network"));
        });
    }
}
