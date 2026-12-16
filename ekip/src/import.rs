//! Import one session recorded by the swarm-scope recorder.
//!
//! The recorder writes one JSON object per line with `ts`, `session`, `agent`, `kind` and fields
//! that depend on the kind. The importer is a user of the kernel like any other: it reads those
//! lines (the kernel does not), and writes one event per line through `emit`.
//!
//! - The session becomes one open space named `scope:<session>`.
//! - Each recorded agent becomes a writer with its own key and read and write grants on that space.
//! - What the person typed is written by the person, so the kernel stamps it `person`.
//!   Everything else is written by the agent that recorded it and is stamped `internal`.
//! - `tags` carry the kind, and the tool or the mark where there is one.
//! - `refs` carry the thread: an agent's events name the message or the start they answer, a
//!   person's message names the last thing the main agent did, and a tool call that ran a
//!   subagent names that subagent's first and last events.
//! - The body is the recorder's line, untouched.
//!
//! Where hooks and the transcript both recorded the same thing, the hook's copy is kept and the
//! transcript's is skipped, as the recorder's own reader does.

use crate::event::Identity;
use crate::kernel::{Kernel, Rule, Session, What};
use crate::{bad, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Counts only: nothing here repeats what the file says.
#[derive(Debug, Default)]
pub struct Report {
    pub space: String,
    pub space_id: String,
    pub lines: usize,
    pub unreadable: usize,
    pub duplicates: usize,
    pub emitted: usize,
    pub from_person: usize,
    pub agents: usize,
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// A tag made from a recorded value: what a tag may not hold becomes a space, and it is cut at
/// the limit. The recorded value stays whole in the body.
fn tag(s: &str) -> String {
    let mut out: String = s.chars().map(|c| if c.is_control() || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c }).collect();
    while out.len() > crate::event::TAG_MAX {
        out.pop();
    }
    out
}

/// Reports from subagents and system notices reach an agent the same way a typed message does.
/// The recorder tells them apart by how they begin, and so does the importer.
fn injected(message: &str) -> bool {
    let t = message.trim_start();
    t.starts_with('<') || t.starts_with("[SYSTEM") || t.starts_with("[Request interrupted")
}

pub fn import(k: &Kernel, person: &Session, path: &Path, space: Option<&str>) -> Result<Report> {
    if !person.is_person()? {
        return bad("only a person can import a recording: what the person typed is written, and stamped, as theirs");
    }
    let raw = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
    let mut report = Report::default();
    let mut records: Vec<(&str, Value)> = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        report.lines += 1;
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.is_object() => records.push((line, v)),
            _ => report.unreadable += 1,
        }
    }
    // hooks append as things happen, the transcript is read in batches afterwards: time decides
    records.sort_by(|a, b| text(&a.1, "ts").cmp(text(&b.1, "ts")));
    let live = |v: &Value| v["src"].is_null();
    let hooked: HashSet<&str> = records.iter().map(|r| &r.1).filter(|v| text(v, "kind") == "action" && live(v)).map(|v| text(v, "tool_use_id")).collect();
    let typed: HashSet<String> = records.iter().map(|r| &r.1).filter(|v| text(v, "kind") == "human" && live(v)).map(|v| clip(text(v, "text").trim(), 200)).collect();

    let session = records.iter().map(|r| text(&r.1, "session")).find(|s| !s.is_empty()).map(String::from);
    let session = session.or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_default();
    report.space = space.map(String::from).unwrap_or_else(|| format!("scope:{session}"));
    if k.space_id(&report.space).is_ok() {
        return bad(format!("a space named \"{}\" exists already: this session was imported before, or name another space", report.space));
    }

    k.batch(|| {
        let space = person.create_space(&report.space, Rule::Open, None)?;
        let mut writers: HashMap<String, Session> = HashMap::new();
        // per agent: what its events answer, and its first and last events
        let (mut answers, mut first, mut last): (HashMap<String, String>, HashMap<String, String>, HashMap<String, String>) = Default::default();
        for (line, v) in &records {
            let (kind, agent) = (text(v, "kind"), if text(v, "agent").is_empty() { "main" } else { text(v, "agent") });
            let said = text(v, "text");
            let copy = !live(v) && ((kind == "action" && hooked.contains(text(v, "tool_use_id"))) || (kind == "human" && typed.contains(&clip(said.trim(), 200))));
            if copy {
                report.duplicates += 1;
                continue;
            }
            let from_person = kind == "human" && agent == "main" && !injected(said);

            let mut tags: Vec<String> = Vec::new();
            if !kind.is_empty() {
                tags.push(tag(kind));
            }
            for key in ["tool", "mark"] {
                if !text(v, key).is_empty() {
                    tags.push(tag(&format!("{key}:{}", text(v, key))));
                }
            }
            let mut refs: Vec<String> = Vec::new();
            if from_person {
                refs.extend(last.get("main").cloned());
            } else {
                refs.extend(answers.get(agent).cloned());
                if let Some(child) = v["child"].as_str() {
                    refs.extend(first.get(child).cloned());
                    refs.extend(last.get(child).cloned());
                }
            }
            refs.dedup();

            if !from_person && !writers.contains_key(agent) {
                let safe: String = agent.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
                let name = format!("scope-{}-{safe}", clip(&session, 8));
                let who = if k.store.has_key(&name) {
                    k.store.load_key(&name)?
                } else {
                    let who = Identity::generate();
                    k.store.save_key(&name, &who)?;
                    who
                };
                // read as well as write: an agent's events refer to events of the session, and a
                // writer may only refer to what it could fetch
                person.grant(&who.id(), What::Write, Some(&space), false)?;
                person.grant(&who.id(), What::Read, Some(&space), false)?;
                writers.insert(agent.to_string(), k.session(who));
            }
            let writer = if from_person { person } else { &writers[agent] };
            let id = writer.emit(&space, *line, &refs, &tags, None, None)?.id;

            report.emitted += 1;
            if from_person {
                report.from_person += 1;
                answers.insert("main".to_string(), id);
            } else {
                if kind == "agent_start" {
                    answers.insert(agent.to_string(), id.clone());
                }
                first.entry(agent.to_string()).or_insert_with(|| id.clone());
                last.insert(agent.to_string(), id);
            }
        }
        report.agents = writers.len();
        report.space_id = space;
        Ok(())
    })?;
    Ok(report)
}
