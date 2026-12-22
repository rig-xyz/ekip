//! What a model call costs, and what a day may spend: pure pieces, no clock, no file and no
//! socket. The model proxy (`model.rs`) reads a request and a response through these, and the
//! node keeps one `Ledger` for the swarm's day.
//!
//! Money is counted in millionths of a dollar at list price, as whole numbers: the format has
//! no fractions. A price is in millionths of a dollar per million tokens.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// The largest number a record holds.
const MAX: u64 = crate::event::MAX_SAFE;
/// What a call that names no limit on its output is taken to produce at most, for its
/// reservation: the largest output any listed model gives.
pub const OUTPUT_UNNAMED: u64 = 128_000;

/// What the swarm may spend in a day. The record of the same name in the kernel's space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Ceiling {
    /// Millionths of a dollar.
    pub per_day: u64,
    /// Minutes after midnight UTC at which a day starts.
    pub day_starts: u64,
    /// No new session opens once less than this is left of the day.
    pub reserve: u64,
}

impl Ceiling {
    pub fn well_formed(&self) -> bool {
        self.per_day <= MAX && self.reserve <= self.per_day && self.day_starts < 24 * 60
    }
    /// The moment the day that holds `now` started, in wall milliseconds.
    pub fn day_start(&self, now: u64) -> u64 {
        let shift = self.day_starts * 60_000;
        // before the first start the day is the first one, cut short: it begins at the epoch
        let Some(shifted) = now.checked_sub(shift) else { return 0 };
        shifted - shifted % DAY_MS + shift
    }
    /// The day that holds `now`, and the one after it.
    pub fn day(&self, now: u64) -> (u64, u64) {
        let start = self.day_start(now);
        (start, start.saturating_add(DAY_MS))
    }
}

/// Who answers a model call, by the shape of its requests and answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Anthropic,
    Openai,
    Gemini,
}

/// What a model charges, in millionths of a dollar per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Past this many tokens of input, every price is multiplied by `long_times`.
    #[serde(default)]
    pub long_above: Option<u64>,
    #[serde(default = "one")]
    pub long_times: u64,
}

fn one() -> u64 {
    1
}

const fn price(input: u64, output: u64, cache_read: u64) -> Price {
    // Step 6a: a cache write at the one-hour rate, twice input, the dearer of the two. Claude
    // Code asks for the one-hour cache; one of five minutes costs less, and the meter never
    // counts below what a call cost
    Price { input, output, cache_read, cache_write: 2 * input, long_above: None, long_times: 1 }
}

/// List prices known to this build, by the start of a model's name. Anthropic's, as its own
/// documentation gave them in November 2026. Other providers' models are priced by a person
/// in `prices.json` in the node's state folder, or at the most a listed model costs.
pub fn listed() -> Vec<(String, Price)> {
    let m = 1_000_000;
    let mut out = vec![
        ("claude-fable-5-2", price(8 * m, 40 * m, m / 5)),
        ("claude-mythos-5-2", price(8 * m, 40 * m, m / 5)),
        ("claude-fable-5", price(10 * m, 50 * m, m)),
        ("claude-mythos-5", price(10 * m, 50 * m, m)),
        ("claude-opus-5-5", price(4 * m, 20 * m, m / 5)),
        ("claude-opus", price(5 * m, 25 * m, m / 2)),
        ("claude-sonnet-5-5", price(2 * m, 10 * m, m / 10)),
        ("claude-sonnet-5", price(2 * m, 10 * m, m / 5)),
        ("claude-sonnet-4", price(3 * m, 15 * m, 3 * m / 10)),
        ("claude-haiku-4", price(m, 5 * m, m / 10)),
    ]
    .into_iter()
    .map(|(name, p)| (name.to_string(), p))
    .collect::<Vec<_>>();
    // Haiku 5.5: five times as much past 100,000 tokens of input
    out.push(("claude-haiku-5-5".to_string(), Price { long_above: Some(100_000), long_times: 5, ..price(m / 10, m / 2, m / 100) }));
    out
}

