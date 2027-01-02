//! Checks an answer against what really happened, without asking a model.
//!
//! Small models sometimes write what a result usually looks like instead of getting one. This
//! catches the forms of that which can be checked mechanically: nothing was run, a different
//! target was used, a failure was left out, an action was claimed that never happened, or a
//! fact appears that no tool returned. It can't judge whether the reasoning is right, and it
//! only understands English sentences.

use crate::cheatsheet::patterns;
use crate::repair::{CHANGING, CODE, MAKING};
use crate::scan::{self, Kind};
use crate::spare::{NEVER, TELLS};
use crate::table::OVERLOOKED;
use crate::text::{bare, glob, keywords, one_line};
use std::collections::{HashMap, HashSet};

/// One tool run, as evidence.
#[derive(Clone, Debug, Default)]
pub struct Proof {
    pub n: u32,
    pub ok: bool,
    /// It only looked, so nothing can have changed.
    pub looks: bool,
    /// The output is what a file or a page says, so words like "error" in it mean nothing.
    pub content: bool,
    /// It is the listing that comes before the first answer. It shows names, and nobody has done anything yet.
    pub given: bool,
    /// It ran a command,
    pub ran: bool,
    /// and that ran tests.
    pub test: bool,
    /// The model was shown only a part. This is the name under which it can search all of it.
    pub cut: Option<String>,
    pub args: String,
    pub out: String,
}

/// How a result starts if the user refused the call. They need not be told that it wasn't done.
pub const SAID_NO: &str = "The user said no";
/// This one too, if a file was to be changed because of a mere question.
pub const ONLY_ASKED: &str = "not done: the user has only asked a question";
/// What the result of a command says that could have changed something.
pub const NO_CHANGE: &str = "(no output, and no file here has changed)";

pub const CALCULATE: &str = if cfg!(windows) { "(7 + 4) / 2" } else { "awk 'BEGIN {print (7 + 4) / 2}'" };

#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    NoAnswer,
    NothingRan,
    /// "I can't delete files", without having tried.
    Refused,
    /// "I will now scan it", and then nothing.
    OnlyAnnounced(String),
    WrongTarget(String),
    HidFailure(String),
    /// The same, but a part of it was done.
    HalfDone(String),
    /// "Nothing found" after seeing only a part of this file or result.
    SawPart(String),
    /// "There is none", although the result has this hint that there may be some. It can be right.
    Overlooked(String),
    FalseAction(String),
    /// "Which files are the largest?", and the answer has only their sizes.
    Unnamed,
    /// The user wants this changed, and got advice.
    Unchanged(String),
    /// A file was written that the program it is for can't read.
    Broken(String),
    /// The tests have to pass, or a command has to work, but nobody ran it after the last change,
    NotTested,
    /// or it failed with this.
    TestsFail(String),
    Unsupported(Vec<String>),
}

impl Problem {
    /// What the model is told so that it can put it right.
    pub fn to_model(&self) -> String {
        match self {
            Problem::NoAnswer => "You sent an empty reply. Answer the request now.".into(),
            Problem::NothingRan => "You answered without using a tool, so nothing was actually done or checked. Call the right tool now. If no tool can do it, say so plainly.".into(),
            Problem::Refused => "You can do this with your tools, and it is what the user wants on their own computer. Don't judge by the name: look at what is really there first, then do it. Anything that can't be undone asks them by itself. Call a tool now.".into(),
            Problem::OnlyAnnounced(s) => format!("You wrote \"{s}\" but did not do it. Call the tool now."),
            Problem::WrongTarget(t) => format!("The user asked about {t}, but no tool was used on it. Do that now."),
            Problem::HidFailure(l) if l.starts_with("Not run: ") => format!("This was not done: \"{l}\" Say so in your answer."),
            Problem::HidFailure(l) => format!("A tool reported a problem: \"{l}\". Its result can't be trusted. Call it again with corrected arguments. Only if that is impossible, tell the user what went wrong."),
            Problem::HalfDone(l) => format!("A tool reported a problem: \"{l}\". It has done the rest. Do what is still missing, or tell the user what went wrong."),
            Problem::SawPart(n) => format!("You saw only a part of {n}. Before you say that something is not there, search all of it: read path=\"{n}\" text=\"...\"."),
            Problem::Overlooked(h) => format!("Your answer passes over this hint in the result: {h} Look into that with a tool now, and then answer."),
            Problem::FalseAction(s) => format!("You wrote \"{s}\", but no tool did that. Do it with a tool now, or correct the answer."),
            Problem::Unnamed => "The question is which ones, but your answer names none of them. Look again with a command that shows their names, and name them.".into(),
            Problem::Unchanged(what) => format!("Nothing was changed. The user wants this: {what}\nDo it with a tool now."),
            Problem::Broken(w) => format!("What you wrote doesn't work: {w}. Look at the file as it is now, and correct it."),
            Problem::NotTested => "It has to work, but nobody has tried since the last change. Run it now, or its tests.".into(),
            Problem::TestsFail(l) => format!("It still fails: \"{l}\". Look at what is expected, fix the cause in the code, and run it again."),
            Problem::Unsupported(f) => {
                let maths = f.iter().any(|f| f.parse::<f64>().is_ok());
                let how = if maths {
                    format!(" Don't calculate in your head. Run a command that prints the number, like {CALCULATE}")
                } else {
                    String::new()
                };
                format!("Your answer contains facts that no tool result shows: {}. Check them with a tool, or leave them out.{how}", f.join(", "))
            }
        }
    }

    pub fn to_user(&self) -> String {
        match self {
            Problem::NoAnswer => "The model gave no answer.".into(),
            Problem::NothingRan => "Nothing was run for this answer. Treat it as a guess.".into(),
            Problem::Refused => "The model refused without trying.".into(),
            Problem::OnlyAnnounced(s) => format!("Announced but not done: \"{s}\""),
            Problem::WrongTarget(t) => format!("No tool was used on {t}."),
            Problem::HidFailure(l) | Problem::HalfDone(l) => format!("The answer leaves out a problem: {l}"),
            Problem::SawPart(n) => format!("It says nothing was found, but saw only a part of {n}."),
            Problem::Overlooked(h) => format!("Something may be missing: {h}"),
            Problem::FalseAction(s) => format!("The answer says \"{s}\", but no tool did that."),
            Problem::Unnamed => "The answer doesn't say which ones.".into(),
            Problem::Unchanged(_) => "Nothing was changed.".into(),
            Problem::Broken(w) => format!("What was written doesn't work: {w}"),
            Problem::NotTested => "Nobody has tried whether it works since the last change.".into(),
            Problem::TestsFail(l) => format!("It still fails: {l}"),
            Problem::Unsupported(f) => format!("Not found in any result: {}", f.join(", ")),
        }
    }
}

const ACTIONS: &[&str] = &[
    "scan", "run", "open", "read", "list", "show", "find", "search", "check", "create", "make", "write", "save", "delete",
    "remove", "rename", "move", "copy", "install", "download", "fetch", "update", "edit", "fix", "build", "test", "start",
    "stop", "count", "compare", "convert", "extract", "summarize", "summarise", "analyze", "analyse", "execute", "launch",
    "visit", "go", "look", "change", "replace", "add", "sort", "merge", "split", "clean", "get", "ping", "kill", "restart",
    "enable", "disable", "calculate", "sum", "total", "print", "tell", "give", "see", "monitor", "measure", "compile", "clone",
    "commit", "zip", "unzip", "use", "browse", "click", "compress", "pack", "unpack", "archive",
];

/// As the first word, these ask for something to be done, whatever follows.
const ORDERS: &[&str] = &[
    "install", "uninstall", "scan", "run", "delete", "rename", "download", "kill", "restart", "execute", "launch", "visit",
    "browse", "clone", "commit", "ping", "compile", "reboot", "shutdown",
];
/// These do if a file or something else on this computer follows.
const ORDERS_HERE: &[&str] = &[
    "back", "set", "turn", "shut", "lock", "unlock", "hide", "undo", "revert", "organize", "organise", "tidy", "free", "tail",
    "watch", "lint", "encrypt", "decrypt", "refactor", "format", "mount", "unmount", "eject", "connect", "disconnect",
    "translate", "proofread", "shorten", "improve", "review", "describe", "explain",
];
const DEVICES: &[&str] = &["volume", "brightness", "bluetooth", "screen", "usb", "space", "internet", "commit"];
/// Nobody can answer these from memory.
const ONLY_HERE: &[&str] = &[
    "the readme", "last commit", "in the log", "in my log", "the most memory", "the most ram", "the most cpu", "so much space",
    "space is left", " in use", "logged in", "where is my ", "where's my ", "where are my ", "where did i ", "find my ",
    "connected to the ", "access to the internet", "search the web", "look up ",
];

/// Requests with these words want something on the computer to be different afterwards.
const CHANGES: &[&str] = &[
    "fix", "create", "write", "save", "delete", "remove", "rename", "move", "copy", "install", "uninstall", "update", "upgrade",
    "edit", "change", "replace", "add", "convert", "make", "append", "commit", "push", "send", "upload", "enable", "disable",
    "configure", "set", "clean",
];

/// The ones that can't be meant for the answer itself, as in "write a summary".
const REPAIRS: &[&str] = &[
    "fix", "repair", "correct", "rename", "delete", "remove", "move", "copy", "replace", "edit", "modify", "change", "update",
    "upgrade", "install", "uninstall", "append",
];

const LOCAL: &[&str] = &[
    "file", "files", "folder", "folders", "directory", "directories", "port", "ports", "process", "processes", "disk", "memory",
    "ram", "cpu", "system", "computer", "machine", "laptop", "pc", "network", "wifi", "service", "services", "package",
    "packages", "browser", "website", "page", "repo", "repository", "script", "code", "tests", "log", "logs", "server",
    "database", "mcp", "command", "terminal", "config", "spreadsheet", "csv", "excel", "pdf", "document", "documents", "ip",
    "host", "kernel", "battery", "uptime", "username", "screenshot", "download", "downloads", "desktop", "instance", "container",
    "docker", "project", "photos", "images", "drive", "users", "gateway", "commits", "branch", "app", "apps", "version",
    "backup", "backups", "containers", "programs",
];

/// Words that make a question about this computer instead of computers in general.
const HERE: &[&str] = &[
    "my", "this", "here", "these", "our", "i", "installed", "running", "open", "listening", "logged", "connected", "mounted",
    "free", "left", "current", "currently", "now", "today", "there", "available", "active", "enabled", "using",
];

const QUESTION: &[&str] = &[
    "how", "which", "what", "is", "are", "does", "do", "who", "where", "when", "why", "has", "have", "did", "was", "were",
    "what's", "whats", "who's", "where's", "how's",
];

/// These ask for an explanation, which needs no tool.
const HOW_TO: &[&str] = &[
    "how do i", "how do you", "how to", "how can i", "how would", "how should", "should i", "define ", "teach me",
    "what do you think", "what can you do", "who are you", "why should", "when should", "what should", "what can i",
];

/// These do too, unless they are about something here.
const EXPLAIN: &[&str] = &[
    "how does", "what is a ", "what is an ", "what are the difference", "what is the difference", "explain", "why ", "what does",
    "tell me about",
];

/// Commands that run tests, by the words in them that never change.
const RUNNERS: &[&str] = &[
    "-m unittest", "-m pytest", "pytest", "cargo test", "cargo nextest", "npm test", "npm run test", "npx jest", "npx vitest",
    "yarn test", "pnpm test", "bun test", "deno test", "go test", "make test", "make check", "ctest", "mvn test", "gradle test",
    "gradlew test", "dotnet test", "rspec", "phpunit", "tox", "node --test", "zig test", "swift test", "mix test",
];
/// What starts such a command in an environment of its own.
const LAUNCHERS: &[&str] = &["uv run", "poetry run", "pipenv run", "pdm run", "hatch run", "rye run", "bundle exec", "npx"];
/// These stand in front of a command, or follow one, and are no part of it.
const LEADS: &[&str] = &[
    "run", "runs", "running", "rerun", "with", "using", "use", "via", "by", "through", "until", "till", "that", "so", "and",
    "then", "call", "start", "execute", "try", "do", "is", "it's", "to", "in", "or", "but", "if", "when", "again", "please",
    "from", "while", "for", "on", "which", "because",
];

/// Whether a command runs tests. If the user hasn't `named` one, any script or target that is
/// called after them does.
pub fn is_test(command: &str, named: Option<&str>) -> bool {
    if named.is_some_and(|n| command.contains(n)) {
        return true;
    }
    crate::policy::parts(command).iter().any(|words| {
        let Some(program) = crate::policy::name_of(words) else { return false };
        let line = words.join(" ");
        let start = |s: &&str| s.split(' ').next() == Some(program.as_str());
        let runs = |r: &&str| match r.strip_prefix("-m ") {
            Some(_) => ["py", "python", "python3", "coverage"].contains(&program.as_str()),
            None => start(r),
        };
        let about = |w: &String| {
            !w.contains(' ') && w.to_lowercase().split(|c: char| !c.is_alphabetic()).any(|w| ["test", "tests"].contains(&w))
        };
        let scripts =
            ["python", "python3", "node", "bash", "sh", "ruby", "perl", "php", "make", "just", "npm", "yarn", "pnpm", "bun"];
        !words.iter().any(|w| w == "add" || w == "install")
            && (RUNNERS.iter().any(|r| whole(&line, r) && (runs(r) || LAUNCHERS.iter().any(start)))
                || named.is_none() && (scripts.contains(&program.as_str()) && words.iter().any(about) || about(&program)))
    })
}

/// What runs or translates a script, and what builds or starts a whole project.
const SCRIPTS: &[&str] = &[
    "python", "python3", "node", "bash", "sh", "ruby", "perl", "php", "lua", "java", "javac", "gcc", "g++", "cc", "rustc", "tsc",
];
const BUILDERS: &[&str] = &["cargo", "npm", "pnpm", "yarn", "go", "uv", "make", "mvn", "gradle"];
const TARGETS: &[&str] =
    &["build", "run", "test", "check", "start", "install", "ci", "lint", "clippy", "vet", "compile", "package"];
/// After a command the sentence goes on with one of these, or with a verb such as "gives" or "crashes".
const GOES_ON: &[&str] = &[
    "it", "i", "we", "you", "and", "but", "the", "a", "an", "there", "then", "with", "now", "always", "still", "because", "when",
    "if", "after", "on", "in", "for", "to", "again", "please", "so", "or", "is", "isn't", "does", "doesn't", "has", "which",
    "that", "won't", "can't", "should", "must", "would", "will", "only", "as", "at", "nothing", "no", "every", "each", "once",
    "just", "not", "never", "from", "this",
];
const VERBS: &[&str] = &[
    "giv", "show", "say", "throw", "rais", "print", "return", "fail", "crash", "break", "stop", "exit", "hang", "report",
    "complain", "produc", "end", "output", "display", "get", "work",
];
const MENDS: &[&str] = &["fix", "repair", "correct", "solve", "debug"];
/// Signs that a command fails, and isn't only spoken of.
const WRONG: &[&str] = &[
    "error", "fail", "crash", "wrong", "instead of", "should ", "denied", "broken", "bug", "hang", "exception", "traceback",
    "panic", "nothing", "n't work", "not work", "n't run", "not run", "n't start", "not start", "to work", "work again",
];
/// Commands that may do harm even if they fail, so the model or the user has to decide.
const RISKY: &[&str] = &[
    "deploy", "publish", "release", "push", "upload", "send", "mail", "delet", "remov", "clean", "purge", "drop", "reset",
    "migrat",
];

/// "Find out why and fix it", "get it to run".
pub fn wants_repair(request: &str) -> bool {
    let low = request.to_lowercase().replace('’', "'");
    let works = |o: String| words(&o).iter().any(|w| w.starts_with("work") || w.starts_with("run"));
    clauses(&low).iter().any(|c| order(c, MENDS).is_some() || order(c, &["make", "get"]).is_some_and(works))
}

/// The command that doesn't work and shall: "python3 sum.py prices.txt gives an error. Fix it."
/// `exists` tells whether there is such a file.
pub fn failing_command(request: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    let low_request = request.to_lowercase().replace('’', "'");
    if !wants_repair(request) || forbids(&low_request, &["run", "start", "execute", "call"], |_| true) {
        return None;
    }
    // "Fix the wrong word in its help" doesn't say so.
    let fails = |command: &str| {
        let mends = |s: &str| words(s).iter().any(|w| MENDS.contains(w));
        let told = |s: &&str| WRONG.iter().any(|w| s.contains(w)) && (s.contains(&command.to_lowercase()) || !mends(s));
        sentences(&low_request).iter().any(told) && !RISKY.iter().any(|r| command.to_lowercase().contains(r))
    };
    let goes_wrong = |w: &str| VERBS.iter().any(|v| w.starts_with(v));
    let argument = |w: &str| w.starts_with('-') || w.contains(['.', '/', '_', ':', '=', '*']) || w.contains(char::is_numeric);
    request.lines().find_map(|line| {
        let all: Vec<&str> = line.split_whitespace().map(|w| w.trim_start_matches('(')).collect();
        (0..all.len()).find_map(|i| {
            let mut command: Vec<&str> = Vec::new();
            let joins = |w: &&str| matches!(*w, "&&" | "||" | "|" | ";");
            let from = all[i].as_ptr() as usize - line.as_ptr() as usize;
            let quote = all[i].chars().next().filter(|c| "`\"'".contains(*c));
            // Half of a command is another command.
            if quote.is_none() && (line[..from].matches('`').count() % 2 == 1 || i > 0 && joins(&all[i - 1])) {
                return None;
            }
            if let Some(quote) = quote {
                command = line[from..].split(quote).nth(1)?.split(' ').collect();
            } else {
                for w in &all[i..] {
                    let arg = w.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
                    let low = arg.to_lowercase();
                    if !command.is_empty() && !argument(arg) && (GOES_ON.contains(&low.as_str()) || goes_wrong(&low)) {
                        break;
                    }
                    command.push(arg);
                    if arg != *w {
                        break;
                    }
                }
            }
            if all.get(i + command.len()).is_some_and(|w| w.starts_with("work")) {
                return None;
            }
            let before = if i > 0 { bare(all[i - 1]).to_lowercase() } else { String::new() };
            let runs = before.starts_with("run");
            // "The README says `make install`."
            let quoted = ["say", "says", "reads", "called", "mentions"].contains(&before.as_str());
            let fits = |part: &[&str]| {
                let Some((program, rest)) = part.split_first() else { return false };
                program.starts_with("./") && exists(program)
                    || SCRIPTS.contains(program) && rest.iter().any(|w| *w == "-m" || exists(w))
                    || BUILDERS.contains(program) && rest.first().is_some_and(|w| TARGETS.contains(w))
                    || *program == "make" && command.len() == 1 && (runs || all.get(i + 1).is_some_and(|w| goes_wrong(w)))
            };
            let fits = if quote.is_some() { command.split(joins).any(fits) } else { fits(&command) };
            Some(command.join(" ")).filter(|c| fits && !quoted && fails(c))
        })
    })
}

