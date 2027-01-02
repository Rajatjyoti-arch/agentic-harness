//! What the model is told, and how a long conversation is made to fit.

use super::*;
use crate::text::{head, one_line};
use std::ops::Range;

/// Rough size of a message in tokens.
pub(super) fn tokens(m: &Msg) -> usize {
    let extra = match m {
        Msg::Assistant { calls, .. } => calls.iter().map(|c| est_tokens(&c.args.to_string()) + 20).sum(),
        _ => 0,
    };
    est_tokens(m.text()) + m.pictures().len() * crate::picture::TOKENS + extra + 6
}

/// The call the model meant, whether or not it went through `use_tool`.
fn real(c: &Call) -> (&str, &Value) {
    if c.name == "use_tool" { (c.args["name"].as_str().unwrap_or(""), &c.args["args"]) } else { (&c.name, &c.args) }
}

impl Agent {
    /// Continues an earlier conversation.
    pub(super) fn resume(&mut self) {
        let mut old = self.session.load();
        // If it was cut off in the middle of a step, that step has calls without results, and
        // some servers refuse the whole conversation for that.
        let mut i = 0;
        while i < old.len() {
            let results = old[i + 1..].iter().take_while(|m| matches!(m, Msg::Tool { .. })).count();
            if matches!(&old[i], Msg::Assistant { calls, .. } if calls.len() > results) {
                old.drain(i..=i + results);
            } else {
                i += 1;
            }
        }
        for m in &old {
            if let Some(request) = m.request() {
                self.hear(request);
            }
            if let Msg::User { text, skip, .. } = m {
                let told = text.get(..*skip).unwrap_or("");
                self.described.extend(self.names.iter().filter(|n| told.contains(&format!("\n- {n}: "))).cloned());
                self.listed |= told.contains(LISTED);
            }
            if let Msg::Assistant { calls, .. } = m {
                self.tainted |= calls.iter().map(real).any(|(name, args)| self.by_strangers(name, args));
            }
        }
        old.iter().for_each(|m| self.keep_private(m));
        self.logs = (1..1000).find(|n| !self.session.dir.join(format!("log{n}.txt")).exists()).unwrap_or(1) - 1;
        self.msgs.extend(old);
    }

    /// Where we are, and what the user wants us to know. Only in the first message.
    pub(super) fn opening(&self) -> String {
        let mut s = format!(
            "Folder: {} (names start from here)\nDate: {}\nSystem: {}\n",
            self.cwd.display(),
            crate::sys::today(),
            crate::sys::system()
        );
        let notes = |dir: &Path| ["AGENTS.md", "CLAUDE.md"].map(|n| dir.join(n)).into_iter().find(|p| p.exists());
        // Those of a whole repository also count in its folders, and the nearest come last.
        let top = self.cwd.ancestors().position(|d| d.join(".git").exists()).filter(|_| !self.local()).unwrap_or(0);
        let above: Vec<PathBuf> = self.cwd.ancestors().take(top + 1).filter_map(notes).collect();
        let max = (self.llm.ep.ctx / 4).min(if self.local() { 2000 } else { 32_000 });
        let own = [("The user asked you to remember", self.shared.home.join("notes.md"))];
        for (title, path) in own.into_iter().chain(above.into_iter().rev().map(|p| ("Notes about this project", p))) {
            if let Ok(t) = std::fs::read_to_string(&path)
                && !t.trim().is_empty()
            {
                let t = crate::text::visible(t);
                let more = if t.len() > max { format!("\n(more in {})", path.display()) } else { String::new() };
                s.push_str(&format!("{title}:\n{}{more}\n", head(t.trim(), max)));
            }
        }
        s
    }

    /// Describes tools from the shelf that fit the request and aren't in the conversation yet.
    pub(super) fn extra(&mut self, request: &str) -> String {
        let fit: Vec<(String, String)> = shelf::pick(&self.shelf, request, if self.llm.ep.is_local() { 450 } else { 4000 })
            .into_iter()
            .map(|i| (i.def.name.clone(), shelf::describe(&i.def)))
            .collect();
        let none = fit.is_empty();
        let new: Vec<String> = fit.into_iter().filter(|(n, _)| self.described.insert(n.clone())).map(|(_, d)| d).collect();
        if !new.is_empty() {
            return format!("These extra tools fit this request. Call them with use_tool:\n{}\n", new.join("\n"));
        }
        // Their descriptions share no word with the request, so at least their names are given.
        let names: Vec<&str> =
            self.shelf.iter().filter(|i| i.source != Source::Builtin).map(|i| i.def.name.as_str()).take(30).collect();
        if !none || names.is_empty() || std::mem::replace(&mut self.listed, true) {
            return String::new();
        }
        format!("{LISTED} {}\n", names.join(", "))
    }