/// The prices a node meters by: the listed ones, and what a person wrote over them.
#[derive(Clone, Debug)]
pub struct Prices(Vec<(String, Price)>);

impl Default for Prices {
    fn default() -> Prices {
        Prices(listed())
    }
}

impl Prices {
    /// The listed prices with a person's own over them: a JSON object of a model's name, or
    /// the start of one, to a price.
    pub fn with(own: &BTreeMap<String, Price>) -> Prices {
        let mut all: Vec<(String, Price)> = listed().into_iter().filter(|(name, _)| !own.contains_key(name)).collect();
        all.extend(own.iter().map(|(n, p)| (n.clone(), *p)));
        Prices(all)
    }
    /// The price of a model: the entry whose name is the longest start of the model's name.
    /// None: the model is not priced.
    pub fn of(&self, model: &str) -> Option<Price> {
        self.0.iter().filter(|(name, _)| model.starts_with(name.as_str())).max_by_key(|(name, _)| name.len()).map(|(_, p)| *p)
    }
    /// The most any priced model costs, each part on its own: what an unpriced model is
    /// charged, so that not knowing a price never lets a call through cheaper.
    pub fn most(&self) -> Price {
        let mut most = Price { input: 0, output: 0, cache_read: 0, cache_write: 0, long_above: None, long_times: 1 };
        for (_, p) in &self.0 {
            // a call below the long threshold is charged once over, whatever long_times says
            let times = p.long_times.max(1);
            most.input = most.input.max(p.input.saturating_mul(times));
            most.output = most.output.max(p.output.saturating_mul(times));
            most.cache_read = most.cache_read.max(p.cache_read.saturating_mul(times));
            most.cache_write = most.cache_write.max(p.cache_write.saturating_mul(times));
        }
        most
    }
}

/// Tokens a call used, as the provider counted them. `input` is what was neither read from
/// nor written to a cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    pub fn cost(&self, p: &Price) -> u64 {
        let all_input = self.input.saturating_add(self.cache_read).saturating_add(self.cache_write);
        let times = if p.long_above.is_some_and(|above| all_input > above) { p.long_times } else { 1 };
        let parts = [(self.input, p.input), (self.output, p.output), (self.cache_read, p.cache_read), (self.cache_write, p.cache_write)];
        let sum: u128 = parts.iter().map(|(n, per)| (*n as u128 * *per as u128).saturating_mul(times as u128)).fold(0u128, u128::saturating_add);
        // whole millionths, rounded up: never cheaper than it was
        sum.div_ceil(1_000_000).min(MAX as u128) as u64
    }
}

/// The model a request names, and the most it can produce.
pub fn asked(provider: Provider, path: &str, body: &serde_json::Value) -> (Option<String>, Option<u64>) {
    match provider {
        Provider::Anthropic => (body["model"].as_str().map(String::from), body["max_tokens"].as_u64()),
        Provider::Openai => (body["model"].as_str().map(String::from), body["max_output_tokens"].as_u64().or(body["max_tokens"].as_u64())),
        // the model is in the path: /v1beta/models/<model>:streamGenerateContent
        Provider::Gemini => {
            let model = path.split("/models/").nth(1).map(|rest| rest.split([':', '?']).next().unwrap_or(rest).to_string());
            (model, body["generationConfig"]["maxOutputTokens"].as_u64())
        }
    }
}

/// The largest context a listed model takes: what a request that refers to what the provider
/// holds may read.
pub const CONTEXT_MAX: u64 = 1_000_000;

/// The most a request can cost, before it is sent, by nothing the body could understate:
/// every byte of it a token of input at the dearer of input and cache write, or a whole
/// context when it refers to what the provider holds (`refers`); and the most output a model
/// gives, whatever limit the body named, since a provider is not held to it here. Past the
/// long tier whenever the input could be.
pub fn worst(price: &Price, request_bytes: u64, output: Option<u64>, refers: bool) -> u64 {
    let output = output.unwrap_or(0).clamp(OUTPUT_UNNAMED, 1 << 20);
    let input = if refers { request_bytes.max(CONTEXT_MAX) } else { request_bytes };
    let dear = Price { input: price.input.max(price.cache_write), ..*price };
    Usage { input, output, cache_read: 0, cache_write: 0 }.cost(&dear)
}

