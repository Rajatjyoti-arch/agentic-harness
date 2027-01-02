//! The loop: ask the model, do what it wants if that's allowed, and check what it says.

mod hands;
mod memory;

use crate::browser::Browser;
use crate::cancel::Cancel;
use crate::config::{Config, State};
use crate::exec;
use crate::files::Undo;
use crate::learn::{Done, Learned};
use crate::llm::{Ask, Llm, LlmError, Reply, Stats, Thoughts};
use crate::mcp::Mcp;
use crate::msg::{Call, Msg, ToolDef};
use crate::receipts::Ledger;
use crate::session::Session;
use crate::shelf::{self, Item, Source};
use crate::spare::Spared;
use crate::table::OVERLOOKED;
use crate::text::{clip, count, est_tokens, secs};
use crate::ui::{Answer, Ui};
use crate::verify::{self, Problem, Proof};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::mem::discriminant;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

/// This and the core tools are the same in every session, down to the byte, so the model server
/// can reuse what it has already read. Anything that varies goes into the user's message.
const SYSTEM: &str = "You are Sahayak, an agent on the user's computer. You act through tools.
- To find out or change anything, call a tool. Never guess or make up results.
- Take one step at a time and look at each result before the next.
- If a tool fails, fix the cause and try again, or say what went wrong.
- In your answer, report only what tool results show. Copy names and numbers exactly.
- Let a command do all counting and arithmetic.
- When the task is done, stop and answer briefly.";

/// Big models do several things at once, and can be trusted with a whole task.
const SYSTEM_BIG: &str = "You are Sahayak, an agent on the user's computer. You act through tools.
- To find out or change anything, call a tool. Never guess or make up results.
- Calls that don't depend on each other go together in one reply.
- Look at what is around a change first, and change only what the task needs.
- For a task of several steps, keep a plan.
- After a change, run what shows whether it works.
- If a tool fails, find the cause. Go on until the whole task is done, or say what stands in the way.
- In your answer, report only what tool results show. Copy names and numbers exactly.
- Let a command do all counting and arithmetic.
- When the task is done, stop and answer briefly.";

fn system(llm: &Llm) -> &'static str {
    if llm.ep.is_local() { SYSTEM } else { SYSTEM_BIG }
}

pub fn core_tools() -> Vec<ToolDef> {
    let s = || json!({"type": "string"});
    let tool = |name: &str, about: &str, props: Value, required: &[&str]| {
        ToolDef::new(name, about, json!({"type": "object", "properties": props, "required": required}))
    };
    vec![
        tool("run", &format!("Run a {} command", exec::Shell::here().name()), json!({"command": s()}), &["command"]),
        tool(
            "read",
            "Read a text file, a picture, or a saved result such as r3",
            json!({"path": s(), "start": {"type": "integer", "description": "first line"}, "text": {"type": "string", "description": "only lines with this"}}),
            &["path"],
        ),
        tool("write", "Create or replace a file", json!({"path": s(), "content": s()}), &["path", "content"]),
        tool(
            "edit",
            "Replace one exact piece of text in a file",
            json!({"path": s(), "old": s(), "new": s(), "line": {"type": "integer", "description": "only if old occurs more than once"}}),
            &["path", "old", "new"],
        ),
        tool(
            "web",
            "Search the web, or read a page as plain text. Can't click or see forms",
            json!({"target": s()}),
            &["target"],
        ),
        tool("use_tool", "Call an extra tool by name", json!({"name": s(), "args": {"type": "object"}}), &["name", "args"]),
    ]
}

fn plan_tool() -> ToolDef {
    ToolDef::new(
        "plan",
        "Show the user the steps of a longer task and how far you are. Send all steps each time",
        json!({"type": "object", "properties": {"steps": {"type": "array", "items": {"type": "object", "properties": {
            "step": {"type": "string"},
            "state": {"type": "string", "enum": ["open", "doing", "done"]}
        }, "required": ["step", "state"]}}}, "required": ["steps"]}),
    )
}

