//! The terminal. Progress goes to stderr and answers to stdout, so scripts get only the answer.
//! Or the program that `sahayak acp` runs in, which shows it all in its own way.

use crate::acp::App;
use crate::llm::Live;
use crate::look::{self, Markdown, OWN, Wrap};
use crate::sys::columns;
use crate::text::{count, one_line, printable, secs};
use rustyline::completion::Completer;
use rustyline::config::{Behavior, ColorMode, Config};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{DefaultEditor, Editor, Helper, error::ReadlineError};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;
use tokio::sync::Mutex;

pub enum Answer {
    Yes,
    Always,
    No(String),
    /// Ctrl-C at the question.
    Stop,
}

pub enum Input {
    Line(String),
    /// Ctrl-C at the prompt.
    Interrupted,
    End,
}

#[derive(Clone)]
pub struct Ui {
    show: bool,
    color: bool,
    /// In front of every line of a swarm agent.
    tag: String,
    /// A half-written line is on the screen: a status that can be wiped, or streamed text.
    open: Rc<Cell<Open>>,
    keyboard: Option<Rc<Mutex<Option<DefaultEditor>>>>,
    /// The program that shows it all instead of the terminal, and the id of the tool call that runs. On
    /// the terminal: what of that call is on the screen.
    app: Option<Rc<App>>,
    call: Rc<RefCell<String>>,
    /// The reply so far, to hide tool calls that a model writes as text.
    reply: Rc<RefCell<String>>,
    thinking: Rc<Cell<Option<(Instant, usize)>>>,
    /// What of the reply is on the screen, if that has colours.
    markdown: Rc<RefCell<(Markdown, Wrap)>>,
    /// The user has seen the change that runs, because it needed a yes.
    seen: Rc<Cell<bool>>,
    /// Lines that were typed while it worked, and not used yet.
    early: Rc<RefCell<Vec<String>>>,
    pretty: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Open {
    No,
    Status,
    Text,
}

/// Writes to stdout. If nobody reads it any more, as in `sahayak ... | head -1`, that's fine.
pub fn out(s: &str) {
    let mut o = std::io::stdout();
    let _ = o.write_all(s.as_bytes()).and_then(|()| o.flush());
}

/// Hides what is typed.
struct Stars;

impl Highlighter for Stars {
    fn highlight<'l>(&self, line: &'l str, _: usize) -> Cow<'l, str> {
        "*".repeat(line.chars().count()).into()
    }
    fn highlight_char(&self, _: &str, _: usize, kind: CmdKind) -> bool {
        kind != CmdKind::MoveCursor
    }
}
impl Completer for Stars {
    type Candidate = String;
}
impl Hinter for Stars {
    type Hint = String;
}
impl Validator for Stars {}
impl Helper for Stars {}

impl Ui {
    /// With `person`, someone is at the keyboard and can be asked.
    pub fn new(show: bool, person: bool, history: Option<&Path>) -> Self {
        crate::sys::enable_colors();
        let keyboard = (person && std::io::stdin().is_terminal())
            .then(|| {
                // The question must reach the person also if the output goes into a file.
                let on_screen = Config::builder().behavior(Behavior::PreferTerm).build();
                let mut e = DefaultEditor::with_config(on_screen).ok()?;
                if let Some(h) = history {
                    let _ = e.load_history(h);
                }
                Some(Rc::new(Mutex::new(Some(e))))
            })
            .flatten();
        let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self {
            show,
            color,
            pretty: color && std::io::stdout().is_terminal(),
            markdown: Rc::default(),
            seen: Rc::default(),
            early: Rc::default(),
            tag: String::new(),
            open: Rc::new(Cell::new(Open::No)),
            keyboard,
            app: None,
            call: Rc::default(),
            reply: Rc::default(),
            thinking: Rc::default(),
        }
    }

    pub fn app(app: Rc<App>) -> Self {
        Self { app: Some(app), ..Self::new(false, false, None) }
    }

    /// Somebody can be asked.
    pub fn has_person(&self) -> bool {
        self.keyboard.is_some() || self.app.is_some()
    }