/// Does a request read more than it carries: a conversation, a file, a cache or a page the
/// provider holds or fetches? Then its bytes say nothing of its input.
pub fn refers_elsewhere(v: &serde_json::Value) -> bool {
    const KEYS: [&str; 12] = ["thread", "previous_response_id", "conversation", "file_id", "fileUri", "file_uri", "fileData", "file_data", "cachedContent", "cached_content", "container", "mcp_servers"];
    match v {
        serde_json::Value::Object(m) => {
            KEYS.iter().any(|k| m.contains_key(*k)) || matches!(m.get("type").and_then(|t| t.as_str()), Some("url" | "file")) || m.values().any(refers_elsewhere)
        }
        serde_json::Value::Array(a) => a.iter().any(refers_elsewhere),
        _ => false,
    }
}

/// A price as dear as both, part by part.
pub fn dearer(a: &Price, b: &Price) -> Price {
    let long = |p: &Price| p.long_above.map(|_| p.long_times).unwrap_or(1);
    Price {
        input: a.input.max(b.input),
        output: a.output.max(b.output),
        cache_read: a.cache_read.max(b.cache_read),
        cache_write: a.cache_write.max(b.cache_write),
        long_above: match (a.long_above, b.long_above) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        },
        long_times: long(a).max(long(b)),
    }
}

/// Reads what a provider says a call used, from its answer as it passes: the lines of a stream
/// of server-sent events, or one JSON body. What it holds is bounded: a line longer than
/// `LINE_MAX` is skipped, and a body longer than `BODY_MAX` is not read.
pub struct Scan {
    refused: bool,
    provider: Provider,
    stream: bool,
    line: Vec<u8>,
    skipping: bool,
    body: Vec<u8>,
    usage: Usage,
    seen: bool,
    /// The model the answer says answered, cut at 128 bytes.
    model: Option<String>,
    /// The answer said it was over: its last event arrived (S4-F3). A stream cut before it is
    /// not read, whatever usage it gave on the way.
    complete: bool,
}

pub const LINE_MAX: usize = 1 << 20;
pub const BODY_MAX: usize = 4 << 20;

impl Scan {
    pub fn new(provider: Provider, content_type: &str) -> Scan {
        Scan { refused: false, provider, stream: content_type.contains("event-stream"), line: Vec::new(), skipping: false, body: Vec::new(), usage: Usage::default(), seen: false, model: None, complete: false }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if !self.stream {
            if self.body.len() + bytes.len() <= BODY_MAX {
                self.body.extend_from_slice(bytes);
            } else {
                self.skipping = true;
            }
            return;
        }
        for &b in bytes {
            if b == b'\n' {
                if !self.skipping {
                    let line = std::mem::take(&mut self.line);
                    self.event_line(&line);
                }
                self.line.clear();
                self.skipping = false;
            } else if !self.skipping {
                if self.line.len() >= LINE_MAX {
                    self.line.clear();
                    self.skipping = true;
                } else {
                    self.line.push(b);
                }
            }
        }
    }

