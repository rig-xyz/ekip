//! Interpret closed-session counters without changing the signed log.
//! ACP harnesses differ on whether input includes cached tokens.
use crate::agent::{tokens_of, UNREPORTED_TOKENS};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Basis {
    #[default]
    Total,
    Uncached,
    Input,
    Output,
    CacheRead,
}

impl Basis {
    pub fn label(self) -> &'static str {
        match self {
            Self::Total => "total",
            Self::Uncached => "uncached",
            Self::Input => "input",
            Self::Output => "output",
            Self::CacheRead => "cache-read",
        }
    }
}

/// Disjoint buckets. Cache writes count as fresh input for an input budget.
/// Thinking is never added on top of output: it may already be included.
#[derive(Default, Debug, Serialize)]
pub struct DailyUsage {
    pub sessions: u64,
    pub reported_total: u64,
    pub fresh_input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
    pub unsplit_total: u64,
    pub estimated_context: u64,
    pub unreported_sessions: u64,
    pub allowance: u64,
    pub reported_cost_millionths: u64,
    pub cost_reports: u64,
}

impl DailyUsage {
    pub fn add(&mut self, u: &BTreeMap<String, u64>) {
        self.sessions += 1;
        if let Some(&cost) = u.get("reported_cost") {
            self.cost_reports += 1;
            self.reported_cost_millionths = self.reported_cost_millionths.saturating_add(cost);
        }
        let Some(&total) = u.get("reported_tokens").filter(|&&n| n > 0) else {
            if !u.contains_key("reported_tokens") && u.get("context_sum").is_some_and(|n| *n > 0) {
                self.estimated_context = self.estimated_context.saturating_add(tokens_of(u));
            } else {
                self.unreported_sessions += 1;
                self.allowance = self.allowance.saturating_add(UNREPORTED_TOKENS);
            }
            return;
        };
        self.reported_total = self.reported_total.saturating_add(total);
        if let Some((input, write, read, output)) = split(u, total) {
            self.fresh_input = self.fresh_input.saturating_add(input);
            self.cache_write = self.cache_write.saturating_add(write);
            self.cache_read = self.cache_read.saturating_add(read);
            self.output = self.output.saturating_add(output);
        } else {
            self.unsplit_total = self.unsplit_total.saturating_add(total);
        }
    }

    /// Reported tokens selected by `basis`, excluding context estimates and silent-close allowances.
    pub fn reported(&self, basis: Basis) -> u64 {
        let input = self.fresh_input.saturating_add(self.cache_write);
        match basis {
            Basis::Total => self.reported_total,
            Basis::Uncached => input.saturating_add(self.output).saturating_add(self.unsplit_total),
            Basis::Input => input.saturating_add(self.unsplit_total),
            Basis::Output => self.output.saturating_add(self.unsplit_total),
            Basis::CacheRead => self.cache_read.saturating_add(self.unsplit_total),
        }
    }

    /// An incomplete or inconsistent report never earns a cache discount.
    pub fn charged(&self, basis: Basis) -> u64 {
        self.reported(basis).saturating_add(self.estimated_context).saturating_add(self.allowance)
    }
}

fn split(u: &BTreeMap<String, u64>, total: u64) -> Option<(u64, u64, u64, u64)> {
    let input = *u.get("reported_input")?;
    let output = *u.get("reported_output")?;
    let read = *u.get("reported_cached_read")?;
    let write = u.get("reported_cached_write").copied().unwrap_or(0);
    let fresh = total.checked_sub(output)?.checked_sub(read)?.checked_sub(write)?;
    // Either the input is exclusive, includes one cache bucket, or includes both.
    let extra = input.checked_sub(fresh)?;
    (extra == 0 || extra == read || extra == write || extra == read + write).then_some((fresh, write, read, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cache_reads_are_subtracted_once_even_with_inclusive_input() {
        for (total, input, write, read, output) in [
            (6_104_149, 102, 145_588, 5_923_087, 35_372),
            (5_122_285, 252_464, 0, 4_833_374, 36_447),
            (117_827, 709, 0, 116_736, 382),
            (117_827, 117_445, 0, 116_736, 382),
        ] {
            let mut day = DailyUsage::default();
            day.add(&serde_json::from_value(json!({"reported_tokens":total, "reported_input":input, "reported_cached_write":write, "reported_cached_read":read, "reported_output":output,"reported_thought":323})).unwrap());
            assert_eq!(day.charged(Basis::Total), total);
            assert_eq!(day.charged(Basis::Uncached), total - read);
            assert_eq!(day.charged(Basis::Input), total - read - output);
            assert_eq!(day.charged(Basis::Output), output);
            assert_eq!(day.charged(Basis::CacheRead), read);
        }
    }

    #[test]
    fn silence_estimates_and_bad_splits_are_never_free() {
        let mut day = DailyUsage::default();
        for value in [
            json!({"reported_tokens":20,"reported_input":3,"reported_output":2,"reported_cached_read":21}),
            json!({"reported_tokens":100,"reported_input":4,"reported_output":1,"reported_cached_read":10}),
            json!({"reported_tokens":12,"reported_cost":23000}),
            json!({"context_sum":17}),
            json!({}),
        ] {
            day.add(&serde_json::from_value(value).unwrap());
        }
        assert_eq!(day.unsplit_total, 132);
        assert_eq!((day.cost_reports, day.reported_cost_millionths), (1, 23000));
        assert_eq!(day.charged(Basis::Output), UNREPORTED_TOKENS + 149);
        assert_eq!(day.charged(Basis::Total), day.charged(Basis::Uncached));
    }
}