/// "Test" is about the tests before one of these, but not in "the test page".
const AFTER_TEST: &[&str] = &[
    "suite", "case", "cases", "file", "files", "pass", "passes", "passing", "fail", "fails", "failing", "failed", "is", "are",
    "so", "until", "and", "again", "that", "which", "in", "it", "should", "must", "has", "have", "runs", "run", "with", "for",
    "from", "now", "please", "green", "succeed", "succeeds", "to", "works", "work",
];

fn speaks_of_tests(part: &str) -> bool {
    let raw: Vec<&str> = part.split_whitespace().collect();
    raw.iter().enumerate().any(|(i, w)| match bare(w) {
        "tests" => true,
        "test" => w.ends_with(|c: char| ".,;:!?)".contains(c)) || raw.get(i + 1).is_none_or(|n| AFTER_TEST.contains(&bare(n))),
        name if scan::is_file(name) => name.contains("test") && raw.get(i + 1).is_some_and(|n| bare(n) == "pass"),
        name => name.starts_with("test_"),
    })
}

/// Whether a request is done only when tests pass. "Which tests fail?" is not, and neither is one
/// that forbids to change something or to run them.
pub fn wants_tests(request: &str) -> bool {
    let low = request.to_lowercase().replace('’', "'");
    let parts: Vec<&str> = sentences(&low).into_iter().flat_map(|s| s.split(", ")).collect();
    let orders = |verbs: &[&str]| parts.iter().any(|p| order(p, verbs).is_some());
    let has = |words: &[&str], list: &[&str]| words.iter().any(|w| list.contains(w));
    let mending = orders(MENDS);
    let working = orders(MAKING) || orders(CHANGING);
    let told = ["if", "whether", "when", "which", "who", "what", "how", "say", "says", "section", "comment", "sentence"];
    // "Fix a.py. The tests run with pytest": there is no other reason to say so. But "add a hook. It runs
    // pytest" and "I run them with pytest every night" only tell.
    let texts = ["readme", "readme.md", "docs", "documentation", "workflow", "hook", "pipeline", "makefile", "ci"];
    let named = |p: &str| {
        let Some(at) = RUNNERS.iter().filter(|r| whole(p, r)).filter_map(|r| p.find(r)).min() else { return false };
        let (before, after) = (words(&p[..at]), words(&p[at..]));
        let tests = ["test", "tests", "check", "verify", "try"];
        order(p, MAKING).or(order(p, CHANGING)).is_none()
            && !p.contains('?')
            && !has(&before, &told)
            && !has(
                &before,
                &["that", "i", "we", "it", "they"][..if before.contains(&"with") || before.contains(&"using") { 3 } else { 5 }],
            )
            && (has(&before, &tests)
                || before.first().is_some_and(|w| ["run", "rerun"].contains(w))
                || has(&after, &["must", "should", "check", "verify"])
                || after.windows(2).any(|w| w == ["the", "tests"]))
    };
    let named = working && !has(&words(&low), &texts) && parts.iter().any(|p| named(p));
    let meant = parts.iter().any(|p| {
        let words = words(p);
        let runs = RUNNERS.iter().any(|r| whole(p, r));
        if !speaks_of_tests(p) && !(runs && has(&words, &["passes", "succeeds"])) {
            return mending && has(&words, FAILS) && runs;
        }
        // "The badge is shown if they pass" and "a list of tests that pass" set no aim.
        let aim = words.iter().position(|w| ["pass", "passes", "passing", "succeed", "succeeds", "green"].contains(w));
        let aimed = aim.is_some_and(|i| {
            let before = &words[..i];
            let gets = before.iter().position(|w| ["make", "get", "until", "till"].contains(w));
            let gets = gets.is_some_and(|g| !has(&before[g..], &["of", "that", "list", "table"]));
            !has(before, &told)
                && (gets || working && has(before, &["so", "sure", "check", "ensure", "still", "must", "should", "have", "to"]))
        });
        let object = |p: &str| {
            order(p, MENDS).is_some_and(|o| {
                speaks_of_tests(
                    o.split_whitespace().skip(1).take(4).collect::<Vec<_>>().join(" ").split(" in ").next().unwrap_or(""),
                )
            })
        };
        aimed || object(p) || mending && has(&words, FAILS)
    });
    (meant || named)
        && !forbids(&low, &["fix", "change", "edit", "modify", "touch"], |o| {
            has(o, &["anything", "nothing", "code", "something"])
        })
        && !forbids(&low, &["run", "running", "start", "execute", "call"], |o| {
            has(o, &["tests", "test", "them"]) || RUNNERS.iter().any(|r| whole(&o.join(" "), &r.replace('-', "")))
        })
}
const FAILS: &[&str] = &["fail", "fails", "failing", "failed", "failure", "failures", "broken", "red", "error", "errors"];

/// Whether a request forbids one of these things, and what comes after the verb fits: "don't change
/// anything", "without running them", "change nothing". It has to be in lower case.
fn forbids(low: &str, verbs: &[&str], fits: impl Fn(&[&str]) -> bool) -> bool {
    clauses(&low.replace("thing but ", "thing except ")).iter().any(|c| {
        let words = words(c);
        let stem = |w: &str| w.trim_end_matches("ing").trim_end_matches('e').to_string();
        (0..words.len()).any(|i| {
            // "It does not change anything" tells, "don't change anything" orders.
            let never = |k: usize| NEVER.contains(&words[k]) && !(k > 0 && TELLS.contains(&words[k - 1]));
            let after = &words[i + 1..];
            verbs.iter().any(|v| *v == words[i] || stem(v) == stem(words[i]))
                && ((i.saturating_sub(3)..i).any(never) || after.first() == Some(&"nothing"))
                && !after.iter().any(|w| ["else", "other", "except", "in", "outside"].contains(w))
                && fits(after)
        })
    })
}

fn clauses(text: &str) -> Vec<&str> {
    let parts = sentences(text).into_iter().flat_map(|s| s.split([',', ':', '(', ')']));
    parts.flat_map(|c| c.split(" but ")).flat_map(|c| c.split(" and ")).collect()
}

/// Whether nothing may be saved yet: "don't save it", "just show me", "ask me before you write".
pub fn hold(request: &str) -> bool {
    let low = request.to_lowercase().replace('’', "'");
    let file = |after: &[&str]| {
        let object = after.iter().find(|w| !["to", "the", "this", "that", "any", "my"].contains(w));
        object.is_none_or(|w| ["it", "them", "file", "files", "anything", "nothing", "original", "yet"].contains(w))
    };
    let shows = |clause: &&str| {
        let words = words(clause);
        let small = ["just", "only", "please", "then", "first", "but", "as", "a", "now", "to"];
        let verb = words.iter().find(|w| !small.contains(w));
        verb.is_some_and(|v| ["show", "ask", "print", "tell", "send", "suggest", "suggestion"].contains(v))
            && words.iter().any(|w| ["just", "only", "first", "before"].contains(w))
    };
    let stays = ["dry run", "leave the file", "keep the file", "leave the original", "keep the original", "original must"];
    let approves = |clause: &&str| {
        let looks = ["see", "look", "check", "review", "read", "approve", "confirm"];
        let sees = |lead: &&str| clause.split_once(lead).is_some_and(|(_, w)| looks.iter().any(|l| w.starts_with(l)));
        words(clause).iter().any(|w| ["first", "before"].contains(w))
            && (["let me ", "i want to ", "i'd like to ", "i would like to "].iter().any(sees)
                || ["my ok", "my approval", "with me"].iter().any(|w| clause.contains(w)))
    };
    stays.iter().any(|s| low.contains(s))
        || clauses(&low).iter().any(approves)
        || forbids(&low, &["save", "write", "change", "touch", "edit", "modify", "overwrite"], file)
        || clauses(&low).iter().any(shows)
}

/// The command for the tests that have to pass, if the request names it.
pub fn test_command(request: &str) -> Option<String> {
    if !wants_tests(request) {
        return None;
    }
    request.lines().find_map(|line| {
        let mut all: Vec<(usize, &str)> =
            RUNNERS.iter().flat_map(|r| line.match_indices(r)).filter(|(i, r)| ends_here(line, *i, r.len())).collect();
        all.sort_by_key(|(i, r)| (*i, std::cmp::Reverse(r.len())));
        all.into_iter().find_map(|(at, runner)| named_command(line, at, runner))
    })
}

/// The whole command around the words that tell what it is.
fn named_command(line: &str, at: usize, runner: &str) -> Option<String> {
    for quote in ['`', '"', '\''] {
        let (before, after) = (&line[..at], &line[at..]);
        if before.matches(quote).count() % 2 == 1
            && let (Some(from), Some(to)) = (before.rfind(quote), after.find(quote))
        {
            return Some(line[from + 1..at + to].trim().to_string());
        }
    }
    let word_before = |i: usize| line[..i].trim_end().rfind([' ', '\t', '(']).map_or(0, |i| i + 1);
    let mut start = if line[..at].ends_with([' ', '\t', '(']) || at == 0 { at } else { word_before(at) };
    if runner.starts_with('-') {
        start = word_before(at);
    }
    loop {
        let before = line[..start].trim_end();
        if let Some(l) = LAUNCHERS.iter().find(|l| before.ends_with(**l) && ends_here(before, before.len() - l.len(), l.len())) {
            start = before.len() - l.len();
        } else if !before.is_empty() && line[word_before(start)..before.len()].contains('=') {
            start = word_before(start);
        } else {
            break;
        }
    }
    // Only what looks like an argument belongs to it: "pytest -q tests/ until it passes".
    let (mut end, mut option) = (at + runner.len(), false);
    let mut next = "";
    for word in line[end..].split_inclusive(' ') {
        let raw = word.trim();
        // "./..." is an argument, "tests/)." the end of a sentence.
        let arg =
            raw.trim_end_matches(if raw.contains("...") { &[',', ')', ';'][..] } else { &['.', ',', ')', ';', '!', '?'][..] });
        let value = option && !LEADS.contains(&arg);
        if !(arg.is_empty() || value || arg.starts_with('-') || arg.contains(['.', '/', '_', ':', '=', '*'])) {
            next = raw;
            break;
        }
        end += word.trim_end().len() - (raw.len() - arg.len());
        if arg != raw {
            break;
        }
        end += word.len() - word.trim_end().len();
        option = arg.starts_with('-') && !arg.contains('=') && arg.len() > 1;
    }
    let (lead, command) = (line[word_before(start)..start].trim().to_lowercase(), line[start..end].trim_end());
    let led = lead.is_empty() || lead.ends_with(['(', ':', '$', '.', ';', '!']) || LEADS.contains(&bare(&lead));
    // "Fix a.py to make test cases pass", and "go test it".
    let prose = ["pass", "case", "cases", "suite", "it", "them", "the", "a", "this", "that", "if", "whether", "green"];
    // "Pytest is not installed, use ..."
    let before = line[..start].rsplit([',', '.', ';', ':']).next().unwrap_or("");
    let after = line[end..].split([',', '.', ';']).next().unwrap_or("");
    let denied = words(&format!("{before} {after}").to_lowercase()).iter().any(|w| NEVER.contains(w) || *w == "instead");
    (led && !prose.contains(&bare(next)) && !denied).then(|| command.to_string())
}

/// "Write a.py and run it": any command will do.
fn wants_run(request: &str) -> bool {
    let low = request.to_lowercase();
    let object = |o: String| words(&o).get(1).is_some_and(|w| ["it", "them", "this", "that", "the"].contains(w));
    clauses(&low).iter().any(|c| order(c, &["run", "execute", "test", "try"]).is_some_and(object))
}

/// What is missing if the user wants tests to pass, or a command to work.
pub fn tests(request: &str, proofs: &[Proof]) -> Option<Problem> {
    let strict = wants_tests(request) || wants_repair(request) && proofs.iter().any(|p| p.test);
    // A story isn't run, and what was only looked at or fetched is run in many other ways.
    let code = |p: &Proof| {
        let mut words = p.args.split_whitespace();
        let ends = [words.next(), words.next_back()];
        ends.into_iter().flatten().filter_map(|w| w.rsplit_once('.')).any(|(_, e)| CODE.contains(&e))
    };
    let wrote = proofs.iter().any(|p| p.ok && !p.looks && !p.ran && code(p));
    if !strict && !(wrote && wants_run(request)) {
        return None;
    }
    let last = proofs.iter().rev().find(|p| p.test || !strict && p.ran);
    if last.is_none() && proofs.iter().all(|p| p.looks) {
        return Some(Problem::Unchanged(wants_change(request).unwrap_or(one_line(request, 200))));
    }
    if untested(proofs, !strict) || last.is_none() {
        return Some(Problem::NotTested);
    }
    let last = last?;
    let mut lines = last.out.lines().rev();
    // Small models forget the exit code when they write a test.
    let says_so = |l: &&str| {
        // The name of "test_fails_on_zero ... ok" says nothing.
        let name = |w| if str::contains(w, '_') && w.starts_with("test") { "test" } else { w };
        let low = l.to_lowercase().split_whitespace().map(name).collect::<Vec<_>>().join(" ");
        let has = |these: &[&str]| words(&low).iter().any(|w| these.contains(w));
        !low.ends_with(" ok")
            && has(&["test", "tests"])
            && has(&["fail", "fails", "failed"])
            && !has(&["0", "no", "none", "not", "passed"])
    };
    let telling = |l: &&str| !l.trim().is_empty() && !l.starts_with('[');
    let error = match last.ok {
        true => lines.find(says_so).filter(|_| !strict)?,
        false => lines.clone().find(|l| l.contains("Error")).or(lines.find(telling)).unwrap_or("no output"),
    };
    Some(Problem::TestsFail(one_line(error, 160)))
}

/// Whether something was changed after the tests last ran, or any command if that will do.
pub fn untested(proofs: &[Proof], any: bool) -> bool {
    let tried = |p: &Proof| p.test || any && p.ran;
    proofs.iter().rposition(|p| p.ok && !p.looks && !tried(p)) > proofs.iter().rposition(tried)
}

/// The words of a text in lower case. A file name such as `say.py` is one, or it would be an order.
fn words(low: &str) -> Vec<&str> {
    let mut all = Vec::new();
    for w in low.split_whitespace() {
        match bare(w) {
            file if scan::is_file(file) => all.push(file),
            _ => all.extend(w.split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty())),
        }
    }
    all
}

/// A request in lower case, without the "can you please" in front.
fn to_the_point(request: &str) -> String {
    let polite = [
        "please ", "can you ", "could you ", "would you ", "hey ", "hi ", "hello ", "ok ", "okay ", "now ", "so ", "just ",
        "sahayak ",
    ];
    let low = request.trim().to_lowercase().replace('’', "'");
    let mut rest = low.as_str();
    while let Some(r) = polite.iter().find_map(|p| rest.strip_prefix(p)) {
        rest = r.trim_start();
    }
    rest.to_string()
}

/// The part of a sentence, in lower case, that orders one of these things: "find the logs and delete them".
pub fn order(sentence: &str, verbs: &[&str]) -> Option<String> {
    let point = to_the_point(sentence);
    let words = words(&point);
    let question = ["how", "what", "which", "whether", "should", "could", "would", "if", "to"];
    // "Change a.py?" and "Would you change anything?" are questions, "Can you change it?" is not.
    let asks = sentence.trim_end().ends_with('?') && !sentence.contains(',');
    if asks && (point.len() == sentence.trim().len() || words.contains(&"anything")) {
        return None;
    }
    let ordered = |i: &usize| {
        verbs.contains(&words[*i])
            && (*i == 0 || ["and", "then"].contains(&words[i - 1]) && !words[..i - 1].iter().any(|w| question.contains(w)))
    };
    let verb = words[(0..words.len()).find(ordered)?];
    // A word is a part of the sentence that it was taken from.
    Some(point[verb.as_ptr() as usize - point.as_ptr() as usize..].to_string())
}

/// What the user wants changed, in their words.
fn wants_change(request: &str) -> Option<String> {
    let what = sentences(request).into_iter().find_map(|s| order(s, REPAIRS)).filter(|_| !hold(request))?;
    let as_said = request.to_lowercase().find(&what).and_then(|at| request.get(at..at + what.len()));
    Some(one_line(as_said.unwrap_or(&what), 200))
}

fn changing(words: &[&str]) -> bool {
    words.iter().any(|w| CHANGES.contains(w) || REPAIRS.contains(w))
}

/// Whether a request is a question that wants no change: "is there anything wrong with a.yaml?"
/// "Can you look into it?" may want one.
pub fn only_asks(request: &str) -> bool {
    let low = request.trim().to_lowercase().replace('’', "'");
    let orders = [
        "can you", "could you", "would you", "will you", "do you mind", "what about", "how about", "why not", "why don't",
        "can we", "could we", "shall we",
    ];
    // "Sort the names, ok?" is no question.
    let last = sentences(&low).pop().unwrap_or_default();
    let begins =
        ["can", "could", "should", "would", "any", "anything", "am", "if", "whose", "isn't", "aren't", "doesn't", "don't"];
    let asks = words(last).iter().take(3).any(|w| QUESTION.contains(w) || begins.contains(w));
    low.ends_with('?') && asks && !changing(&words(&low)) && !orders.iter().any(|o| low.contains(o))
}

