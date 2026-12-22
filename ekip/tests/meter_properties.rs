//! Property tests for `model-proxy-meter` (`meter.rs`, `usage.rs`, `model.rs`).
//!
//! Covers five pure function groups:
//! 1. `Usage::cost`, `Prices::{of, most}`, `dearer`, `worst` (exact oracle, dominance, upper bound)
//! 2. `Ceiling::{day_start, day}` (bracketing, 24 h span, idempotence for timestamps past shift)
//! 3. `Scan::{new, feed, finish}` (round-trip, chunk invariance, incomplete-stream refusal, no-panic)
//! 4. `DailyUsage::{add, reported, charged}` (4-convention split, conservation, commutativity,
//!    monotonicity, bad-split no-discount, `tokens_of` agreement, `reported_thought` invariance)
//! 5. `admitted`, `asked`, `refers_elsewhere`, `Route::check`, and `Ledger` (request admission,
//!    uncounted feature refusal, nested reference detection, ledger ceiling/reserve invariants)

use kernel::agent::tokens_of;
use kernel::event::MAX_SAFE;
use kernel::meter::{
    asked, dearer, listed, refers_elsewhere, worst, Ceiling, Ledger, Price, Prices, Provider, Scan,
    Usage, CONTEXT_MAX, OUTPUT_UNNAMED,
};
use kernel::model::{admitted, Route};
use kernel::usage::{Basis, DailyUsage};
use proptest::prelude::*;
use proptest::test_runner::Config;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn cfg() -> Config {
    Config {
        cases: 512,
        failure_persistence: None,
        ..Config::default()
    }
}

fn arb_provider() -> impl Strategy<Value = Provider> {
    prop_oneof![
        Just(Provider::Anthropic),
        Just(Provider::Openai),
        Just(Provider::Gemini),
    ]
}

fn arb_u64_edge() -> impl Strategy<Value = u64> {
    prop_oneof![
        3 => Just(0u64),
        2 => Just(1u64),
        3 => 2u64..1_000_000u64,
        2 => Just(100_000u64),
        2 => Just(100_001u64),
        2 => Just(MAX_SAFE),
        2 => Just(u64::MAX),
        2 => (u64::MAX - 10)..=u64::MAX,
        2 => any::<u64>(),
    ]
}

/// Realistic non-overflowing prices (`long_times >= 1`, `cache_read <= max(input, cache_write)`,
/// rates bounded so `u64 * rate * long_times` stays within `u128`).
fn arb_price_realistic() -> impl Strategy<Value = Price> {
    (
        0u64..=100_000_000u64,
        0u64..=200_000_000u64,
        0u64..=200_000_000u64,
        0u64..=100u64,
        prop::option::of(0u64..=2_000_000u64),
        1u64..=10u64,
    )
        .prop_map(|(input, output, cache_write, cr_pct, long_above, long_times)| {
            let max_in = input.max(cache_write);
            let cache_read = max_in.saturating_mul(cr_pct) / 100;
            Price {
                input,
                output,
                cache_read,
                cache_write,
                long_above,
                long_times,
            }
        })
}

fn arb_usage() -> impl Strategy<Value = Usage> {
    (arb_u64_edge(), arb_u64_edge(), arb_u64_edge(), arb_u64_edge()).prop_map(
        |(input, output, cache_read, cache_write)| Usage {
            input,
            output,
            cache_read,
            cache_write,
        },
    )
}

/// Independent exact integer oracle for `Usage::cost`:
/// computes `ceil(sum / 1_000_000).min(MAX_SAFE)` without overflowing `u128`.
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

#[derive(Clone, Debug)]
enum LedgerOp {
    Set(Option<Ceiling>, u64),
    Reserve(usize, u64),
    Settle(usize, u64, u64),
    Close(usize),
}

