//! Typed, bounded outcomes for an individual wake. Never infer a provider decision
//! from an agent message, stderr, an HTTP error page, or the absence of a reply.
use crate::agent::{did_nothing, How, Sat};
use crate::wake::Trigger;
use crate::{Kernel, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// After this many wakes in a row that failed before the model did anything, an agent waits for
/// a person. The first and twelve retries, which the node's backoff spreads over some 24 minutes:
/// a short outage passes by itself, and a missing sign-in or a wrong model name does not reopen
/// the agent for ever.
pub const EMPTY_WAKES_MAX: u32 = 13;

/// 0.2.4: after this many sessions of an agent in a row that a stop of the node cut off, the agent
/// waits for a person. Fewer than empty failures: each may have spent a whole session's tokens,
/// and one of them may be what takes the node down.
pub const CUT_OFF_MAX: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Open,
    Ended,
    Failed,
    Capped,
    Lost,
    Unknown,
    PolicyRefusal,
    AuthenticationRequired,
    ProviderUnavailable,
    RateLimited,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Kernel,
    Harness,
    Provider,
}

/// Produced only by the upstream response reader, never by a proxy-local error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProviderStop {
    pub reason: Reason,
    pub retry_after_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub reason: Reason,
    pub source: Source,
    pub retry_at_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Signal {
    pub wake: String,
    #[serde(flatten)]
    pub(crate) outcome: Outcome,
    pub no_work: bool,
}

impl Outcome {
    /// Only a refusal waits for a person at once. A missing sign-in and a rate limit may pass by
    /// themselves, and the ordinary backoff finds out when they have, up to `EMPTY_WAKES_MAX`.
    pub(crate) fn review(self) -> bool {
        self.reason == Reason::PolicyRefusal
    }

    /// A rate limit that says when it is over. The provider asked for a wait, so the agent waits
    /// and is tried again, without end: it does not count towards `EMPTY_WAKES_MAX`.
    fn limited(self) -> bool {
        self.reason == Reason::RateLimited && self.retry_at_ms.is_some()
    }

    fn ordinary(how: Option<How>) -> Self {
        let reason = match how {
            None => Reason::Open,
            Some(How::Ended) => Reason::Ended,
            Some(How::Failed) => Reason::Failed,
            Some(How::Lost) => Reason::Lost,
            Some(How::Capped) => Reason::Capped,
        };
        Self {
            reason,
            source: Source::Kernel,
            retry_at_ms: None,
        }
    }

    fn harness_stop(report: Option<&Value>, signed_out: bool) -> Option<Self> {
        let reason = if report.is_some_and(|v| v["stop"] == "refusal") {
            Reason::PolicyRefusal
        } else if signed_out {
            Reason::AuthenticationRequired
        } else {
            return None;
        };
        Some(Self {
            reason,
            source: Source::Harness,
            retry_at_ms: None,
        })
    }

    pub(crate) fn at_close(how: How, ended: &crate::body::Ended, upstream: Option<ProviderStop>, now: u64) -> Self {
        let basic = Self::ordinary(Some(how));
        if matches!(how, How::Lost | How::Capped) {
            return basic;
        }
        if upstream.is_some_and(|s| s.reason == Reason::PolicyRefusal) {
            return Self {
                reason: Reason::PolicyRefusal,
                source: Source::Provider,
                retry_at_ms: None,
            };
        }
        if let Some(reported) = Self::harness_stop(ended.trace.as_ref(), ended.signed_out) {
            return reported;
        }
        if how == How::Failed {
            if let Some(stop) = upstream {
                let retry_at_ms = stop.retry_after_ms.map(|ms| now.saturating_add(ms).min(crate::event::MAX_SAFE));
                return Self {
                    reason: stop.reason,
                    source: Source::Provider,
                    retry_at_ms,
                };
            }
        }
        basic
    }
}

