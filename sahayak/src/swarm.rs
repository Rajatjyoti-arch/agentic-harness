//! Several agents at once, each with one job and its own empty context.
//!
//! On one local model they take turns: side by side they would push each other out of the model
//! server's cache and all become slower. With more model servers they really run in parallel.

use crate::agent::Agent;
use crate::files::Undo;
use crate::llm::Stats;
use crate::verify::Problem;
use futures_util::{StreamExt, stream};
use std::path::PathBuf;
use std::rc::Rc;

#[derive(serde::Serialize)]
pub struct Outcome {
    pub task: String,
    pub answer: String,
    pub ok: bool,
    pub note: String,
    pub cost: Stats,
    /// Where its receipts are.
    pub dir: PathBuf,
    #[serde(skip)]
    pub undo: Option<Undo>,
}

pub const MAX_TASKS: usize = 200;

pub async fn run(parent: &Agent, tasks: Vec<String>) -> Vec<Outcome> {
    let slots = parent.shared.slots.borrow().len().max(1);
    parent.shared.written.borrow_mut().clear();
    let jobs = tasks.into_iter().take(MAX_TASKS).enumerate().map(|(i, task)| {
        // Boxed because an agent can start a swarm, whose agents have the same type.
        Box::pin(one(parent, i + 1, task))
    });
    stream::iter(jobs).buffered(slots).collect().await
}

async fn one(parent: &Agent, n: usize, task: String) -> Outcome {
    let shared = parent.shared.clone();
    let session = parent.session.child(n);
    let mut o = Outcome {
        task,
        answer: String::new(),
        ok: false,
        note: "stopped".into(),
        cost: Stats::default(),
        dir: session.dir.clone(),
        undo: None,
    };
    if shared.cancel.is_set() {
        return o;
    }
    let free = shared.slots.borrow_mut().pop();
    let llm = free.clone().unwrap_or_else(|| parent.llm.clone());
    let ui = parent.ui.tagged(n);
    ui.line(&crate::text::one_line(&o.task, 100));
    let mut a = parent.helper(llm, ui, session);
    let got = a.turn(&o.task).await;
    a.close().await;
    o.undo = Some(a.undo);
    if let Some(l) = free {
        shared.slots.borrow_mut().push(l);
    }
    match got {
        Ok(t) => {
            let mut notes: Vec<String> = t.problems.iter().map(Problem::to_user).collect();
            if t.unapproved {
                notes.push("Something needed a yes from the user, and nobody was there.".into());
            }
            (o.ok, o.note, o.answer, o.cost) = (notes.is_empty(), notes.join(" "), t.answer, t.stats);
        }
        Err(e) => o.note = e.to_string(),
    }
    o
}

/// All answers as one text, saying which of them passed the check.
pub fn report(all: &[Outcome]) -> String {
    all.iter()
        .enumerate()
        .map(|(i, o)| {
            let state = if o.ok { "checked".to_string() } else { format!("NOT CONFIRMED: {}", o.note) };
            format!("{}. {} [{state}]\n{}", i + 1, crate::text::one_line(&o.task, 120), o.answer)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// One slot for each agent a server can serve at the same time.
pub fn slots(main: &Rc<crate::llm::Llm>, others: &[crate::llm::Endpoint]) -> Vec<Rc<crate::llm::Llm>> {
    let mut all = Vec::new();
    for ep in others {
        let l = Rc::new(crate::llm::Llm::new(ep.clone()));
        all.extend(std::iter::repeat_n(l, ep.parallel.max(1)));
    }
    // Taken from the end, so the main model, whose cache is warm, is used first.
    all.extend(std::iter::repeat_n(main.clone(), main.ep.parallel.max(1)));
    all
}
