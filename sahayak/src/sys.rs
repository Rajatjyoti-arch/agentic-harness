//! The few things we need to ask the operating system, without a helper library.

use std::path::PathBuf;

/// Total and available memory in bytes. Zero when unknown.
pub fn ram() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let get = |k: &str| {
            text.lines()
                .find(|l| l.starts_with(k))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0)
                * 1024
        };
        (get("MemTotal:"), get("MemAvailable:"))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: the struct is plain data and dwLength is set as the API requires.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) != 0 {
                return (m.ullTotalPhys, m.ullAvailPhys);
            }
        }
        (0, 0)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    (0, 0)
}

/// Peak memory of this process in bytes.
pub fn own_peak() -> u64 {
    #[cfg(target_os = "linux")]
    {
        status_kb("/proc/self/status", "VmHWM:") * 1024
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: plain data, sized as the API requires.
        unsafe {
            let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) != 0 {
                return c.PeakWorkingSetSize as u64;
            }
        }
        0
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    0
}

#[cfg(target_os = "linux")]
fn status_kb(path: &str, key: &str) -> u64 {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Memory of all programs with this name, whoever started them. Linux only; zero elsewhere.
pub fn mem_of(name: &str) -> u64 {
    #[cfg(target_os = "linux")]
    return std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name))
        .map(|e| status_kb(&e.path().join("status").to_string_lossy(), "VmRSS:") * 1024)
        .sum();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = name;
        0
    }
}

/// Memory used right now by a process and everything it started. Linux only; zero elsewhere.
/// Uses proportional size, so memory shared between processes is counted once.
pub fn tree_mem(root: u32) -> u64 {
    #[cfg(target_os = "linux")]
    {
        let mut kids: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
        for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // "pid (name) state ppid ..." where the name may contain spaces or brackets.
            let ppid = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)).and_then(|s| s.parse::<u32>().ok());
            if let Some(ppid) = ppid {
                kids.entry(ppid).or_default().push(pid);
            }
        }
        let (mut todo, mut sum) = (vec![root], 0);
        while let Some(pid) = todo.pop() {
            let pss = status_kb(&format!("/proc/{pid}/smaps_rollup"), "Pss:");
            sum += if pss > 0 { pss } else { status_kb(&format!("/proc/{pid}/status"), "VmRSS:") } * 1024;
            todo.extend(kids.get(&pid).into_iter().flatten());
        }
        sum
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        0
    }
}

/// Ends a helper when Sahayak ends, however that happens. A forgotten browser would keep hundreds
/// of megabytes.
/// shortcut: Linux only, and not what the helper itself started. Windows has job objects for this.
pub fn ends_with_us(cmd: &mut tokio::process::Command) {
    #[cfg(target_os = "linux")]
    // SAFETY: between fork and exec this makes one system call and nothing else.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

pub fn cpu() -> String {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let name = text.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(": ").nth(1));
        name.unwrap_or("unknown CPU").to_string()
    }
    #[cfg(not(target_os = "linux"))]
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| std::env::consts::ARCH.into())
}

/// A graphics card with memory of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub name: String,
    /// In bytes. Zero if its driver doesn't say, which mostly means that there is none.
    pub memory: u64,
    /// How much of it is in use, by whatever program.
    pub used: u64,
}

/// shortcut: cards of NVIDIA, and on Linux those of AMD. Others, and chips that share the computer's
/// memory, gain little here; add them when somebody measures more.
pub fn cards() -> Vec<Card> {
    let asked = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=name,memory.total,memory.used", "--format=csv,noheader,nounits"])
        .output();
    let mut cards = asked.map_or_else(|_| Vec::new(), |o| nvidia(&String::from_utf8_lossy(&o.stdout)));
    for dir in std::fs::read_dir("/sys/bus/pci/devices").into_iter().flatten().flatten().map(|e| e.path()) {
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default().trim().to_string();
        if !read("class").starts_with("0x03") {
            continue;
        }
        let bytes = |f: &str| read(f).parse().unwrap_or(0);
        let (memory, used) = (bytes("mem_info_vram_total"), bytes("mem_info_vram_used"));
        match read("vendor").as_str() {
            "0x10de" if cards.is_empty() => cards.push(Card { name: "NVIDIA card".into(), memory: 0, used: 0 }),
            // Chips inside the processor have a small part of the computer's memory.
            "0x1002" if memory >= 2_000_000_000 => cards.push(Card { name: "AMD card".into(), memory, used }),
            _ => {}
        }
    }
    cards
}

/// Reads "NVIDIA GeForce RTX 3050, 4096, 12", in units of 1024 * 1024 bytes.
fn nvidia(list: &str) -> Vec<Card> {
    let card = |l: &str| {
        let (rest, used) = l.rsplit_once(", ")?;
        let (name, memory) = rest.rsplit_once(", ")?;
        let bytes = |mb: &str| mb.trim().parse::<u64>().ok().map(|n| n << 20);
        Some(Card { name: name.trim().into(), memory: bytes(memory)?, used: bytes(used)? })
    };
    list.lines().filter_map(card).collect()
}

