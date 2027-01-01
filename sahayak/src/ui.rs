//! The terminal. Progress goes to stderr and answers to stdout, so scripts get only the answer.
//! Or the program that `sahayak acp` runs in, which shows it all in its own way.

use crate::acp::App;
use crate::llm::Live;
use crate::text::{count, one_line, printable, secs};
use rustyline::config::Behavior;
use rustyline::{DefaultEditor, error::ReadlineError};
use serde_json::Value;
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
    /// The program that shows it all instead of the terminal, and the id of the tool call that runs.
    app: Option<Rc<App>>,
    call: Rc<RefCell<String>>,
    /// The reply so far, to hide tool calls that a model writes as text.
    reply: Rc<RefCell<String>>,
    thinking: Rc<Cell<Option<(Instant, usize)>>>,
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

impl Ui {
    /// With `person`, someone is at the keyboard and can be asked.
    pub fn new(show: bool, person: bool, history: Option<&Path>) -> Self {
        crate::sys::enable_colors();
        let keyboard = (person && std::io::stdin().is_terminal())
            .then(|| {
                // The question must reach the person also if the output goes into a file.
                let on_screen = rustyline::Config::builder().behavior(Behavior::PreferTerm).build();
                let mut e = DefaultEditor::with_config(on_screen).ok()?;
                if let Some(h) = history {
                    let _ = e.load_history(h);
                }
                Some(Rc::new(Mutex::new(Some(e))))
            })
            .flatten();
        Self {
            show,
            color: std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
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
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }

    fn close(&self) {
        match (self.open.replace(Open::No), &self.app) {
            (Open::Text, Some(app)) => app.say("\n\n"),
            (Open::Text, None) => out("\n"),
            (Open::Status, None) => eprint!("\r\x1b[2K"),
            _ => {}
        }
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
            let _ = writeln!(std::io::stderr(), "{}{s}", self.tag);
        }
    }

    pub fn quiet(&self, s: &str) {
        self.thought(s);
        self.raw(&self.paint("2", &printable(s)));
    }

    /// The line under an answer.
    pub fn footer(&self, s: &str) {
        match &self.app {
            Some(app) => app.say(&format!("\n\n*{}*", printable(s))),
            None => self.quiet(s),
        }
    }

    pub fn warn(&self, s: &str) {
        if let Some(app) = &self.app {
            self.close();
            app.say(&format!("\n\n**!** {}\n\n", printable(s)));
        }
        self.raw(&format!("{} {}", self.paint("33", "!"), printable(s)));
    }

    /// Announces a tool call before it runs.
    pub fn step(&self, tool: &str, detail: &str, args: &Value) {
        let detail = one_line(detail, 110);
        if let Some(app) = &self.app {
            self.close();
            *self.call.borrow_mut() = app.step(tool, &format!("{}{tool} {}", self.tag, printable(&detail)), args);
        }
        self.raw(&format!("{} {} {}", self.paint("36", "▸"), self.paint("1", &printable(tool)), printable(&detail)));
    }

    /// `change` is a file that was changed, with what was in it before and what is now.
    pub fn done(&self, ok: bool, receipt: u32, ms: u64, output: &str, change: Option<(&Path, Option<&str>, &str)>) {
        if let Some(app) = &self.app {
            app.done(&self.call.borrow(), ok, receipt, output, change);
        }
        let note = one_line(output.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), 90);
        let mark = if ok { self.paint("32", "✓") } else { self.paint("31", "✗") };
        self.raw(&format!("  {mark} {}", self.paint("2", &format!("r{receipt}  {}  {}", secs(ms), printable(&note)))));
    }

    /// A line that the next output replaces.
    pub fn status(&self, s: &str) {
        if self.show && self.color && self.open.get() != Open::Text {
            // Without line breaks, because only one row can be wiped again.
            eprint!("\r\x1b[2K\x1b[?7l{}{}\x1b[?7h", self.tag, self.paint("2", &printable(s)));
            let _ = std::io::stderr().flush();
            self.open.set(Open::Status);
        }
    }

    pub fn start_reply(&self) {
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
                self.status(&format!("reading {left}… {}{about}", secs(ms)));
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
        let safe = std::io::stdout().is_terminal().then(|| printable(s));
        out(&format!("{}\n", safe.as_deref().unwrap_or(s)));
    }

    async fn read(&self, prompt: String) -> Input {
        let Some(k) = &self.keyboard else { return Input::End };
        let mut slot = k.lock().await; // agents of a swarm ask one at a time
        self.close();
        let Some(mut e) = slot.take() else { return Input::End };
        let back = tokio::task::spawn_blocking(move || {
            let got = e.readline(&prompt);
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

    pub async fn request(&self, mode: &str, history: &Path) -> Input {
        let got = self.read(format!("\n{mode} › ")).await;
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
        // The short line above may have cut something off.
        if what.contains('\n') || what.chars().count() > 110 {
            self.line(what);
        }
        if !why.is_empty() {
            self.warn(why);
        }
        let more = always.map_or(String::new(), |a| format!(", a = always allow {a}"));
        let prompt = format!("{}  allow? y = yes{more}, n = no, or say what to do instead: ", self.tag);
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