    fn event_line(&mut self, line: &[u8]) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(data) = line.strip_prefix(b"data:") else { return };
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
            self.read(&v);
        }
    }

    fn read(&mut self, v: &serde_json::Value) {
        self.refused |= crate::recovery::refused(self.provider, v);
        let n = |v: &serde_json::Value| v.as_u64();
        let said = [&v["message"]["model"], &v["response"]["model"], &v["model"], &v["modelVersion"]].into_iter().find_map(|m| m.as_str());
        if let Some(model) = said {
            self.model = Some(model.chars().take(128).collect());
        }
        // the last event of an answer, by provider; a whole body that is not a stream is over
        // by being whole
        self.complete |= match self.provider {
            Provider::Anthropic => v["type"] == "message_stop" || (!self.stream && v["usage"].is_object()),
            Provider::Openai => v["type"] == "response.completed" || (!self.stream && v["usage"].is_object()),
            Provider::Gemini => v["candidates"].as_array().is_some_and(|c| c.iter().any(|c| c["finishReason"].is_string())) || (!self.stream && v["usageMetadata"].is_object()),
        };
        match self.provider {
            Provider::Anthropic => {
                // message_start carries the input; message_delta the output so far. A body
                // that is not a stream carries both at its top.
                let usage = if v["type"] == "message_start" { &v["message"]["usage"] } else { &v["usage"] };
                if usage.is_object() {
                    let counted = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"].iter().any(|k| n(&usage[*k]).is_some());
                    if let Some(i) = n(&usage["input_tokens"]) {
                        self.usage.input = i;
                    }
                    if let Some(i) = n(&usage["cache_read_input_tokens"]) {
                        self.usage.cache_read = i;
                    }
                    if let Some(i) = n(&usage["cache_creation_input_tokens"]) {
                        self.usage.cache_write = i;
                    }
                    if let Some(o) = n(&usage["output_tokens"]) {
                        self.usage.output = o;
                    }
                    self.seen |= counted;
                }
            }
            Provider::Openai => {
                let usage = if v["response"]["usage"].is_object() { &v["response"]["usage"] } else { &v["usage"] };
                if let (Some(input), Some(output)) = (n(&usage["input_tokens"]), n(&usage["output_tokens"])) {
                    let cached = n(&usage["input_tokens_details"]["cached_tokens"]).unwrap_or(0).min(input);
                    self.usage = Usage { input: input - cached, output, cache_read: cached, cache_write: 0 };
                    self.seen = true;
                }
            }
            Provider::Gemini => {
                // each chunk says the total so far; the last one counts
                let usage = &v["usageMetadata"];
                if let Some(prompt) = n(&usage["promptTokenCount"]) {
                    let cached = n(&usage["cachedContentTokenCount"]).unwrap_or(0).min(prompt);
                    let output = n(&usage["candidatesTokenCount"]).unwrap_or(0).saturating_add(n(&usage["thoughtsTokenCount"]).unwrap_or(0));
                    self.usage = Usage { input: prompt - cached, output, cache_read: cached, cache_write: 0 };
                    self.seen = true;
                }
            }
        }
    }

    /// What the answer said it used, if it said, and which model it said answered.
    pub fn finish(self) -> (Option<Usage>, Option<String>) {
        let (usage, model, _) = self.finish_with_signal();
        (usage, model)
    }

    pub(crate) fn finish_with_signal(mut self) -> (Option<Usage>, Option<String>, bool) {
        if self.stream {
            let line = std::mem::take(&mut self.line);
            if !self.skipping && !line.is_empty() {
                self.event_line(&line);
            }
        } else if !self.skipping {
            let body = std::mem::take(&mut self.body);
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                self.read(&v);
            } else {
                // a stream the provider sent with another content type
                self.stream = true;
                self.feed(&body);
                self.feed(b"\n");
            }
        }
        ((self.seen && self.complete).then_some(self.usage), self.model, self.refused)
    }
}

/// The swarm's day, as the node counts it: what sessions that are over spent today, by the
/// log, and what open sessions have spent and hold in reserve for calls in flight.
#[derive(Default)]
pub struct Ledger(Mutex<Book>);

#[derive(Default)]
struct Book {
    ceiling: Option<Ceiling>,
    closed: u64,
    open: HashMap<String, Open>,
}

impl Book {
    fn totals(&self) -> (u64, u64) {
        let spent = self.open.values().fold(self.closed, |sum, o| sum.saturating_add(o.spent));
        (spent, self.open.values().fold(0u64, |sum, o| sum.saturating_add(o.held)))
    }
    fn left(&self) -> Option<u64> {
        let c = self.ceiling?;
        let (spent, held) = self.totals();
        Some(c.per_day.saturating_sub(spent.saturating_add(held)))
    }
}

