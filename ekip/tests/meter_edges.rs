//! Failing property replays for defects found in `ekip/src/meter.rs` at commit `67e659a8864047560d194f4234ecce8510bfe9e6`.
//!
//! Each test documents the expectation source (code comments, docs, and the 0.2.1 saturation fix)
//! and fails on the unmodified source tree.

use kernel::event::MAX_SAFE;
use kernel::meter::{Price, Prices, Provider, Scan, Usage};
use proptest::prelude::*;
use proptest::test_runner::Config;
use std::collections::BTreeMap;

fn cfg() -> Config {
    Config {
        cases: 256,
        failure_persistence: None,
        ..Config::default()
    }
}

fn exact_cost_oracle(u: &Usage, p: &Price) -> u64 {
    let all_input = u.input.saturating_add(u.cache_read).saturating_add(u.cache_write);
    let times = if p.long_above.is_some_and(|above| all_input > above) {
        p.long_times
    } else {
        1
    };
    let cap: u128 = (MAX_SAFE as u128) * 1_000_000;
    let mut sum: u128 = 0;
    for (n, per) in [
        (u.input, p.input),
        (u.output, p.output),
        (u.cache_read, p.cache_read),
        (u.cache_write, p.cache_write),
    ] {
        let prod = (n as u128)
            .checked_mul(per as u128)
            .and_then(|x| x.checked_mul(times as u128));
        match prod {
            Some(v) => match sum.checked_add(v) {
                Some(s) if s <= cap => sum = s,
                _ => return MAX_SAFE,
            },
            None => return MAX_SAFE,
        }
    }
    sum.div_ceil(1_000_000).min(MAX_SAFE as u128) as u64
}

/// Expectation: `ekip/src/model.rs:394` (`None` when a call that was answered did not say) and
/// `docs/build-log.md:3459` ("An answer that says nothing of its usage is charged its reservation").
///
/// Defect: `Scan::read` in `ekip/src/meter.rs:285-303` sets `self.seen = true` whenever
/// `usage.is_object()` is true for Anthropic, even when the object contains no numeric token
/// counts (e.g. `{"usage":{}}`). Both JSON bodies and SSE streams therefore return
/// `Some(Usage::default())` ($0 cost) instead of `None` (reservation).
#[test]
fn repro_scan_anthropic_empty_usage_object_charges_zero() {
    for (ct, payload) in [
        ("application/json", r#"{"usage":{}}"#),
        (
            "text/event-stream",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{}}}\ndata: {\"type\":\"message_stop\"}\n",
        ),
    ] {
        let mut scan = Scan::new(Provider::Anthropic, ct);
        scan.feed(payload.as_bytes());
        assert_eq!(
            scan.finish().0,
            None,
            "Anthropic {ct} with empty usage object must return None, not $0 usage"
        );
    }
}

/// Expectation: `ekip/src/meter.rs:124-126` ("The most any priced model costs, each part on its
/// own: what an unpriced model is charged, so that not knowing a price never lets a call through
/// cheaper").
///
/// Defect: `Prices::most` (`ekip/src/meter.rs:131-136`) unconditionally computes
/// `p.<part> * p.long_times`:
/// 1. When `long_times == 0` (allowed by serde on `prices.json`) and `long_above` is `None`
///    (or `all_input <= long_above`), `Usage::cost` multiplies by 1 while `Prices::most` multiplies
///    by 0, making an unpriced model cheaper than the priced model.
/// 2. Large `p.<part>` and `p.long_times` overflow `u64` (panic in debug, wrap in release).
#[test]
fn repro_prices_most_undercharges_when_long_times_is_zero() {
    let custom = Price {
        input: 100_000_000,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        long_above: None,
        long_times: 0,
    };
    let prices = Prices::with(&BTreeMap::from([("custom-expensive".to_string(), custom)]));
    let most = prices.most();
    let u = Usage { input: 1_000_000, ..Usage::default() };
    assert!(
        u.cost(&most) >= u.cost(&custom),
        "most ({most:?}) charged {} < custom model's {}",
        u.cost(&most),
        u.cost(&custom)
    );
}

proptest! {
    #![proptest_config(cfg())]

    /// Expectation: `CHANGELOG.md` 0.2.1 ("Usage metering saturates token totals instead of
    /// overflowing when provider counts exceed `u64`") and `ekip/src/meter.rs:153-160` (saturates
    /// input total and clamps result to `MAX_SAFE`).
    ///
    /// Defect: `Usage::cost` (`ekip/src/meter.rs:157`) computes
    /// `(*n as u128 * *per as u128 * times as u128)` and `.sum()` without saturation, overflowing
    /// `u128` (panicking in debug, wrapping to a smaller cost in release).
    /// Shrunk input: `u = Usage { input: 0, output: 0, cache_read: 0, cache_write: 9007199254740991 }`,
    /// `p = Price { input: 0, output: 0, cache_read: 0, cache_write: u64::MAX, long_above: Some(0), long_times: 2049 }`.
    #[test]
    fn repro_usage_cost_u128_overflow(
        n in prop_oneof![Just(MAX_SAFE), Just(u64::MAX), any::<u64>()],
        per in prop_oneof![Just(u64::MAX), any::<u64>()],
        times in prop_oneof![Just(2049u64), Just(u64::MAX), 1u64..=u64::MAX],
    ) {
        let u = Usage { cache_write: n, ..Usage::default() };
        let p = Price {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: per,
            long_above: Some(0),
            long_times: times,
        };
        prop_assert_eq!(u.cost(&p), exact_cost_oracle(&u, &p));
    }

    /// Expectation: `Prices::most` (`ekip/src/meter.rs:131-136`) never panics or wraps on any
    /// deserialized `Price` from `prices.json`.
    /// Shrunk input: `Price { cache_write: 2, long_above: None, long_times: u64::MAX, .. }`.
    #[test]
    fn repro_prices_most_u64_overflow(
        rate in prop_oneof![Just(2u64), Just(u64::MAX), 1u64..=u64::MAX],
        long_times in prop_oneof![Just(u64::MAX), 2u64..=u64::MAX],
    ) {
        let p = Price {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: rate,
            long_above: None,
            long_times,
        };
        let prices = Prices::with(&BTreeMap::from([("-".to_string(), p)]));
        let most = prices.most();
        prop_assert!(most.cache_write >= rate);
    }
}