    /// A very long message is saved, and the model gets its start and end.
    pub(super) fn shorten(&mut self, request: &str) -> String {
        let max = self.budget() * 2;
        if request.len() <= max {
            return request.to_string();
        }
        let request = crate::receipts::hide_secrets(request);
        let r = self.ledger.record("paste", &json!({}), true, 0, &request);
        clip(&request, max, r.n, "")
    }

    /// Longest tool result that goes into the conversation, in characters.
    pub(super) fn budget(&self) -> usize {
        (self.llm.ep.ctx * 3 / 8).min(if self.local() { 30_000 } else { 60_000 })
    }

    /// Estimated size of the next prompt in tokens.
    pub(super) fn size(&self) -> usize {
        let sum: usize = self.msgs[1..].iter().map(tokens).sum();
        ((sum + self.fixed) as f64 * self.scale) as usize
    }

    /// A request with what the user has added while the model worked on it.
    fn request(&self, now: usize) -> String {
        let added = self.msgs[now..].iter().filter_map(|m| m.text().strip_prefix(ADDED));
        self.msgs[now].request().into_iter().chain(added).collect::<Vec<_>>().join("\n")
    }

    /// Shortens the conversation now, whether or not it has to be.
    pub async fn make_room(&mut self) -> Result<String, LlmError> {
        let before = self.size();
        let mut t = Turn::default();
        if self.local() {
            self.compact(0);
        } else {
            self.hand_over(&mut t).await?;
        }
        let cost = if t.stats.cost > 0.0 { format!(" This cost ${:.4}.", t.stats.cost) } else { String::new() };
        Ok(format!("The model now reads {} tokens instead of {}.{cost}", count(self.size()), count(before)))
    }

    /// The model writes down what it needs to go on, and then starts with an empty window and that. Big
    /// models do this well, and a long task depends on it: why something was decided is in no receipt.
    pub(super) async fn hand_over(&mut self, t: &mut Turn) -> Result<(), LlmError> {
        let Some(now) = self.msgs.iter().rposition(|m| m.request().is_some()) else { return Ok(()) };
        let open = !matches!(self.msgs.last(), Some(Msg::Assistant { calls, .. }) if calls.is_empty());
        self.msgs.push(Msg::automatic(HANDOVER.into()));
        let ask = Ask {
            msgs: &self.msgs,
            // Without them the provider would have to read everything again.
            tools: &self.tools,
            names: &self.names,
            think: false,
            max_tokens: 16_000,
            temperature: 0.2,
            enough: &|_| false,
        };
        let r = self.llm.chat(&ask, &self.shared.cancel, &|_| {}).await;
        self.msgs.pop();
        let r = match r {
            Ok(r) => r,
            Err(LlmError::TooLong(_)) => Reply::default(),
            Err(e) => return Err(e),
        };
        t.calls += 1;
        t.stats.add(&r.stats);
        if r.text.trim().is_empty() || r.cut {
            self.compact(self.llm.ep.ctx * 2 / 5);
            return Ok(());
        }
        // What tools have shown stays a proof, also when the conversation no longer has it.
        let shown = self.msgs.iter().rev().filter_map(|m| match m {
            Msg::Tool { receipt: 1.., text, .. } => Some(text.as_str()),
            _ => None,
        });
        self.facts = head(&shown.chain([self.facts.as_str()]).collect::<Vec<_>>().join("\n"), FACTS).to_string();
        let request = self.request(now);
        let asked: Vec<String> =
            self.msgs[..now].iter().filter_map(Msg::request).map(|q| format!("- {}", one_line(q, 1000))).collect();
        let mut text = self.opening();
        if !asked.is_empty() {
            let last = asked.len().saturating_sub(30);
            text.push_str(&format!("What the user asked for earlier:\n{}\n", asked[last..].join("\n")));
        }
        text.push_str(&format!(
            "The conversation got too long, so it starts again here. You wrote this down for yourself:\n{}\n{}\n{}\n",
            r.text.trim(),
            if self.plan.is_empty() { String::new() } else { format!("\nYour plan:\n{}\n", self.plan) },
            if open { "Go on from there. The request was:" } else { "You have already answered the last request, which was:" }
        ));
        let pictures = self.msgs[now].pictures().to_vec();
        self.msgs.truncate(1);
        self.described.clear();
        self.listed = false;
        (self.known, self.scale) = (0, 1.0);
        self.session.cut();
        let skip = text.len();
        self.push(Msg::User { text: text + &request, skip, pictures });
        Ok(())
    }