    /// Somebody can type into the terminal that a command gets.
    pub fn has_keyboard(&self) -> bool {
        self.keyboard.is_some()
    }

    pub fn tagged(&self, n: usize) -> Self {
        Self { tag: format!("[{n}] "), reply: Rc::default(), call: Rc::default(), thinking: Rc::default(), ..self.clone() }
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color { look::paint(code, s) } else { s.to_string() }
    }

    fn close(&self) {
        match (self.open.replace(Open::No), &self.app) {
            (Open::Text, Some(app)) => app.say("\n\n"),
            (Open::Text, None) if self.pretty => out(&(self.rest() + "\n\n")),
            (Open::Text, None) => out("\n"),
            (Open::Status, None) => eprint!("\r\x1b[2K"),
            _ => {}
        }
    }

    /// The next part of an answer, as it is shown.
    fn styled(&self, s: &str) -> String {
        let mut both = self.markdown.borrow_mut();
        let s = both.0.add(s);
        both.1.add(&s, columns())
    }

    /// What of an answer was held back.
    fn rest(&self) -> String {
        let mut both = self.markdown.borrow_mut();
        let s = both.0.end();
        both.1.add(&s, columns()) + &both.1.end(columns())
    }

    pub fn line(&self, s: &str) {
        self.thought(s);
        self.raw(&printable(s));
    }

    /// What a program shows apart from the answer.
    fn thought(&self, s: &str) {
        if let Some(app) = &self.app {
            self.close();
            app.think(&format!("{}{}\n", self.tag, printable(s)));
        }
    }

    /// For text that holds our own colours.
    fn raw(&self, s: &str) {
        if self.show {
            self.close();
            let s = if self.color { look::wrap(s, columns()) } else { s.to_string() };
            let _ = writeln!(std::io::stderr(), "{}{s}", self.tag);
        }
    }

    pub fn quiet(&self, s: &str) {
        self.thought(s);
        self.raw(&self.paint("2", &printable(s)));
    }

    /// The line under an answer.
    pub fn footer(&self, s: &str) {
        match (&self.app, s.strip_prefix("checked ")) {
            (Some(app), _) => app.say(&format!("\n\n*{}*", printable(s))),
            (None, Some(rest)) if self.color => {
                let (by, cost) = rest.split_once(" · ").unwrap_or((rest, ""));
                let by = self.paint("1;38;5;114", &format!("✓ checked {}", printable(by)));
                self.raw(&format!("{by}{}", self.paint("2", &format!(" · {}", printable(cost)))));
            }
            (None, _) => self.quiet(s),
        }
    }

    /// What is seen at the start: the name, and a few facts with their titles.
    pub fn hello(&self, facts: &[(&str, String)]) {
        if self.color {
            self.raw(&format!("\n{}\n", look::sign(columns())));
        }
        for (title, fact) in facts {
            self.raw(&format!("  {} {}", self.paint("2", &format!("{title:<8}")), printable(fact)));
        }
    }

    pub fn warn(&self, s: &str) {
        if let Some(app) = &self.app {
            self.close();
            app.say(&format!("\n\n**!** {}\n\n", printable(s)));
        }
        self.raw(&format!("{} {}", self.paint("1;33", "!"), printable(s)));
    }

    /// Announces a tool call before it runs.
    pub fn step(&self, tool: &str, detail: &str, args: &Value) {
        self.seen.set(false);
        // What goes into a file is shown when it is done, or when the user is asked.
        let first = detail.lines().next().unwrap_or("");
        let room = if self.color { columns().saturating_sub(tool.len() + 6) } else { 110 };
        let detail = one_line(if matches!(tool, "write" | "edit") { first } else { detail }, room.min(110));
        if let Some(app) = &self.app {
            self.close();
            *self.call.borrow_mut() = app.step(tool, &format!("{}{tool} {}", self.tag, printable(&detail)), args);
        }
        if self.app.is_none() {
            self.call.borrow_mut().clone_from(&detail);
        }
        self.raw(&format!("{} {}  {}", self.paint(OWN, "●"), self.paint("1", &printable(tool)), printable(&detail)));
    }