fn arb_ceiling() -> impl Strategy<Value = Ceiling> {
    (0u64..=10_000_000u64, 0u64..(24 * 60), 0u64..=100u64).prop_map(
        |(per_day, day_starts, res_pct)| Ceiling {
            per_day,
            day_starts,
            reserve: per_day.saturating_mul(res_pct) / 100,
        },
    )
}

fn arb_ledger_op() -> impl Strategy<Value = LedgerOp> {
    prop_oneof![
        1 => (prop::option::of(arb_ceiling()), 0u64..=2_000_000u64)
            .prop_map(|(c, closed)| LedgerOp::Set(c, closed)),
        4 => (0usize..4, 0u64..=2_000_000u64)
            .prop_map(|(s, amt)| LedgerOp::Reserve(s, amt)),
        4 => (0usize..4, 0u64..=2_000_000u64, 0u64..=2_000_000u64)
            .prop_map(|(s, h, c)| LedgerOp::Settle(s, h, c)),
        2 => (0usize..4).prop_map(LedgerOp::Close),
    ]
}

proptest! {
    #![proptest_config(cfg())]

    // ---------------- Group 1: Usage::cost, Prices, dearer, worst ----------------

    #[test]
    fn usage_cost_matches_exact_oracle_and_is_monotone(
        u in arb_usage(),
        p in arb_price_realistic(),
        d_in in 0u64..100_000u64,
        d_out in 0u64..100_000u64,
        d_cr in 0u64..100_000u64,
        d_cw in 0u64..100_000u64,
    ) {
        let got = u.cost(&p);
        let want = exact_cost_oracle(&u, &p);
        prop_assert_eq!(got, want);
        prop_assert!(got <= MAX_SAFE);

        let bigger = Usage {
            input: u.input.saturating_add(d_in),
            output: u.output.saturating_add(d_out),
            cache_read: u.cache_read.saturating_add(d_cr),
            cache_write: u.cache_write.saturating_add(d_cw),
        };
        prop_assert!(bigger.cost(&p) >= got);
    }

    #[test]
    fn prices_most_dominates_every_realistic_entry(
        own in prop::collection::btree_map("[a-z0-9-]{1,16}", arb_price_realistic(), 0..6),
        u in arb_usage(),
    ) {
        let prices = Prices::with(&own);
        let most = prices.most();
        let most_cost = u.cost(&most);
        for (name, p) in listed() {
            let eff = own.get(&name).copied().unwrap_or(p);
            prop_assert!(
                most_cost >= u.cost(&eff),
                "most ({:?}) gave {} < {} for {} ({:?})",
                most, most_cost, u.cost(&eff), name, eff
            );
        }
        for (name, p) in &own {
            prop_assert!(
                most_cost >= u.cost(p),
                "most ({:?}) gave {} < {} for {} ({:?})",
                most, most_cost, u.cost(p), name, p
            );
        }
    }

    #[test]
    fn dearer_dominates_both_and_is_commutative_and_associative(
        a in arb_price_realistic(),
        b in arb_price_realistic(),
        c in arb_price_realistic(),
        u in arb_usage(),
    ) {
        let ab = dearer(&a, &b);
        let ba = dearer(&b, &a);
        prop_assert_eq!(ab, ba);
        prop_assert_eq!(dearer(&ab, &c), dearer(&a, &dearer(&b, &c)));
        let c_ab = u.cost(&ab);
        prop_assert!(c_ab >= u.cost(&a));
        prop_assert!(c_ab >= u.cost(&b));
    }

    #[test]
    fn worst_never_underestimates_actual_cost_and_ignores_low_output_limit(
        p in arb_price_realistic(),
        request_bytes in 0u64..=(32u64 << 20),
        output_limit in prop::option::of(0u64..=(2u64 << 20)),
        refers in any::<bool>(),
        in_frac in 0u64..=100,
        cr_frac in 0u64..=100,
        out_frac in 0u64..=100,
    ) {
        let eff_in = if refers { request_bytes.max(CONTEXT_MAX) } else { request_bytes };
        let eff_out = output_limit.unwrap_or(0).clamp(OUTPUT_UNNAMED, 1 << 20);
        let input = eff_in.saturating_mul(in_frac) / 100;
        let rem = eff_in - input;
        let cache_read = rem.saturating_mul(cr_frac) / 100;
        let cache_write = rem - cache_read;
        let actual_output = eff_out.saturating_mul(out_frac) / 100;
        let actual = Usage { input, output: actual_output, cache_read, cache_write };

        let w = worst(&p, request_bytes, output_limit, refers);
        prop_assert!(
            w >= actual.cost(&p),
            "worst={} < actual={} for p={:?} actual={:?}",
            w, actual.cost(&p), p, actual
        );
        let small = output_limit.map(|x| x.min(OUTPUT_UNNAMED));
        prop_assert_eq!(worst(&p, request_bytes, small, refers), worst(&p, request_bytes, None, refers));
        prop_assert!(worst(&p, request_bytes, output_limit, true) >= worst(&p, request_bytes, output_limit, false));
    }

    #[test]
    fn prices_of_matches_longest_prefix_oracle(
        own in prop::collection::btree_map("[a-z0-9-]{0,16}", arb_price_realistic(), 0..8),
        model in prop_oneof![
            "[a-z0-9-]{0,30}",
            Just("claude-opus-5-5-20261101".to_string()),
            Just("claude-haiku-5-5".to_string()),
            Just("claude-sonnet-4-5".to_string()),
            Just("".to_string()),
        ],
    ) {
        let prices = Prices::with(&own);
        let mut oracle_map: BTreeMap<String, Price> = listed().into_iter().collect();
        for (k, v) in &own {
            oracle_map.insert(k.clone(), *v);
        }
        let want = oracle_map
            .iter()
            .filter(|(k, _)| model.starts_with(k.as_str()))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, p)| *p);
        prop_assert_eq!(prices.of(&model), want);
    }

    // ---------------- Group 2: Ceiling::day_start & Ceiling::day ----------------

    #[test]
    fn ceiling_day_brackets_now_and_is_idempotent_past_epoch_shift(
        day_starts in 0u64..(24 * 60),
        now in prop_oneof![
            2 => DAY_MS..(4 * DAY_MS),
            4 => 1_700_000_000_000u64..1_900_000_000_000u64,
            2 => (MAX_SAFE - 2 * DAY_MS)..=MAX_SAFE,
        ],
    ) {
        let c = Ceiling { per_day: 1_000_000, day_starts, reserve: 0 };
        prop_assert!(c.well_formed());
        let shift = day_starts * 60_000;
        let (start, end) = c.day(now);
        prop_assert!(start <= now && now < end);
        prop_assert_eq!(end - start, DAY_MS);
        prop_assert_eq!((start - shift) % DAY_MS, 0);
        prop_assert_eq!(c.day_start(start), start);
        prop_assert_eq!(c.day_start(end - 1), start);
        prop_assert_eq!(c.day_start(end), end);
    }

    // ---------------- Group 3: Scan ----------------

    #[test]
    fn scan_roundtrips_anthropic_stream_and_body(
        input in arb_u64_edge(),
        output in arb_u64_edge(),
        cache_read in arb_u64_edge(),
        cache_write in arb_u64_edge(),
        model in prop::option::of("[a-zA-Z0-9._-]{1,160}"),
        as_stream in any::<bool>(),
        crlf in any::<bool>(),
        splits in prop::collection::vec(0usize..128, 0..16),
    ) {
        let nl = if crlf { "\r\n" } else { "\n" };
        let (ct, payload) = if as_stream {
            let mut msg = json!({
                "usage": {
                    "input_tokens": input,
                    "cache_read_input_tokens": cache_read,
                    "cache_creation_input_tokens": cache_write,
                    "output_tokens": 0u64,
                }
            });
            if let Some(m) = &model {
                msg["model"] = json!(m);
            }
            let ev1 = json!({ "type": "message_start", "message": msg });
            let ev2 = json!({ "type": "message_delta", "usage": { "output_tokens": output } });
            let ev3 = json!({ "type": "message_stop" });
            let text = format!("event: message_start{nl}data: {ev1}{nl}{nl}data: {ev2}{nl}data: {ev3}{nl}");
            ("text/event-stream", text.into_bytes())
        } else {
            let mut body = json!({
                "usage": {
                    "input_tokens": input,
                    "cache_read_input_tokens": cache_read,
                    "cache_creation_input_tokens": cache_write,
                    "output_tokens": output,
                }
            });
            if let Some(m) = &model {
                body["model"] = json!(m);
            }
            ("application/json", body.to_string().into_bytes())
        };

        let mut scan = Scan::new(Provider::Anthropic, ct);
        let mut pos = 0;
        for step in splits {
            if pos >= payload.len() { break; }
            let end = (pos + step).min(payload.len());
            scan.feed(&payload[pos..end]);
            pos = end;
        }
        if pos < payload.len() {
            scan.feed(&payload[pos..]);
        }
        let (got_u, got_m) = scan.finish();
        prop_assert_eq!(got_u, Some(Usage { input, output, cache_read, cache_write }));
        prop_assert_eq!(got_m, model.map(|m| m.chars().take(128).collect()));
    }

    #[test]
    fn scan_roundtrips_openai_and_gemini(
        provider in prop_oneof![Just(Provider::Openai), Just(Provider::Gemini)],
        raw_in in arb_u64_edge(),
        raw_cached in arb_u64_edge(),
        out_a in arb_u64_edge(),
        out_b in arb_u64_edge(),
        as_stream in any::<bool>(),
    ) {
        let cached = raw_cached.min(raw_in);
        let (ct, payload, expected) = match provider {
            Provider::Openai => {
                let usage = json!({
                    "input_tokens": raw_in,
                    "input_tokens_details": { "cached_tokens": raw_cached },
                    "output_tokens": out_a,
                });
                let expected = Usage { input: raw_in - cached, output: out_a, cache_read: cached, cache_write: 0 };
                if as_stream {
                    let ev = json!({ "type": "response.completed", "response": { "usage": usage } });
                    ("text/event-stream", format!("data: {ev}\n").into_bytes(), expected)
                } else {
                    let body = json!({ "usage": usage });
                    ("application/json", body.to_string().into_bytes(), expected)
                }
            }
            Provider::Gemini => {
                let meta = json!({
                    "promptTokenCount": raw_in,
                    "cachedContentTokenCount": raw_cached,
                    "candidatesTokenCount": out_a,
                    "thoughtsTokenCount": out_b,
                });
                let expected = Usage { input: raw_in - cached, output: out_a.saturating_add(out_b), cache_read: cached, cache_write: 0 };
                if as_stream {
                    let ev = json!({ "candidates": [{ "finishReason": "STOP" }], "usageMetadata": meta });
                    ("text/event-stream", format!("data: {ev}\n").into_bytes(), expected)
                } else {
                    let body = json!({ "usageMetadata": meta });
                    ("application/json", body.to_string().into_bytes(), expected)
                }
            }
            Provider::Anthropic => unreachable!(),
        };
        let mut scan = Scan::new(provider, ct);
        scan.feed(&payload);
        prop_assert_eq!(scan.finish().0, Some(expected));
    }

    #[test]
    fn scan_refuses_incomplete_streams(
        provider in arb_provider(),
        input in 1u64..100_000u64,
        output in 1u64..100_000u64,
    ) {
        let payload = match provider {
            Provider::Anthropic => format!(
                "data: {}\ndata: {}\n",
                json!({"type":"message_start","message":{"usage":{"input_tokens":input,"output_tokens":1}}}),
                json!({"type":"message_delta","usage":{"output_tokens":output}}),
            ),
            Provider::Openai => format!(
                "data: {}\n",
                json!({"type":"response.in_progress","response":{"usage":{"input_tokens":input,"output_tokens":output}}}),
            ),
            Provider::Gemini => format!(
                "data: {}\n",
                json!({"candidates":[{}],"usageMetadata":{"promptTokenCount":input,"candidatesTokenCount":output}}),
            ),
        };
        let mut scan = Scan::new(provider, "text/event-stream");
        scan.feed(payload.as_bytes());
        prop_assert_eq!(scan.finish().0, None);
    }

    #[test]
    fn scan_is_chunk_invariant_and_never_panics(
        provider in arb_provider(),
        ct in prop_oneof![
            Just("text/event-stream".to_string()),
            Just("application/json".to_string()),
            Just("TEXT/EVENT-STREAM".to_string()),
            "[a-zA-Z0-9/;= -]{0,40}",
        ],
        bytes in prop_oneof![
            2 => prop::collection::vec(any::<u8>(), 0..512),
            2 => Just(b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-haiku-5-5\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\ndata: {\"type\":\"message_stop\"}\n".to_vec()),
            2 => Just(b"data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":30},\"output_tokens\":7}}}\n".to_vec()),
            2 => Just(b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":2}}\n".to_vec()),
        ],
        chunk_sizes in prop::collection::vec(1usize..32, 1..32),
    ) {
        let mut whole = Scan::new(provider, &ct);
        whole.feed(&bytes);
        let res_whole = whole.finish();

        let mut chunked = Scan::new(provider, &ct);
        let mut pos = 0;
        for sz in chunk_sizes {
            if pos >= bytes.len() { break; }
            let end = (pos + sz).min(bytes.len());
            chunked.feed(&bytes[pos..end]);
            pos = end;
        }
        if pos < bytes.len() {
            chunked.feed(&bytes[pos..]);
        }
        prop_assert_eq!(res_whole, chunked.finish());
    }

    // ---------------- Group 4: DailyUsage ----------------

    #[test]
    fn daily_usage_valid_splits_agree_across_all_four_conventions_and_ignore_thought(
        fresh in 0u64..1_000_000u64,
        write in 0u64..1_000_000u64,
        read in 0u64..1_000_000u64,
        output in 0u64..1_000_000u64,
        thought in arb_u64_edge(),
        convention in 0usize..4,
    ) {
        let total = fresh + write + read + output;
        prop_assume!(total > 0);
        let input = match convention {
            0 => fresh,
            1 => fresh + read,
            2 => fresh + write,
            _ => fresh + read + write,
        };
        let mut u = BTreeMap::new();
        u.insert("reported_tokens".into(), total);
        u.insert("reported_input".into(), input);
        u.insert("reported_cached_read".into(), read);
        u.insert("reported_cached_write".into(), write);
        u.insert("reported_output".into(), output);
        u.insert("reported_thought".into(), thought);

        let mut day = DailyUsage::default();
        day.add(&u);
        prop_assert_eq!(day.fresh_input, fresh);
        prop_assert_eq!(day.cache_write, write);
        prop_assert_eq!(day.cache_read, read);
        prop_assert_eq!(day.output, output);
        prop_assert_eq!(day.unsplit_total, 0);
        prop_assert_eq!(day.charged(Basis::Total), total);
        prop_assert_eq!(day.charged(Basis::Uncached), fresh + write + output);
        prop_assert_eq!(day.charged(Basis::Input), fresh + write);
        prop_assert_eq!(day.charged(Basis::Output), output);
        prop_assert_eq!(day.charged(Basis::CacheRead), read);
        prop_assert_eq!(day.charged(Basis::Total), tokens_of(&u));
    }

    #[test]
    fn daily_usage_inconsistent_splits_never_earn_a_cache_discount(
        total in 1u64..1_000_000u64,
        input in 0u64..2_000_000u64,
        output in 0u64..1_000_000u64,
        read in 0u64..1_000_000u64,
        write in 0u64..1_000_000u64,
    ) {
        let valid = output
            .checked_add(read)
            .and_then(|s| s.checked_add(write))
            .is_some_and(|s| {
                s <= total && {
                    let fresh = total - s;
                    input >= fresh && {
                        let extra = input - fresh;
                        extra == 0 || extra == read || extra == write || extra == read + write
                    }
                }
            });
        prop_assume!(!valid);
        let mut u = BTreeMap::new();
        u.insert("reported_tokens".into(), total);
        u.insert("reported_input".into(), input);
        u.insert("reported_output".into(), output);
        u.insert("reported_cached_read".into(), read);
        u.insert("reported_cached_write".into(), write);

        let mut day = DailyUsage::default();
        day.add(&u);
        prop_assert_eq!(day.unsplit_total, total);
        for basis in [Basis::Total, Basis::Uncached, Basis::Input, Basis::Output, Basis::CacheRead] {
            prop_assert_eq!(day.charged(basis), total);
        }
    }

    #[test]
    fn daily_usage_conservation_monotonicity_commutativity_and_tokens_of(
        sessions in prop::collection::vec(
            prop::collection::btree_map(
                prop_oneof![
                    Just("reported_tokens".to_string()),
                    Just("reported_input".to_string()),
                    Just("reported_output".to_string()),
                    Just("reported_cached_read".to_string()),
                    Just("reported_cached_write".to_string()),
                    Just("reported_thought".to_string()),
                    Just("reported_cost".to_string()),
                    Just("context_sum".to_string()),
                ],
                arb_u64_edge(),
                0..8,
            ),
            0..12,
        )
    ) {
        let mut fwd = DailyUsage::default();
        let mut rev = DailyUsage::default();
        for u in &sessions {
            let mut single = DailyUsage::default();
            single.add(u);
            prop_assert_eq!(single.charged(Basis::Total), tokens_of(u));
            fwd.add(u);
        }
        for u in sessions.iter().rev() {
            rev.add(u);
        }
        prop_assert_eq!(serde_json::to_value(&fwd).unwrap(), serde_json::to_value(&rev).unwrap());

        let total = fwd.charged(Basis::Total);
        for basis in [Basis::Total, Basis::Uncached, Basis::Input, Basis::Output, Basis::CacheRead] {
            prop_assert!(fwd.charged(basis) <= total);
        }

        if fwd.reported_total < u64::MAX {
            let bucket_sum = fwd.fresh_input
                .saturating_add(fwd.cache_write)
                .saturating_add(fwd.cache_read)
                .saturating_add(fwd.output)
                .saturating_add(fwd.unsplit_total);
            prop_assert_eq!(bucket_sum, fwd.reported_total);
        }
    }

    // ---------------- Group 5: admitted, asked, refers_elsewhere, Route::check, Ledger ----------------

    #[test]
    fn admitted_enforces_method_path_and_asked_agreement(
        provider in arb_provider(),
        method in prop_oneof![Just("POST".to_string()), Just("GET".to_string()), Just("DELETE".to_string()), "[A-Z]{1,8}"],
        path in prop_oneof![
            Just("/v1/messages".to_string()),
            Just("/v1/messages?beta=true".to_string()),
            Just("/v1/responses".to_string()),
            Just("/v1/chat/completions".to_string()),
            "/v1beta/models/[a-zA-Z0-9._-]{1,20}:(generateContent|streamGenerateContent|countTokens)(\\?alt=sse)?",
            ".{0,48}",
        ],
    ) {
        let body = json!({});
        if admitted(provider, &method, &path, &body).is_ok() {
            prop_assert_eq!(method, "POST");
            prop_assert!(path.bytes().all(|b| b.is_ascii_graphic()));
            prop_assert!(!path.contains('%'));
            prop_assert!(!path.contains(".."));
            prop_assert!(!path.contains("//"));
            prop_assert!(!path.contains('#'));
            if provider == Provider::Gemini {
                let (m, _) = asked(provider, &path, &body);
                let m = m.expect("admitted Gemini path must carry a model");
                prop_assert!(!m.is_empty() && !m.starts_with('.'));
                prop_assert!(m.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)));
            }
        }
    }

    #[test]
    fn admitted_always_rejects_uncounted_provider_features(
        provider in arb_provider(),
        variant in 0usize..6,
        extra_key in "[a-z_]{1,12}",
    ) {
        let (path, mut body) = match provider {
            Provider::Anthropic => ("/v1/messages", json!({"model": "claude-haiku-5-5", "max_tokens": 100})),
            Provider::Openai => ("/v1/responses", json!({"model": "gpt-5", "max_output_tokens": 100})),
            Provider::Gemini => ("/v1beta/models/gemini-4:generateContent", json!({})),
        };
        if !matches!(extra_key.as_str(), "mcp_servers" | "container" | "speed" | "tools" | "background" | "prompt" | "web_search_options" | "service_tier") {
            body[&extra_key] = json!("ok");
        }
        prop_assert!(admitted(provider, "POST", path, &body).is_ok());

        match provider {
            Provider::Anthropic => match variant % 4 {
                0 => body["mcp_servers"] = json!([]),
                1 => body["container"] = json!({}),
                2 => body["speed"] = json!("fast"),
                _ => body["tools"] = json!([{"type": "web_search_20260209"}]),
            },
            Provider::Openai => match variant % 5 {
                0 => body["background"] = json!(true),
                1 => body["prompt"] = json!({"id": "p"}),
                2 => body["web_search_options"] = json!({}),
                3 => body["service_tier"] = json!("priority"),
                _ => body["tools"] = json!([{"type": "code_interpreter"}]),
            },
            Provider::Gemini => match variant % 3 {
                0 => body["tools"] = json!([{"googleSearch": {}}]),
                1 => body["tools"] = json!([{"codeExecution": {}}]),
                _ => body["tools"] = json!([{"urlContext": {}}]),
            },
        }
        prop_assert!(admitted(provider, "POST", path, &body).is_err());
    }

    #[test]
    fn route_check_rejects_clear_remote_paths_userinfo_and_bad_headers(
        host in "[a-z0-9-]{1,12}\\.[a-z]{2,6}",
        port in prop::option::of(1u16..=65535u16),
        bad_header in "[a-z-]{1,16}",
    ) {
        let base = match port {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        let make = |upstream: String, header: String| Route {
            provider: Provider::Anthropic,
            upstream,
            secret: "claude".into(),
            header,
            scheme: "Bearer ".into(),
        };
        let https_url = format!("https://{base}");
        let http_url = format!("http://{base}");
        // Valid HTTPS route passes
        prop_assert!(make(https_url.clone(), "authorization".into()).check().is_ok());
        // Plain HTTP to remote host is always refused
        prop_assert!(make(http_url, "authorization".into()).check().is_err());
        // Path, query, fragment, userinfo, space are always refused
        for bad in [
            format!("https://{base}/v1"),
            format!("https://{base}?a=1"),
            format!("https://{base}#x"),
            format!("https://u@{base}"),
            format!("https://{base} x"),
        ] {
            prop_assert!(make(bad, "authorization".into()).check().is_err());
        }
        // Only the 3 allowed credential headers pass
        let header_allowed = matches!(bad_header.as_str(), "authorization" | "x-api-key" | "x-goog-api-key");
        prop_assert_eq!(make(https_url, bad_header).check().is_ok(), header_allowed);
    }

    #[test]
    fn refers_elsewhere_detects_nested_keys_and_rejects_clean_json(
        depth in 0usize..6,
        key_idx in 0usize..14,
        as_array in any::<bool>(),
    ) {
        const KEYS: [&str; 12] = [
            "thread", "previous_response_id", "conversation", "file_id",
            "fileUri", "file_uri", "fileData", "file_data",
            "cachedContent", "cached_content", "container", "mcp_servers",
        ];
        let mut clean = json!({"model": "claude-haiku-5-5", "messages": [{"role": "user", "content": "hi"}]});
        for _ in 0..depth {
            clean = if as_array { json!([clean]) } else { json!({"nested": clean}) };
        }
        prop_assert!(!refers_elsewhere(&clean));

        let mut leaf = Map::new();
        match key_idx {
            0..=11 => { leaf.insert(KEYS[key_idx].to_string(), json!("x")); }
            12 => { leaf.insert("type".to_string(), json!("url")); }
            _ => { leaf.insert("type".to_string(), json!("file")); }
        }
        let mut dirty = Value::Object(leaf);
        for _ in 0..depth {
            dirty = if as_array { json!([dirty]) } else { json!({"nested": dirty}) };
        }
        prop_assert!(refers_elsewhere(&dirty));
    }

    #[test]
    fn ledger_matches_reference_model_and_enforces_ceiling_and_reserve_invariants(
        ops in prop::collection::vec(arb_ledger_op(), 1..40),
    ) {
        let ledger = Ledger::default();
        let mut m_ceiling: Option<Ceiling> = None;
        let mut m_closed: u64 = 0;
        let mut m_open: HashMap<String, (u64, u64)> = HashMap::new();

        let totals = |closed: u64, open: &HashMap<String, (u64, u64)>| -> (u64, u64) {
            let spent = open.values().fold(closed, |a, &(s, _)| a.saturating_add(s));
            let held = open.values().fold(0u64, |a, &(_, h)| a.saturating_add(h));
            (spent, held)
        };

        for op in ops {
            match op {
                LedgerOp::Set(c, closed) => {
                    ledger.set(c, closed);
                    m_ceiling = c;
                    m_closed = closed;
                }
                LedgerOp::Reserve(s, amt) => {
                    let key = format!("s{s}");
                    let before_in_reserve = ledger.in_reserve();
                    let (sp, he) = totals(m_closed, &m_open);
                    let m_left = m_ceiling.map(|c| c.per_day.saturating_sub(sp.saturating_add(he)));
                    let want = !m_left.is_some_and(|l| amt > l);
                    let got = ledger.reserve(&key, amt);
                    prop_assert_eq!(got, want);
                    if want {
                        let e = m_open.entry(key).or_default();
                        e.1 = e.1.saturating_add(amt);
                    }
                    // Holding for a call in flight must never flip open sessions into reserve
                    prop_assert_eq!(ledger.in_reserve(), before_in_reserve);
                }
                LedgerOp::Settle(s, held, cost) => {
                    let key = format!("s{s}");
                    ledger.settle(&key, held, cost);
                    let e = m_open.entry(key).or_default();
                    e.1 = e.1.saturating_sub(held);
                    e.0 = e.0.saturating_add(cost);
                }
                LedgerOp::Close(s) => {
                    let key = format!("s{s}");
                    let got = ledger.close(&key);
                    let want = m_open.remove(&key).map_or(0, |(sp, _)| sp);
                    m_closed = m_closed.saturating_add(want);
                    prop_assert_eq!(got, want);
                }
            }
            let (sp, he) = totals(m_closed, &m_open);
            prop_assert_eq!(ledger.spent(), (sp, he));
            let m_left = m_ceiling.map(|c| c.per_day.saturating_sub(sp.saturating_add(he)));
            prop_assert_eq!(ledger.left(), m_left);
            let want_open = match (m_left, m_ceiling) {
                (Some(l), Some(c)) => l > c.reserve,
                _ => true,
            };
            prop_assert_eq!(ledger.open_to_new(), want_open);
            let want_in_res = m_ceiling.is_some_and(|c| c.per_day.saturating_sub(sp) <= c.reserve);
            prop_assert_eq!(ledger.in_reserve(), want_in_res);
        }
    }
}