/// "Arch Linux", "Ubuntu 24.04.5 LTS", "windows"
pub fn system() -> String {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="));
    name.map_or_else(|| std::env::consts::OS.into(), |n| n.trim_matches('"').into())
}

pub fn user_home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Where settings, sessions and learned things live.
pub fn home() -> PathBuf {
    std::env::var_os("SAHAYAK_HOME").map_or_else(|| user_home().join(".sahayak"), PathBuf::from)
}

pub fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Local date, for the model: "2026-12-26".
pub fn today() -> String {
    #[cfg(unix)]
    {
        let t = (unix_ms() / 1000) as libc::time_t;
        // SAFETY: localtime_r writes only into the struct we pass.
        let tm = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            tm
        };
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        // SAFETY: fills a plain struct.
        let t = unsafe {
            let mut t = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
    }
}

/// Finds a program on PATH. On Windows also tries .exe, .cmd and .bat, which npx and friends need.
pub fn which(name: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(name);
    if direct.components().count() > 1 {
        return direct.is_file().then_some(direct);
    }
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// A short unique name that sorts by time.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("{}-{:x}{:02x}", unix_ms(), std::process::id() & 0xffff, n & 0xff)
}

/// How many letters fit in a row of the terminal.
pub fn columns() -> usize {
    #[cfg(unix)]
    {
        // SAFETY: the call only fills in this plain struct.
        let (ok, size) = unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            (libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut w) == 0, w)
        };
        if ok && size.ws_col > 0 {
            return size.ws_col.into();
        }
    }
    80 // shortcut: on Windows always, until somebody misses it there
}

/// Lets old Windows consoles show colours. Nothing to do elsewhere.
pub fn enable_colors() {
    #[cfg(windows)]
    // SAFETY: only reads and sets the mode of our own console handle.
    unsafe {
        use windows_sys::Win32::System::Console::{
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleMode,
            SetConsoleOutputCP,
        };
        SetConsoleOutputCP(65001);
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(h, &mut mode) != 0 {
            SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

/// The lines that wait in a terminal. What has no Enter yet stays there.
#[cfg(unix)]
pub fn typed_lines(tty: &std::path::Path) -> Vec<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut out = vec![];
    let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(tty) else {
        return out;
    };
    let mut line = [0; 4096]; // the longest that a terminal takes
    while let Ok(n @ 1..) = f.read(&mut line) {
        out.push(String::from_utf8_lossy(&line[..n]).trim().to_string());
    }
    out.retain(|l| !l.is_empty());
    out
}

#[cfg(not(unix))]
pub fn typed_lines(_: &std::path::Path) -> Vec<String> {
    vec![]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn only_whole_lines_are_taken_from_a_terminal() {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        let (mut master, mut slave, mut name) = (0, 0, [0u8; 64]);
        // SAFETY: the buffer is larger than any name of a terminal, and both files are ours.
        let mut person = unsafe {
            assert_eq!(libc::openpty(&mut master, &mut slave, name.as_mut_ptr().cast(), std::ptr::null(), std::ptr::null()), 0);
            std::fs::File::from_raw_fd(master)
        };
        let name = String::from_utf8_lossy(&name).trim_end_matches('\0').to_string();
        let mut typed = |s: &str| {
            person.write_all(s.as_bytes()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            typed_lines(std::path::Path::new(&name))
        };
        assert_eq!(typed("also test it\nand th"), ["also test it"]);
        assert_eq!(typed("en stop\n"), ["and then stop"]);
        assert!(typed("").is_empty());
    }

    #[test]
    fn reads_what_the_nvidia_driver_says() {
        let list = "NVIDIA GeForce RTX 3050 Laptop GPU, 4096, 3\nNVIDIA A100, 40960, 0\n";
        let cards = nvidia(list);
        assert_eq!(cards[0], Card { name: "NVIDIA GeForce RTX 3050 Laptop GPU".into(), memory: 4 << 30, used: 3 << 20 });
        assert_eq!(cards.len(), 2);
        assert!(nvidia("NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver.\n").is_empty());
    }

    #[test]
    fn reads_the_machine() {
        assert!(own_peak() > 0);
        assert!(!cpu().is_empty());
        assert_eq!(today().len(), 10);
        assert_ne!(new_id(), new_id());
        #[cfg(target_os = "linux")]
        {
            let (total, free) = ram();
            assert!(total > free && free > 0);
            assert!(tree_mem(std::process::id()) > 0);
            assert!(which("sh").is_some());
        }
        assert!(which("no-such-program-here").is_none());
    }
}