/// Tools that are always available but described only when they fit the request.
fn built_in() -> Vec<Item> {
    let browser = ToolDef::new(
        "browser",
        "Use a real web browser: pages with scripts, forms, buttons and logins",
        json!({"type": "object", "properties": {
            "do": {"type": "string", "enum": ["open", "click", "type", "enter", "back", "read"]},
            "target": {"type": "string", "description": "web address, or the number of a link, button or field"},
            "text": {"type": "string", "description": "what to type"}
        }, "required": ["do"]}),
    );
    let delegate = ToolDef::new(
        "delegate",
        "Give several separate jobs to helper agents, one each, and get all their answers",
        json!({"type": "object", "properties": {
            "tasks": {"type": "array", "items": {"type": "string"}, "description": "one complete instruction per job"}
        }, "required": ["tasks"]}),
    );
    let table = ToolDef::new(
        "table",
        "Add up, average, count, filter or group the rows of a CSV file",
        json!({"type": "object", "properties": {
            "path": {"type": "string"},
            "do": {"type": "string", "enum": ["look", "sum", "average", "count", "min", "max", "list"]},
            "column": {"type": "string", "description": "such as price, or price*quantity"},
            "where": {"type": "string", "description": "such as city=Pune and price>100"},
            "by": {"type": "string", "description": "column to group by"}
        }, "required": ["path", "do"]}),
    );
    let ports = ToolDef::new(
        "scan_ports",
        "Find the open TCP ports of a computer",
        json!({"type": "object", "properties": {
            "target": {"type": "string", "description": "its name or address"},
            "ports": {"type": "string", "description": "such as 22,80 or 1-1000. All if left out"}
        }, "required": ["target"]}),
    );
    vec![
        Item::new(ports, Source::Builtin, ""),
        Item::new(table, Source::Builtin, "csv tsv column spreadsheet total average"),
        Item::new(browser, Source::Builtin, "browser website click login form button sign"),
        Item::new(delegate, Source::Builtin, "swarm agents helpers subagents parallel delegate"),
    ]
}

/// All tools beyond the core ones: built in, from MCP servers, and skills.
pub fn extras(shared: &Shared, cwd: &Path) -> Vec<Item> {
    let mut all = built_in();
    all.extend(shared.mcp.shelf());
    all.extend(shelf::skills(&[
        cwd.join(".agents/skills"),
        cwd.join(".claude/skills"),
        shared.home.join("skills"),
        crate::sys::user_home().join(".agents/skills"),
    ]));
    all
}

pub const NOTHING_TO_UNDO: &str = "no file change to undo";

/// What all agents of a run have in common.
pub struct Shared {
    pub home: PathBuf,
    pub cfg: RefCell<Config>,
    pub mcp: Mcp,
    pub cancel: Cancel,
    pub http: reqwest::Client,
    /// One entry for every agent that may think at the same time.
    pub slots: RefCell<Vec<Rc<Llm>>>,
    /// Which swarm agent wrote a file, so that no other overwrites it. Files written by
    /// commands are not covered.
    pub written: RefCell<HashMap<PathBuf, PathBuf>>,
}

impl Shared {
    pub fn new(home: &Path, cfg: Config, llm: &Rc<Llm>) -> Result<Self, String> {
        Ok(Self {
            slots: RefCell::new(crate::swarm::slots(llm, &cfg.workers)),
            mcp: Mcp::new(home, &cfg.mcp),
            cancel: Cancel::default(),
            http: crate::web::reader()?,
            written: RefCell::default(),
            cfg: RefCell::new(cfg),
            home: home.to_path_buf(),
        })
    }
}

pub struct Agent {
    pub shared: Rc<Shared>,
    pub ui: Ui,
    pub session: Session,
    pub undo: Undo,
    pub llm: Rc<Llm>,
    cwd: PathBuf,
    ledger: Ledger,
    msgs: Vec<Msg>,
    tools: Vec<ToolDef>,
    shelf: Vec<Item>,
    /// Every tool that can be called.
    names: Vec<String>,
    /// Tools from the shelf that the conversation explains.
    described: HashSet<String>,
    /// What helpers have cost since the last reply.
    spent: Stats,
    /// The steps that the model has set itself, and how far it is.
    plan: String,
    /// The conversation names all the other tools.
    listed: bool,
    browser: Option<Browser>,
    /// Pages that are loaded before it is their turn.
    ahead: HashMap<String, hands::Loaded>,
    /// Those that the model gets with the next message.
    pictures: RefCell<Vec<PathBuf>>,
    /// How many programs were left running in the background.
    logs: usize,
    /// Text written by strangers is in the conversation, and it may contain instructions.
    tainted: bool,
    /// What tools returned from this computer. A page may not get it, also not after the
    /// conversation was shortened.
    private: String,
    helper: bool,
    last_request: String,
    /// What the user wants left alone.
    spared: Spared,
    /// The user has spoken of something in /tmp, so this is about the real one.
    real_tmp: bool,
    /// Exchanges and finished steps that no longer fit, as a line each.
    earlier: Vec<String>,
    steps: Vec<String>,
    /// What the user said, and answers that passed the check. Later answers may repeat it.
    facts: String,
    /// A command of this request that the user has allowed for as long as it takes.
    agreed: Option<String>,
    /// The last call was refused because nobody was there to say yes.
    unapproved: Cell<bool>,
    /// What the unchanging part of the prompt costs, and whether the server has read it.
    fixed: usize,
    warmed: Rc<Cell<bool>>,
    /// How many of `msgs` the model server has read before.
    known: usize,
    /// Real tokens for each estimated one.
    scale: f64,
}

