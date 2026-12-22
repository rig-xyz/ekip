//! An opt-in, single-writer assignment chain in an ordinary shared space.
//! A new owner is notified by the very event that changes ownership. There
//! is no second "send" to lose or repeat. No new log operation or table.
use crate::recovery::{Reason, Source};
use crate::{bad, Body, Event, Kernel, Result, Session};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::Value;

pub(crate) const MARK: &str = "ekip-assignment-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assignment {
    task: String,
    worker: String,
    previous: Option<String>,
    failed_wake: Option<String>,
    strategy_revision: Option<String>,
}

fn tag<'a>(event: &'a Event, prefix: &str) -> Option<&'a str> {
    event.tags.iter().find_map(|s| s.strip_prefix(prefix))
}

impl Kernel {
    fn assignment_head(&self, space: &str, owner: &str, task: &str) -> Result<Option<Event>> {
        // Never silently roll back to an older owner when a record is withdrawn.
        let row: Option<(String, bool)> = self
            .conn
            .prepare_cached(
                "SELECT e.event, u.undid IS NOT NULL FROM tags t JOIN events e ON e.seq = t.seq
             JOIN tags m ON m.seq = t.seq LEFT JOIN undone u ON e.id = u.undid
             WHERE t.tag = ?1 AND m.tag = ?2 AND e.space = ?3 AND e.by = ?4
             ORDER BY e.seq DESC LIMIT 1",
            )?
            .query_row(params![task, MARK, space, owner], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        match row {
            Some((_, true)) => bad("assignment withdrawn; review required"),
            Some((text, false)) => Ok(Some(serde_json::from_str(&text)?)),
            None => Ok(None),
        }
    }

    fn dedicated(&self, key: &str, owner: &str, space: &str) -> Result<()> {
        let subs = self.live_subs(key)?;
        let [sub] = subs.as_slice() else {
            return bad("assignment needs a dedicated worker subscription");
        };
        // A repeating, cursorless filter advances with the wake. A timer or a
        // fixed cursor could re-run the previous assignment after handoff.
        let worker = format!("worker-{key}");
        if !sub.repeat
            || sub.cursor.is_some()
            || sub.timer.is_some()
            || sub.count.is_some()
            || !sub.filter.as_ref().is_some_and(|f| {
                f.by == [owner]
                    && f.spaces == [space]
                    && f.tags.contains(&worker)
                    && f.tags.iter().all(|t| t == &worker || t == MARK)
                    && f.origin.is_none()
                    && f.tainted.is_none()
                    && f.refs.is_none()
            })
        {
            return bad("assignment needs a repeating worker filter pinned to scheduler and space");
        }
        if !self.can_read(key, space)? || !self.stuck(key)?.is_empty() {
            return bad("worker lacks access or is waiting on a gate");
        }
        Ok(())
    }

    fn allowed_transfer(&self, from: &str, to: &str, previous: &str, wake: &str, cooldown_ms: u64) -> Result<()> {
        let Some(old) = self.agent_of(from)? else {
            return bad("missing prior worker");
        };
        let Some(new) = self.agent_of(to)? else {
            return bad("missing next worker");
        };
        if old.key == new.key || old.body == new.body || old.script.is_some() || new.script.is_some() {
            return bad("handoff requires distinct model bodies");
        }
        let sessions = self.sessions()?;
        let Some(sat) = sessions.iter().rev().find(|s| s.agent == old.id) else {
            return bad("no prior wake");
        };
        if sat.wake != wake {
            return bad("stale failed wake");
        }
        if cooldown_ms > 0 && sat.closed_at.is_none_or(|at| at.saturating_add(cooldown_ms) > (self.clock)()) {
            return bad("recovery cooldown has not elapsed");
        }
        let signal = self.session_signal(sat, from)?;
        if !signal.no_work
            || signal.outcome.reason != Reason::ProviderUnavailable
            || signal.outcome.source != Source::Provider
            || signal.outcome.retry_at_ms.is_some_and(|at| at > (self.clock)())
        {
            return bad("handoff needs a confirmed, unused provider failure past its retry window");
        }
        // Only a single matching event can account for the session. A batched
        // wake cannot be spent as independent proof for several transfers.
        let Some(last) = self.last_wake(&old.id)? else {
            return bad("missing assignment wake");
        };
        let Some(bytes) = self.store.get(&last.digest)? else {
            return bad("missing wake digest");
        };
        let digest: crate::lens::Digest = serde_json::from_slice(&bytes)?;
        if last.id != wake || !matches!(digest.why.as_slice(), [crate::lens::Why::Event { id }] if id == previous) {
            return bad("failed wake does not belong exclusively to this assignment");
        }
        // No wider grants, including pass-through or spawn. Each worker has
        // its own private journal, so normalize that space before comparing.
        let grants = |key: &str, journal: &str| -> Result<Vec<String>> {
            let mut stmt = self.conn.prepare_cached(&format!(
                "SELECT DISTINCT json_array(what, CASE WHEN space=?2 THEN 'journal' ELSE space END,
                 pass,bodies,scripts,spaces,sealed_only) FROM grants WHERE holder=?1 AND {} ORDER BY 1",
                crate::index::HOLDS
            ))?;
            let rows = stmt.query_map(params![key, journal], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        if grants(from, &old.id)? != grants(to, &new.id)? {
            return bad("worker grants differ");
        }
        Ok(())
    }
}

impl Session<'_> {
    pub(crate) fn assign(&self, space: &str, body: String, a: Assignment, inspect: crate::tools::Inspector<'_>) -> Result<Event> {
        if a.task.is_empty()
            || a.task.len() > 64
            || !a.task.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            || body.len() > crate::kernel::INLINE_MAX
            || !crate::event::is_hash(&a.worker)
        {
            return bad("invalid assignment task, worker or body length");
        }
        let k = self.k;
        let owner = self.id();
        let task = format!("task-{}", a.task);
        k.tx(|| {
            self.plain_coordination_space(space)?;
            let head = k.assignment_head(space, &owner, &task)?;
            let mut tags = vec![MARK.to_string(), task, format!("worker-{}", a.worker)];
            let attempt = match (&head, a.previous.as_deref(), a.failed_wake.as_deref()) {
                (None, None, None) => 1,
                (Some(e), prev, failed)
                    if e.body == Body::Text(body.clone())
                        && tag(e, "worker-") == Some(a.worker.as_str())
                        && tag(e, "after-") == prev
                        && tag(e, "failure-") == failed =>
                {
                    return Ok(e.clone())
                }
                (Some(e), Some(prev), Some(wake)) if e.id == prev && e.body == Body::Text(body.clone()) => {
                    tags.extend([format!("after-{prev}"), format!("failure-{wake}")]);
                    let Some(n) = tag(e, "attempt-").and_then(|s| s.parse::<u64>().ok()).and_then(|n| n.checked_add(1)) else {
                        return bad("invalid attempt");
                    };
                    n
                }
                _ => return bad("assignment conflict; read the current owner"),
            };
            // A retry of an acknowledged write returned above. Only a new
            // decision must obey the policy in force at commit time.
            let view = self.recovery_strategy(space, &owner)?;
            let strategy = view.effective;
            if strategy.paused == Some(true) {
                return bad("recovery assignments paused");
            }
            if a.strategy_revision.is_some_and(|s| s != view.revision) {
                return bad("recovery strategy changed; query again");
            }
            if strategy.max_attempts.is_some_and(|n| attempt > u64::from(n)) {
                return bad("recovery attempt limit reached");
            }
            if let (Some(e), Some(wake)) = (&head, a.failed_wake.as_deref()) {
                let Some(old) = tag(e, "worker-") else {
                    return bad("invalid assignment head");
                };
                k.dedicated(old, &owner, space)?;
                k.allowed_transfer(old, &a.worker, &e.id, wake, strategy.cooldown_ms.unwrap_or_default())?;
            }
            tags.push(format!("attempt-{attempt}"));
            k.dedicated(&a.worker, &owner, space)?;
            let Some(target) = k.agent_of(&a.worker)? else {
                return bad("unknown worker");
            };
            if !k.triggers_of(&target, &a.worker)?.is_empty() {
                return bad("worker already has a pending wake");
            }
            let snap = inspect(Some("agents"));
            let worker = |key: &str| -> Result<&Value> {
                let Some(row) = snap["agents"].as_array().and_then(|rows| rows.iter().find(|r| r["key"] == key)) else {
                    return bad("worker not registered");
                };
                if !row["held"].is_null()
                    || row["last_how"] == "capped"
                    || row["last_how"].is_null()
                    || row["stuck_gates"].as_array().is_none_or(|g| !g.is_empty())
                {
                    return bad("worker busy, held, capped or waiting on a gate");
                }
                Ok(row)
            };
            let next = worker(&a.worker)?;
            if next["last_how"] != "ended" || next["last_signal"]["reason"] != "ended" {
                return bad("next worker is not ready");
            }
            if let Some(old) = head.as_ref().and_then(|e| tag(e, "worker-")) {
                let prior = worker(old)?;
                if prior["sealed"] != next["sealed"] || prior["writes"] != next["writes"] || prior["habitat"] != next["habitat"] {
                    return bad("worker execution permissions differ");
                }
            }
            self.emit(space, body, &[], &tags, None, None)
        })
    }
}
