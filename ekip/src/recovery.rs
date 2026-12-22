//! Typed, bounded outcomes for an individual wake. Never infer a provider decision
//! from an agent message, stderr, an HTTP error page, or the absence of a reply.
use crate::agent::{did_nothing, How, Sat};
use crate::{Kernel, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    /// Only a refusal waits for a person. A missing sign-in and a rate limit pass by
    /// themselves, and the ordinary backoff finds out when they have.
    pub(crate) fn review(self) -> bool {
        self.reason == Reason::PolicyRefusal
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