#[derive(Default)]
pub struct Turn {
    pub answer: String,
    pub problems: Vec<Problem>,
    pub stats: Stats,
    pub calls: usize,
    pub receipts: Vec<u32>,
    pub replayed: bool,
    pub corrected: bool,
    /// It had a picture to look at.
    pub saw: bool,
    /// Something was left undone because it needed a yes and nobody was there.
    pub unapproved: bool,
    /// Files were changed, and that can be undone.
    pub changed: bool,
}

/// What happened since the user's last message.
#[derive(Default)]
struct Run {
    background: String,
    proofs: Vec<Proof>,
    /// For each proof: the call, and whether a stranger's text may have led to it.
    done: Vec<(String, Value, bool)>,
    seen: HashMap<String, Seen>,
    changes: usize,
    repeats: usize,
    /// What needed a yes while nobody was there, and has not been done since.
    refused: Vec<String>,
    /// The command that the request names for its tests, or says doesn't work, and whether it takes
    /// too long to run by itself.
    tests: Option<String>,
    slow: bool,
    /// Files that `write` and `edit` have changed.
    wrote: BTreeMap<PathBuf, Wrote>,
    /// What failed when tests last ran.
    failures: Option<String>,
    /// The last of these that shows what the tests expect.
    telling: Option<String>,
    /// What was tested last, and what did best so far.
    last: Tried,
    best: Tried,
    /// How it was before the first change.
    start: Option<Start>,
    /// How often the tests have failed since then without more of them passing than ever before, which
    /// is how many. A change without effect counts twice.
    failed: usize,
    passing: usize,
    /// How often it went back there.
    fresh: usize,
}

/// How many of a thousand tests passed, and the files that had been written by then.
type Tried = (usize, BTreeMap<PathBuf, String>);

/// Where a new try begins.
struct Start {
    msgs: Vec<Msg>,
    earlier: Vec<String>,
    steps: Vec<String>,
    /// How many changes could be undone, and how much had been done.
    undo: usize,
    done: usize,
}

impl Run {
    /// Whether this file could not be written before. Then showing it again changes nothing.
    fn denied(&self, path: &str) -> bool {
        self.done.iter().zip(&self.proofs).any(|((name, args, _), p)| name == "write" && !p.ok && args["path"] == path)
    }

    /// An earlier run of the same call, if nothing has changed since. What failed may work the second
    /// time, but not the third.
    fn again(&self, key: &str) -> Option<Seen> {
        self.seen.get(key).copied().filter(|s| s.changes == self.changes && (s.ok || s.tries > 1))
    }

    /// A file from this turn that has a syntax error, unless it had one before and nobody minds.
    fn broken(&self, request: &str) -> Option<Problem> {
        let low = request.to_lowercase();
        let mend = ["repair", "fix", "correct", "valid", "syntax", "broken"].iter().any(|w| low.contains(w));
        self.wrote.iter().filter(|(_, was)| mend || !was.broken).find_map(|(path, _)| {
            let why = crate::files::broken(path)?;
            Some(Problem::Broken(format!("{}: {}", path.file_name()?.display(), crate::text::one_line(&why, 300))))
        })
    }
}

struct Wrote {
    /// It had a syntax error before.
    broken: bool,
    /// What the last change left there. None if somebody else has worked on it in between.
    left: Option<String>,
}

/// An earlier run of the same call.
#[derive(Clone, Copy)]
struct Seen {
    receipt: u32,
    /// How many changes had been made by then.
    changes: usize,
    ok: bool,
    /// Looking again costs next to nothing, and something may have changed by itself.
    quick: bool,
    tries: usize,
}

fn size(tool: &ToolDef) -> usize {
    est_tokens(&tool.to_json().to_string())
}

impl Agent {
    pub fn new(shared: Rc<Shared>, llm: Rc<Llm>, ui: Ui, cwd: PathBuf, session: Session, helper: bool) -> Self {
        let mut a = Self {
            ledger: Ledger::open(&session.dir),
            undo: Undo::new(session.dir.join("undo")),
            names: vec![],
            fixed: 0,
            spent: Stats::default(),
            plan: String::new(),
            described: HashSet::new(),
            listed: false,
            browser: None,
            ahead: HashMap::new(),
            pictures: RefCell::default(),
            logs: 0,
            tainted: false,
            private: String::new(),
            last_request: String::new(),
            spared: Spared::default(),
            real_tmp: false,
            earlier: vec![],
            steps: vec![],
            facts: String::new(),
            agreed: None,
            unapproved: Cell::default(),
            warmed: Rc::default(),
            known: 0,
            scale: 1.0,
            msgs: vec![Msg::System { text: system(&llm).into() }],
            shared,
            llm,
            ui,
            cwd,
            session,
            tools: vec![],
            shelf: vec![],
            helper,
        };
        a.equip();
        a.resume();
        a
    }