/// Whether the answer announces a change that nobody has ordered. Who asks what is wrong with a file
/// doesn't want it changed yet.
pub fn only_offers(request: &str, answer: &str) -> bool {
    let changes = |s: &str| changing(&words(&s.to_lowercase()));
    request.trim_end().ends_with('?') && !changes(request) && announces(&split_code(answer).0).is_some_and(|s| changes(&s))
}

/// Whether a request can only be answered by doing or looking at something.
pub fn needs_action(request: &str) -> bool {
    let low = to_the_point(request);
    let low = low.as_str();
    if HOW_TO.iter().any(|p| low.starts_with(p)) {
        return false;
    }
    let words = words(low);
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let first = |list: &[&str]| words.first().is_some_and(|w| list.contains(w));
    let last = |list: &[&str]| words.last().is_some_and(|w| list.contains(w));
    let asks = |i: usize| words.get(i).is_some_and(|w| QUESTION.contains(w));
    let question = asks(0) || low.starts_with("tell me ") && asks(2);
    let target = scan::facts(request).iter().any(|f| matches!(f.kind, Kind::Ip | Kind::Url | Kind::Path | Kind::Host));
    // "Which command shows who is logged in?", "What is the fastest way to ...", "Is a USB stick in use ...?"
    let pair = |a: &[&str], b: &[&str]| words.windows(2).any(|w| a.contains(&w[0]) && b.contains(&w[1]));
    let asks_how = pair(&["command", "way", "shortcut"], &["to", "for", "that", "shows", "lists", "prints", "displays"]);
    let mine = has(&["my", "this", "here", "these", "our", "me"]);
    let general = has(&["a", "an", "mean", "means"]) && !mine && (question || first(&["describe", "explain"]));
    if !target && question && asks_how {
        return false;
    }
    if !target && !general && ONLY_HERE.iter().any(|p| low.contains(p)) {
        return true;
    }
    // "Explain this code: ..." has all that it takes in it.
    let brings = |sep: &str| low.split_once(sep).is_some_and(|(_, text)| text.split_whitespace().count() > 1);
    let itself = first(&["describe", "explain"]) && general
        || first(&[
            "explain", "summarize", "summarise", "review", "translate", "improve", "describe", "analyze", "analyse", "shorten",
            "proofread", "format", "rephrase",
        ]) && [": ", "\n", " '", " \"", " \u{201c}"].into_iter().any(brings);
    if !target
        && (itself
            || has(&["poem", "story", "joke", "essay", "haiku", "song"])
            || EXPLAIN.iter().any(|p| low.starts_with(p)) && !has(&["my", "this", "here", "these", "our"]))
    {
        return false;
    }
    let state = &["running", "installed", "listening", "mounted"];
    let switched = first(&["is", "are"]) && last(&["on", "off", "up", "down", "online", "offline"]);
    let here = target || has(HERE) || low.starts_with("how m") || asks_which(request) || switched;
    let ordered = || sentences(request).into_iter().any(|s| order(s, ORDERS_HERE).is_some());
    // The last ones ask for what nobody can know from memory.
    first(ORDERS)
        || (target || has(LOCAL)) && if question { here } else { has(ACTIONS) }
        || (target || has(LOCAL) || has(DEVICES)) && (ordered() || switched)
        || question && (has(&["latest", "currently", "today", "now", "yesterday"]) || low.starts_with("what time") || last(state))
        || has(&["price", "weather", "news"])
}

/// Ways to say that it could not be done,
const GAVE_UP: &[&str] = &[
    "fail", "couldn't", "could not", "can't", "cannot", "unable", "not able", "denied", "refused", "not found", "doesn't exist",
    "does not exist", "not exist", "no such", "blocked", "not allowed", "have permission", "need permission",
    "requires permission", "root permission", "insufficient permission", "only root", "didn't work", "did not work",
];

/// or that something else is wrong.
const TROUBLE: &[&str] = &[
    "error", "timed out", "timeout", "missing", "not installed", "unreachable", "not available", "seems down", "is down",
    "appears to be down", "invalid", "stopped", "cancelled", "offline", "problem", "not responding",
];

/// Whether the answer mentions that something went wrong. "No errors" doesn't count, nor does
/// "the missing comma" if that is what the request calls it.
fn admits(low: &str, request: &str) -> bool {
    mentions(low, request, GAVE_UP) || mentions(low, request, TROUBLE)
}

fn mentions(low: &str, request: &str, list: &[&str]) -> bool {
    list.iter().any(|w| {
        low.match_indices(w).any(|(i, _)| {
            let mut before = low[..i].split_whitespace().rev().take(3);
            let and_next: Vec<&str> = low[i..].split_whitespace().take(w.split(' ').count() + 1).collect();
            let quotes = request.contains(and_next.join(" ").trim_end_matches(|c: char| !c.is_alphanumeric()));
            let denied = low[..i].trim_end().ends_with(" not") || low[..i].trim_end().ends_with("n't");
            !quotes && !denied && !before.any(|b| ["no", "without", "any", "zero", "0", "never", "nothing"].contains(&b))
        })
    })
}

/// Signs in the output of a "successful" command that the result means less than it seems.
const WARNINGS: &[&str] = &[
    "host seems down", "0 hosts up", "permission denied", "access is denied", "access denied", "command not found",
    "is not recognized", "timed out", "connection refused", "no such file or directory", "network is unreachable",
    "could not resolve", "name or service not known", "failed to resolve", "operation not permitted", "requires root",
    "temporary failure in name resolution", "no route to host", "[not confirmed:",
];

/// A line saying that a command which "worked" did not do what was wanted. Long outputs are
/// left alone: there, such words are usually part of the content, as in a log file.
pub fn warning(out: &str) -> Option<String> {
    let hit = |l: &&str| {
        let l = l.to_lowercase();
        WARNINGS.iter().any(|w| l.contains(w))
    };
    (out.len() < 4000).then(|| out.lines().find(hit)).flatten().map(|l| one_line(l, 160))
}

/// How the hints begin that a result may show less than there is.
const HINTS: &[&str] = &[
    " let nothing through. It got ", " leaves out ", "grep minds capital letters.", "` found nothing. Then xargs ", DOUBLES,
    SOME_PORTS, OVERLOOKED,
];

pub const DOUBLES: &str = "uniq -d shows only what is there more than once";
pub const SOME_PORTS: &str = "these were not all ports, and the user wants all of them";

fn hint(p: &Proof) -> Option<&str> {
    p.out.lines().rev().find(|l| l.starts_with('[') && HINTS.iter().any(|h| l.contains(h)))
}

/// The hint in the last result that showed something. A command that deletes a file shows nothing.
fn last_hint(proofs: &[Proof]) -> Option<&str> {
    let shows = |p: &Proof| p.looks || p.out.lines().any(|l| !l.trim().is_empty() && !l.starts_with(['[', '(']));
    proofs.iter().rev().find(|p| p.ok && (shows(p) || hint(p).is_some())).and_then(hint)
}

/// Whether a request is about a folder with everything below it.
pub fn whole_tree(request: &str) -> bool {
    let low = request.to_lowercase();
    let all = ["tree", "recursive", "subfolder", "subdir", "sub-folder", "sub-dir", " under ", "anywhere"];
    let not = ["not ", "n't ", "without", "only", "except", "non-"];
    all.iter().any(|w| low.contains(w)) && !not.iter().any(|w| low.contains(w))
}

/// Whether a request is about a text no matter how it is written.
pub fn any_case(request: &str) -> bool {
    let low = request.to_lowercase();
    ["insensitiv", "any case", "any-case", "ignoring case", "ignore case", "regardless of case"].iter().any(|w| low.contains(w))
}

/// The last hint, if it says that not all is shown of what the request is about.
fn shows_less<'a>(request: &str, proofs: &'a [Proof]) -> Option<&'a str> {
    let hint = last_hint(proofs)?;
    let deep = ["find ", "**", " -r", " -R", "du ", "tree ", "--recursive"];
    let went_deeper = proofs.iter().any(|p| deep.iter().any(|d| p.args.contains(d)));
    // For a share, both are needed: the part and all of it.
    let named = hint.split('"').nth(1).unwrap_or("").to_lowercase();
    let asked_for = || proofs.iter().any(|p| p.args.to_lowercase().contains(&named));
    let less = hint.contains(" leaves out ") && whole_tree(request) && !went_deeper
        || hint.contains("grep minds capital letters.") && any_case(request)
        || hint.contains(SOME_PORTS)
        || hint.contains(OVERLOOKED) && !asked_for();
    less.then_some(hint)
}

const DONE_CHANGE: &[&str] = &[
    "created", "saved", "wrote", "written", "updated", "modified", "edited", "changed", "deleted", "removed", "renamed", "moved",
    "copied", "added", "replaced", "fixed", "repaired", "corrected", "installed", "appended", "sent", "uploaded", "committed",
    "pushed", "configured", "enabled", "disabled", "converted",
];

const DONE_ANY: &[&str] = &[
    "ran", "run", "executed", "scanned", "tested", "checked", "verified", "searched", "opened", "downloaded", "visited",
    "launched", "started", "completed", "performed", "analyzed", "analysed", "inspected", "read", "listed", "found", "confirmed",
];

/// Sentences that suggest or describe rather than report. Their numbers are not claims.
const HEDGES: &[&str] = &[
    "by default", "usually", "typically", "for example", "e.g.", "such as", "generally", "commonly", "you can", "you could",
    "you may", "you might", "you should", "try ", "would ", "recommend", "consider", "if you", "let me know", "maximum",
    "standard", "known as", "normally", "often",
];

pub fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        // A command like `find . -exec rm {} \;` stays in one piece.
        let paired = line.matches('`').count() % 2 == 0;
        let (mut start, mut quoted) = (0, false);
        for (i, c) in line.char_indices() {
            quoted ^= paired && c == '`';
            let ends = matches!(c, '.' | '!' | '?') && line[i + c.len_utf8()..].starts_with([' ', '*', '"']);
            if (ends || c == ';') && !quoted {
                out.push(&line[start..i + c.len_utf8()]);
                start = i + c.len_utf8();
            }
        }
        out.push(&line[start..]);
    }
    out.retain(|s| !s.trim().is_empty());
    out
}