    /// Makes room in one big step, because the model server has to read everything again that comes
    /// after a change. So what a later step has made worthless goes first. If that isn't enough, old
    /// exchanges and finished steps become a line each, with the number of the receipt that holds the
    /// rest. What the user asked last always stays.
    pub(super) fn compact(&mut self, room: usize) {
        let Some(now) = self.msgs.iter().rposition(|m| m.request().is_some()) else { return };
        for r in replaced(&self.msgs[now + 1..], &self.cwd).into_iter().rev() {
            self.known = self.known.min(now + 1 + r.start);
            let gone = now + 1 + r.start..now + 1 + r.end;
            let added: Vec<Msg> = self.msgs[gone.clone()].iter().filter(|m| m.text().starts_with(ADDED)).cloned().collect();
            self.msgs.splice(gone, added);
        }
        if self.size() <= room * 3 / 2 {
            return;
        }
        let request = self.request(now);
        let pictures = self.msgs[now].pictures().to_vec();
        let mut steps = self.msgs.split_off(now + 1);
        steps.retain(|m| !m.text().starts_with(ADDED));
        self.known = 0;
        let (mut asked, mut answer, mut receipt) = ("", "", String::new());
        for m in &self.msgs[1..] {
            match m {
                Msg::Assistant { text, calls, .. } if calls.is_empty() => answer = text,
                Msg::Tool { receipt: n @ 1.., .. } => receipt = format!(" (r{n})"),
                m => {
                    let Some(q) = m.request() else { continue };
                    if !answer.is_empty() {
                        self.earlier.push(format!("- \"{}\" -> {}{receipt}", one_line(asked, 120), one_line(answer, 200)));
                    }
                    (asked, answer, receipt) = (q, "", String::new());
                }
            }
        }
        self.earlier.drain(..self.earlier.len().saturating_sub(10));

        self.msgs.truncate(1);
        self.described.clear();
        self.listed = false;
        let (opening, extra) = (self.opening(), self.extra(&request));
        loop {
            let mut text = opening.clone();
            for (title, lines) in
                [("Earlier in this conversation", &self.earlier), ("Steps already done for this request", &self.steps)]
            {
                if !lines.is_empty() {
                    text.push_str(&format!("{title}:\n{}\n", lines.join("\n")));
                }
            }
            text.push_str(&extra);
            text.push('\n');
            let skip = text.len();
            self.msgs.push(Msg::User { text: text + &request, skip, pictures: pictures.clone() });
            let left: usize = steps.iter().map(tokens).sum();
            // The newest step always stays.
            let next = (1..steps.len()).find(|i| matches!(steps[*i], Msg::Assistant { .. }));
            let Some(next) = next.filter(|_| self.size() + (left as f64 * self.scale) as usize > room) else { break };
            self.msgs.truncate(1);
            let gone: Vec<Msg> = steps.drain(..next).collect();
            if let Msg::Assistant { calls, .. } = &gone[0] {
                self.steps.extend(calls.iter().zip(&gone[1..]).map(|(c, r)| {
                    let (name, args) = real(c);
                    let receipt = if let Msg::Tool { receipt: n @ 1.., .. } = r { format!(" (r{n})") } else { String::new() };
                    format!("- {name} {}: {}{receipt}", one_line(&hands::flat(args), 100), first_line(r.text(), 120))
                }));
                self.steps.drain(..self.steps.len().saturating_sub(30));
            }
            let undone = gone.iter().filter(|m| m.text().starts_with(hands::UNDONE));
            self.steps.extend(undone.map(|m| format!("- {}", one_line(m.text(), 300))));
        }
        self.msgs.extend(steps);
    }
}