impl Kernel {
    /// Does this agent wait for a person before it wakes again? It does when its last wake was
    /// refused, or when too many in a row failed before doing anything or were cut off. Read from
    /// the log, so a restart changes nothing. `sessions` is what `Kernel::sessions` gave.
    pub fn needs_review(&self, sessions: &[Sat], agent: &str, key: &str) -> Result<bool> {
        let (mut empty, mut cut_off) = (0, 0);
        for (back, sat) in sessions.iter().rev().filter(|s| s.agent == agent).enumerate() {
            let Signal { outcome, no_work, .. } = self.session_signal(sat, key)?;
            if self.was_cut_off(&sat.wake)? {
                cut_off += 1;
                if cut_off >= CUT_OFF_MAX {
                    return Ok(true);
                }
                continue;
            }
            if !no_work || (back == 0 && outcome.limited()) {
                return Ok(false);
            }
            if back == 0 && outcome.review() {
                return Ok(true);
            }
            if !outcome.limited() {
                empty += 1;
            }
            if empty >= EMPTY_WAKES_MAX {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Of what would wake an agent that waits for a person, keep what a person wrote after its
    /// last wake. What that wake was already shown can still match, when a subscription with a
    /// cursor of its own was not spent, and would open it again at once for ever.
    pub(crate) fn keep_a_persons_news(&self, agent: &str, triggers: &mut Vec<Trigger>) -> Result<()> {
        let mut news = Vec::new();
        for t in triggers.drain(..) {
            let Trigger::Event { id, person: true } = &t else { continue };
            let after: bool = self
                .conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM events WHERE id = ?1 AND seq > (SELECT COALESCE(MAX(seq), 0) FROM wakes WHERE agent = ?2 AND by = ?3))")?
                .query_row(rusqlite::params![id, agent, self.own], |r| r.get(0))?;
            if after {
                news.push(t);
            }
        }
        *triggers = news;
        Ok(())
    }

    /// Why a session failed, in words a person reads; None when it did not.
    pub fn why_failed(&self, sat: &Sat, key: &str) -> Result<Option<&'static str>> {
        let signal = self.session_signal(sat, key)?;
        Ok(match signal.outcome.reason {
            Reason::AuthenticationRequired => Some("its harness is not signed in"),
            Reason::PolicyRefusal => Some("its model refused what it was asked"),
            Reason::ProviderUnavailable => Some("its model's provider does not answer"),
            Reason::RateLimited => Some("its model's provider takes no more calls for now"),
            Reason::Failed if signal.no_work => Some("its last session ended before it did anything"),
            Reason::Failed => Some("its last session broke off with an error"),
            Reason::Open | Reason::Ended | Reason::Capped | Reason::Lost | Reason::Unknown => None,
        })
    }

    /// What the harness or the node said as a session failed, when its trace has it. Another
    /// program's words: quoted, and cleaned for the terminal by whoever shows them.
    pub fn failed_with(&self, sat: &Sat) -> Result<Option<String>> {
        let Some(hash) = sat.trace.as_ref().filter(|_| sat.how == Some(How::Failed)) else { return Ok(None) };
        Ok(self.trace(hash)?.and_then(|v| v.pointer("/reported/detail").and_then(Value::as_str).map(String::from)))
    }

    /// The signed close already references a content-addressed trace. An old or
    /// absent trace gives only the original close disposition, never a handoff.
    pub(crate) fn session_signal(&self, sat: &Sat, key: &str) -> Result<Signal> {
        let basic = Outcome::ordinary(sat.how);
        let outcome = match (&sat.trace, sat.how) {
            (Some(hash), Some(How::Failed | How::Ended)) => self
                .trace(hash)?
                .and_then(|v| {
                    v.pointer("/observed/outcome")
                        .and_then(|x| serde_json::from_value::<Outcome>(x.clone()).ok())
                        .filter(|o| o.source == Source::Provider)
                        .or_else(|| Outcome::harness_stop(v.get("reported"), v["reported"]["signed_out"] == true))
                })
                .unwrap_or(basic),
            _ => basic,
        };
        let no_work = sat.how == Some(How::Failed) && did_nothing(&sat.usage) && !self.agent_wrote_during(key, &sat.wake)?;
        Ok(Signal {
            wake: sat.wake.clone(),
            outcome,
            no_work,
        })
    }
}

/// Only protocol fields count. Free-form generated text and tool arguments
/// are deliberately not traversed.
pub(crate) fn refused(provider: crate::meter::Provider, v: &Value) -> bool {
    use crate::meter::Provider::*;
    match provider {
        Anthropic => v["stop_reason"] == "refusal" || v["delta"]["stop_reason"] == "refusal",
        Openai => {
            let item = |v: &Value| v["content"].as_array().is_some_and(|cs| cs.iter().any(|c| c["type"] == "refusal"));
            matches!(v["type"].as_str(), Some("response.refusal.delta" | "response.refusal.done"))
                || v["part"]["type"] == "refusal"
                || item(&v["item"])
                || [&v["output"], &v["response"]["output"]]
                    .iter()
                    .any(|o| o.as_array().is_some_and(|a| a.iter().any(item)))
                || v["choices"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|c| c["finish_reason"] == "content_filter" || c["message"]["refusal"].is_string() || c["delta"]["refusal"].is_string())
                })
        }
        Gemini => {
            let block = |s: &Value| matches!(s.as_str(), Some("SAFETY" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "IMAGE_SAFETY" | "SPII"));
            block(&v["promptFeedback"]["blockReason"]) || v["candidates"].as_array().is_some_and(|a| a.iter().any(|c| block(&c["finishReason"])))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meter::{Provider::*, Scan};
    #[test]
    fn only_structured_refusals_count_in_streams_and_whole_responses() {
        for (provider, response) in [
            (Anthropic, r#"{"stop_reason":"refusal"}"#),
            (Anthropic, r#"{"delta":{"stop_reason":"refusal"}}"#),
            (Openai, r#"{"output":[{"content":[{"type":"refusal"}]}]}"#),
            (Openai, r#"{"type":"response.refusal.done"}"#),
            (Gemini, r#"{"candidates":[{"finishReason":"SAFETY"}]}"#),
            (Gemini, r#"{"promptFeedback":{"blockReason":"PROHIBITED_CONTENT"}}"#),
        ] {
            for stream in [true, false] {
                let mut scan = Scan::new(provider, if stream { "text/event-stream" } else { "application/json" });
                if stream {
                    scan.feed(b"data: ");
                }
                for chunk in response.as_bytes().chunks(3) {
                    scan.feed(chunk);
                }
                assert!(scan.finish_with_signal().2);
            }
            assert!(!refused(
                provider,
                &serde_json::json!({"text":"I cannot help","arguments":{"stop_reason":"refusal"}})
            ));
        }
    }
}