    /// The tools and instructions that suit the model.
    fn equip(&mut self) {
        let (mut tools, mut shelf) = (core_tools(), extras(&self.shared, &self.cwd));
        let offline = self.shared.cfg.borrow().offline;
        let barred =
            |t: &ToolDef| self.helper && t.name == "delegate" || offline && ["web", "browser"].contains(&t.name.as_str());
        shelf.retain(|i| !barred(&i.def));
        tools.retain(|t| !barred(t));
        if !self.local() {
            // It is told about these at once. For a small one they would be a burden.
            tools.push(plan_tool());
            tools.extend(shelf.extract_if(.., |i| ["browser", "delegate"].contains(&i.def.name.as_str())).map(|i| i.def));
        }
        self.names = tools.iter().chain(shelf.iter().map(|i| &i.def)).map(|d| d.name.clone()).collect();
        self.fixed = est_tokens(system(&self.llm)) + tools.iter().map(size).sum::<usize>();
        (self.tools, self.shelf) = (tools, shelf);
    }

    /// Goes on with another model. It gets the conversation, but not what the one before only thought.
    pub fn switch(&mut self, llm: Rc<Llm>) {
        self.shared.slots.replace(crate::swarm::slots(&llm, &self.shared.cfg.borrow().workers));
        self.msgs[0] = Msg::System { text: system(&llm).into() };
        self.warmed.set(false);
        (self.known, self.scale, self.llm) = (0, 1.0, llm);
        self.equip();
    }

    /// An agent for one job of a swarm. What misled this one may have led to that job.
    pub fn helper(&self, llm: Rc<Llm>, ui: Ui, session: Session) -> Self {
        let mut a = Self::new(self.shared.clone(), llm, ui, self.cwd.clone(), session, true);
        a.tainted = self.tainted;
        a.private.clone_from(&self.private);
        a.spared = self.spared.clone();
        a.real_tmp = self.real_tmp;
        a
    }