pub(super) const ADDED: &str = "[automatic] While you work on this, the user adds: ";

const HANDOVER: &str = "[automatic] The conversation has become too long and will be cut here. Don't call a tool. \
Write down what you need to go on without it: what the user wants, in their words, with every condition they named; \
what is done; which files you changed and how they are now; what you decided and why; what you tried that did not \
work; commands, paths, names and numbers that you still need; what is open, and the very next step.";

/// How many characters of earlier results still count as shown.
pub(super) const FACTS: usize = 400_000;

/// The steps that don't matter any more: old versions of a file, commands that ran again later, and
/// answers that were sent back.
fn replaced(steps: &[Msg], cwd: &Path) -> Vec<Range<usize>> {
    let begin: Vec<usize> = (0..steps.len()).filter(|i| matches!(steps[*i], Msg::Assistant { .. })).collect();
    let calls = |i: usize| if let Msg::Assistant { calls, .. } = &steps[begin[i]] { calls.as_slice() } else { &[] };
    let path = |args: &Value| args["path"].as_str().map(|p| crate::files::resolve(cwd, p));
    let same = |old: &Call, new: &Call| {
        let ((a, x), (b, y)) = (real(old), real(new));
        a == b && x == y || matches!(a, "write" | "edit" | "read") && b == "write" && path(x) == path(y)
    };
    // "Exactly the same as r1" is worth nothing without r1.
    let refers = |k: usize| {
        let end = begin.get(k + 1).copied().unwrap_or(steps.len());
        steps[begin[k]..end].iter().any(|m| m.text().starts_with(hands::SAME_AS) || matches!(m, Msg::Tool { receipt: 0, .. }))
    };
    let later = |i: usize, old: &Call| (i + 1..begin.len()).any(|k| !refers(k) && calls(k).iter().any(|new| same(old, new)));
    let last = begin.len().saturating_sub(1);
    (0..last).filter(|i| calls(*i).iter().all(|c| later(*i, c))).map(|i| begin[i]..begin[i + 1]).collect()
}

/// In front of the names of tools that were not described.
const LISTED: &str = "Extra tools, called with use_tool:";

fn first_line(s: &str, max: usize) -> String {
    one_line(s.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_versions_go_first() {
        let step = |name: &str, args: Value| {
            let call = Call { id: "1".into(), name: name.into(), args };
            let result = Msg::Tool { id: "1".into(), name: name.into(), text: "done".into(), receipt: 1 };
            [Msg::Assistant { text: String::new(), calls: vec![call], echo: Value::Null }, result]
        };
        let write = |path: &str, text: &str| step("write", json!({"path": path, "content": text}));
        let mut steps = Vec::new();
        steps.extend(step("read", json!({"path": "tests.py"})));
        steps.extend(step("read", json!({"path": "a.py"})));
        steps.extend(write("a.py", "1"));
        steps.extend(step("run", json!({"command": "make"})));
        steps.extend([
            Msg::Assistant { text: "It works.".into(), calls: vec![], echo: Value::Null },
            Msg::automatic("No.".into()),
        ]);
        steps.extend(write("/x/a.py", "2"));
        steps.extend(step("edit", json!({"path": "b.py", "old": "1", "new": "2"})));
        steps.extend(step("run", json!({"command": "make"})));
        assert_eq!(replaced(&steps, Path::new("/x")), [2..4, 4..6, 6..8, 8..10]);
        assert_eq!(replaced(&steps[..2], Path::new("/x")), []);
        // What refers to an earlier result can't replace it.
        let mut twice = [step("run", json!({"command": "make"})), step("run", json!({"command": "make"}))].concat();
        twice.extend(step("run", json!({"command": "ls"})));
        assert_eq!(replaced(&twice, Path::new("/x")).len(), 1);
        twice[3] = Msg::Tool { id: "1".into(), name: "run".into(), text: format!("{}1.", hands::SAME_AS), receipt: 2 };
        assert_eq!(replaced(&twice, Path::new("/x")), []);
        assert_eq!(replaced(&[], Path::new("/x")), []);
    }
}