#[derive(Default, Clone, Copy)]
struct Open {
    spent: u64,
    held: u64,
}

impl Ledger {
    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
    /// What the log says: the ceiling, and what sessions that are over spent today.
    pub fn set(&self, ceiling: Option<Ceiling>, closed: u64) {
        let mut book = self.book();
        book.ceiling = ceiling;
        book.closed = closed;
    }
    pub fn ceiling(&self) -> Option<Ceiling> {
        self.book().ceiling
    }
    /// Spent today, and held for calls in flight.
    pub fn spent(&self) -> (u64, u64) {
        self.book().totals()
    }
    /// What is left today, past what is spent and held. None: there is no ceiling.
    pub fn left(&self) -> Option<u64> {
        self.book().left()
    }
    /// May a new session open? Not once what is left, counting what calls in flight hold, is
    /// under the reserve.
    pub fn open_to_new(&self) -> bool {
        let book = self.book();
        match (book.left(), book.ceiling) {
            (Some(left), Some(c)) => left > c.reserve || (c.reserve == 0 && left > 0),
            _ => true,
        }
    }
    /// Is what was spent into the reserve? Then open sessions wrap up: they write only their
    /// journals. Counted on what is spent and not on what is held, so that one large call in
    /// flight does not stop every other session from writing (review of step 4).
    pub fn in_reserve(&self) -> bool {
        let book = self.book();
        let Some(c) = book.ceiling else { return false };
        c.per_day.saturating_sub(book.totals().0) <= c.reserve
    }
    /// Hold `amount` for a call of a session, if it fits under the ceiling: read, checked and
    /// held under one lock, so that calls that arrive together cannot all see the same room
    /// (S4-F1).
    pub fn reserve(&self, wake: &str, amount: u64) -> bool {
        let mut book = self.book();
        if book.left().is_some_and(|left| amount > left) {
            return false;
        }
        let open = book.open.entry(wake.to_string()).or_default();
        open.held = open.held.saturating_add(amount);
        true
    }
    /// The call is over: what was held for it is released, and what it cost is spent.
    pub fn settle(&self, wake: &str, held: u64, cost: u64) {
        let mut book = self.book();
        let open = book.open.entry(wake.to_string()).or_default();
        open.held = open.held.saturating_sub(held);
        open.spent = open.spent.saturating_add(cost);
    }
    /// The session is over: what it spent counts with the closed ones until the log says so.
    pub fn close(&self, wake: &str) -> u64 {
        let mut book = self.book();
        let spent = book.open.remove(wake).map_or(0, |o| o.spent);
        book.closed = book.closed.saturating_add(spent);
        spent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_always_holds_the_moment_it_is_asked_for() {
        // every start minute near the edges and every moment around each start, near the epoch
        // and a few days on: the day that holds `now` starts at or before it and ends after it
        for day_starts in [0, 1, 59, 60, 360, 1380, 1439] {
            let c = Ceiling { per_day: 1, day_starts, reserve: 0 };
            let shift = day_starts * 60_000;
            let moments = (0..3).flat_map(|d| [0, 1, DAY_MS - 1, DAY_MS, DAY_MS + 1].map(|m| d * DAY_MS + m)).chain([shift.saturating_sub(1), shift, shift + 1]);
            for now in moments {
                let (start, end) = c.day(now);
                assert!(start <= now && now < end, "day_starts {day_starts}, now {now}: day {start}..{end}");
                assert_eq!(end - start, DAY_MS);
            }
        }
    }

    #[test]
    fn a_day_never_ends_before_it_starts_at_any_timestamp() {
        // every start of day, at and around the ends of the range, and at every day edge
        for day_starts in 0..24 * 60 {
            let c = Ceiling { per_day: 1, day_starts, reserve: 0 };
            for now in (0..3).flat_map(|i| [i, DAY_MS - 1 + i, u64::MAX - i, u64::MAX - DAY_MS + i]) {
                let (start, end) = c.day(now);
                assert!(start <= now.max(c.day_start(0)) && end >= start, "{day_starts} {now}");
                if end < u64::MAX {
                    assert_eq!(end - start, DAY_MS, "{day_starts} {now}");
                }
            }
        }
    }

    #[test]
    fn a_day_starts_where_the_ceiling_says() {
        let c = Ceiling { per_day: 1, day_starts: 6 * 60, reserve: 0 };
        let six = 6 * 3_600_000;
        assert_eq!(c.day_start(DAY_MS * 3 + six), DAY_MS * 3 + six);
        assert_eq!(c.day_start(DAY_MS * 3 + six - 1), DAY_MS * 2 + six);
        assert_eq!(c.day(DAY_MS * 3 + six + 5).1, DAY_MS * 4 + six);
        assert!(!Ceiling { per_day: 1, day_starts: 1440, reserve: 0 }.well_formed());
        assert!(!Ceiling { per_day: 1, day_starts: 0, reserve: 2 }.well_formed());
    }

    #[test]
    fn a_price_is_the_longest_name_that_starts_the_model_and_an_unknown_one_the_most() {
        let p = Prices::default();
        assert_eq!(p.of("claude-opus-5-5").unwrap().input, 4_000_000);
        assert_eq!(p.of("claude-opus-4-8").unwrap().input, 5_000_000);
        assert!(p.of("gpt-6.2-sol").is_none());
        assert_eq!(p.most().output, 50_000_000);
        let own = Prices::with(&BTreeMap::from([("gpt-6".to_string(), price(1, 2, 0))]));
        assert_eq!(own.of("gpt-6.2-sol").unwrap().output, 2);
    }

    #[test]
    fn cost_counts_cache_and_the_long_tier_and_rounds_up() {
        let haiku = Prices::default().of("claude-haiku-5-5").unwrap();
        // 1,000 in and 1,000 out: 0.1 + 0.5 = 0.6 dollars per million each... 600 millionths
        assert_eq!(Usage { input: 1_000, output: 1_000, ..Usage::default() }.cost(&haiku), 600);
        // past 100,000 in, five times as much
        let long = Usage { input: 100_001, output: 0, ..Usage::default() }.cost(&haiku);
        assert_eq!(long, (100_001u64 * 500_000).div_ceil(1_000_000));
        assert_eq!(Usage { input: 1, ..Usage::default() }.cost(&haiku), 1);
        let opus = Prices::default().of("claude-opus-5-5").unwrap();
        assert_eq!(Usage { cache_read: 1_000_000, cache_write: 1_000_000, ..Usage::default() }.cost(&opus), 200_000 + 8_000_000);
    }

    #[test]
    fn step_6a_a_cache_write_is_priced_at_the_one_hour_rate() {
        // the proxy's first live session: Claude Code writes the one-hour cache, twice input.
        // The harness said 0.002866 dollars; at the five-minute rate the meter said 0.00191
        let haiku = Prices::default().of("claude-haiku-5-5").unwrap();
        let seen = Usage { input: 4, output: 380, cache_read: 12_293, cache_write: 12_761 };
        assert_eq!(seen.cost(&haiku), 2_866);
        // and the reservation prices every byte at no less than that
        assert!(worst(&haiku, 12_761, Some(380), false) >= Usage { cache_write: 12_761, output: 380, ..Usage::default() }.cost(&haiku));
    }

    #[test]
    fn the_worst_case_is_never_under_what_a_call_can_cost() {
        let opus = Prices::default().of("claude-opus-5-5").unwrap();
        let w = worst(&opus, 10_000, Some(1_000), false);
        assert!(w >= Usage { input: 10_000, output: 1_000, ..Usage::default() }.cost(&opus));
        assert!(w >= Usage { cache_write: 10_000, output: 1_000, ..Usage::default() }.cost(&opus));
        assert_eq!(worst(&opus, 0, None, false), Usage { output: OUTPUT_UNNAMED, ..Usage::default() }.cost(&opus));
        assert_eq!(worst(&opus, 0, Some(1), false), worst(&opus, 0, None, false), "a limit the body names does not lower it");
        assert!(worst(&opus, 10, None, true) >= Usage { cache_write: CONTEXT_MAX, ..Usage::default() }.cost(&opus));
    }

    #[test]
    fn usage_is_read_from_each_providers_stream_and_body() {
        let mut s = Scan::new(Provider::Anthropic, "text/event-stream");
        s.feed(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":5,\"cache_creation_input_tokens\":2,\"output_tokens\":1}}}\n\n");
        s.feed(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\r\n");
        s.feed(b"data: {\"type\":\"message_stop\"}\n");
        assert_eq!(s.finish().0, Some(Usage { input: 10, output: 42, cache_read: 5, cache_write: 2 }));

        let mut s = Scan::new(Provider::Openai, "text/event-stream");
        s.feed(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":40},\"output_tokens\":7}}}\n");
        assert_eq!(s.finish().0, Some(Usage { input: 60, output: 7, cache_read: 40, cache_write: 0 }));

        let mut s = Scan::new(Provider::Gemini, "application/json");
        s.feed(br#"{"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3,"thoughtsTokenCount":2}}"#);
        assert_eq!(s.finish().0, Some(Usage { input: 9, output: 5, cache_read: 0, cache_write: 0 }));

        let mut s = Scan::new(Provider::Anthropic, "application/json");
        s.feed(b"not json");
        assert_eq!(s.finish().0, None);
    }

    #[test]
    fn gemini_output_usage_saturates_when_candidates_and_thoughts_overflow() {
        let mut s = Scan::new(Provider::Gemini, "application/json");
        let body = format!(
            r#"{{"usageMetadata":{{"promptTokenCount":1,"candidatesTokenCount":{},"thoughtsTokenCount":1}}}}"#,
            u64::MAX
        );
        s.feed(body.as_bytes());
        assert_eq!(s.finish().0.unwrap().output, u64::MAX);
    }

    #[test]
    fn a_stream_cut_before_its_last_event_is_not_read() {
        let mut s = Scan::new(Provider::Anthropic, "text/event-stream");
        s.feed(b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n");
        assert_eq!(s.finish().0, None);
        let mut s = Scan::new(Provider::Gemini, "text/event-stream");
        s.feed(b"data: {\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":3}}\n");
        assert_eq!(s.finish().0, None);
    }

    #[test]
    fn a_line_past_the_bound_is_skipped_and_reading_goes_on() {
        let mut s = Scan::new(Provider::Anthropic, "text/event-stream");
        s.feed(&vec![b'x'; LINE_MAX + 10]);
        s.feed(b"\ndata: {\"usage\":{\"output_tokens\":3}}\ndata: {\"type\":\"message_stop\"}\n");
        assert_eq!(s.finish().0.map(|u| u.output), Some(3));
    }

    #[test]
    fn the_ledger_refuses_past_the_ceiling_and_closes_new_sessions_at_the_reserve() {
        let l = Ledger::default();
        assert!(l.reserve("w", u64::MAX) && l.open_to_new());
        l.settle("w", u64::MAX, 0);
        l.set(Some(Ceiling { per_day: 100, day_starts: 0, reserve: 20 }), 50);
        assert!(l.reserve("w", 30));
        assert!(!l.reserve("w", 21), "50 spent and 30 held leave 20");
        assert!(!l.open_to_new(), "no new session while what is held leaves less than the reserve");
        assert!(!l.in_reserve(), "but open sessions go on writing: only 50 is spent");
        l.settle("w", 30, 10);
        assert_eq!(l.spent(), (60, 0));
        assert!(l.open_to_new());
        assert_eq!(l.close("w"), 10);
        assert_eq!(l.spent(), (60, 0));
    }
}