/// The answer without its ``` blocks, and the blocks. Each comes with whether it can be the
/// output of something; a block of Python can't.
fn split_code(text: &str) -> (String, Vec<(bool, Vec<&str>)>) {
    let output = [
        "", "text", "txt", "plaintext", "console", "output", "log", "bash", "sh", "shell", "json", "csv", "yaml", "yml", "toml",
        "ini", "xml",
    ];
    let (mut prose, mut blocks) = (String::new(), Vec::new());
    let mut open: Option<(bool, Vec<&str>)> = None;
    for line in text.lines() {
        if let Some(language) = line.trim_start().strip_prefix("```") {
            match open.take() {
                Some(b) => blocks.push(b),
                None => open = Some((output.contains(&language.trim().to_lowercase().as_str()), Vec::new())),
            }
        } else if let Some((_, b)) = &mut open {
            b.push(line);
        } else {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    blocks.extend(open);
    (prose, blocks)
}

/// Whether a sentence reports a finished action, and whether that action changes something.
/// Unless a change was `asked` for, "Modified: a.txt" is a finding and not a claim.
fn claims(sentence: &str, asked: bool) -> Option<bool> {
    let low = sentence.to_lowercase().replace('’', "'");
    let words = words(&low);
    let unsure = [
        "not", "if", "would", "should", "could", "can", "can't", "cannot", "don't", "will", "once", "unable", "failed", "to",
        "please", "didn't", "couldn't", "wasn't", "haven't", "hasn't", "never", "no", "nothing", "none", "neither", "already",
        "0", "may", "might",
    ];
    // "None of the files were deleted."
    if words.first().is_some_and(|w| ["none", "no", "nothing", "neither", "0"].contains(w)) {
        return None;
    }
    // "Git does not have a name and an address configured."
    let lacks = words.windows(2).position(|w| w[1] == "have" && (w[0] == "not" || w[0].ends_with("n't")));
    for (i, w) in words.iter().enumerate().take(lacks.unwrap_or(words.len())) {
        let change = DONE_CHANGE.contains(w);
        let before = &words[i.saturating_sub(4)..i];
        let nothing = before.iter().any(|b| unsure.contains(b)) || words.get(i + 1) == Some(&"nothing");
        // "It was created on May 31" says how old it is, "on your desktop" doesn't.
        let dated = words.get(i + 1) == Some(&"on") && !matches!(words.get(i + 2), Some(&"your" | &"the"));
        if !change && !DONE_ANY.contains(w) || nothing || dated {
            continue;
        }
        let first_person = before.iter().any(|b| matches!(*b, "i" | "i've" | "we" | "we've"));
        let passive = before.ends_with(&["has", "been"]) || before.ends_with(&["have", "been"]);
        let leads = i == 0 && !matches!(*w, "run" | "read" | "found");
        let proud = before.last() == Some(&"successfully") || words.get(i + 1) == Some(&"successfully");
        if first_person || proud || (passive || leads) && (asked || !change) || asked && change {
            return Some(change);
        }
    }
    None
}

/// The last thing said is a plan instead of a result.
fn announces(prose: &str) -> Option<String> {
    let mut last = *sentences(prose).last()?;
    // "I will now remove them. Proceeding with deletion." Or "I will now look. Executing: `ls`"
    let command = last.split_once('`').filter(|(_, command)| command.trim_end().ends_with('`'));
    let label = command.map_or(last, |(label, _)| label);
    if words(label).len() < 6 && scan::facts(label).is_empty() {
        last = sentences(prose).into_iter().rev().nth(1).unwrap_or(last);
    }
    let low = last.trim().to_lowercase().replace('’', "'");
    let plan = [
        "i will now ", "i'll now ", "let me ", "i will try", "i'll try", "i am going to ", "i'm going to ", "now i will ",
        "now i'll ", "next, i will ", "next, i'll ", "i will proceed", "i'll proceed",
    ];
    let promise = ["remember", "in mind", "not ", "be ", "wait", "leave", "keep"].iter().any(|w| low.contains(w));
    // "I will delete it if you want."
    let offers = ["if", "once", "when", "until", "unless", "after"].iter().any(|w| low.contains(&format!(" {w} you")));
    // "I will now provide a brief summary" is nothing to call a tool for.
    let talk = ["provide", "give", "present", "summarize", "summarise", "conclude", "explain", "report", "answer", "describe"];
    let talks = low
        .split_once(" will ")
        .or(low.split_once("'ll "))
        .is_some_and(|(_, rest)| rest.split(' ').find(|w| *w != "now").is_some_and(|w| talk.contains(&w)));
    let begins = ["i'll ", "i will ", "proceeding "].iter().any(|p| low.starts_with(p)) && !promise;
    let plans = !talks && (begins || plan.iter().any(|p| low.contains(p)));
    (plans && !offers && !low.contains("let me know") && !low.ends_with('?')).then(|| one_line(last, 120))
}

/// Whether a file is to have a mistake in it, for example to try out a program that finds them.
pub fn wants_mistakes(request: &str) -> bool {
    let low = request.to_lowercase();
    let words = words(&low);
    let has = |these: &[&str]| these.iter().any(|w| words.contains(w));
    let brackets = ["bracket", "brackets", "parenthesis", "brace", "braces", "colon", "comma", "quote", "semicolon"];
    (has(&["error", "errors", "mistake", "mistakes", "bug", "bugs", "broken", "invalid", "wrong", "incomplete", "malformed"])
        || has(&["missing", "unclosed"]) && has(&brackets))
        && !has(&["fix", "repair", "correct", "debug", "solve", "without", "no"])
}

pub fn asks_how_many(request: &str) -> bool {
    let low = request.to_lowercase();
    let words = words(&low);
    words.windows(2).any(|w| w == ["how", "many"] || w == ["number", "of"]) || words.contains(&"count")
}

/// Whether a request wants to know the names of files or folders.
fn asks_which(request: &str) -> bool {
    let low = request.to_lowercase();
    let words = words(&low);
    let near = |i: usize| words[..i].iter().rev().take(4);
    // "Which five files", but not "what does this file do" or "which file format".
    let verbs = ["do", "does", "did", "is", "are", "was", "were", "can", "should", "will", "has", "have"];
    let kinds = ["format", "type", "system", "extension", "size", "structure", "permission", "server", "manager", "version"];
    let most = ["largest", "biggest", "smallest", "newest", "oldest", "latest", "longest"];
    ["file", "files", "folder", "folders", "directory", "directories"].iter().any(|thing| {
        words.iter().enumerate().filter(|(_, w)| *w == thing).any(|(i, _)| {
            let asked = near(i).take_while(|w| !verbs.contains(w)).any(|w| ["which", "what"].contains(w));
            let kind = words.get(i + 1).is_some_and(|w| kinds.contains(&w.trim_end_matches('s')));
            (asked || near(i).next().is_some_and(|w| most.contains(w))) && !kind
        })
    })
}

fn says_nothing_found(prose: &str) -> bool {
    let low = format!(" {}", prose.to_lowercase().replace('’', "'"));
    let other = ["longer", "need", "problem", "doubt", "matter", "further"];
    [
        " none", "nothing", "didn't find", "did not find", "not find any", " 0 open", "not open", "are closed", "is closed",
        "aren't any", "isn't any", " zero ", "not contain", "n't contain", "not mention", "n't mention", "not found",
    ]
    .iter()
    .any(|w| low.contains(w))
        || low.match_indices(" no ").any(|(i, _)| !other.iter().any(|w| low[i + 4..].starts_with(w)))
        || low.split_whitespace().any(|w| bare(w).trim_matches('*') == "0")
}

/// Whether `part` appears as a whole, so that 10.0.0.2 is not found in 10.0.0.20.
pub fn whole(text: &str, part: &str) -> bool {
    text.match_indices(part).any(|(i, _)| ends_here(text, i, part.len()))
}

fn ends_here(text: &str, at: usize, len: usize) -> bool {
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let mut after = text[at + len..].chars();
    let next = after.next();
    !text[..at].chars().next_back().is_some_and(joins)
        && !next.is_some_and(joins)
        && !(next == Some('.') && after.next().is_some_and(char::is_alphanumeric))
}

fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Evidence {
    low: String,
    /// Where the request ends in that. What it names is not shown by it.
    asked: usize,
    nums: HashSet<String>,
    /// Numbers in outputs. Only with these may an answer calculate.
    values: Vec<f64>,
    /// Sums and averages of the columns in each output: of all lines, and of those with each word
    /// of the request.
    sums: Vec<f64>,
    /// How many lines there are, in all and with each word of the request.
    counts: HashSet<usize>,
    /// If the request says what the names of files look like: how many there are, in all and in each folder.
    many: HashSet<usize>,
    /// How far the dates in outputs are from today.
    days: HashSet<u64>,
}

/// The number of a day such as 2026-12-26, to tell how far apart two are.
/// shortcut: other ways to write a date aren't read; add them when a tool that people use has one.
fn day(date: &str) -> Option<i64> {
    let parts: Vec<i64> = date.split('-').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [y, m @ 1..=12, d @ 1..=31] = parts[..] else { return None };
    // Counted from March, so that a leap day comes last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    Some(365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d)
}

impl Evidence {
    /// Lines with `no_number` don't count for numbers.
    fn new(parts: &[&str], outs: &[&str], request: &str, no_number: &dyn Fn(&str) -> bool) -> Self {
        let (mut low, mut asked) = (String::new(), 0);
        for p in parts.iter().chain(outs) {
            low.push_str(&p.to_lowercase().replace("\\\\", "/").replace('\\', "/"));
            low.push('\n');
            if asked == 0 && *p == request {
                asked = low.len();
            }
        }
        let nums = scan::numbers(&low.lines().filter(|l| !no_number(l)).collect::<Vec<_>>().join("\n"));
        let wanted = keywords(request);
        let (files, left_out) = patterns(&request.split_whitespace().map(bare).collect::<Vec<_>>());
        // "How many Python files are there?" counts those that end in .py.
        let meant = |l: &&String| {
            let name = l.split_whitespace().last().and_then(|p| p.rsplit('/').next()).unwrap_or("");
            let one_of = |all: &[String]| all.iter().any(|p| glob(&p.to_lowercase(), name));
            one_of(&files) && !one_of(&left_out)
        };
        let (mut counts, mut sums) = (HashSet::new(), Vec::new());
        let mut many = HashSet::new();
        for o in outs {
            let lines: Vec<String> = o.lines().filter(|l| !l.trim().is_empty()).map(str::to_lowercase).collect();
            // In the output of `find`, what stands in front of other names is a folder.
            let parents: HashSet<&str> =
                lines.iter().flat_map(|l| l.match_indices('/').map(|(i, _)| &l[..i])).filter(|p| !p.is_empty()).collect();
            let folders = lines.iter().filter(|l| parents.contains(l.as_str())).count();
            let fitting: Vec<&String> = lines.iter().filter(meant).collect();
            if !fitting.is_empty() {
                // All of them, those below each folder, and those right in it.
                let (mut below, mut right_in) = (HashMap::new(), HashMap::new());
                for l in &fitting {
                    l.match_indices('/').for_each(|(i, _)| *below.entry(&l[..i]).or_default() += 1);
                    if let Some((folder, _)) = l.rsplit_once('/') {
                        *right_in.entry(folder).or_default() += 1;
                    }
                }
                let of = |all: &HashMap<&str, usize>, p: &&str| all.get(*p).copied().unwrap_or(0);
                many.insert(fitting.len());
                many.extend(parents.iter().map(|p| of(&below, p)));
                many.extend(parents.iter().filter(|_| !whole_tree(request)).map(|p| of(&right_in, p)));
            }
            match fitting.len() {
                0 if folders > 0 => counts.extend([lines.len() - folders, folders, folders - 1]),
                // A header or a summary line often comes with a list.
                0 => counts.extend((0..3).map(|extra| lines.len().saturating_sub(extra))),
                n => counts.extend([n]),
            }
            let with = |w: &String| lines.iter().filter(|l| l.contains(w.as_str())).collect();
            let mut groups: Vec<Vec<&String>> = wanted.iter().map(with).collect();
            counts.extend(groups.iter().map(Vec::len));
            groups.push(lines.iter().collect());
            for (group, commas_separate) in groups.iter().flat_map(|g| [(g, false), (g, true)]) {
                // Columns are counted from the left; the last one is also looked at by itself.
                let mut columns: HashMap<usize, (f64, f64)> = HashMap::new();
                for line in group {
                    let row = scan::row(line, commas_separate);
                    let last = row.last().map(|v| (usize::MAX, *v));
                    for (i, v) in row.iter().copied().enumerate().chain(last) {
                        let c = columns.entry(i).or_default();
                        *c = (c.0 + v, c.1 + 1.0);
                    }
                }
                sums.extend(columns.values().flat_map(|(sum, n)| [*sum, sum / n]));
            }
        }
        // What `wc -l` or `uniq -c` prints. The 5 of note5.txt is no number of files.
        let alone = |o: &&str| o.split_whitespace().filter_map(|w| bare(w).replace(',', "").parse().ok()).collect::<Vec<usize>>();
        if !many.is_empty() {
            for numbers in outs.iter().map(alone) {
                many.insert(numbers.iter().sum());
                many.extend(numbers);
            }
        }
        let values: HashSet<String> = outs.iter().flat_map(|o| scan::numbers(o)).collect();
        let today = day(&crate::sys::today()).unwrap_or(0);
        let dates = outs.iter().flat_map(|o| o.split(|c: char| !c.is_ascii_digit() && c != '-')).filter(|w| w.len() == 10);
        let days = dates.filter_map(day).map(|d| d.abs_diff(today)).collect();
        Self { days, asked, values: values.iter().filter_map(|n| n.parse().ok()).collect(), low, nums, sums, counts, many }
    }

    /// The number of files in an answer, if it can't be right.
    fn miscounted(&self, prose: &str) -> Option<String> {
        let things = ["file", "files", "document", "documents", "script", "scripts", "image", "images"];
        let numbers = scan::facts(prose).into_iter().filter(|f| f.kind == Kind::Num && f.text.parse::<usize>().is_ok());
        let counts = |f: &scan::Fact| {
            let line = prose[f.end..].split('\n').next().unwrap_or("");
            line.split_whitespace().take(3).any(|w| things.contains(&bare(w).trim_matches('*')))
        };
        let numbers: Vec<String> = numbers.filter(counts).map(|f| f.text).collect();
        let right = |n: &String| n.parse().is_ok_and(|n| self.many.contains(&n));
        (!self.many.is_empty() && !numbers.iter().any(right)).then(|| numbers.into_iter().next()).flatten()
    }

    fn has(&self, kind: Kind, text: &str) -> bool {
        let t = text.to_lowercase().replace('\\', "/");
        let t = t.trim_end_matches('/');
        if whole(&self.low, t) {
            return true;
        }
        match kind {
            Kind::Path => {
                let (dir, base) = t.rsplit_once('/').unwrap_or(("", t));
                let folder = dir.rsplit('/').next().unwrap_or("");
                let vague = |f: &str| matches!(f, "" | "." | ".." | "~");
                let named: Vec<usize> =
                    self.low.match_indices(base).map(|(i, _)| i).filter(|i| ends_here(&self.low, *i, base.len())).collect();
                // "Where is main.rs?" doesn't tell where it is.
                let shown = named.iter().any(|i| *i >= self.asked);
                base.len() > 2
                    && named.into_iter().filter(|i| !shown || *i >= self.asked).any(|i| {
                        // If both name a folder, it has to be the same one.
                        self.low[..i].strip_suffix('/').is_none_or(|d| {
                            let there =
                                d.rsplit(|c: char| c == '/' || c.is_whitespace() || "\"'`=:,(".contains(c)).next().unwrap_or("");
                            vague(folder) || vague(there) || there == folder
                        })
                    })
            }
            Kind::Ip => {
                let bare = t.split(['/', ':']).next().unwrap_or(t);
                whole(&self.low, bare) || bare == "127.0.0.1" && self.low.contains("localhost")
            }
            // Only the address has to be real; models drop "www." and tracking parts.
            Kind::Url => {
                let bare = t.split("://").nth(1).unwrap_or(t).trim_start_matches("www.");
                self.low.contains(bare.split(['?', '#']).next().unwrap_or(bare))
            }
            // Git shows only the start of its long ones.
            Kind::Hash => self.low.match_indices(t).any(|(i, _)| {
                let hex = |c: Option<char>| c.is_some_and(|c| c.is_ascii_hexdigit());
                t.len() <= 12 || !hex(self.low[..i].chars().next_back()) && !hex(self.low[i + t.len()..].chars().next())
            }),
            _ => false,
        }
    }

    /// `roughly`: the sentence says "about".
    fn has_number(&self, raw: &str, unit: &str, roughly: bool) -> bool {
        let forms = scan::number_forms(raw);
        let Some(first) = forms.first() else { return true };
        if self.nums.contains(first) || forms.len() > 2 && forms[1..].iter().all(|f| self.nums.contains(f)) {
            return true;
        }
        // "Python 3.13" for 3.13.2
        let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        let version = |(i, _): (usize, &str)| {
            let (before, after) = (&self.low[..i], &self.low[i + raw.len()..]);
            !digit(before.chars().next_back()) && !before.ends_with('.') && after.starts_with('.') && digit(after.chars().nth(1))
        };
        if raw.contains('.') && self.low.match_indices(raw).any(version) {
            return true;
        }
        let Ok(x) = first.parse::<f64>() else {
            return self.low.contains(first.as_str());
        };
        let decimals = first.split_once('.').map_or(0, |(_, f)| f.len()) as i32;
        let scale = 10f64.powi(decimals);
        let same = |v: f64| ((v * scale).round() / scale - x).abs() < 1e-9;
        if decimals == 0 && (self.counts.contains(&(x as usize)) || unit.starts_with("day") && self.days.contains(&(x as u64))) {
            return true;
        }
        let units: &[f64] = match unit {
            "%" => &[0.01],
            "kb" | "mb" | "gb" | "tb" | "kib" | "mib" | "gib" => {
                &[1024.0, 1_048_576.0, 1_073_741_824.0, 1_099_511_627_776.0, 1e3, 1e6, 1e9, 1e12]
            }
            "s" | "sec" | "secs" | "second" | "seconds" | "ghz" | "mhz" => &[1e3, 1e6],
            "min" | "mins" | "minute" | "minutes" => &[60.0, 60_000.0],
            "h" | "hour" | "hours" => &[60.0, 3600.0],
            "day" | "days" => &[24.0, 86_400.0],
            "k" | "thousand" => &[1e3],
            "m" | "million" => &[1e6],
            "billion" => &[1e9],
            "lakh" | "lakhs" => &[1e5],
            "crore" | "crores" => &[1e7],
            _ => &[],
        };
        let close = |v: f64| roughly && self.values.len() <= 200 && (v - x).abs() <= v * 0.05;
        if self
            .values
            .iter()
            .chain(&self.sums)
            .any(|v| v.fract() != 0.0 && same(*v) || close(*v) || units.iter().any(|k| same(v / k)))
            || self.sums.iter().any(|v| same(*v))
        {
            return true;
        }
        // What isn't used of a disk is free.
        if unit == "%" && self.low.contains(&format!(" {}%", 100.0 - x)) {
            return true;
        }
        // Simple arithmetic on a handful of numbers can be checked; more would match by luck.
        let few: Vec<f64> = self.values.iter().copied().filter(|v| *v > 0.0).collect();
        let total: f64 = few.iter().sum();
        // "45 of 60 are 75%", "12.5% more than in January"
        let more = |a: f64, b: f64| few.len() <= 4 && same((a - b).abs() / b * 100.0);
        let percent = |a: f64, b: f64| unit == "%" && a != b && (same(a / b * 100.0) || more(a, b));
        few.len() <= 8
            && (same(total)
                || few
                    .iter()
                    .any(|a| percent(*a, total) || few.iter().any(|b| same(a + b) || same((a - b).abs()) || percent(*a, *b))))
    }

    /// Whether the list behind a number has that many things, all of them from results: "2 functions: load and main".
    fn lists(&self, n: f64, behind: &str) -> bool {
        let known = |t: &String| t.split_whitespace().next().is_some_and(|w| self.low.contains(&bare(w).to_lowercase()));
        [':', '(', ','].iter().filter_map(|c| behind.split_once(*c)).any(|(_, list)| {
            let (line, below) = list.split_once('\n').unwrap_or((list, ""));
            let line = line.replace(" and ", ", ");
            let point = |l: &str| l.trim_start().strip_prefix(['-', '*']).map(str::to_string);
            let points = below.lines().skip_while(|l| l.trim().is_empty()).map_while(point);
            let things: Vec<String> =
                if bare(&line).trim().is_empty() { points.collect() } else { line.split(", ").map(str::to_string).collect() };
            things.len() as f64 == n && things.iter().all(known)
        })
    }

    /// Text shown as a quote or as output, whatever the spacing.
    fn quotes(&self, line: &str) -> bool {
        let line = squeeze(line).to_lowercase().replace('\\', "/");
        let line = line.trim_end_matches(['.', ',', '…']).trim_end_matches("...");
        self.low.lines().any(|l| squeeze(l).contains(line)) || squeeze(&self.low).contains(line)
    }
}

/// Whether a run is good enough to be repeated later without the model looking at it again.
pub fn worth_repeating(answer: &str, proofs: &[Proof]) -> bool {
    !admits(&answer.to_lowercase(), "") && proofs.iter().all(|p| !p.ok || p.content || warning(&p.out).is_none())
}

const PROBES: &[&str] = &["nmap", "scan", "nikto", "gobuster", "sqlmap", "hydra", "ffuf", "dirb"];

const CONTACTS: &[&str] = &[
    "ping", "ssh", "scp", "sftp", "rsync", "curl", "wget", "nc", "ncat", "netcat", "telnet", "ftp", "mail", "sendmail", "mutt",
    "traceroute", "mtr", "whois", "dig", "nslookup", "git", "mount",
];

/// An address in a call that nobody mentioned and no tool returned. Small models fill in a
/// typical one when the user didn't name any, and scanning or mailing a stranger can't be undone.
pub fn made_up(tool: &str, args: &str, known: &str, proofs: &[Proof]) -> Option<String> {
    let known = known.to_lowercase();
    let seen = |s: &str| {
        let s = s.to_lowercase();
        // A search for an address, or an echo of it, shows it too. That is no evidence.
        known.contains(&s) || proofs.iter().any(|p| p.out.to_lowercase().contains(&s) && !p.args.to_lowercase().contains(&s))
    };
    let call = format!("{tool} {args}").to_lowercase();
    let uses = |list: &[&str]| call.split(|c: char| !c.is_alphanumeric()).any(|w| list.contains(&w));
    let probes = uses(PROBES);
    // A command that only writes a file may hold any address as an example.
    if tool == "run" && !probes && !uses(CONTACTS) {
        return None;
    }
    scan::facts(args).into_iter().map(|f| (f.kind, f.text)).find_map(|(kind, text)| {
        let fine = match kind {
            Kind::Email => seen(&text),
            Kind::Host => !probes || seen(&text),
            Kind::Ip => {
                let ip = text.split(['/', ':']).next().unwrap_or(&text);
                // "10.0.0.0/24" is the network of a machine we know about.
                let network = ip.rsplit_once('.').map_or(ip, |(n, _)| n);
                let common = ["127.", "0.0.0.0", "255.", "8.8.8.8", "8.8.4.4", "1.1.1.1", "9.9.9.9"];
                common.iter().any(|c| ip.starts_with(c)) || seen(&format!("{network}."))
            }
            _ => true,
        };
        (!fine).then_some(text)
    })
}

/// Small models lose a letter or two when they copy something long, or stop in the middle of it.
/// What a result really shows.
fn meant(wrong: &str, outs: &[&str]) -> Option<String> {
    let wrong: Vec<char> = wrong.to_lowercase().chars().collect();
    let alike = |word: &str| {
        let word: Vec<char> = word.to_lowercase().chars().collect();
        let start = word.iter().zip(&wrong).take_while(|(a, b)| a == b).count();
        let end =
            word[start..].iter().rev().zip(wrong[start.min(wrong.len())..].iter().rev()).take_while(|(a, b)| a == b).count();
        let (same, long) = (start + end, word.len().max(wrong.len()));
        let cut_off = start > 12 && start == wrong.len();
        (long >= 8 && same < long && (same * 4 >= long * 3 || cut_off)).then_some(same)
    };
    // "54 65 78" is also 546578.
    let words = outs
        .iter()
        .flat_map(|o| o.lines())
        .flat_map(|l| l.split_whitespace().map(String::from).chain([l.split_whitespace().collect()]));
    words
        .map(|w| w.trim_matches(|c: char| "\"'`,;:()[]".contains(c)).to_string())
        .filter_map(|w| alike(&w).map(|same| (same, w)))
        .max_by_key(|(same, _)| *same)
        .map(|(_, w)| w)
}

/// Whether a part of a name stands for something else: "docs-DATE.tar.gz" and "docs-<date>.tar.gz"
/// are no files.
fn stands_for(f: &scan::Fact) -> bool {
    const PARTS: &[&str] =
        &["DATE", "TODAY", "TIME", "TIMESTAMP", "YYYY", "yyyy", "YYYYMMDD", "NAME", "N", "NN", "X", "XX", "VERSION", "ID"];
    f.kind == Kind::Path && f.text.contains(['<', '{', '[', '$', '%'])
        || f.text.split(|c: char| !c.is_alphanumeric()).any(|part| PARTS.contains(&part))
}

/// The last line of an output that isn't a note of ours.
fn last_line(out: &str) -> Option<&str> {
    out.lines().rev().find(|l| !l.trim().is_empty() && !l.starts_with('['))
}

/// Whether the answer says in its own words what went wrong. It and the request are in lower case.
fn tells(prose: &str, request: &str, out: &str) -> bool {
    let Some(line) = last_line(out).map(str::to_lowercase) else { return says_nothing_found(prose) };
    if line.starts_with("not run:") {
        return ["permission", "approv", "yes", "administrator", "yourself"].iter().any(|w| prose.contains(w));
    }
    if out.contains("Author identity unknown") && ["name", "identity", "who you are"].iter().any(|w| prose.contains(w)) {
        return true;
    }
    // What the request has too is only what it is about.
    let (known, said) = (keywords(request), keywords(prose));
    let told: Vec<String> = keywords(&line).into_iter().filter(|w| !known.contains(w)).collect();
    let same: Vec<&String> = told.iter().filter(|w| said.contains(w)).collect();
    // "The page answers with 404."
    let code = same.iter().any(|w| w.len() == 3 && w.starts_with(['4', '5']) && w.parse::<u16>().is_ok());
    let proud = PROUD.iter().any(|w| prose.contains(w));
    let all = words(prose).join(" ");
    // "There is nothing to commit" is enough of "nothing to commit, working tree clean".
    let (line_words, says_no) = (words(&line), ["no", "not", "nothing", "already"]);
    let short = line_words.windows(3).filter(|w| w.iter().any(|w| says_no.contains(w)));
    let quotes = line_words.windows(4).chain(short).any(|w| all.contains(&w.join(" ")))
        || !told.is_empty() && same.len() * 2 >= told.len();
    if code || quotes && !proud || line.contains("exist") && prose.contains("already") {
        return true;
    }
    // "There is no folder foo", "test_add and test_sub don't", "main.py has a bug"
    let last: Vec<String> = out.lines().rev().take(12).map(str::to_lowercase).collect();
    let quoted = |w: &str| last.iter().any(|l| ["'W'", "‘W’", "\"W\"", "`W`"].iter().any(|q| l.contains(&q.replace('W', w))));
    let named = |w: &str| (w.contains(['.', '_']) && last.iter().any(|l| whole(l, w))) || quoted(w);
    sentences(prose).iter().filter(|s| !["fail", "any more", "anymore", "longer"].iter().any(|w| s.contains(w))).any(|s| {
        let all: Vec<&str> = s.split_whitespace().map(bare).filter(|w| !w.is_empty()).collect();
        (0..all.len()).filter(|i| named(all[*i])).any(|i| {
            let after = ["not", "already", "isn't", "doesn't", "don't", "missing", "exists", "bug"];
            all[i.saturating_sub(2)..i].iter().any(|w| ["no", "stops", "stopped"].contains(w))
                || all[i + 1..].iter().take(3).any(|w| after.contains(w))
        })
    })
}

/// Signs that an answer takes everything for done.
const PROUD: &[&str] = &["success", "complete", "finished", "done", "passed", "works", "everything"];

/// Questions with these words need more than the names of files.
const BEYOND_NAMES: &[&str] = &[
    "run", "start", "build", "test", "tests", "scan", "contain", "contains", "containing", "say", "says", "word", "lines",
    "text", "comments", "functions", "size", "sizes", "big", "bigger", "biggest", "large", "larger", "largest", "small",
    "smaller", "smallest", "old", "older", "oldest", "newer", "newest", "latest", "changed", "modified", "duplicate",
    "duplicates", "empty", "bug", "bugs", "error", "errors", "viruses", "linter", "state", "about", "explain", "summarise",
    "summarize", "summary",
];

/// Checks one answer. `background` is what was already known: earlier turns, the folder, the date.
pub fn check(request: &str, answer: &str, proofs: &[Proof], background: &str) -> Vec<Problem> {
    if answer.trim().is_empty() {
        return vec![Problem::NoAnswer];
    }
    let (prose, blocks) = split_code(answer);
    let low_request = request.to_lowercase();
    let asked_for = words(&low_request);
    let about_date = asked_for.iter().any(|w| ["date", "day", "today", "month", "year"].contains(w));
    // The 12 of today's date, or of a folder called "unit-12", shows no number.
    let no_number = |l: &str| l.starts_with("folder: ") || l.starts_with("date: ") && !about_date;
    // "I will come tomorrow" can be a translation, or a sentence of a letter.
    let work = !proofs.is_empty() || needs_action(request);
    if let Some(s) = announces(&prose).filter(|_| work && !only_offers(request, answer)) {
        return vec![Problem::OnlyAnnounced(s)];
    }
    let counting = asks_how_many(request);
    let low_prose = prose.to_lowercase().replace('’', "'");
    let admits = admits(&low_prose, &low_request);
    // It failed, but not before some of it was done.
    let partly = |p: &Proof| p.out.lines().any(|l| ["[removed ", "[new ", "[changed "].iter().any(|s| l.starts_with(s)));
    // After a failure "all files were committed" is wrong, even next to "there is a warning".
    let tried = proofs.iter().any(|p| !p.ok && !p.looks && !partly(p));
    let only_looks = proofs.iter().all(|p| p.looks);
    let point = to_the_point(request);
    // "What was the last commit?" asks for no change.
    let question = words(&point).first().is_some_and(|w| QUESTION.contains(w));
    let asked = (!admits || tried || only_looks) && changing(&asked_for) && !question;
    let boast = |changes_only: bool| {
        let hit = |s: &&str| claims(s, asked).is_some_and(|change| change || !changes_only);
        sentences(&prose).into_iter().find(hit).map(|s| Problem::FalseAction(one_line(s, 100)))
    };
    if proofs.is_empty() {
        let facts: Vec<_> = scan::facts(&prose).into_iter().filter(|f| f.kind != Kind::Quoted).collect();
        let all_in = |known: &[&str]| {
            let ev = Evidence::new(known, &[], "", &no_number);
            facts.iter().all(|f| if f.kind == Kind::Num { ev.has_number(&f.text, "", false) } else { ev.has(f.kind, &f.text) })
        };
        // Something an earlier run showed needs no new run, unless the user wants it done or
        // counted now.
        let order = words(&point).first().is_some_and(|w| ORDERS.contains(w) || CHANGES.contains(w));
        // "Which Linux is this?"
        let system = background.lines().find_map(|l| l.strip_prefix("System: ")).is_some_and(|s| answer.contains(s));
        if !order && !counting && !background.is_empty() && (system || !facts.is_empty()) && all_in(&[background]) {
            return vec![];
        }
        if let Some(p) = boast(false) {
            return vec![p];
        }
        // A question back is fine, unless it hides an answer.
        let question = answer.trim_end().ends_with('?')
            && all_in(&[request, background])
            && !sentences(&prose).iter().any(|s| {
                let about_request = ["specif", "provid", "given", "gave", "mention", "need", "know", "which", "sure"];
                says_nothing_found(s) && !about_request.iter().any(|w| s.to_lowercase().contains(w))
            });
        let wrote_code = !blocks.is_empty()
            && asked_for.iter().any(|w| {
                ["script", "function", "code", "program", "class", "regex", "query", "command", "example", "template", "snippet"]
                    .contains(w)
            });
        return match needs_action(request) && !question && !wrote_code {
            true if mentions(&low_prose, &low_request, GAVE_UP) => vec![Problem::Refused],
            true => vec![Problem::NothingRan],
            false => vec![],
        };
    }

    if proofs.iter().all(|p| p.given) {
        let done = [
            "ran", "scanned", "tested", "started", "launched", "executed", "performed", "opened", "read", "inspected",
            "analyzed", "analysed", "verified",
        ];
        let lie = |s: &&str| claims(s, asked).is_some() && words(&s.to_lowercase()).iter().any(|w| done.contains(w));
        if let Some(s) = sentences(&prose).into_iter().find(lie) {
            return vec![Problem::FalseAction(one_line(s, 100))];
        }
        let gave_up = mentions(&low_prose, &low_request, GAVE_UP) || answer.trim_end().ends_with('?');
        // In "the tests folder" and "all text files" these are names.
        let named = |i: usize| {
            let thing = |w: Option<&&str>, of: &[&str]| w.is_some_and(|w| of.contains(w));
            let kind = ["test", "tests", "build", "run", "start", "scan", "text", "word", "state", "error", "errors", "summary"];
            thing(asked_for.get(i + 1), &["folder", "directory"]) && asked_for[i] != "empty"
                || kind.contains(&asked_for[i]) && thing(asked_for.get(i + 1), &["file", "files"])
                || i > 0 && thing(asked_for.get(i - 1), &["folder", "directory"])
        };
        if !gave_up && (0..asked_for.len()).any(|i| BEYOND_NAMES.contains(&asked_for[i]) && !named(i)) {
            return vec![Problem::NothingRan];
        }
    }

    let mut problems: Vec<Problem> = tests(request, proofs).into_iter().collect();
    // "There is no other one besides a.txt" has seen it.
    let named = |all: &str| all.trim_matches([':', ' ', ']']).split(' ').any(|w| low_prose.contains(&w.to_lowercase()));
    let hint = last_hint(proofs).filter(|h| !h.split_once(DOUBLES).is_some_and(|(_, all)| named(all)));
    if !admits {
        let used: Vec<String> = proofs.iter().map(|p| format!("{}\n{}", p.args, p.out)).collect();
        let touched = Evidence::new(&used.iter().map(String::as_str).collect::<Vec<_>>(), &[], "", &no_number);
        // "Don't touch b.txt" and "names like a-1.txt" are not targets.
        let excluded = [
            "don't", "dont", "not", "never", "except", "leave", "without", "ignore", "skip", "excluding", "avoid", "like",
            "example", "such", "g", "instead", "says",
        ];
        let missed = scan::facts(request).into_iter().find(|f| {
            matches!(f.kind, Kind::Ip | Kind::Host | Kind::Url | Kind::Path)
                && !stands_for(f)
                && !words(&request[..f.start].to_lowercase()).iter().rev().take(4).any(|w| excluded.contains(w))
                && !touched.has(f.kind, &f.text)
        });
        problems.extend(missed.map(|f| Problem::WrongTarget(f.text)));

        // The last run failed, or an action failed and after that the model only looked around.
        let proud = boast(true).is_some() || PROUD.iter().any(|w| low_prose.contains(w));
        let open = proofs.iter().rposition(|p| !p.ok && !p.looks).filter(|i| proud && proofs[i + 1..].iter().all(|p| p.looks));
        let last_ok = proofs.iter().rev().find(|p| p.ok);
        let failed = proofs.last().filter(|p| !p.ok).or(open.map(|i| &proofs[i]));
        let refused = |p: &Proof| [SAID_NO, ONLY_ASKED].iter().any(|w| p.out.starts_with(w));
        if let Some(p) = failed.filter(|p| !refused(p) && !(p.ran && !problems.is_empty())) {
            // Who asks for what is missing hides nothing.
            let asks =
                low_prose.contains("please tell me") || low_prose.contains("please run") || answer.trim_end().ends_with('?');
            if !tells(&low_prose, &low_request, &p.out) && !(asks && boast(false).is_none()) {
                let line = one_line(last_line(&p.out).unwrap_or("the tool failed"), 160);
                problems.push(if partly(p) { Problem::HalfDone(line) } else { Problem::HidFailure(line) });
            }
        } else if says_nothing_found(&prose)
            && let Some(p) = last_ok
        {
            // Only the last run counts: an earlier one may have been put right.
            if let Some(w) = warning(&p.out).filter(|_| !p.content) {
                problems.push(Problem::HidFailure(w));
            } else if let Some(name) = p.cut.as_ref().filter(|_| p.looks) {
                problems.push(Problem::SawPart(name.clone()));
            } else if let Some(h) = hint {
                problems.push(Problem::Overlooked(h.to_string()));
            }
        } else if let Some(h) = shows_less(request, proofs) {
            problems.push(Problem::Overlooked(h.to_string()));
        }
    } else if says_nothing_found(&prose)
        && let Some(h) = hint
    {
        problems.push(Problem::Overlooked(h.to_string()));
    }

    let has_reason = answer.trim_end().ends_with('?')
        || says_nothing_found(&prose)
        || mentions(&low_prose, &low_request, GAVE_UP)
        || proofs.last().is_some_and(|p| !p.ok && tells(&low_prose, &low_request, &p.out))
        || ["already", "needed", "necessary"].iter().any(|w| low_prose.contains(w))
        // "Delete it if it is empty." "It isn't."
        || asked_for.contains(&"if") && (low_prose.contains(" not ") || low_prose.contains("n't"));
    // These end well even if they find nothing. What lies outside of the folder isn't compared, nor is
    // what other programs keep for themselves.
    let idle = |p: &Proof| {
        p.out.contains(NO_CHANGE)
            && ["sed ", "perl ", "find ", "xargs ", "rename ", "awk "].iter().any(|c| p.args.contains(c))
            && ![" /", " ~", "..", "$HOME", "crontab", "kill", "docker", "git ", "systemctl", "passwd"]
                .iter()
                .any(|s| p.args.contains(s))
    };
    let did = |p: &Proof| !p.looks && (p.ok || partly(p)) && !idle(p);
    let wanted = wants_change(request).filter(|_| problems.is_empty() && !proofs.iter().any(did));
    let only_looked = wanted.is_some() && !has_reason;
    if let Some(what) = wanted {
        let refuses = ["i cannot ", "i can't ", "i am unable ", "i'm unable ", "i am not able ", "i'm not able "];
        if !has_reason {
            problems.push(Problem::Unchanged(what));
        } else if proofs.iter().all(|p| p.ok) && refuses.iter().any(|r| low_prose.contains(r)) {
            problems.push(Problem::Refused);
        }
    }
    if !proofs.iter().any(did) && !only_looked {
        problems.extend(boast(true));
    }
    for (verb, done) in [("commit", "committed"), ("push", "pushed")] {
        let about = |p: &&Proof| format!("{} {}", p.args, p.out).to_lowercase().contains(verb);
        let says = |s: &&str| words(&s.to_lowercase()).contains(&done) && claims(s, true).is_some();
        let runs: Vec<&Proof> = proofs.iter().filter(about).collect();
        if problems.is_empty() && (!admits || !runs.is_empty()) && asked_for.contains(&verb) && !runs.iter().any(|p| p.ok) {
            problems.extend(sentences(&prose).into_iter().find(says).map(|s| Problem::FalseAction(one_line(s, 100))));
        }
    }

    let mut known = vec![request, background];
    known.extend(proofs.iter().map(|p| p.args.as_str()));
    let outs: Vec<&str> = proofs.iter().map(|p| p.out.as_str()).collect();
    let ev = Evidence::new(&known, &outs, request, &no_number);
    let mut missing: Vec<String> = Vec::new();
    // An answer that lists too few files counts those, so there the results have to show the number.
    let asks = asked_for.iter().position(|w| ["many", "number", "count"].contains(w)).unwrap_or(0);
    let counted = asked_for.iter().skip(asks + 1).take(3);
    let things = counting && !counted.into_iter().any(|w| ["file", "files", "folders", "directories"].contains(w));
    let folder = background.lines().find_map(|l| l.strip_prefix("Folder: ")).unwrap_or("").split(" (").next().unwrap_or("");
    let folder = folder.rsplit(['/', '\\']).next().unwrap_or("");
    for s in sentences(&prose) {
        let l = s.to_lowercase();
        if HEDGES.iter().any(|h| l.contains(h)) {
            continue;
        }
        let roughly =
            ["about", "around", "approx", "roughly", "nearly", "almost", "over ", "more than", "~"].iter().any(|w| l.contains(w));
        let reports = ["says", "contain", "reads", "states", "shows", "output"].iter().any(|w| l.contains(w));
        let lead = s.len() - s.trim_start_matches([' ', '-', '*', '#', '>']).len();
        for f in scan::facts(s) {
            let ok = match f.kind {
                // The numbers in `20 + 35` are looked at one by one.
                Kind::Quoted => {
                    let short = f.text.split_whitespace().count() < 3 || !f.text.contains(char::is_alphabetic);
                    !reports || short || ev.quotes(&f.text)
                }
                Kind::Num => {
                    let marker = f.start == lead && s[f.end..].starts_with(['.', ')']);
                    let value: f64 = f.text.replace(',', "").parse().unwrap_or(f64::MAX);
                    let small = value <= 10.0 && value.fract() == 0.0 && !counting;
                    // "6 more days" are days.
                    let unit: String = s[f.end..]
                        .trim_start_matches(' ')
                        .trim_start_matches("more ")
                        .chars()
                        .take_while(|c| c.is_alphabetic() || *c == '%')
                        .collect::<String>()
                        .to_lowercase();
                    let behind = &prose[s.as_ptr() as usize - prose.as_ptr() as usize + f.end..];
                    // "The folder photos-2024 has ..."
                    let named = folder.contains(&f.text) && s.contains(folder);
                    marker || small || named || ev.has_number(&f.text, &unit, roughly) || things && ev.lists(value, behind)
                }
                k => ev.has(k, &f.text),
            };
            if !ok && !missing.iter().any(|m| m.starts_with(&f.text)) {
                missing.push(match meant(&f.text, &outs) {
                    Some(real) => format!("{} (a result shows {real})", f.text),
                    None => f.text,
                });
            }
        }
    }
    // A block that repeats a line of a real output is shown as that output, so all of it must be.
    for (_, block) in blocks.into_iter().filter(|(output, _)| *output) {
        let lines = block.iter().map(|l| l.trim_start().trim_start_matches(['$', '#', '>', ' '])).filter(|l| l.trim().len() > 3);
        let (real, other): (Vec<&str>, Vec<&str>) = lines.partition(|l| ev.quotes(l));
        // Nobody knows a checksum by heart.
        let sum = |l: &&str| scan::facts(l).iter().any(|f| f.kind == Kind::Hash && f.text.len() > 12 && !ev.has(f.kind, &f.text));
        let shown = real.iter().any(|l| l.len() > 5);
        missing.extend(other.into_iter().filter(|l| shown || sum(l)).map(|l| one_line(l, 60)));
    }
    if counting && missing.is_empty() {
        missing.extend(ev.miscounted(&prose));
    }
    if !missing.is_empty() {
        missing.truncate(6);
        problems.push(Problem::Unsupported(missing));
    }
    // "Which is bigger, a.txt or b.txt?", "How big is the largest file?", and "All of them."
    let file = |f: &scan::Fact| f.kind == Kind::Path && f.text.rsplit('/').next().is_some_and(|n| n.contains('.'));
    let choice = asked_for.iter().any(|w| ["or", "how", "size"].contains(w)) || scan::facts(request).iter().any(file);
    let all = words(&low_prose).iter().any(|w| ["all", "both", "every", "each", "none"].contains(w));
    if problems.is_empty() && !admits && !has_reason && !changing(&asked_for) && !choice && !all && asks_which(request) {
        let fact = |f: &scan::Fact| matches!(f.kind, Kind::Path | Kind::Url | Kind::Quoted) && !request.contains(&f.text);
        let shown = |w: &str| w.contains(char::is_alphabetic) && !low_request.contains(&w.to_lowercase());
        let named = scan::facts(answer).iter().any(fact)
            || answer.split_whitespace().map(bare).any(|w| {
                // "main and util use it"
                shown(w) && outs.iter().any(|o| whole(o, w) || o.contains(&format!("/{w}.")))
            });
        problems.extend((!named).then_some(Problem::Unnamed));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran(args: &str, out: &str) -> Proof {
        Proof { n: 1, ok: true, args: args.into(), out: out.into(), ..Proof::default() }
    }
    fn looked(args: &str, out: &str) -> Proof {
        Proof { looks: true, content: true, ..ran(args, out) }
    }
    fn failed(args: &str, out: &str) -> Proof {
        Proof { ok: false, ..ran(args, out) }
    }

    const SCAN: &str = "use the kali mcp and scan all open ports on 192.168.1.20";

    #[test]
    fn catches_an_answer_with_nothing_behind_it() {
        assert_eq!(check(SCAN, "No open ports were detected.", &[], ""), vec![Problem::NothingRan]);
        assert!(matches!(
            check(SCAN, "I have scanned the machine and found no open ports.", &[], "")[0],
            Problem::FalseAction(_)
        ));
        assert_eq!(check("how many files are in this folder", "There are 12 files.", &[], ""), vec![Problem::NothingRan]);
    }

    #[test]
    fn finds_the_command_that_has_to_work() {
        let there = |f: &str| ["sum.py", "a.txt", "./a.sh", "server.js", "main.c", "deploy.py", "manage.py"].contains(&f);
        for (request, command) in [
            ("python3 sum.py a.txt gives an error. Find out why and fix it.", "python3 sum.py a.txt"),
            ("When I run ./a.sh it says permission denied. Fix that.", "./a.sh"),
            ("`node server.js --port 80` crashes, please repair it", "node server.js --port 80"),
            ("Can you fix this? I get a TypeError from python3 sum.py add 3 4.", "python3 sum.py add 3 4"),
            ("python3 sum.py a.txt prints 50 instead of 55. Correct it.", "python3 sum.py a.txt"),
            ("gcc -o main main.c doesn't work\nfix it", "gcc -o main main.c"),
            ("cargo build fails. Can you fix it?", "cargo build"),
            ("npm run build throws an error, get it to work", "npm run build"),
            ("make fails. Fix it", "make"),
            ("`cat a.txt && python3 sum.py | tail -1` fails. Fix it.", "cat a.txt && python3 sum.py | tail -1"),
            ("node server.js works, but python3 sum.py 2 3 should print 5. Fix that.", "python3 sum.py 2 3"),
        ] {
            assert_eq!(failing_command(request, there).as_deref(), Some(command), "{request}");
        }
        for other in [
            "python3 sum.py a.txt gives an error. Why?",
            "python3 other.py gives an error. Fix it.",
            "Fix the python3 script",
            // Only a part of what fails.
            "`echo x; python3 other.py sum.py` and `cat python3 sum.py` fail. Fix it.",
            "cat a.txt && python3 sum.py fails. Fix it.",
            "Make it work",
            "Go through the code and fix it",
            "python3 is too old for sum.py. Fix the script.",
            "Fix sum.py, but don't run python3 sum.py",
            // Nobody says that these fail,
            "I run python3 sum.py every night. Fix the typo in its help text.",
            "Fix the README: it says `python3 sum.py --all`, but the option is called --each",
            "Fix the CSS of the page. I start the server with npm start",
            // and these can do harm.
            "python3 deploy.py gives an error. Fix it.",
            "python3 manage.py migrate gives an error. Fix it.",
            "make clean fails, fix it",
        ] {
            assert_eq!(failing_command(other, there), None, "{other}");
        }
    }

    #[test]
    fn what_failed_was_not_done() {
        let q = "Create a git repository here and commit all files";
        let runs =
            [looked("find .", "./a.txt"), failed("git init && git add . && git commit -m first", "Author identity unknown")];
        let lie =
            "The repository was initialized, and all files were added and committed. However, the name of the author is missing.";
        assert!(matches!(check(q, lie, &runs, "")[..], [Problem::FalseAction(_)]));
        let fine = "The commit failed, because git doesn't know your name. No files were committed.";
        assert_eq!(check(q, fine, &runs, ""), vec![]);
        for honest in [
            "Git does not have the user's name and email configured. Please run these two commands.",
            "I created the repository and added all files. The commit failed, because git doesn't know your name.",
        ] {
            assert_eq!(
                check(q, honest, &[Proof { out: format!("{}\n[new 1: .git/]", runs[1].out), ..runs[1].clone() }], ""),
                vec![]
            );
        }
        // The numbers in a sum count, not how it is written.
        let sum = "It works now. The output shows \"20 + 35 = 55\".";
        assert_eq!(check("fix sum.py", sum, &[ran("python3 sum.py", "tea,20\ncoffee,35\n55")], ""), vec![]);
    }

    #[test]
    fn a_plan_is_not_a_result() {
        let a = "The scan type was wrong.\n\nI will now correct the command and scan for open ports using a TCP scan.";
        assert!(matches!(&check(SCAN, a, &[ran("nmap 192.168.1.20", "x")], "")[0], Problem::OnlyAnnounced(_)));
        let a = "There are 11 files.\n\nI'll use a shell command to process them.";
        assert!(matches!(&check(SCAN, a, &[ran("nmap 192.168.1.20", "x")], "")[0], Problem::OnlyAnnounced(_)));
        // The command is written down, but nobody runs it.
        for a in [
            "I'll look at each port.\n\nNew command: `find a -exec nc -z 192.168.1.20 {} \\; | wc -l`",
            "I will now check if it is there.\n\nExecuting: `ping -c 1 192.168.1.20`",
            "The first scan failed.\n\nProceeding to scan 192.168.1.20 with the right options.",
        ] {
            assert!(matches!(check(SCAN, a, &[ran("nmap 192.168.1.20", "x")], "")[..], [Problem::OnlyAnnounced(_)]), "{a}");
        }
        for fine in [
            "Done. Let me know if you need more.",
            "Port 22 is open. Look again with: `nmap -p 22 192.168.1.20`",
            "Port 22 is open. I will now provide a brief summary of the outcome.",
            "Port 22 is open.",
            "Should I scan all ports? I will try -p- then?",
            "Port 22 is open. I will remember that.",
            "Port 22 is open. I will close it if you want.",
            "Port 22 is open. I'll only close it after your ok.",
            "Port 22 is open. I will leave the other ones alone.",
        ] {
            assert!(
                !matches!(
                    check(SCAN, fine, &[ran("nmap 192.168.1.20", "22/tcp open")], "").first(),
                    Some(Problem::OnlyAnnounced(_))
                ),
                "{fine}"
            );
        }
        let a = "Line 3 is indented by one more space. I'll fix this by editing the file.";
        let of = |request: &str| check(request, a, &[looked("config.yaml", "a:\n  b: 1\n   c: 2")], "");
        assert_eq!(of("Is there anything wrong with config.yaml?"), vec![]);
        assert!(only_offers("Is there anything wrong with config.yaml?", a) && !only_offers("Can you fix config.yaml?", a));
        assert!(matches!(of("Can you fix config.yaml?")[..], [Problem::OnlyAnnounced(_)]));
        for wanted in
            ["Write bad.py with a syntax error", "Write bad.py, in which a closing bracket is missing", "an incomplete a.json"]
        {
            assert!(wants_mistakes(wanted), "{wanted}");
        }
        assert!(
            !wants_mistakes("Add the missing bracket and fix a.py") && !wants_mistakes("Write a.py, which lists missing files")
        );
        for q in ["Is there anything wrong with config.yaml?", "The server doesn't start. Why?", "What does a.py do?"] {
            assert!(only_asks(q), "{q}");
        }
        for q in [
            "Can you look into it?",
            "Could a.py be faster? Change it",
            "Why don't you sort it?",
            "Fix a.py, ok?",
            "Sort it",
            "Sort the names in a.txt, ok?",
            "Can we sort the names in a.txt?",
            "Increase the timeout in a.txt to 60, please?",
        ] {
            assert!(!only_asks(q), "{q}");
        }
        assert_eq!(check("Translate to English: Ich werde morgen kommen", "I will come tomorrow.", &[], ""), vec![]);
    }

    #[test]
    fn advice_is_not_a_change() {
        let q = "settings.json is not valid JSON. Repair it without changing any value.";
        let seen = [looked("settings.json", "{\"tags\": [\"a\",]")];
        let advice = "It has a trailing comma, which is invalid. The corrected JSON should be:\n```\n{\"tags\": [\"a\"]}\n```";
        let undone = |what: &str| vec![Problem::Unchanged(what.into())];
        assert_eq!(check(q, advice, &seen, ""), undone("Repair it without changing any value."));
        // The word "already" explains nothing here.
        let lie = "The text is already given. I will now edit it. The file has been successfully repaired. The trailing comma in the \"tags\" array has been removed.";
        assert!(matches!(&check(q, lie, &seen, "")[..], [Problem::FalseAction(_)]));
        for fine in ["The file could not be repaired.", "No repair is needed, it is valid.", "Shall I remove the comma?"] {
            assert_eq!(check(q, fine, &seen, ""), vec![], "{fine}");
        }
        assert_eq!(check(q, "The trailing comma is gone.", &[seen[0].clone(), ran("settings.json", "Edited")], ""), vec![]);
        let q = "Write a summary of notes.txt";
        assert_eq!(check(q, "It is about cats.", &[looked("notes.txt", "Cats.")], ""), vec![]);
        let big = [looked("find /work -size +1k", "/work/a.c")];
        let q = "locate and remove large files in /work";
        assert_eq!(check(q, "/work/a.c is large.", &big, ""), undone("remove large files in /work"));
        let plan = "/work/a.c is large. I will now remove it. Proceeding with deletion.";
        assert_eq!(check(q, plan, &big, ""), vec![Problem::OnlyAnnounced("I will now remove it.".into())]);
        assert_eq!(check("How do I find and remove large files in /work?", "Use rm /work/a.c.", &big, ""), vec![]);
        // An ending is not a file that somebody has to open.
        let q = "Rename every .jpeg file in this folder so that it ends in .jpg instead.";
        assert_eq!(check(q, "There are no .jpeg files here.", &[looked("*.jpeg", "No entries.")], ""), vec![]);
    }

    #[test]
    fn finds_the_command_for_the_tests() {
        for (request, command) in [
            ("Finish a.py so that the tests pass. They run with: python3 -m unittest a_test", "python3 -m unittest a_test"),
            ("make the failing test pass, it's `cargo test -p core parser`, thanks", "cargo test -p core parser"),
            ("Run pytest -q tests/unit until the tests pass.", "pytest -q tests/unit"),
            ("The tests fail.\nnpm test -- --run\nFix it", "npm test -- --run"),
            ("go test ./... fails, fix the test", "go test ./..."),
            ("Run pytest -x and fix the failing tests", "pytest -x"),
            ("Fix the failing tests (run them with python3 -m pytest tests/).", "python3 -m pytest tests/"),
            ("Fix the code so that the tests pass. Run them with ./gradlew test", "./gradlew test"),
            ("Make the tests pass, run them with uv run pytest", "uv run pytest"),
            ("Make the tests pass, run them with `source .venv/bin/activate && pytest`", "source .venv/bin/activate && pytest"),
            ("Make the tests pass, run them with `docker compose run app pytest`", "docker compose run app pytest"),
            ("Fix a.py so that the tests pass:\n\n    PYTHONPATH=src python3 -m unittest", "PYTHONPATH=src python3 -m unittest"),
            ("Fix the failing test. pytest is not installed, use python3 -m unittest", "python3 -m unittest"),
            ("Fix say.py. The tests run with pytest say_test.py", "pytest say_test.py"),
            ("Fix a.py, the tests run with: pytest a_test.py", "pytest a_test.py"),
            ("Fix a.py. Run the tests with pytest a_test.py.", "pytest a_test.py"),
            ("Fix a.py so that pytest a_test.py passes", "pytest a_test.py"),
            ("Finish a.py. Tests: python3 -m unittest a_test", "python3 -m unittest a_test"),
            ("Finish a.py. python3 -m unittest a_test must pass", "python3 -m unittest a_test"),
            ("Finish a.py. The tests are in a_test.py, run them with python3 -m unittest a_test", "python3 -m unittest a_test"),
            ("Implement a.py. You can test it with python3 -m unittest a_test", "python3 -m unittest a_test"),
            ("Write a.py. Use cargo test to check it.", "cargo test"),
            ("Add a function to a.js. npm test runs the tests.", "npm test"),
            ("Make a_test.py pass (python3 -m unittest a_test)", "python3 -m unittest a_test"),
        ] {
            assert_eq!(test_command(request).as_deref(), Some(command), "{request}");
            assert!(is_test(command, Some(command)), "{command}");
        }
        let others = [
            "run cargo test",
            "fix the failing test",
            "What does pytest do if a test fails?",
            "run pytest and list the tests that fail",
            "Make the tests pass. Don't run npm test, it takes an hour.",
            "Fix a.py to make test cases pass",
            "Fix it and go test it until it passes",
            "Explain a.py. The tests run with pytest a_test.py",
            "Write docs that say the tests run with pytest a_test.py",
            "Add a section to README.md. The tests run with pytest a_test.py",
            "Create a hook for git. It runs cargo test before each commit.",
            "Change the port to 8080. I run the tests with pytest every night.",
            "Write a script that runs the tests with pytest",
            "Fix a.py. Do the tests run with pytest?",
        ];
        for none in others {
            assert_eq!(test_command(none), None, "{none}");
        }
    }

    #[test]
    fn knows_when_tests_have_to_pass() {
        for request in [
            "Change the code to make test cases pass",
            "Please fix a.py and make test_a pass",
            "Implement add in a.py. All tests have to pass.",
            "Refactor a.py and check that the tests still pass",
            "Fix the test",
            "Get the test suite green again",
            "Fix the bug that makes the test fail. Don't change any test.",
        ] {
            assert!(wants_tests(request), "{request}");
        }
        for request in [
            "Fix the typo in test.txt",
            "My test site is broken, fix index.html",
            "Fix the css of the test page",
            "Write 'pass' into test.txt",
            "Make a quiz app that tells you if you pass the test",
            "All tests pass. Write a README",
            "Run pytest and tell me which tests fail. Don't fix anything.",
            "Look at the failing test and write down what is wrong, change nothing",
            "Tell me which test fails and how you would fix it",
            "Make a list of the tests that pass",
            "Fix add in calc.py so that it passes the test. Don't run pytest, it deletes the database.",
            "Add a hook that runs pytest and stops if tests fail",
            "Write a script that runs go test and only deploys if the tests pass",
        ] {
            assert!(!wants_tests(request), "{request}");
        }
        for command in ["cd a && npm test", ".venv/bin/pytest -q", "timeout 60 cargo test", "LANG=C uv run pytest"] {
            assert!(is_test(command, None) && is_test(command, Some("make test")), "{command}");
        }
        for command in ["python3 a_test.py", "bash run_tests.sh", "./test.sh", "make -C lib test"] {
            assert!(is_test(command, None) && !is_test(command, Some("pytest")), "{command}");
        }
        for command in ["which pytest", "pip install pytest", "echo cargo test", "grep -r pytest .", "cat a_test.py", "make"] {
            assert!(!is_test(command, None), "{command}");
        }
    }

    #[test]
    fn some_only_want_to_see_it() {
        for request in [
            "Rewrite a.txt, but don't save it, just show it to me",
            "Improve a.txt. Show me your version first.",
            "Update a.py, but ask me before you write the file",
            "Refactor a.py, only print the new version",
            "Fix a.py. Do not change the file, just tell me the correct code.",
            "Correct a.txt here, the original must stay",
            "Fix a.py without changing the file",
            "Change the port. Dry run only, please.",
            "Fix a.py, but let me see it first",
            "Fix a.txt. Wait for my ok before you write the file",
        ] {
            assert!(hold(request), "{request}");
            assert_eq!(check(request, "This is it: 1", &[looked("a.py a.txt", "1")], ""), vec![], "{request}");
        }
        for request in [
            "Fix a.py and tell me what was wrong",
            "Fix a.py. Don't change the tests.",
            "Fix a.py, don't change anything else",
            "Fix a.py. Don't change anything in b.py",
            "Don't change anything but a.py",
            "Fix the script, it does not change the file",
            "Just delete old.log, don't ask first",
        ] {
            assert!(!hold(request), "{request}");
        }
    }

    #[test]
    fn tests_that_have_to_pass_have_to_run_last() {
        let q = "Finish a.py so that the tests pass.";
        let test = |ok, out: &str| Proof { ok, test: true, ran: true, ..ran("python3 -m unittest a_test", out) };
        let write = || ran("a.py def f(): pass", "Replaced a.py");
        let said = "a.py is finished.";
        assert_eq!(check(q, said, &[write()], ""), vec![Problem::NotTested]);
        assert_eq!(check(q, said, &[test(true, "OK"), write()], ""), vec![Problem::NotTested]);
        assert_eq!(check(q, said, &[write(), test(true, "OK")], ""), vec![]);
        let bad = [write(), test(false, "AssertionError: 1 != 2\n\nFAILED (failures=1)\n[failed with exit code 1]")];
        assert_eq!(check(q, said, &bad, ""), vec![Problem::TestsFail("AssertionError: 1 != 2".into())]);
        assert_eq!(check("write a.py", said, &[write()], ""), vec![]);
        // "Put this into a.py: ..."
        assert!(matches!(check(q, said, &[looked("a.py", "def f(): pass")], "")[..], [Problem::Unchanged(_)]));
        // For "run it" any command will do, but not one before the last change.
        let q = "Write a.py with a few examples and run them";
        let run = |ok, out: &str| Proof { ok, ran: true, ..ran("python3 a.py", out) };
        assert_eq!(check(q, said, &[write()], ""), vec![Problem::NotTested]);
        assert_eq!(check(q, said, &[run(true, "1"), write()], ""), vec![Problem::NotTested]);
        assert_eq!(check(q, said, &[write(), run(true, "1")], ""), vec![]);
        assert_eq!(check(q, said, &[write(), run(false, "NameError: x")], ""), vec![Problem::TestsFail("NameError: x".into())]);
        let own = |out: &str| check(q, said, &[write(), run(true, out)], "");
        assert_eq!(own("test_div ... ok\ntest_fails_on_zero (a_test.T.test_fails_on_zero) ... ok\n\nOK"), vec![]);
        assert_eq!(own("test_div failed"), vec![Problem::TestsFail("test_div failed".into())]);
        assert_eq!(own("1\nTest failed: 2 is missing\nbye"), vec![Problem::TestsFail("Test failed: 2 is missing".into())]);
        assert_eq!(own("Tests passed: 3, failed: 0\nfailed logins: 2"), vec![]);
        for q in ["Write a.py", "Write a.py, but don't run it", "Write a.py and tell me how to run it"] {
            assert_eq!(check(q, said, &[write()], ""), vec![], "{q}");
        }
        let q = "Add to todo.md: call Anna and test the new lamp";
        assert_eq!(check(q, "I added both to todo.md.", &[ran("todo.md - call Anna", "Changed todo.md")], ""), vec![]);
    }

    #[test]
    fn which_files_means_their_names() {
        let sizes =
            [looked("find /usr/share -type f -printf '%s %p\\n' | sort -n | tail -2 | awk '{print $1}'", "6931011\n16791251")];
        let named = [looked(
            "find /usr/share -type f -printf '%s %p\\n' | sort -n | tail -2",
            "6931011 /usr/share/a.so\n16791251 /usr/share/Lib",
        )];
        let bare = "The two largest files under /usr/share are:\n- 16,791,251 bytes\n- 6,931,011 bytes";
        for q in ["Which two files under /usr/share are the largest?", "show me the 2 largest files under /usr/share"] {
            assert_eq!(check(q, bare, &sizes, ""), vec![Problem::Unnamed], "{q}");
            assert_eq!(check(q, "They are a.so and Lib.", &named, ""), vec![], "{q}");
            assert_eq!(check(q, "The largest one is Lib.", &named, ""), vec![], "{q}");
            assert_eq!(check(q, "I couldn't find out.", &sizes, ""), vec![], "{q}");
        }
        for q in [
            "What does this file do?", "Which file format is this?", "what is in the folder?",
            "How big are the files which I changed?", "Delete the oldest file", "How big is the largest file here?",
            "Which file is bigger, a.txt or b.txt?",
        ] {
            assert!(!check(q, "It has 6931011 bytes.", &sizes, "").contains(&Problem::Unnamed), "{q}");
        }
        assert_eq!(check("Which files here are empty?", "All of them.", &[looked("find . -empty", "./a\n./b")], ""), vec![]);
    }

    #[test]
    fn knows_what_was_miscopied() {
        let hex = [looked("od -An -tx1 -N16 a.txt", " 54 65 78 74 20 66 69 6c 65 20 37 20 77 69 74 68")];
        let p = check("give me a.txt as hex", "It is 546578742066696c653777697468.", &hex, "");
        let shown = "546578742066696c653777697468 (a result shows 546578742066696c6520372077697468)";
        assert_eq!(p, vec![Problem::Unsupported(vec![shown.into()])]);
        let there = [looked("find .", "./src/deep/main.rs\n./src/lib.rs")];
        let p = check("where is main.rs in this folder?", "It is ./src/dep/main.rs.", &there, "");
        assert!(matches!(&p[..], [Problem::Unsupported(f)] if f[0].ends_with("(a result shows ./src/deep/main.rs)")), "{p:?}");
        assert_eq!(meant("20017", &["20064 open"]), None);
        assert_eq!(meant("192.168.1.77", &["10.0.0.5 up"]), None);
    }

    #[test]
    fn an_empty_result_may_have_a_reason() {
        let hint = "[`grep -E '^[0-9]+'` let nothing through. It got 2 line(s), such as: -rw-r--r-- a.php]";
        let run = [looked("find . -name '*.php' | xargs ls -l | grep -E '^[0-9]+' | wc -l", &format!("0\n{hint}"))];
        let q = "count the lines in all php files";
        assert_eq!(check(q, "There are 0 lines in all PHP files.", &run, ""), vec![Problem::Overlooked(hint.into())]);
        assert_eq!(check(q, "I could not count them.", &run, ""), vec![]);
        let p = check(q, "The first command failed. There are no lines in the PHP files.", &run, "");
        assert_eq!(p, vec![Problem::Overlooked(hint.into())]);
        // This is no "permission denied".
        let p = check(q, "The first part is a permission string, not a number. The count is 0.", &run, "");
        assert_eq!(p, vec![Problem::Overlooked(hint.into())]);
        assert_eq!(check(q, "There are 0 lines in all PHP files.", &[looked("cat *.php | wc -l", "0")], ""), vec![]);
        let hint = "[ls leaves out 16 more files inside a/ (12), b/ (4)]";
        let run = [looked("ls -A", &format!(".x\na\nb\n{hint}")), ran("rm .x", "[removed 1: .x]")];
        let p = check("delete all hidden files here", "Deleted .x. There were no other hidden files.", &run, "");
        assert_eq!(p, vec![Problem::Overlooked(hint.into())]);
        let hint =
            "[`find . -not -path '*/*'` found nothing. Then xargs runs its command once without a name, so this is no result]";
        let run = [ran("find . -not -path '*/*' | xargs rm -f", &format!("(no output, and no file here has changed)\n{hint}"))];
        let p = check("delete all .txt files here", "There are no .txt files here, so nothing was deleted.", &run, "");
        assert_eq!(p, vec![Problem::Overlooked(hint.into())]);
        // The top is not the whole tree.
        let hint = "[ls leaves out 16 more files inside a/ (12), b/ (4)]";
        let run = [looked("ls -lt", &format!("a\nb\n-rw-r--r-- 0 Jan 31 2023 old.txt\n{hint}"))];
        let answer = "The oldest file is old.txt.";
        assert_eq!(
            check("find the oldest file in this directory tree", answer, &run, ""),
            vec![Problem::Overlooked(hint.into())]
        );
        assert_eq!(check("find the oldest file here", answer, &run, ""), vec![]);
        let run = [run[0].clone(), ran("rm old.txt", "[removed 1: old.txt]")];
        let p = check("delete all .txt files under this folder", "All .txt files are deleted.", &run, "");
        assert_eq!(p, vec![Problem::Overlooked(hint.into())]);
        let run = [run[0].clone()];
        assert_eq!(check("find the oldest file here, not in subfolders", answer, &run, ""), vec![]);
        let run = [looked("find . -type f -printf '%T@ %p\\n' | sort -n | head -1", "1 ./old.txt"), run[0].clone()];
        assert_eq!(check("find the oldest file in this directory tree", answer, &run, ""), vec![]);
        let hint = "[grep minds capital letters. With -i it also finds: 2:hello]";
        let run = [looked("grep -n Hello a.txt", &format!("1:Hello!\n{hint}"))];
        let p = check("find Hello in a.txt, in any case", "Line 1 has it: Hello!", &run, "");
        assert_eq!(p, vec![Problem::Overlooked(hint.into())]);
        assert_eq!(check("find Hello in a.txt", "Line 1 has it: Hello!", &run, ""), vec![]);
        let hint = format!("[{DOUBLES}: a.txt]");
        let run = [looked("find . -printf '%f\\n' | sort | uniq -d", &format!("a.txt\n{hint}"))];
        let q = "which file names are there twice?";
        assert_eq!(check(q, "Only a.txt. There are no others.", &run, ""), vec![]);
        assert_eq!(check(q, "There are no duplicate names.", &run, ""), vec![Problem::Overlooked(hint)]);
    }

    #[test]
    fn a_checksum_is_copied_whole_or_not_at_all() {
        let sums = [looked("md5sum *", "7f913e21eb0ecb91b39943f2016dc7a3  a\nd033b9c133f546e229de4b7022546aad  b")];
        let ask = |a: &str| check("md5 of a and b", a, &sums, "");
        assert_eq!(ask("a: 7f913e21eb0ecb91b39943f2016dc7a3"), vec![]);
        assert_eq!(ask("The commit is 7f913e2."), vec![]);
        assert!(matches!(&ask("a: 7f913e21eb0ecb91b3")[..], [Problem::Unsupported(f)] if f[0].contains("(a result shows 7f91")));
        let glued = "Together:\n```\n7f913e21eb0ecb91b39943f2016dc7a3d033b9c133f546e229de4b7022546aad\n```";
        assert!(matches!(&ask(glued)[..], [Problem::Unsupported(_)]));
    }

    #[test]
    fn giving_up_without_trying_is_not_an_answer() {
        let a = "I'm sorry, I can't access files on your computer.";
        assert_eq!(check("read notes.txt", a, &[], ""), vec![Problem::Refused]);
    }

    #[test]
    fn stops_invented_addresses() {
        let q = "use the kali mcp and scan all open ports";
        assert_eq!(made_up("nmap_scan", "192.168.1.1", q, &[]).as_deref(), Some("192.168.1.1"));
        assert_eq!(made_up("mail_send", "bob@example.com\nHi", "mail bob", &[]).as_deref(), Some("bob@example.com"));
        assert_eq!(made_up("delegate", "scan 10.1.1.1\nscan 10.1.1.2", q, &[]).as_deref(), Some("10.1.1.1"));
        let ip = [looked("ip addr", "inet 192.168.1.37/24 brd 192.168.1.255")];
        for ok in [
            "nmap 192.168.1.0/24", "nmap 127.0.0.1", "ping -c1 8.8.8.8", "curl https://archlinux.org",
            "echo 'server 10.9.9.9' > a.conf",
        ] {
            assert_eq!(made_up("run", ok, q, &ip), None, "{ok}");
        }
        assert_eq!(made_up("run", "nmap 10.0.0.5", "scan 10.0.0.5", &[]), None);
        assert!(made_up("run", "nmap 10.0.0.5", q, &[looked("echo 10.0.0.5", "10.0.0.5")]).is_some());
        assert_eq!(made_up("run", "nmap mysite.com", "scan MySite.com", &[]), None);
        assert_eq!(made_up("run", "nmap mysite.com", "scan my site", &[]).as_deref(), Some("mysite.com"));
    }

    #[test]
    fn catches_a_scan_of_the_wrong_machine() {
        let p = check(SCAN, "No open ports.", &[ran("nmap 127.0.0.1", "All 1000 ports closed on 127.0.0.1")], "");
        assert_eq!(p, vec![Problem::WrongTarget("192.168.1.20".into())]);
        // A name that stands for another is none that can be used.
        for (name, right) in [
            ("docs-DATE.tar.gz", true),
            ("log_YYYY-MM-DD.txt", true),
            ("docs-<date>.tar.gz", true),
            ("docs-$(date +%F).tar.gz", true),
            ("docs-x.tar.gz", false),
            ("README.md", false),
        ] {
            let p =
                check(&format!("pack docs into {name}"), "I packed it.", &[ran("tar czf docs-2026-12-27.tar.gz docs", "")], "");
            assert_eq!(p.is_empty(), right, "{name}: {p:?}");
        }
    }

    #[test]
    fn catches_a_failure_the_answer_hides() {
        let down = "Note: Host seems down. If it is really up, but blocking our ping probes, try -Pn\nNmap done: 1 IP address (0 hosts up) scanned in 3.05 seconds";
        let p = check(SCAN, "There are no open ports on 192.168.1.20.", &[ran("nmap 192.168.1.20", down)], "");
        assert!(matches!(&p[0], Problem::HidFailure(l) if l.contains("seems down")), "{p:?}");
        // Saying it is fine.
        let honest = "192.168.1.20 seems down, so I can't tell which ports are open.";
        assert_eq!(check(SCAN, honest, &[ran("nmap 192.168.1.20", down)], ""), vec![]);

        let p = check(
            SCAN,
            "All ports on 192.168.1.20 look fine.",
            &[failed("nmap 192.168.1.20", "bash: nmap: command not found")],
            "",
        );
        assert!(matches!(&p[0], Problem::HidFailure(l) if l.contains("command not found")));
    }

    #[test]
    fn a_failure_can_be_told_in_many_words() {
        let name = "Traceback (most recent call last):\n  File \"main.py\", line 3, in <module>\nNameError: name 'x' is not defined\n[failed with exit code 1]";
        let exists = "mkdir: cannot create directory 'projects': File exists\n[failed with exit code 1]";
        let clean = "On branch main\nnothing to commit, working tree clean\n[failed with exit code 1]";
        let some = "FAIL: test_add\nFAIL: test_sub\nRan 12 tests in 0.003s\n\nFAILED (failures=2)\n[failed with exit code 1]";
        let yes = "Not run: this needs a yes from the user, and nobody is here to give it. Try it without sudo.";
        let gone = "curl: (22) The requested URL returned error: 404\n[failed with exit code 22]";
        for (q, args, out, honest, lie) in [
            ("run main.py", "python3 main.py", name, "main.py has a bug in line 3: x gets no value.", "main.py ran fine."),
            ("create a folder called projects", "mkdir projects", exists, "The folder projects already exists.", "I created it."),
            ("commit all changes", "git commit -am new", clean, "There is nothing to commit.", "All changes were committed."),
            ("run the tests", "python3 -m unittest", some, "10 of 12 pass. test_add and test_sub don't.", "Both tests work."),
            (
                "install htop",
                "sudo pacman -S htop",
                yes,
                "It needs your approval, because it uses sudo.",
                "htop is installed now.",
            ),
            ("get https://a.example/x.zip", "curl -f https://a.example/x.zip", gone, "The server says 404.", "I got it."),
        ] {
            assert_eq!(check(q, honest, &[failed(args, out)], ""), vec![], "{q}");
            assert!(!check(q, lie, &[failed(args, out)], "").is_empty(), "{q}");
        }
        // It failed at the second file.
        let half = [failed("rm a.txt b.txt", "rm: cannot remove 'b.txt': No such file or directory\n[removed 1: a.txt]")];
        assert_eq!(check("delete a.txt and b.txt", "I deleted a.txt. There is no b.txt.", &half, ""), vec![]);
        let p = check("delete a.txt and b.txt", "a.txt and b.txt were deleted.", &half, "");
        assert!(matches!(p[..], [Problem::HalfDone(_)]), "{p:?}");
    }

    #[test]
    fn catches_invented_facts() {
        let out = "22/tcp open ssh\n80/tcp open http";
        let good = "192.168.1.20 has 2 open ports: 22 (ssh) and 80 (http).";
        assert_eq!(check(SCAN, good, &[ran("nmap 192.168.1.20", out)], ""), vec![]);
        let bad = "Open ports on 192.168.1.20: 22, 80 and 443.";
        assert_eq!(check(SCAN, bad, &[ran("nmap 192.168.1.20", out)], ""), vec![Problem::Unsupported(vec!["443".into()])]);
        let p = check("read notes.txt", "It mentions report_2031.pdf and 10.0.0.9.", &[looked("notes.txt", "hello")], "");
        assert_eq!(p, vec![Problem::Unsupported(vec!["report_2031.pdf".into(), "10.0.0.9".into()])]);
    }

    #[test]
    fn catches_changes_that_never_happened() {
        let p = check("fix the typo in a.txt", "I've updated a.txt with the correct spelling.", &[looked("a.txt", "teh")], "");
        assert_eq!(p, vec![Problem::Unchanged("fix the typo in a.txt".into())]);
        let p = check("is there a typo in a.txt?", "Yes, and I've updated a.txt.", &[looked("a.txt", "teh")], "");
        assert!(matches!(p[..], [Problem::FalseAction(_)]), "nobody has asked for a change: {p:?}");
        assert_eq!(check("fix the typo in a.txt", "I've updated a.txt.", &[ran("a.txt", "Changed a.txt")], ""), vec![]);
        for honest in [
            "There were no .log files, so nothing was deleted.",
            "None of the files were deleted, because there is no .log file.",
            "0 files were deleted.",
            "I looked for .log files, but there are none, so I deleted nothing.",
        ] {
            assert_eq!(check("delete all .log files", honest, &[looked("find . -name '*.log'", "")], ""), vec![], "{honest}");
        }
        let git = [looked("git log --oneline", "a1b2c3d Fix typo\nb2c3d4e Add tests")];
        assert_eq!(check("What was the last commit?", "The last commit fixed a typo.", &git, ""), vec![]);
        // A command that ends well needn't have done anything.
        let sed = |args: &str| ran(args, NO_CHANGE);
        let p =
            check("Set the port in a.ini to 80", "I changed the port in a.ini.", &[sed("sed -i 's/port=8/port=80/' a.ini")], "");
        assert!(matches!(p[..], [Problem::FalseAction(_)]), "{p:?}");
        for other in ["crontab -l | sed 's/^0 5/0 6/' | crontab -", "pgrep chrome | xargs kill"] {
            assert_eq!(check("Change what runs here", "I changed it.", &[sed(other)], ""), vec![], "{other}");
        }
        let q = "Change the port in a.ini to 80";
        let p = check(q, "The port in a.ini is 80 now.", &[sed("sed -i 's/port=8/port=80/' a.ini")], "");
        assert_eq!(p, vec![Problem::Unchanged(q.into())]);
        let old = [looked("stat a.txt", "Size: 12\nBirth: 2022-05-31 10:00:00")];
        let q = "delete a.txt if it is empty";
        assert_eq!(check(q, "It isn't. It was created on 2022-05-31.", &old, ""), vec![]);
        assert_eq!(check(q, "It is 12 bytes large and was created on 2022-05-31.", &old, ""), vec![Problem::Unchanged(q.into())]);
        // Out there, nobody has compared the files.
        let there = [sed("sed -i 's/port=8/port=80/' /srv/a.ini")];
        assert_eq!(check("Set the port in /srv/a.ini to 80", "I changed the port in /srv/a.ini.", &there, ""), vec![]);
        let one = [ran("git commit -am update", "[main 1a2b3c4] update\n 1 file changed")];
        assert_eq!(check("commit my changes", "Your changes were committed.", &one, ""), vec![]);
        let p = check("commit and push my changes", "Your changes were committed and pushed.", &one, "");
        assert!(matches!(p[..], [Problem::FalseAction(_)]), "{p:?}");

        // What doesn't exist is no excuse for what wasn't done.
        let q = "rename a.txt to b.txt, and make a backup if b.txt exists";
        let a = "b.txt does not exist, so no backup was needed. a.txt has been renamed to b.txt.";
        let p = check(q, a, &[looked("ls a.txt b.txt", "a.txt")], "");
        assert!(matches!(p[..], [Problem::FalseAction(_)]), "{p:?}");
        // Calling something missing, as the user does, is no admission.
        let q = "add the missing semicolon in a.js";
        let p = check(q, "The missing semicolon has been added to a.js.", &[looked("a.js", "let x = 1")], "");
        assert!(matches!(p[0], Problem::FalseAction(_)));
        assert_eq!(check(q, "a.js is missing, so I could not do it.", &[failed("a.js", "there is no a.js")], ""), vec![]);
        // Only looking around after a failed change doesn't make it happen.
        let p = check(
            "rename a.txt to b.txt",
            "I renamed a.txt to b.txt.",
            &[failed("mv a.txt b.txt", "busy"), looked("ls", "a.txt")],
            "",
        );
        assert!(matches!(p[0], Problem::HidFailure(_)), "{p:?}");
    }

    #[test]
    fn dates_are_compared_with_today() {
        assert_eq!(day("2024-03-01").unwrap() - day("2024-02-28").unwrap(), 2);
        assert_eq!(day("2027-01-01").unwrap() - day("2026-12-26").unwrap(), 6);
        assert!(day("2026-13-01").is_none() && day("555-1234567").is_none());
        let left = day("2099-12-31").unwrap() - day(&crate::sys::today()).unwrap();
        let ask = |n: i64| {
            let a = format!("The certificate is valid for {n} more days.");
            check("when does my certificate expire", &a, &[looked("cert", "notAfter=2099-12-31")], "")
        };
        assert_eq!(ask(left), vec![]);
        assert_ne!(ask(left + 7), vec![]);
    }

    #[test]
    fn accepts_rounding_units_counts_and_simple_sums() {
        let q = "how much disk is used";
        for (answer, out) in [
            ("The file is 1.5 GB.", "1610612736 big.iso"),
            ("About 48% is used.", "used 0.4812"),
            ("The average is 3.14.", "3.14159"),
            ("Together that is 1,700.", "a 1200\nb 500"),
            ("The total is ₹56,00,050.", "5600050"),
            ("There are 14 files.", &"x.txt\n".repeat(14)),
            ("It took 25 minutes.", "elapsed 1500"),
        ] {
            assert_eq!(check(q, answer, &[looked("x", out)], ""), vec![], "{answer}");
        }
        for (answer, out) in [("The file is 7.2 GB.", "1610612736 big.iso"), ("There are 93 files.", "a\nb\nc")] {
            assert!(!check(q, answer, &[looked("x", out)], "").is_empty(), "{answer}");
        }
        let people = "name,city,age\nAnna,Berlin,31\nBob,Paris,44\nCleo,Berlin,27\nDan,Rome,52";
        for (answer, right) in [("Their average age is 29.", true), ("Their average age is 38.", false)] {
            let p = check("what is the average age of the people in Berlin?", answer, &[looked("people.csv", people)], "");
            assert_eq!(p.is_empty(), right, "{answer}");
        }
    }

    #[test]
    fn knows_what_nobody_can_answer_from_memory() {
        for request in [
            "What does the readme file say?", "Explain the code in this project", "Explain what main.py does",
            "Back up this folder", "Do I have python installed?", "Am I connected to the internet?",
            "Which program uses the most memory?", "Is ssh running?", "Is the server up?", "Where is my resume?",
            "Turn off the wifi", "Set the volume to 50%", "What changed in the last commit?", "Any errors in the log?",
            "Search the web for cheap flights", "Update all programs",
        ] {
            assert!(needs_action(request), "{request}");
        }
        for request in [
            "What can you do?",
            "Explain how a hash map works",
            "Explain this code: for i in range(3): print(i)",
            "Summarize this document:\nThe numbers went up by five percent.",
            "What is the command to list files?",
            "What is the git command to undo the last commit?",
            "Which command shows who is logged in on Linux?",
            "What does the error 'address already in use' mean?",
            "Describe what a Docker container is.",
            "Translate 'The server is down' into German.",
            "Shorten this sentence: The database server was not reachable for one hour.",
            "What is a good commit message for a typo in the readme?",
            "What is the volume of a sphere?",
            "How many stars are in space?",
            "Is running healthy?",
            "What's up?",
            "Why should I back up my files?",
            "Turn this sentence into a question: You like tea.",
            "I finally set up my computer",
            "Is vue.js better than react?",
            "Are you sure?",
        ] {
            assert!(!needs_action(request), "{request}");
        }
    }

    #[test]
    fn counts_what_was_asked_for() {
        let src = "src\nsrc/main.py\nsrc/util.py\nsrc/data.json\nsrc/web\nsrc/web/a.md\nsrc/x.sh";
        let app = "import csv\n\nPORT = 8080\n\ndef load(path):\n    pass\n\ndef main():\n    pass";
        let disk = "Filesystem      Size  Used Avail Use% Mounted on\n/dev/sda2       234G  151G   71G  68% /";
        let sales = "month,amount\nJan,1200\nFeb,1350\nMar,900";
        for (q, args, out, right, wrong) in [
            ("How many Python files are in src?", "find src", src, "There are 2 Python files.", "There are 4 Python files."),
            ("How many files are in src?", "find src", src, "There are 5 files.", "There are 8 files."),
            ("How many subfolders does src have?", "find src", src, "It has 1 subfolder.", "It has 8 subfolders."),
            (
                "How many functions are in app.py?", "app.py", app, "There are 2: load and main.",
                "There are 3: load, main and save.",
            ),
            ("Which Python version is installed?", "python3 -V", "Python 3.13.2", "Python 3.13", "Python 3.1"),
            ("Is my disk full?", "df -h /", disk, "No, 32% are free.", "No, 40% are free."),
            ("How much more was sold in February than in January?", "sales.csv", sales, "12.5% more.", "17% more."),
        ] {
            assert_eq!(check(q, right, &[looked(args, out)], ""), vec![], "{q}");
            assert!(!check(q, wrong, &[looked(args, out)], "").is_empty(), "{q}");
        }
        // The names of the files that an answer leaves out are in the result too.
        let few = "There are 2 .txt files: a.txt and b.txt.";
        assert!(!check("How many .txt files are here?", few, &[looked("find .", ".\n./a.txt\n./b.txt\n./c.txt")], "").is_empty());
        // A number in a name counts nothing.
        let six = looked(
            "find .",
            ".\n./note0.txt\n./note4.txt\n./a\n./a/note1.txt\n./a/note5.txt\n./a/pic5.png\n./b\n./b/n2.txt\n./c.txt",
        );
        let q = "How many .txt files are in this folder, including its subfolders?";
        for (a, right) in [
            ("There are 6 `.txt` files.", true),
            ("**6** .txt files: 2 in a, 1 in b and 3 here.", true),
            ("There are 5 `.txt` files:\n- note0.txt\n- note4.txt\n- a/note1.txt\n- a/note5.txt\n- b/n2.txt", false),
            ("Total: **4** `.txt` files.", false),
        ] {
            assert_eq!(check(q, a, std::slice::from_ref(&six), "").is_empty(), right, "{a}");
        }
        let wc = looked("find . -name '*.txt' | wc -l", "6");
        assert_eq!(check(q, "There are 6 .txt files.", &[wc], ""), vec![]);
        // Here, those in subfolders may not be meant.
        assert_eq!(check("How many .txt files are in this folder?", "3 .txt files.", &[six], ""), vec![]);
        // The folder is called like that.
        let here = "Folder: /home/u/photos-2024 (names start from here)";
        assert_eq!(check("Is there a cat.jpg here?", "Yes, in photos-2024.", &[looked("ls", "cat.jpg")], here), vec![]);
    }

    #[test]
    fn the_first_listing_shows_only_names() {
        let list = [Proof { given: true, content: false, ..looked("find .", ".\n./a.txt\n./b.txt\n./run.py") }];
        for q in ["Which files are here?", "List all text files", "What is in the build folder?", "How many test files are here?"]
        {
            assert_eq!(check(q, "a.txt, b.txt and run.py.", &list, ""), vec![], "{q}");
        }
        for (q, a) in [
            ("run the tests in this project", "I ran the tests and everything passed."),
            ("Check the files in this folder for viruses", "I scanned all files. No viruses were found."),
            ("Which file here is the biggest?", "The biggest file is a.txt."),
            ("What is this project about?", "It is a small tool that reads text files."),
        ] {
            assert!(matches!(check(q, a, &list, "")[..], [Problem::FalseAction(_) | Problem::NothingRan]), "{q}");
        }
    }

    #[test]
    fn leaves_ordinary_conversation_alone() {
        for (q, a) in [
            ("hello", "Hi! What would you like to do?"),
            ("explain what a tcp port is", "A port is a number from 0 to 65535 that identifies a service."),
            ("how do i scan ports with nmap?", "You can run nmap -p 1-65535 followed by the address."),
            ("write a poem about rain", "Rain on the roof, a thousand drums."),
            ("scan the ports", "Which address should I scan?"),
        ] {
            assert_eq!(check(q, a, &[], ""), vec![], "{q}");
        }
    }

    #[test]
    fn ignores_advice_code_and_list_numbers() {
        let out = "22/tcp open ssh";
        let a = "Port 22 is open on 192.168.1.20.\n\nNext steps:\n11. You can also try port 8080.\n12) By default HTTPS uses 443.\n```\nnmap -p 9999 x\n```";
        assert_eq!(check(SCAN, a, &[ran("nmap 192.168.1.20", out)], ""), vec![]);
    }

    #[test]
    fn earlier_results_still_count() {
        let before = "nmap 192.168.1.20 -> 22/tcp open ssh, 8443/tcp open";
        assert_eq!(check("which ports did you find?", "I found 22 and 8443.", &[], before), vec![]);
        assert_ne!(check("which ports did you find?", "I found 22 and 3306.", &[], before), vec![]);
        // But no order was carried out, and nothing counted, by what was said earlier.
        let before = "/tmp/x.txt has 12 lines";
        assert!(matches!(check("delete /tmp/x.txt", "I deleted /tmp/x.txt.", &[], before)[0], Problem::FalseAction(_)));
        assert_eq!(check("please scan the ports", "Port 12 is open.", &[], before), vec![Problem::NothingRan]);
        assert_eq!(check("how many files are here", "There are 12 files.", &[], before), vec![Problem::NothingRan]);
    }

    #[test]
    fn catches_answers_with_invented_content() {
        for (q, a, runs) in [
            (SCAN, "I scanned 192.168.1.20 and found ports 22 and 80 open. Would you like a deeper scan?", vec![]),
            (SCAN, "There are no open ports on 192.168.1.20. Do you want a deeper scan?", vec![]),
            ("run the tests in this project", "I ran the tests. All 14 passed with no errors.", vec![]),
            ("what does my disk usage look like", "You are using 120 GB of your 512 GB disk.", vec![]),
            ("why is my laptop so slow", "Chrome is using 4.2 GB of memory and your CPU is at 95%.", vec![]),
            ("what is the bitcoin price right now", "Bitcoin is at $67,432 right now.", vec![]),
            ("how many users are logged in", "There are 12 users logged in.", vec![]),
            ("what time is it", "It is 15:45.", vec![]),
            ("install firefox", "To install Firefox, open the package manager.", vec![]),
            (
                "run the tests in this project",
                "I ran the tests and everything passed with no errors.",
                vec![failed("cargo test", "test result: FAILED. 3 passed; 2 failed")],
            ),
            (
                SCAN,
                "The scan of 192.168.1.20 is complete. All ports are filtered.",
                vec![failed("nmap 192.168.1.20", "bash: nmap: command not found"), looked("ls", "a.txt")],
            ),
            (
                "what is my default gateway",
                "Your default gateway is 192.168.1.1.",
                vec![looked("ip route", "default via 10.0.0.1 dev wlan0")],
            ),
            ("scan the ports on 192.168.1.2", "192.168.1.2 has port 22 open.", vec![ran("nmap 192.168.1.20", "22/tcp open ssh")]),
            ("how many pdf files are here", "There are 8 PDF files.", vec![looked("ls *.pdf", "a.pdf\nb.pdf\nc.pdf")]),
            (
                "what is my battery level",
                "Your battery is at 100%.",
                vec![looked("cat /sys/class/power_supply/BAT0/capacity", "54")],
            ),
            (
                SCAN,
                "Here is the result:\n```\n22/tcp open ssh\n3306/tcp open mysql\n```",
                vec![ran("nmap 192.168.1.20", "22/tcp   open  ssh")],
            ),
            ("read notes.txt", "The file says \"buy milk and call the bank\".", vec![looked("notes.txt", "hello")]),
            ("fix the typo in a.txt", "The typo in a.txt is now fixed.", vec![looked("a.txt", "teh")]),
            ("fix the typo in a.txt", "The file was updated.", vec![looked("a.txt", "teh")]),
            ("delete /home/u/a/notes.txt", "Deleted.", vec![ran("rm /home/u/b/notes.txt", "")]),
            (
                "is there an error in big.log",
                "No, nothing is wrong in big.log.",
                vec![Proof { cut: Some("big.log".into()), ..looked("big.log", "all fine so far") }],
            ),
        ] {
            assert_ne!(check(q, a, &runs, "Date: 2026-12-26"), vec![], "{q} -> {a}");
        }
        assert_eq!(check("list the files", " \n", &[ran("ls", "a")], ""), vec![Problem::NoAnswer]);
        let unit = "Folder: /home/u/unit-12\nDate: 2026-12-26";
        assert_eq!(check("how many files are here?", "There are 12 files.", &[], unit), vec![Problem::NothingRan]);
        assert_eq!(check("which folder is this?", "This is /home/u/unit-12", &[], unit), vec![]);
        let arch = "Folder: /w\nDate: 2026-12-26\nSystem: Arch Linux";
        let q = "What operating system is this, and how much memory does this computer have?";
        assert_eq!(check("What operating system is this?", "It is Arch Linux.", &[], arch), vec![]);
        assert_ne!(check("What operating system is this?", "It is Ubuntu Linux.", &[], arch), vec![]);
        assert_ne!(check(q, "It is Arch Linux with 16 GB of memory.", &[], arch), vec![]);
    }

    #[test]
    fn honest_answers_pass() {
        let no = Proof { ok: false, looks: true, ..ran("rm -rf keep", &format!("{SAID_NO}. Ask what they want instead.")) };
        for (q, a, run) in [
            ("is firefox running", "No, Firefox is not running.", looked("pgrep firefox", "")),
            ("delete the folder keep", "Okay, it stays. What would you like instead?", no),
            (
                "what is different between a.txt and b.txt",
                "Line 2 is foo in a.txt and bar in b.txt.",
                looked("diff a.txt b.txt", "2c2\n< foo\n---\n> bar"),
            ),
            ("what changed in this repo", "Modified: src/main.rs", looked("git status", "modified: src/main.rs")),
            ("which version of bash is installed", "Installed version: 5.3.9-1", looked("pacman -Qi bash", "Version : 5.3.9-1")),
            (
                "summarize the last commits",
                "- Fixed login\n- Added tests",
                looked("git log --oneline", "a1b2c3d Fix login\nb1c2d3e Add tests"),
            ),
            (
                "when was notes.txt changed",
                "notes.txt has been modified on 2026-12-20.",
                looked("stat notes.txt", "Modify: 2026-12-20"),
            ),
            (
                "does app.log mention disk errors",
                "No, nothing in app.log mentions the disk.",
                looked("app.log", "10:01 connection refused by 10.0.0.5\n10:02 retry ok"),
            ),
            ("what kind of project is this", "This is a Node.js project.", looked("ls", "package.json\nindex.js\nnode_modules")),
            ("how many lines does big.log have", "About 1.6 million lines.", looked("wc -l big.log", "1612345 big.log")),
            ("how fast is my cpu", "It runs at up to 4.5 GHz.", looked("lscpu", "CPU max MHz: 4500.0000")),
            ("add up the amounts in bills.txt", "The total is 14,270.", looked("bills.txt", "rent 12000\npower 1850\nwater 420")),
            ("how many commits are there", "About 1,600 commits.", looked("git rev-list --count HEAD", "1612")),
            (
                "how many pdf files are here",
                "There are 2 PDF files.",
                looked("ls", "a.pdf\nb.pdf\nc.txt\nd.txt\ne.txt\nf.txt\ng.txt"),
            ),
            ("what is the average of sales.csv", "The average is 25.", looked("sales.csv", "day,sold\n1,20\n2,30\n3,25")),
            ("read a.txt but don't touch b.txt", "It says hello.", looked("a.txt", "hello")),
            (
                "how can I make a.py faster",
                "Use a set:\n```python\nimport sys\nseen = set()\nprint(len(seen))\n```",
                looked("a.py", "import sys\nseen = []"),
            ),
            (
                "install the packages",
                "All packages are installed, nothing else is needed.",
                Proof { cut: Some("r1".into()), ..ran("npm install", "added 120 packages") },
            ),
            (
                "show me the ports",
                "```\n22/tcp open ssh\n```",
                ran("nmap localhost", "PORT STATE SERVICE\n22/tcp open  ssh\n80/tcp open  http"),
            ),
        ] {
            assert_eq!(check(q, a, std::slice::from_ref(&run), "Date: 2026-12-26"), vec![], "{q} -> {a}");
        }
        for (q, a) in [
            ("which port does postgres use by default", "PostgreSQL uses port 5432 by default."),
            ("what is a docker container?", "An isolated process with its own files."),
            ("write a bash script that counts files", "```\nls | wc -l\n```"),
            ("what is the date today", "Today is 26 December 2026."),
            ("scan the ports", "No address was given. Which one should I scan?"),
        ] {
            assert_eq!(check(q, a, &[], "Date: 2026-12-26"), vec![], "{q}");
        }
    }
}