    /// Lets the server read the fixed part of the prompt while the user is still typing.
    pub fn warm(&self) -> impl Future<Output = ()> + 'static {
        let (llm, cancel, warmed) = (self.llm.clone(), self.shared.cancel.clone(), self.warmed.clone());
        let (msgs, tools) = (vec![self.msgs[0].clone()], self.tools.clone());
        async move {
            // There it takes no time, but money.
            if !llm.ep.is_local() {
                return;
            }
            warmed.set(llm.warm(&msgs, &tools, &cancel).await.is_some());
        }
    }

    pub async fn close(&mut self) {
        if let Some(b) = self.browser.take() {
            b.close().await;
            if self.helper {
                let _ = std::fs::remove_dir_all(self.session.dir.join("browser"));
            }
        }
    }

    /// What needs no model: `/undo`, and something to remember. None if this is a real request.
    pub fn chore(&mut self, request: &str) -> Option<Result<String, String>> {
        match request.split_once(' ').unwrap_or((request, "")) {
            ("/undo", _) => Some(Ok(self.undo.pop().unwrap_or_else(|| NOTHING_TO_UNDO.into()))),
            ("remember" | "Remember", note) if !note.is_empty() && !note.ends_with('?') => {
                let noted = self.remember(note.strip_prefix("that ").unwrap_or(note));
                Some(noted.map(|p| format!("noted in {}", p.display())).map_err(|e| e.to_string()))
            }
            _ => None,
        }
    }

    /// Notes something for all later conversations, and for this one.
    pub fn remember(&mut self, note: &str) -> std::io::Result<PathBuf> {
        let path = self.shared.home.join("notes.md");
        write!(std::fs::OpenOptions::new().create(true).append(true).open(&path)?, "\n- {note}")?;
        // A conversation that has begun already read its notes.
        if self.msgs.len() > 1 {
            self.push(Msg::automatic(format!("The user asked you to remember: {note}")));
            self.facts.push_str(note);
        }
        Ok(path)
    }

    fn local(&self) -> bool {
        self.llm.ep.is_local()
    }

    /// Shows a picture to the model, together with what it gets next.
    pub fn attach(&self, data: &[u8]) -> Result<(), String> {
        self.pictures.borrow_mut().push(crate::picture::keep(data, &self.session.dir)?);
        Ok(())
    }

    fn push(&mut self, m: Msg) {
        self.session.save(&m);
        self.keep_private(&m);
        self.msgs.push(m);
    }

    fn keep_private(&mut self, m: &Msg) {
        let Msg::Tool { name, text, .. } = m else { return };
        if name != "web" {
            self.private.push_str(text);
            self.private.push('\n');
        }
        if self.private.len() > 400_000 {
            let cut = (200_000..).find(|i| self.private.is_char_boundary(*i)).unwrap_or(0);
            self.private.drain(..cut);
        }
    }

    /// Handles one message from the user, start to finish.
    pub async fn turn(&mut self, request: &str) -> Result<Turn, LlmError> {
        let begin = Instant::now();
        let home = self.shared.home.clone();
        if crate::learn::is_complaint(request) && !self.last_request.is_empty() {
            let mut l = Learned::load(&home);
            l.forget(&self.last_request);
            l.save(&home);
        }
        self.last_request = request.to_string();
        self.hear(request);
        self.steps.clear();
        self.plan.clear();

        let broken = verify::failing_command(request, |f| crate::files::resolve(&self.cwd, f).is_file());
        let tests = verify::test_command(request).or(broken.clone());
        let about = self.about(request);
        let git = about.is_some_and(|f| crate::files::has_repo(&crate::files::resolve(&self.cwd, f)));
        let sheet = crate::cheatsheet::fit(request, about, git);
        let refused = self.agree(tests.as_deref()).await;
        let (first, mut hint) = self.begin(request, broken);
        hint.push_str(&refused);
        // What the model itself said proves nothing. Neither do corrections and summaries of
        // earlier exchanges, which quote it.
        let opening = self.opening();
        let heard = self.msgs[1..].iter().filter_map(|m| match m {
            Msg::Tool { receipt: 1.., text, .. } => Some(text.as_str()),
            m => m.request(),
        });
        let background = heard.chain([self.facts.as_str(), &opening, &hint]).collect::<Vec<_>>().join("\n");
        let mut text = if self.msgs.len() == 1 { opening } else { String::new() };
        // Models that think call extra tools by their own names. At the start there is next to
        // nothing to read again, so these are declared at once.
        let extra = self.extra(request);
        let at_once = self.msgs.len() == 1 && !extra.is_empty() && self.llm.thoughts().await != Thoughts::None;
        if !(at_once && self.declare()) {
            text.push_str(&extra);
        }
        text.push_str(&hint);
        // The numbers and names in them are examples, so they are no evidence.
        text.push_str(&sheet);
        if !text.is_empty() {
            text.push('\n');
        }
        let skip = text.len();
        text.push_str(&self.shorten(request));
        self.push(Msg::User { text, skip, pictures: self.pictures.take() });

        let mut run = Run { background, tests, ..Run::default() };
        let (mut t, steps) = (Turn::default(), self.undo.steps());
        let learn = self.shared.cfg.borrow().learn;
        if learn && let Some(known) = Learned::load(&home).recall(request, &self.cwd) {
            self.ui.quiet("done before, repeating the steps that worked");
            t.replayed = true;
            for s in known {
                let call = Call { id: String::new(), name: s.tool, args: s.args };
                if !self.calls(Reply { calls: vec![call], ..Reply::default() }, &mut run).await {
                    break;
                }
            }
        }
        if let Some(step) = first.filter(|_| !t.replayed) {
            let begin = Instant::now();
            self.calls(Reply { calls: vec![step], ..Reply::default() }, &mut run).await;
            run.slow = begin.elapsed() > hands::SLOW;
            run.proofs.iter_mut().for_each(|p| p.given = p.looks);
        }
        let result = self.work(&mut run, &mut t).await;
        self.keep_best(&mut run, &mut t).await;
        // A browser takes hundreds of megabytes that the model may need more.
        if crate::sys::ram().1 < 1_500_000_000 {
            self.close().await;
        }
        t.receipts = run.proofs.iter().map(|p| p.n).collect();
        t.unapproved = !run.refused.is_empty();
        t.changed = self.undo.steps() > steps;
        t.stats.total_ms = begin.elapsed().as_millis() as u64;
        let confirmed = if result.is_ok() && t.problems.is_empty() { t.answer.as_str() } else { "" };
        self.facts = [request, confirmed, &self.facts]
            .map(|s| crate::text::head(s, if self.local() { 10_000 } else { memory::FACTS }))
            .join("\n");
        if learn && !matches!(result, Err(LlmError::Cancelled)) {
            let clean =
                result.is_ok() && t.problems.is_empty() && !t.corrected && verify::worth_repeating(&t.answer, &run.proofs);
            let mut l = Learned::load(&home);
            if t.replayed && !clean {
                l.failed(request);
            }
            let done: Vec<Done<'_>> = run
                .done
                .iter()
                .zip(&run.proofs)
                .filter(|(_, p)| !p.given)
                .map(|((tool, args, tainted), p)| Done { tool, args, ok: p.ok, tainted: *tainted, out: &p.out })
                .collect();
            l.note(&done);
            if clean {
                l.keep(request, &done, &self.cwd, &run.background);
            }
            l.save(&home);
        }
        result.map(|()| t)
    }

    async fn work(&mut self, run: &mut Run, t: &mut Turn) -> Result<(), LlmError> {
        let local = self.llm.ep.is_local();
        // A big model may need hundreds of steps. What they cost is the limit.
        let (max_steps, mut most, stuck) = {
            let c = self.shared.cfg.borrow();
            if local { (c.max_steps, usize::MAX, 3) } else { (usize::MAX, c.task_tokens / if self.helper { 4 } else { 1 }, 10) }
        };
        let (mut closing, mut nudged, mut cut, mut unreadable, mut again) = (false, false, 0, 0, 0);
        // The answers that were sent back, their problems, and how much had been changed and done by then.
        let mut sent: Vec<(String, Vec<Problem>, usize, usize)> = vec![];
        let (mut request, cwd) = (self.last_request.clone(), self.cwd.clone());
        loop {
            for said in if self.helper { vec![] } else { self.ui.typed() } {
                self.ui.quiet(&format!("heard: {said}"));
                self.hear(&said);
                for all in [&mut request, &mut run.background] {
                    all.push_str(&format!("\n{said}"));
                }
                self.push(Msg::automatic(format!("{}{said}", memory::ADDED)));
            }
            t.stats.add(&std::mem::take(&mut self.spent));
            let mut dear = !closing && t.stats.worth() > most;
            if dear && self.ui.has_person() && !self.helper {
                let so_far = format!(
                    "This task has read {} tokens ({} reused) and written {} so far. Go on?",
                    count(t.stats.prompt),
                    count(t.stats.cached),
                    count(t.stats.output)
                );
                match self.ui.ask(&so_far, "", None).await {
                    Answer::Stop => return Err(LlmError::Cancelled),
                    Answer::No(_) => {}
                    _ => (most, dear) = (most + self.shared.cfg.borrow().task_tokens, false),
                }
            } else if dear {
                self.ui.warn("This has cost as much as one task may: \"task_tokens\" in the settings.");
            }
            if !closing && (dear || t.calls >= max_steps || run.repeats >= stuck || cut >= 2) {
                closing = true;
                self.push(Msg::automatic(
                    "[automatic] Stop calling tools now. Say what you found, and what is still open.".into(),
                ));
            }
            // The higher, the more it differs from what is likely.
            let temperature = [if run.fresh > 0 { 0.7 } else { 0.2 }, 0.8, 1.1][again];
            // Something is still to be done. Then a file that the model only shows is meant to be saved.
            let open = || run.changes == 0 || verify::tests(&request, &run.proofs).is_some() || run.broken(&request).is_some();
            // A big one shows a file because it wants to.
            let shown = |text: &str| {
                if !local {
                    return None;
                }
                crate::repair::shown_file(&request, text, &cwd).filter(|(path, ..)| !closing && open() && !run.denied(path))
            };
            // What follows after one that replaces a file would be explanations and untested guesses.
            // In place of a file that doesn't exist, it could be just an example.
            let enough = |text: &str| shown(text).is_some_and(|(path, ..)| crate::files::resolve(&cwd, &path).exists());
            let r = match self.ask(t, temperature, &enough).await {
                Err(LlmError::BadCall(why)) if unreadable < 2 => {
                    unreadable += 1;
                    let how = match why.contains("unexpected end of JSON") {
                        true => "because its end is missing. Write it again, shorter, and close all quotes and brackets.".into(),
                        false => format!("({}). Write it again as correct JSON.", crate::text::one_line(&why, 200)),
                    };
                    self.push(Msg::automatic(format!("[automatic] Your tool call could not be read {how}")));
                    continue;
                }
                r => r?,
            };
            unreadable = 0;
            if !r.calls.is_empty() && !closing {
                if r.cut {
                    // Half a file is worse than none.
                    cut += 1;
                    self.push(Msg::Assistant { text: r.text, calls: vec![], echo: Value::Null });
                    self.push(Msg::automatic(
                        "[automatic] That call was cut off because it was too long, so it was not run. Do it in smaller parts."
                            .into(),
                    ));
                } else {
                    let repeats = self.repeats(&r.calls, run);
                    if repeats && local && again < 2 {
                        // In the conversation, a copy would only make the next one more likely.
                        again += 1;
                        self.ui.quiet("the same step again, so asking for another one");
                        continue;
                    }
                    again = if repeats { again } else { 0 };
                    self.calls(r, run).await;
                }
                continue;
            }
            // Ollama leaves out a call that was cut off, or that names a tool it wasn't told about. No
            // call is as short as this, but a reply can be empty.
            if r.text.is_empty() && !r.cut && r.stats.output > 4 && !closing && self.declare() {
                continue;
            }
            if r.text.is_empty() && !nudged && !closing {
                nudged = true;
                let why = match r.cut {
                    true => "Your call was cut off because it was too long, so it was not run. Write a shorter one.",
                    false => {
                        "You sent an empty reply. Answer the request now, or call a tool. Extra tools are called with use_tool."
                    }
                };
                self.push(Msg::automatic(format!("[automatic] {why}")));
                continue;
            }
            if !r.cut
                && let Some((path, content, rest)) = shown(&r.text)
            {
                let args = json!({"path": path, "content": content});
                let calls = vec![Call { id: String::new(), name: "write".into(), args }];
                self.calls(Reply { text: rest, calls, ..Reply::default() }, run).await;
                continue;
            }
            let mut problems = verify::check(&request, &r.text, &run.proofs, &run.background);
            // What it has seen in a picture is in no result, and it needs no tool to look.
            t.saw = self.msgs.iter().any(|m| !m.pictures().is_empty());
            if t.saw {
                problems.retain(|p| !matches!(p, Problem::Unsupported(_) | Problem::NothingRan | Problem::Refused));
            }
            problems.extend(run.broken(&request));
            // The check itself doesn't know which command was meant if it never ran.
            if problems.is_empty() && run.tests.is_some() && verify::untested(&run.proofs, false) {
                problems.push(Problem::NotTested);
            }
            if closing || !sent.is_empty() {
                // It has been told, and may be right. But a sum of too much looks like any other number.
                problems.retain(|p| !matches!(p, Problem::Overlooked(h) if !h.contains(OVERLOOKED)));
            }
            let undone = |p: &Problem| {
                matches!(p, Problem::Unchanged(_) | Problem::NotTested | Problem::TestsFail(_) | Problem::Broken(_))
            };
            let unfinished = problems.iter().any(undone);
            // Code seldom works at once, and many steps can be announced one by one. As long as
            // something is done about it, there are more chances, and one for each new kind of problem.
            let plan = matches!(problems[..], [Problem::OnlyAnnounced(_)]);
            if (unfinished || plan) && again < 2 && sent.last().is_some_and(|(text, ..)| *text == r.text) {
                again += 1;
                continue;
            }
            let told = |p: &Problem| sent.iter().flat_map(|s| &s.1).any(|o| discriminant(o) == discriminant(p));
            let more = sent.last().is_none_or(|(.., changes, steps)| {
                let done = unfinished && run.changes > *changes || plan && run.proofs.len() > *steps;
                sent.len() < 5 && (done || !problems.iter().all(told))
            });
            if problems.is_empty() || closing || !more {
                let said = r.text.clone();
                // The next try can be worse than the one before.
                let (mut text, problems) = match sent.pop() {
                    Some((text, p, ..)) if p.len() < problems.len() && !unfinished => (text, p),
                    _ => (r.text, problems),
                };
                let kept = text == said && !r.cut;
                if r.cut {
                    text.push_str("\n[cut off at the output limit]");
                }
                let echo = if kept { r.echo } else { Value::Null };
                self.push(Msg::Assistant { text: text.clone(), calls: vec![], echo });
                if text.is_empty() {
                    // Whatever was found out should not be lost.
                    text = run.proofs.last().map_or_else(String::new, |p| {
                        format!("The model gave no answer. The last result (r{}) was:\n{}", p.n, clip(&p.out, 1500, p.n, ""))
                    });
                }
                (t.answer, t.problems) = (text, problems);
                return Ok(());
            }
            t.corrected = true;
            self.ui.warn(&format!("check: {} Asking the model to fix it.", problems[0].to_user()));
            let mut fix: Vec<String> = problems.iter().map(Problem::to_model).collect();
            if unfinished && r.text.contains("```") {
                fix.push("What you only show in an answer is not saved. Call write or edit.".into());
            }
            self.push(Msg::Assistant { text: r.text.clone(), calls: vec![], echo: r.echo });
            self.push(Msg::automatic(format!("[automatic check] {}", fix.join(" "))));
            sent.push((r.text, problems, run.changes, run.proofs.len()));
        }
    }

    /// Tells the server about the extra tools that were described to the model. It then has to read
    /// everything again, so this is not done at once. False if there are no more.
    fn declare(&mut self) -> bool {
        let new = |d: &&ToolDef| self.described.contains(&d.name) && !self.tools.iter().any(|t| t.name == d.name);
        let more: Vec<ToolDef> = self.shelf.iter().map(|i| &i.def).filter(new).cloned().collect();
        let any = !more.is_empty();
        self.fixed += more.iter().map(size).sum::<usize>();
        self.tools.extend(more);
        if any {
            self.known = 0;
            self.warmed.set(false);
        }
        any
    }

    async fn ask(&mut self, t: &mut Turn, temperature: f64, enough: &dyn Fn(&str) -> bool) -> Result<Reply, LlmError> {
        let (mut think, max_tokens) = {
            let c = self.shared.cfg.borrow();
            (c.think, c.max_tokens)
        };
        think |= self.llm.thoughts().await == Thoughts::Long;
        let ctx = self.llm.ep.ctx;
        let max_tokens = if !self.llm.ep.is_local() {
            max_tokens.max(32_000).min(ctx / 3)
        } else if think {
            max_tokens.max(4000).min(ctx / 2)
        } else {
            max_tokens.min(ctx / 3)
        };
        let room = ctx - max_tokens;
        if self.size() > room * 5 / 6 {
            if self.local() {
                self.compact(room * 2 / 5);
            } else {
                self.ui.quiet("the window is nearly full, so writing down what matters");
                self.hand_over(t).await?;
            }
        }
        let (mut again, mut lost) = (true, 0);
        loop {
            let new: usize = self.msgs[self.known.min(self.msgs.len())..].iter().map(memory::tokens).sum();
            let fixed = if self.known == 0 && !self.warmed.get() { self.fixed } else { 0 };
            let new = ((new + fixed) as f64 * self.scale) as usize;
            let mut state = State::load(&self.shared.home);
            let rate = state.speed.get(&self.llm.ep.model).map_or(0.0, |s| s.read);
            self.ui.start_reply();
            let ask = Ask { msgs: &self.msgs, tools: &self.tools, names: &self.names, think, max_tokens, temperature, enough };
            match self.llm.chat(&ask, &self.shared.cancel, &|l| self.ui.live(l, new, rate)).await {
                Ok(r) => {
                    let guess = self.size() as f64 / self.scale;
                    if r.stats.prompt > 200 && guess > 0.0 {
                        self.scale = (r.stats.prompt as f64 / guess).clamp(0.5, 3.0);
                    }
                    self.known = self.msgs.len();
                    t.calls += 1;
                    t.stats.add(&r.stats);
                    state.learn(&self.llm.ep.model, &r.stats);
                    state.save(&self.shared.home);
                    return Ok(r);
                }
                Err(LlmError::Lost(why)) if !self.local() && lost < 3 => {
                    lost += 1;
                    // It has to be paid for all the same.
                    t.stats.prompt += self.size();
                    self.ui.quiet(&format!("{why}. Trying again"));
                }
                Err(LlmError::TooLong(_)) if again => {
                    again = false;
                    self.compact(room / 4);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The line under an answer: how it was checked and what it cost.
    pub fn summary(&self, t: &Turn) -> String {
        let mut parts = Vec::new();
        if t.saw {
            parts.push("not fully checked, because it looked at a picture".into());
        } else if t.problems.is_empty() && !t.receipts.is_empty() {
            let r: Vec<String> = t.receipts.iter().map(|n| format!("r{n}")).collect();
            parts.push(format!(
                "checked against {}",
                if r.len() > 4 { format!("{} to {}", r[0], r[r.len() - 1]) } else { r.join(", ") }
            ));
        }
        if !t.changed && verify::only_offers(&self.last_request, &t.answer) {
            parts.push("nothing was changed, because you only asked".into());
        }
        parts.push(secs(t.stats.total_ms));
        parts.push(format!("read {} tokens ({} reused)", count(t.stats.prompt), count(t.stats.cached)));
        parts.push(format!("wrote {}", count(t.stats.output)));
        if t.stats.cost > 0.0 {
            parts.push(format!("${:.4}", t.stats.cost));
        }
        parts.join(" · ")
    }

    /// Shows the answer and what came of the check. `undo` is what to type to undo it.
    pub fn show(&self, t: &Turn, undo: &str) {
        self.ui.answer(&t.answer);
        for p in &t.problems {
            self.ui.warn(&p.to_user());
        }
        if t.unapproved {
            self.ui.warn("Something was left out, because it needed a yes and nobody was here. See --mode.");
        }
        let changed = if t.changed { format!(" · {undo} takes the last change back") } else { String::new() };
        self.ui.footer(&(self.summary(t) + &changed));
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The hash of the last receipt.
    pub fn seal(&self) -> &str {
        self.ledger.seal()
    }
}