    /// Shows the steps of a plan, and returns them as text.
    pub fn plan(&self, steps: &Value) -> String {
        let steps: Vec<(String, &str)> = (steps.as_array().into_iter().flatten())
            .map(|s| (printable(s["step"].as_str().unwrap_or("")), s["state"].as_str().unwrap_or("open")))
            .collect();
        if let Some(app) = &self.app {
            self.close();
            app.plan(&steps);
        }
        let mark = |state: &str| match state {
            "done" => "✓",
            "doing" => "›",
            _ => "·",
        };
        let text: Vec<String> = steps.iter().map(|(step, state)| format!("{} {}", mark(state), one_line(step, 200))).collect();
        self.raw(&format!("{} {}", self.paint(OWN, "●"), self.paint("1", "plan")));
        for (line, (_, state)) in text.iter().zip(&steps) {
            let color = match *state {
                "done" => "2",
                "doing" => "1",
                _ => "",
            };
            self.raw(&format!("  {}", self.paint(color, line)));
        }
        text.join("\n")
    }

    /// `change` is a file that was changed, with what was in it before and what is now.
    pub fn done(&self, ok: bool, receipt: u32, ms: u64, output: &str, change: Option<(&Path, Option<&str>, &str)>) {
        if let Some(app) = &self.app {
            app.done(&self.call.borrow(), ok, receipt, output, change);
        }
        self.call.borrow_mut().clear();
        let seen = self.seen.replace(false);
        let note = one_line(output.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), 90);
        let mark = if ok { self.paint("32", "✓") } else { self.paint("31", "✗") };
        let more = self.paint("2", &format!("r{receipt}  {}  {}", secs(ms), printable(&note)));
        self.raw(&format!("{} {mark} {more}", self.paint("2", "╰")));
        if let Some((_, old, new)) = change.filter(|_| ok && self.color && !seen) {
            let lines = look::change(&printable(old.unwrap_or("")), &printable(new), columns());
            if !lines.is_empty() {
                self.raw(&lines);
            }
        }
    }

    /// A line that the next output replaces.
    pub fn status(&self, s: &str) {
        self.status_raw(&printable(s));
    }

    fn status_raw(&self, s: &str) {
        if self.show && self.color && self.open.get() != Open::Text {
            // Without line breaks, because only one row can be wiped again.
            eprint!("\r\x1b[2K\x1b[?7l{}{}\x1b[?7h", self.tag, self.paint("2", s));
            let _ = std::io::stderr().flush();
            self.open.set(Open::Status);
        }
    }

    pub fn start_reply(&self) {
        // Or the next answer would count as shown, or stick to what was said before.
        if self.open.get() == Open::Text {
            self.close();
        }
        self.reply.borrow_mut().clear();
        self.thinking.set(None);
    }

    /// Shows what the model is doing. `tokens` is what it has to read, `rate` how fast it reads.
    pub fn live(&self, l: Live<'_>, tokens: usize, rate: f64) {
        // Such a program has its own sign that something goes on.
        if let (Some(app), Live::Thinking(s), true) = (&self.app, &l, self.tag.is_empty()) {
            app.think(s);
        }
        match l {
            Live::Waiting { ms, done, total } if ms > 400 => {
                let left = if total > 0 {
                    format!("{} of {} tokens", count(done), count(total))
                } else {
                    format!("{} tokens", count(tokens))
                };
                let guess = tokens as f64 / rate * 1000.0;
                let about =
                    if rate > 0.0 && guess > 3000.0 { format!(" of about {}", secs(guess as u64)) } else { String::new() };
                let part = if total > 0 { done as f64 / total as f64 } else { ms as f64 / guess };
                let bar = if rate > 0.0 || total > 0 { look::bar(part.min(0.99)) + " " } else { String::new() };
                self.status_raw(&format!("{bar}{}", self.paint("2", &format!("reading {left}… {}{about}", secs(ms)))));
                // A program can't replace a line, so it gets one if this takes long.
                if let Some(app) = self.app.as_ref().filter(|_| ms > 3000 && self.open.get() == Open::No) {
                    app.think(&format!("{}reading {left}{about}\n", self.tag));
                    self.open.set(Open::Status);
                }
            }
            Live::Waiting { .. } => {}
            Live::Thinking(s) => {
                // What it has written so far was no answer yet.
                if self.open.get() == Open::Text {
                    self.close();
                    self.reply.borrow_mut().clear();
                }
                let (since, mut words) = self.thinking.get().unwrap_or((Instant::now(), 0));
                words += s.split_whitespace().count();
                self.thinking.set(Some((since, words)));
                self.status(&format!("thinking… {words} words, {}", secs(since.elapsed().as_millis() as u64)));
            }
            Live::Call(s) => {
                // Writing a file can take minutes.
                let line = one_line(&s.rsplit("\\n").next().unwrap_or("").replace("\\\"", "\""), 90);
                match s.matches("\\n").count() {
                    0 => self.status("writing…"),
                    n => self.status(&format!("writing line {}: {line}", n + 1)),
                }
            }
            Live::Text(s) => {
                let mut r = self.reply.borrow_mut();
                r.push_str(s);
                let so_far = r.trim_start();
                // Tool calls written as text are not for reading, and swarm agents would mix.
                if so_far.is_empty() || so_far.starts_with(['<', '{', '`']) || !self.has_person() || !self.tag.is_empty() {
                    self.status("writing…");
                    return;
                }
                let first = self.open.get() != Open::Text;
                if first {
                    self.close();
                }
                let new = printable(if first { so_far } else { s });
                match &self.app {
                    Some(app) => app.say(&new),
                    // A little room between what was done and what is said.
                    None if self.pretty => out(&(if first { "\n" } else { "" }.to_string() + &self.styled(&new))),
                    None => out(&new),
                }
                self.open.set(Open::Text);
            }
        }
    }

    /// Prints an answer that was not already streamed to the screen.
    pub fn answer(&self, s: &str) {
        if self.has_person() && self.reply.borrow().trim() == s.trim() && self.open.get() == Open::Text {
            // What a program gets after it, it can set apart itself.
            match self.app {
                Some(_) => self.open.set(Open::No),
                None => self.close(),
            }
            return;
        }
        self.close();
        if let Some(app) = &self.app {
            app.say(&printable(s));
            return;
        }
        // A script gets it unchanged.
        let safe = std::io::stdout().is_terminal().then(|| match self.pretty {
            true => format!("\n{}{}\n", self.styled(&printable(s)), self.rest()),
            false => printable(s),
        });
        out(&format!("{}\n", safe.as_deref().unwrap_or(s)));
    }

    async fn read(&self, prompt: String) -> Input {
        self.read_from(prompt, String::new()).await
    }

    /// Waits for Enter while somebody speaks. False if they don't want to after all.
    pub async fn done_talking(&self) -> bool {
        matches!(self.read("● listening. Enter when you are done, Ctrl-C to drop it ".into()).await, Input::Line(_))
    }

    /// `start` is already typed, and can be changed.
    async fn read_from(&self, prompt: String, start: String) -> Input {
        let Some(k) = &self.keyboard else { return Input::End };
        let mut slot = k.lock().await; // agents of a swarm ask one at a time
        self.close();
        let Some(mut e) = slot.take() else { return Input::End };
        let back = tokio::task::spawn_blocking(move || {
            let got = e.readline_with_initial(&prompt, (&start, ""));
            (e, got)
        })
        .await;
        let Ok((e, got)) = back else { return Input::End };
        *slot = Some(e);
        match got {
            Ok(l) => Input::Line(l),
            Err(ReadlineError::Interrupted) => Input::Interrupted,
            Err(_) => Input::End,
        }
    }

    /// What the person has typed while it worked. The terminal keeps every line until somebody reads it.
    // shortcut: what is typed shows up in the middle of the output. A line of its own at the bottom once
    // that bothers people, which means drawing the whole screen.
    /// A command such as /undo waits for the end of the task, and everything behind it too.
    pub fn typed(&self) -> Vec<String> {
        self.look_for_lines();
        let mut early = self.early.borrow_mut();
        let n = early.iter().position(|l| l.starts_with('/')).unwrap_or(early.len());
        early.drain(..n).collect()
    }

    /// What has to wait, one line at a time.
    pub fn waiting(&self) -> Option<String> {
        self.look_for_lines();
        let mut early = self.early.borrow_mut();
        (!early.is_empty()).then(|| early.remove(0))
    }

    fn look_for_lines(&self) {
        if self.has_keyboard() {
            self.early.borrow_mut().extend(crate::sys::typed_lines(Path::new("/dev/tty")));
        }
    }

    /// One line from the person or, in a script, from what is piped in.
    pub async fn word(&self, prompt: &str) -> Option<String> {
        let said = match self.has_keyboard() {
            true => match self.read(prompt.into()).await {
                Input::Line(l) => l,
                _ => return None,
            },
            false => std::io::stdin().lines().next()?.ok()?,
        };
        Some(said.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// The same, but stars are shown for what is typed, and it isn't remembered.
    pub async fn secret(&self, prompt: &str) -> Option<String> {
        if !self.has_keyboard() {
            return self.word(prompt).await;
        }
        let prompt = prompt.to_string();
        let typed = tokio::task::spawn_blocking(move || {
            let on_screen = Config::builder().behavior(Behavior::PreferTerm).color_mode(ColorMode::Forced).build();
            let mut e = Editor::<Stars, _>::with_config(on_screen).ok()?;
            e.set_helper(Some(Stars));
            e.readline(&prompt).ok()
        });
        typed.await.ok()?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub async fn request(&self, mode: &str, history: &Path, start: String) -> Input {
        let prompt = match self.color {
            true => {
                format!("\n{} {} ", self.paint(&format!("7;{OWN}"), &format!(" {mode} ")), self.paint(&format!("1;{OWN}"), "›"))
            }
            false => format!("\n{mode} › "),
        };
        let got = self.read_from(prompt, start).await;
        if self.color {
            self.raw("");
        }
        if let (Input::Line(l), Some(k)) = (&got, &self.keyboard)
            && let Some(e) = k.lock().await.as_mut()
            && !l.trim().is_empty()
        {
            let _ = e.add_history_entry(l.trim());
            let _ = e.save_history(history);
        }
        got
    }

    /// Asks before something runs. `what` is all of it, because nobody may be asked about hidden text.
    /// `always` names what "a" would allow from now on.
    pub async fn ask(&self, what: &str, why: &str, always: Option<&str>) -> Answer {
        if let Some(app) = &self.app {
            let call = self.call.borrow().clone();
            return app.ask(&call, &printable(what), &printable(why), always).await;
        }
        if !self.has_person() {
            return Answer::No("nobody is here to approve this".into());
        }
        // A line that was typed before the question is no answer to it.
        self.look_for_lines();
        // The line above may have cut something off, or there is none.
        let shown = self.call.borrow().clone();
        self.seen.set(true);
        if shown != what {
            let color = |l: &str| match l.strip_prefix("  ").and_then(|l| l.chars().next()) {
                Some('+') => self.paint("38;5;114", l),
                Some('-') => self.paint("38;5;203", l),
                _ => l.to_string(),
            };
            let rest = what.strip_prefix(&format!("{shown}\n")).unwrap_or(what);
            self.raw(&printable(rest).lines().map(color).collect::<Vec<_>>().join("\n"));
        }
        if !why.is_empty() {
            self.warn(why);
        }
        let more = always.map_or(String::new(), |a| format!(" · a always allow {a}"));
        self.raw(&self.paint("2", &format!("  y yes{more} · n no · or say what to do instead")));
        let prompt = format!("{}  {} ", self.tag, self.paint("1;33", "allow?"));
        match self.read(prompt).await {
            Input::Line(l) => match l.trim().to_lowercase().as_str() {
                "y" | "yes" => Answer::Yes,
                "a" | "always" if always.is_some() => Answer::Always,
                "" | "n" | "no" => Answer::No(String::new()),
                _ => Answer::No(l.trim().to_string()),
            },
            Input::Interrupted => Answer::Stop,
            Input::End => Answer::No(String::new()),
        }
    }
}
