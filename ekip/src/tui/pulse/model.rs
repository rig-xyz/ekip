//! Pulse's reducers: pure functions of what was read, with bounded memory. Nothing here reads
//! the disk, the log or the clock; the caller hands in events, sessions and the time.
//!
//! What counts as a contact: an event written by an agent, in a space Pulse may show, that
//! mentions another agent. People, the node, self mentions, journals and the kernel's own
//! records never enter the graph. A mention is an observation that one agent addressed
//! another, not proof that it was delivered or read.
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

/// The one horizon every chart uses.
pub const HORIZON_MS: u64 = 15 * 60_000;
/// Directed mentions kept. Older ones are dropped in chunks and the history says it is trimmed.
pub const MAX_MENTIONS: usize = 20_000;
/// How many are dropped at once when the cap is passed, so trimming is not paid per event.
const TRIM_CHUNK: usize = 2_000;
/// Metadata rows kept for the Events timeline and the message chart.
pub const MAX_EVENTS: usize = 2_000;
/// Event ids remembered to drop duplicates.
const MAX_SEEN: usize = 50_000;
/// Live samples: one at most every `SAMPLE_EVERY_MS`, enough for the horizon.
pub const SAMPLE_EVERY_MS: u64 = 5_000;
const MAX_SAMPLES: usize = (HORIZON_MS / SAMPLE_EVERY_MS) as usize + 8;
/// Sessions kept for charts: open ones and those closed inside the horizon.
pub const MAX_SESSIONS: usize = 5_000;

/// Identities with a count, busiest first.
pub type Counted = Vec<(String, u64)>;
/// A directed route and how many mentions took it.
pub type Route = ((String, String), u64);

/// One event as Pulse keeps it: metadata only, never its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventMeta {
    pub id: String,
    pub at: u64,
    /// The space's id; `space_name` is how the terminal names it.
    pub space: String,
    pub space_name: String,
    pub by: String,
    /// The writer is an agent of this swarm.
    pub by_agent: bool,
    /// Matches the node’s automatic last-words notice to the spawner.
    pub notice: bool,
    /// Agents it mentions, in tag order, without the writer and without repeats.
    pub to: Vec<String>,
    /// Mentions of someone who is not an agent (a person, the node): counted, not graphed.
    pub other_mentions: usize,
    pub file: bool,
    pub tags: usize,
    pub refs: usize,
    pub stamp: String,
    pub tainted: bool,
}

/// One directed mention, with what the graph looked like right after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Obs {
    at: u64,
    space: String,
    from: String,
    to: String,
    tainted: bool,
    /// The first mention between these two, in either direction.
    first: bool,
    /// The first in this direction when the other already existed: the pair became two-way.
    closes_pair: bool,
    links_after: usize,
    mutual_after: usize,
}

/// A session as the charts need it. Usage is what the close record settled; an estimate is
/// never added to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMark {
    pub agent: String,
    pub opened: u64,
    pub closed: Option<u64>,
    pub how: Option<&'static str>,
    /// Tokens the harness reported at close, on the node's budget basis.
    pub settled: Option<u64>,
    /// A context-size estimate standing in for a count the harness did not report.
    pub estimated: u64,
    /// The close reported neither tokens nor context.
    pub unreported: bool,
    pub ctx_end: Option<u64>,
    pub ctx_window: Option<u64>,
    pub tools: Option<u64>,
}

/// What the live snapshot said at one moment: open sessions, never a close record.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    pub at: u64,
    pub open: usize,
    /// Highest context fill among open sessions that report one.
    pub ctx_max: Option<f64>,
    pub ctx_known: usize,
    pub tool_calls: u64,
    /// The provisional budget estimate of the open sessions: not settled usage.
    pub live_estimate: u64,
}

/// The graph's figures. `None` where the denominator is zero or the figure would be a guess.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub agents: usize,
    pub linked: usize,
    pub edges: usize,
    pub two_way: usize,
    pub directed: u64,
    pub centralization: Option<f64>,
    pub hub: Option<String>,
    pub hub_touching: u64,
    pub hub_share: Option<f64>,
    /// Connected pairs that do not have the hub as an endpoint, and how many of them keep a
    /// path once the hub is removed.
    pub paths: Option<(usize, usize)>,
    pub density: Option<f64>,
    pub avg_degree: Option<f64>,
    pub shape: &'static str,
    pub tainted: u64,
}

/// The reducer. Feed it with `ingest`, `set_agents`, `set_sessions` and `sample`; read with
/// `summary` and `series`.
#[derive(Default)]
pub struct Model {
    obs: VecDeque<Obs>,
    events: VecDeque<EventMeta>,
    seen: HashSet<String>,
    seen_order: VecDeque<String>,
    directed: HashMap<(String, String), u64>,
    sent: HashMap<String, u64>,
    recv: HashMap<String, u64>,
    contacts: HashMap<String, HashSet<String>>,
    /// When each writer last wrote, among the retained events.
    last_by: HashMap<String, u64>,
    agents: Vec<String>,
    pub sessions: Vec<SessionMark>,
    samples: VecDeque<Sample>,
    /// Current counters track every poll, even between history samples.
    current: Option<Sample>,
    /// Mentions dropped to keep memory bounded: the history no longer starts at the beginning.
    pub trimmed: bool,
    /// Event retention is shorter than contact retention.
    events_trimmed: bool,
    /// When the first retained observation or event happened.
    pub since: Option<u64>,
    /// When live sampling began: live charts know nothing before it.
    pub sampling_since: Option<u64>,
    summary: Option<Summary>,
    /// Routes sorted once per change, shared with every frame that draws them.
    routes: RefCell<Option<Rc<Vec<Route>>>>,
    /// Each agent's sessions, by position in `sessions`.
    by_agent: HashMap<String, Vec<usize>>,
    /// Observations were inserted out of time order since the last `settle`.
    unsettled: bool,
    /// Bumped on every change, so a cached rendering knows when to recompute.
    pub generation: u64,
    pub ingested: u64,
    pub duplicates: u64,
}

impl Model {
    /// The agents of the swarm Pulse may show. Mentions of anyone else are not edges.
    pub fn set_agents(&mut self, mut keys: Vec<String>) {
        keys.sort();
        keys.dedup();
        if keys != self.agents {
            self.agents = keys;
            // an agent no longer listed (undone) takes its contacts with it
            let gone = |k: &String| self.agents.binary_search(k).is_err();
            if self.obs.iter().any(|o| gone(&o.from) || gone(&o.to)) {
                let agents = std::mem::take(&mut self.agents);
                self.obs.retain(|o| agents.binary_search(&o.from).is_ok() && agents.binary_search(&o.to).is_ok());
                self.agents = agents;
                self.rebuild();
            }
            self.summary = None;
            self.routes.replace(None);
            self.generation += 1;
        }
    }

    pub fn agents(&self) -> &[String] {
        &self.agents
    }

    /// Take one event. A repeat of an id already taken changes nothing.
    pub fn ingest(&mut self, e: EventMeta) -> bool {
        if self.seen.contains(&e.id) {
            self.duplicates += 1;
            return false;
        }
        self.seen.insert(e.id.clone());
        self.seen_order.push_back(e.id.clone());
        while self.seen_order.len() > MAX_SEEN {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen.remove(&old);
            }
        }
        self.ingested += 1;
        // only an agent of this swarm mentioning another one is an edge
        if e.by_agent && !e.notice && self.agents.binary_search(&e.by).is_ok() {
            let targets: Vec<String> = e.to.iter().filter(|t| **t != e.by && self.agents.binary_search(t).is_ok()).cloned().collect();
            for to in targets {
                self.observe(e.at, &e.space, e.by.clone(), to, e.tainted);
            }
        }
        let last = self.last_by.entry(e.by.clone()).or_insert(e.at);
        *last = (*last).max(e.at);
        // kept in time order whatever order the spaces were read in, so the oldest go first
        let at = self.events.partition_point(|x| x.at <= e.at);
        self.events.insert(at, e);
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
            self.events_trimmed = true;
            self.trimmed = true;
        }
        self.since = self.events.front().map(|e| e.at).into_iter().chain(self.obs.front().map(|o| o.at)).min();
        if self.obs.len() > MAX_MENTIONS + TRIM_CHUNK {
            self.obs.drain(..TRIM_CHUNK);
            self.trimmed = true;
            self.rebuild();
        }
        self.summary = None;
        self.routes.replace(None);
        self.generation += 1;
        true
    }

    fn observe(&mut self, at: u64, space: &str, from: String, to: String, tainted: bool) {
        let back = self.directed.contains_key(&(to.clone(), from.clone()));
        let fwd = self.directed.entry((from.clone(), to.clone())).or_insert(0);
        let first = *fwd == 0 && !back;
        let closes_pair = *fwd == 0 && back;
        *fwd += 1;
        *self.sent.entry(from.clone()).or_default() += 1;
        *self.recv.entry(to.clone()).or_default() += 1;
        if first {
            self.contacts.entry(from.clone()).or_default().insert(to.clone());
            self.contacts.entry(to.clone()).or_default().insert(from.clone());
        }
        let (links_after, mutual_after) = match self.obs.back() {
            Some(last) => (last.links_after + first as usize, last.mutual_after + closes_pair as usize),
            None => (first as usize, closes_pair as usize),
        };
        let obs = Obs { at, space: space.to_string(), from, to, tainted, first, closes_pair, links_after, mutual_after };
        if self.obs.back().is_some_and(|last| last.at > at) {
            // read out of time order: the counts stand, the flags that depend on order are
            // worked out again once the batch is in (`settle`)
            let pos = self.obs.partition_point(|o| o.at <= at);
            self.obs.insert(pos, obs);
            self.unsettled = true;
        } else {
            self.obs.push_back(obs);
        }
    }

    /// After reading out of time order: work out again which mention was a first link, and
    /// the links to date after each.
    pub fn settle(&mut self) {
        if self.unsettled {
            self.unsettled = false;
            self.rebuild();
        }
    }

    /// Recompute everything from the retained observations: after trimming, or when a space
    /// can no longer be shown.
    fn rebuild(&mut self) {
        let obs: Vec<Obs> = self.obs.drain(..).collect();
        self.directed.clear();
        self.sent.clear();
        self.recv.clear();
        self.contacts.clear();
        for o in obs {
            self.observe(o.at, &o.space, o.from, o.to, o.tainted);
        }
        self.summary = None;
        self.routes.replace(None);
        self.generation += 1;
    }

    /// Spaces Pulse may show changed: whatever came from one it may no longer show is dropped.
    pub fn retain_spaces(&mut self, visible: &HashSet<String>) {
        let before = (self.obs.len(), self.events.len());
        self.obs.retain(|o| visible.contains(&o.space));
        self.events.retain(|e| visible.contains(&e.space));
        if (self.obs.len(), self.events.len()) != before {
            // ids of dropped events are forgotten too, so a grant given back reads them again
            let kept: HashSet<String> = self.events.iter().map(|e| e.id.clone()).collect();
            self.seen.retain(|id| kept.contains(id));
            self.seen_order.retain(|id| kept.contains(id));
            self.since = self.events.iter().map(|e| e.at).chain(self.obs.iter().map(|o| o.at)).min();
            self.last_by.clear();
            for e in &self.events {
                let last = self.last_by.entry(e.by.clone()).or_insert(e.at);
                *last = (*last).max(e.at);
            }
            self.rebuild();
        }
    }

    pub fn set_sessions(&mut self, sessions: Vec<SessionMark>) {
        if sessions != self.sessions {
            self.by_agent.clear();
            for (i, x) in sessions.iter().enumerate() {
                self.by_agent.entry(x.agent.clone()).or_default().push(i);
            }
            self.sessions = sessions;
            self.generation += 1;
        }
    }

    /// One live reading, kept at most every `SAMPLE_EVERY_MS`.
    pub fn sample(&mut self, s: Sample) {
        self.current = Some(s);
        if self.samples.back().is_some_and(|last| s.at < last.at + SAMPLE_EVERY_MS) {
            return;
        }
        self.sampling_since.get_or_insert(s.at);
        self.samples.push_back(s);
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.generation += 1;
    }

    pub fn events(&self) -> impl DoubleEndedIterator<Item = &EventMeta> + ExactSizeIterator {
        self.events.iter()
    }

    pub fn event(&self, id: &str) -> Option<&EventMeta> {
        self.events.iter().rev().find(|e| e.id == id)
    }

    /// The agent's latest sign of life: its last retained event, or a session opening or
    /// closing.
    pub fn last_seen(&self, key: &str) -> Option<u64> {
        let sessions = self.agent_sessions(key).map(|s| s.closed.unwrap_or(s.opened)).max();
        self.last_by.get(key).copied().max(sessions)
    }

    pub fn sent(&self, key: &str) -> u64 {
        self.sent.get(key).copied().unwrap_or(0)
    }

    pub fn received(&self, key: &str) -> u64 {
        self.recv.get(key).copied().unwrap_or(0)
    }

    pub fn contacts(&self, key: &str) -> usize {
        self.contacts.get(key).map_or(0, HashSet::len)
    }

    /// Directed routes, busiest first, then by name for a stable order.
    pub fn routes(&self) -> Rc<Vec<Route>> {
        if let Some(cached) = self.routes.borrow().as_ref() {
            return cached.clone();
        }
        let mut out: Vec<_> = self.directed.iter().map(|(k, v)| (k.clone(), *v)).collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let out = Rc::new(out);
        self.routes.replace(Some(out.clone()));
        out
    }

    /// One agent's sessions among those kept.
    pub fn agent_sessions<'a>(&'a self, key: &str) -> impl Iterator<Item = &'a SessionMark> + 'a {
        self.by_agent.get(key).into_iter().flatten().map(|i| &self.sessions[*i])
    }

    pub fn route(&self, from: &str, to: &str) -> u64 {
        self.directed.get(&(from.to_string(), to.to_string())).copied().unwrap_or(0)
    }

    /// When the mentions of a route happened, oldest first, from `since` on.
    pub fn route_times(&self, from: &str, to: &str, since: u64) -> Vec<u64> {
        let first = self.obs.partition_point(|o| o.at < since);
        self.obs.range(first..).filter(|o| o.from == from && o.to == to).map(|o| o.at).collect()
    }

    /// Every route's mention times from `since` on, in one pass: for drawing many routes.
    pub fn recent_ticks(&self, since: u64) -> HashMap<(&str, &str), Vec<u64>> {
        let first = self.obs.partition_point(|o| o.at < since);
        let mut out: HashMap<(&str, &str), Vec<u64>> = HashMap::new();
        for o in self.obs.range(first..) {
            out.entry((o.from.as_str(), o.to.as_str())).or_default().push(o.at);
        }
        out
    }

    /// Who an agent mentioned and who mentioned it, with counts, busiest first.
    pub fn neighbours(&self, key: &str) -> (Counted, Counted) {
        let mut to = Vec::new();
        let mut from = Vec::new();
        for ((a, b), n) in &self.directed {
            if a == key {
                to.push((b.clone(), *n));
            }
            if b == key {
                from.push((a.clone(), *n));
            }
        }
        to.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        from.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        (to, from)
    }

    /// The graph's figures, computed once per change.
    pub fn summary(&mut self) -> &Summary {
        if self.summary.is_none() {
            self.summary = Some(summarize(&self.agents, &self.directed, &self.contacts, self.obs.iter().filter(|o| o.tainted).count() as u64));
        }
        self.summary.as_ref().expect("just set")
    }

    /// Every chart's columns over the horizon ending at `now`, `columns` wide.
    pub fn series(&mut self, now: u64, columns: usize) -> Series {
        self.settle();
        series(self, now, columns.max(1))
    }

    pub fn latest_sample(&self) -> Option<&Sample> {
        self.current.as_ref()
    }
}

fn summarize(agents: &[String], directed: &HashMap<(String, String), u64>, contacts: &HashMap<String, HashSet<String>>, tainted: u64) -> Summary {
    let n = agents.len();
    let degree = |a: &str| contacts.get(a).map_or(0, HashSet::len);
    let linked = agents.iter().filter(|a| degree(a) > 0).count();
    let edges = contacts.values().map(HashSet::len).sum::<usize>() / 2;
    let two_way = directed.keys().filter(|(a, b)| a < b && directed.contains_key(&(b.clone(), a.clone()))).count();
    let total: u64 = directed.values().sum();
    let peak = agents.iter().map(|a| degree(a)).max().unwrap_or(0);
    let centralization = (n >= 3 && edges > 0).then(|| agents.iter().map(|a| (peak - degree(a)) as f64).sum::<f64>() / ((n - 1) * (n - 2)) as f64);
    let mut touching: BTreeMap<&str, u64> = BTreeMap::new();
    for ((a, b), c) in directed {
        *touching.entry(a).or_default() += c;
        *touching.entry(b).or_default() += c;
    }
    // ties go to the first key, so the hub does not flicker between equals
    let hub = touching.iter().fold(None::<(&str, u64)>, |best, (k, v)| match best {
        Some((_, bv)) if bv >= *v => best,
        _ => Some((k, *v)),
    });
    let paths = hub.map(|(h, _)| peer_paths(contacts, h)).filter(|(before, _)| *before > 0);
    Summary {
        agents: n,
        linked,
        edges,
        two_way,
        directed: total,
        centralization,
        hub: hub.map(|(h, _)| h.to_string()),
        hub_touching: hub.map_or(0, |(_, v)| v),
        hub_share: hub.filter(|_| total > 0).map(|(_, v)| v as f64 / total as f64),
        paths,
        density: (n >= 2).then(|| 2.0 * edges as f64 / (n * (n - 1)) as f64),
        avg_degree: (n > 0).then_some(2.0 * edges as f64 / n as f64),
        shape: shape(contacts),
        tainted,
    }
}

/// Connected pairs that do not have `hub` as an endpoint, and how many of them stay connected
/// once `hub` is removed. Counted by component sizes, never by enumerating paths.
pub fn peer_paths(contacts: &HashMap<String, HashSet<String>>, hub: &str) -> (usize, usize) {
    let pairs = |drop: bool| {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut total = 0usize;
        let mut nodes: Vec<&str> = contacts.keys().map(String::as_str).collect();
        nodes.sort_unstable();
        for start in nodes {
            if seen.contains(start) || (drop && start == hub) {
                continue;
            }
            let mut queue = vec![start];
            seen.insert(start);
            let mut i = 0;
            while i < queue.len() {
                let u = queue[i];
                i += 1;
                for v in contacts.get(u).into_iter().flatten() {
                    if !seen.contains(v.as_str()) && !(drop && v == hub) {
                        seen.insert(v);
                        queue.push(v);
                    }
                }
            }
            let size = queue.len() - (!drop && queue.contains(&hub)) as usize;
            total += size * size.saturating_sub(1) / 2;
        }
        total
    };
    (pairs(false), pairs(true))
}

/// A one-word reading of the undirected graph, ignoring agents with no contact.
pub fn shape(contacts: &HashMap<String, HashSet<String>>) -> &'static str {
    let nodes: Vec<&String> = contacts.iter().filter(|(_, v)| !v.is_empty()).map(|(k, _)| k).collect();
    let n = nodes.len();
    if n < 2 {
        return "No links";
    }
    if n == 2 {
        return "Pair";
    }
    let ds: Vec<usize> = nodes.iter().map(|k| contacts[*k].len()).collect();
    let (min, max, sum) = (*ds.iter().min().unwrap_or(&0), *ds.iter().max().unwrap_or(&0), ds.iter().sum::<usize>());
    if min == n - 1 {
        return "Mesh";
    }
    if max == n - 1 && sum == 2 * (n - 1) {
        return "Star";
    }
    let mut seen: HashSet<&str> = HashSet::from([nodes[0].as_str()]);
    let mut queue = vec![nodes[0].as_str()];
    let mut i = 0;
    while i < queue.len() {
        for v in &contacts[queue[i]] {
            if seen.insert(v) {
                queue.push(v);
            }
        }
        i += 1;
    }
    if seen.len() < n {
        return "Groups";
    }
    if max == 2 {
        return if min == 2 { "Ring" } else { "Chain" };
    }
    "Mixed"
}

/// Columns of every chart over one horizon. `None` in an `Option` column: nothing known there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Series {
    pub columns: usize,
    pub start: u64,
    pub end: u64,
    /// Posts per column, and those of them in `#main`.
    pub messages: Vec<u64>,
    pub messages_missing: Vec<bool>,
    pub partial_minute: bool,
    pub messages_main: Vec<u64>,
    pub mentions: Vec<u64>,
    pub first_links: Vec<u64>,
    pub involved: Vec<u64>,
    pub links: Vec<u64>,
    pub mutual: Vec<u64>,
    /// Mean open sessions over the column, from session records.
    pub open: Vec<f64>,
    pub settled: Vec<u64>,
    pub estimated: Vec<u64>,
    pub gaps: Vec<u64>,
    pub tools: Vec<u64>,
    pub tools_missing: Vec<u64>,
    /// Highest context fill at a close in the column, and closes there with none known.
    pub ctx_close: Vec<Option<f64>>,
    pub ctx_missing: Vec<u64>,
    /// Highest live context fill sampled in the column: `None` before sampling began.
    pub ctx_live: Vec<Option<f64>>,
    pub ended: Vec<u64>,
    pub failed: Vec<u64>,
    // trailing-minute rates and horizon totals, as the labels say them
    pub messages_minute: u64,
    pub main_minute: u64,
    pub mentions_minute: u64,
    pub first_minute: u64,
    pub involved_minute: u64,
    pub closes: u64,
    pub ctx_known: u64,
    pub ctx_hot: u64,
    pub ctx_p90: Option<f64>,
    pub settled_total: u64,
    pub estimated_total: u64,
    pub gaps_total: u64,
    pub tools_total: u64,
    pub tools_missing_total: u64,
    pub ended_total: u64,
    pub failed_total: u64,
    /// Share of occupied time with two or more sessions open.
    pub parallel: Option<f64>,
    pub peak_open: usize,
}

#[allow(clippy::needless_range_loop)]
fn series(m: &Model, now: u64, columns: usize) -> Series {
    let end = now;
    let start = now.saturating_sub(HORIZON_MS);
    let span = (end - start).max(1);
    let col = |t: u64| -> Option<usize> { (t >= start && t <= end).then(|| (((t - start) as u128 * columns as u128 / span as u128) as usize).min(columns - 1)) };
    let minute = now.saturating_sub(60_000);
    let mut s = Series { columns, start, end, ..Series::default() };
    for v in [&mut s.messages, &mut s.messages_main, &mut s.mentions, &mut s.first_links, &mut s.involved, &mut s.links, &mut s.mutual, &mut s.settled, &mut s.estimated, &mut s.gaps, &mut s.tools, &mut s.tools_missing, &mut s.ctx_missing, &mut s.ended, &mut s.failed] {
        *v = vec![0; columns];
    }
    s.open = vec![0.0; columns];
    s.ctx_close = vec![None; columns];
    s.ctx_live = vec![None; columns];

    // The first retained timestamp may share a bucket with discarded
    // messages. Mark empty buckets through that point as unknown.
    let floor = m.events.front().map(|e| e.at).unwrap_or(end);
    s.messages_missing = (0..columns).map(|i| {
        m.events_trimmed && start + (i as u128 * span as u128 / columns as u128) as u64 <= floor
    }).collect();
    s.partial_minute = m.events_trimmed && minute <= floor;

    for e in m.events.iter().rev() {
        if e.at < start {
            break;
        }
        if let Some(i) = col(e.at) {
            s.messages[i] += 1;
            if e.space_name == "main" {
                s.messages_main[i] += 1;
            }
        }
        if e.at >= minute {
            s.messages_minute += 1;
            s.main_minute += (e.space_name == "main") as u64;
        }
    }

    // cumulative links before the window, then step through it
    let mut involved: Vec<HashSet<&str>> = vec![HashSet::new(); columns];
    let mut minute_agents: HashSet<&str> = HashSet::new();
    // the same columns as every other series: `col` places each mention
    let first_inside = m.obs.partition_point(|o| o.at < start);
    let (mut links, mut mutual) = first_inside.checked_sub(1).map_or((0, 0), |i| (m.obs[i].links_after, m.obs[i].mutual_after));
    let mut at_end: Vec<Option<(usize, usize)>> = vec![None; columns];
    for o in m.obs.range(first_inside..).take_while(|o| o.at <= end) {
        let Some(i) = col(o.at) else { continue };
        s.mentions[i] += 1;
        s.first_links[i] += o.first as u64;
        involved[i].insert(&o.from);
        involved[i].insert(&o.to);
        at_end[i] = Some((o.links_after, o.mutual_after));
        if o.at >= minute {
            s.mentions_minute += 1;
            s.first_minute += o.first as u64;
            minute_agents.insert(&o.from);
            minute_agents.insert(&o.to);
        }
    }
    for i in 0..columns {
        if let Some((l, m)) = at_end[i] {
            (links, mutual) = (l, m);
        }
        s.involved[i] = involved[i].len() as u64;
        s.links[i] = links as u64;
        s.mutual[i] = mutual as u64;
    }
    s.involved_minute = minute_agents.len() as u64;

    // sessions: occupancy integrated per column, and what each close settled
    let mut ctx_closes = Vec::new();
    let mut edges: Vec<(u64, i64)> = Vec::new();
    for x in &m.sessions {
        let close = x.closed.unwrap_or(end).min(end);
        if close < start || x.opened > end {
            continue;
        }
        let lo = x.opened.max(start);
        edges.push((lo, 1));
        edges.push((close, -1));
        let (first, last) = (col(lo).unwrap_or(0), col(close).unwrap_or(columns - 1));
        for i in first..=last {
            let l = start + (span as u128 * i as u128 / columns as u128) as u64;
            let r = start + (span as u128 * (i as u128 + 1) / columns as u128) as u64;
            let overlap = close.min(r).saturating_sub(lo.max(l));
            if overlap > 0 && r > l {
                s.open[i] += overlap as f64 / (r - l) as f64;
            }
        }
        let Some(closed) = x.closed else { continue };
        let Some(i) = col(closed) else { continue };
        s.closes += 1;
        match x.how {
            Some("ended") | None => {
                s.ended[i] += 1;
                s.ended_total += 1;
            }
            Some(_) => {
                s.failed[i] += 1;
                s.failed_total += 1;
            }
        }
        if let Some(t) = x.settled {
            s.settled[i] += t;
            s.settled_total += t;
        }
        s.estimated[i] += x.estimated;
        s.estimated_total += x.estimated;
        if x.unreported {
            s.gaps[i] += 1;
            s.gaps_total += 1;
        }
        match x.tools {
            Some(t) => {
                s.tools[i] += t;
                s.tools_total += t;
            }
            None => {
                s.tools_missing[i] += 1;
                s.tools_missing_total += 1;
            }
        }
        match (x.ctx_end, x.ctx_window) {
            (Some(used), Some(window)) if window > 0 => {
                let f = (used as f64 / window as f64).min(1.0);
                s.ctx_close[i] = Some(s.ctx_close[i].map_or(f, |v: f64| v.max(f)));
                ctx_closes.push(f);
                s.ctx_known += 1;
                s.ctx_hot += (f >= 0.8) as u64;
            }
            _ => s.ctx_missing[i] += 1,
        }
    }
    ctx_closes.sort_by(|a, b| a.total_cmp(b));
    s.ctx_p90 = (!ctx_closes.is_empty()).then(|| ctx_closes[((ctx_closes.len() as f64 * 0.9).ceil() as usize).saturating_sub(1).min(ctx_closes.len() - 1)]);
    // overlap: time with one or more open, and with two or more
    edges.sort();
    let (mut count, mut last, mut occupied, mut parallel) = (0i64, start, 0u64, 0u64);
    for (t, d) in edges {
        if count >= 1 {
            occupied += t.saturating_sub(last);
        }
        if count >= 2 {
            parallel += t.saturating_sub(last);
        }
        count += d;
        s.peak_open = s.peak_open.max(count.max(0) as usize);
        last = t;
    }
    s.parallel = (occupied > 0).then_some(parallel as f64 / occupied as f64);

    for x in m.samples.iter().filter(|x| x.at >= start) {
        if let (Some(i), Some(f)) = (col(x.at), x.ctx_max) {
            s.ctx_live[i] = Some(s.ctx_live[i].map_or(f, |v: f64| v.max(f)));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: &str) -> String {
        format!("{n:0>8}")
    }

    fn post(id: &str, at: u64, by: &str, to: &[&str]) -> EventMeta {
        EventMeta {
            id: id.into(),
            at,
            space: "s1".into(),
            space_name: "work".into(),
            by: key(by),
            notice: false,
            by_agent: !by.starts_with('p'),
            to: to.iter().map(|t| key(t)).collect(),
            other_mentions: 0,
            file: false,
            tags: to.len(),
            refs: 0,
            stamp: String::new(),
            tainted: false,
        }
    }

    fn model(agents: &[&str]) -> Model {
        let mut m = Model::default();
        m.set_agents(agents.iter().map(|a| key(a)).collect());
        m
    }

    #[test]
    fn a_star_is_fully_central_and_its_hub_carries_every_path() {
        let mut m = model(&["h", "a", "b", "c", "d"]);
        for (i, leaf) in ["a", "b", "c", "d"].iter().enumerate() {
            m.ingest(post(&format!("e{i}"), 1_000 + i as u64, leaf, &["h"]));
        }
        let s = m.summary().clone();
        assert_eq!((s.agents, s.linked, s.edges, s.two_way), (5, 5, 4, 0));
        assert_eq!(s.centralization, Some(1.0));
        assert_eq!(s.hub.as_deref(), Some(key("h").as_str()));
        assert_eq!(s.hub_share, Some(1.0));
        // six leaf pairs are connected only through the hub: none keep a path without it
        assert_eq!(s.paths, Some((6, 0)));
        assert_eq!(s.shape, "Star");
    }

    #[test]
    fn a_cross_link_keeps_a_pair_connected_without_the_hub() {
        let mut m = model(&["h", "a", "b", "c"]);
        m.ingest(post("1", 1, "a", &["h"]));
        m.ingest(post("2", 2, "b", &["h"]));
        m.ingest(post("3", 3, "c", &["h"]));
        m.ingest(post("4", 4, "a", &["b"]));
        let s = m.summary().clone();
        assert_eq!(s.edges, 4);
        assert_eq!(s.paths, Some((3, 1)));
        // degrees 3,2,2,1 with N=4: gaps 0+1+1+2 over (3*2)
        assert_eq!(s.centralization, Some(4.0 / 6.0));
        assert_eq!(s.shape, "Mixed");
    }

    #[test]
    fn a_reply_makes_a_pair_two_way_and_is_not_a_new_link() {
        let mut m = model(&["a", "b"]);
        m.ingest(post("1", 1, "a", &["b"]));
        m.ingest(post("2", 2, "b", &["a"]));
        m.ingest(post("3", 3, "b", &["a"]));
        let s = m.summary().clone();
        assert_eq!((s.edges, s.two_way, s.directed), (1, 1, 3));
        // two agents: no centralization, and no pair is left once one is the hub
        assert_eq!((s.centralization, s.paths), (None, None));
        let series = m.series(10_000, 4);
        assert_eq!(series.links.last(), Some(&1));
        assert_eq!(series.mutual.last(), Some(&1));
        assert_eq!(series.first_links.iter().sum::<u64>(), 1);
        assert_eq!(series.mentions.iter().sum::<u64>(), 3);
    }

    #[test]
    fn duplicates_self_mentions_people_and_strangers_do_not_inflate_the_graph() {
        let mut m = model(&["a", "b"]);
        assert!(m.ingest(post("1", 1, "a", &["b"])));
        assert!(!m.ingest(post("1", 1, "a", &["b"])), "the same event twice");
        m.ingest(post("2", 2, "a", &["a"]));
        m.ingest(post("3", 3, "person", &["a", "b"]));
        m.ingest(post("4", 4, "a", &["zz"]));
        let s = m.summary().clone();
        assert_eq!((s.edges, s.directed), (1, 1));
        assert_eq!(m.duplicates, 1);
        assert_eq!(m.events().count(), 4, "every distinct event is still on the timeline");
    }

    #[test]
    fn zero_traffic_gives_no_ratio_and_no_hub() {
        let mut m = model(&["a", "b", "c"]);
        let s = m.summary().clone();
        assert_eq!((s.linked, s.edges, s.hub.clone(), s.hub_share, s.paths, s.centralization), (0, 0, None, None, None, None));
        assert_eq!(s.shape, "No links");
        let series = m.series(HORIZON_MS, 10);
        assert!(series.mentions.iter().all(|v| *v == 0));
        assert_eq!(series.parallel, None);
        assert_eq!(series.ctx_p90, None);
        assert!(series.ctx_live.iter().all(Option::is_none), "no sample is not a zero");
    }

    #[test]
    fn live_values_refresh_between_history_samples() {
        let mut m = Model::default();
        m.sample(Sample { at: 10_000, ..Default::default() });
        m.sample(Sample { at: 10_001, open: 1, tool_calls: 2, ..Default::default() });
        assert_eq!(m.samples.len(), 1);
        assert_eq!(m.latest_sample().unwrap().open, 1);
        assert_eq!(m.latest_sample().unwrap().tool_calls, 2);
    }

    #[test]
    fn samples_and_closes_outside_the_horizon_expire() {
        let mut m = model(&["a"]);
        let now = 10 * HORIZON_MS;
        m.sample(Sample { at: now - HORIZON_MS - 1, open: 1, ctx_max: Some(0.9), ..Sample::default() });
        m.sample(Sample { at: now - 1_000, open: 1, ctx_max: Some(0.4), ..Sample::default() });
        m.set_sessions(vec![
            SessionMark { agent: key("a"), opened: now - 2 * HORIZON_MS, closed: Some(now - HORIZON_MS - 5), how: Some("ended"), settled: Some(500), ..SessionMark::default() },
            SessionMark { agent: key("a"), opened: now - 60_000, closed: Some(now - 30_000), how: Some("failed"), settled: None, unreported: true, ..SessionMark::default() },
        ]);
        let s = m.series(now, 15);
        assert_eq!(s.settled_total, 0, "the old close is past the horizon");
        assert_eq!((s.gaps_total, s.failed_total, s.closes), (1, 1, 1));
        assert_eq!(s.ctx_live.iter().flatten().copied().collect::<Vec<_>>(), vec![0.4]);
        assert_eq!(s.ctx_missing.iter().sum::<u64>(), 1, "a close without context is missing, not zero");
    }

    #[test]
    fn overlap_counts_time_with_two_sessions_open() {
        let mut m = model(&["a", "b"]);
        let now = HORIZON_MS * 2;
        m.set_sessions(vec![
            SessionMark { agent: key("a"), opened: now - 100_000, closed: Some(now - 50_000), ..SessionMark::default() },
            SessionMark { agent: key("b"), opened: now - 75_000, closed: None, ..SessionMark::default() },
        ]);
        let s = m.series(now, 30);
        // occupied 100s, two open for 25s
        assert_eq!(s.parallel, Some(0.25));
        assert_eq!(s.peak_open, 2);
    }

    #[test]
    fn spaces_read_out_of_time_order_still_chart_and_trim_by_time() {
        let now = 10 * HORIZON_MS;
        let mut m = model(&["a", "b", "c"]);
        for i in 0..5 {
            m.ingest(post(&format!("w{i}"), now - 10_000 + i, "a", &["b"]));
        }
        // an older space's backlog arrives after the recent posts
        m.ingest(post("old", 1_000, "c", &["b"]));
        let s = m.series(now, 10);
        assert_eq!(s.messages.iter().sum::<u64>(), 5, "recent posts stay on the chart");
        assert_eq!(s.mentions.iter().sum::<u64>(), 5);
        // the old mention made the first link; the recent ones are repeats of another pair's first
        assert_eq!(s.first_links.iter().sum::<u64>(), 1);
        assert_eq!(s.links.last(), Some(&2));
        assert_eq!(m.since, Some(1_000));
        assert!(!s.messages_missing.iter().any(|missing| *missing));
        for i in 0..MAX_EVENTS as u64 {
            m.ingest(post(&format!("n{i}"), now - 5_000, "a", &[]));
        }
        let after = m.series(now, 10);
        assert!(after.messages_missing[0]);
        assert!(after.partial_minute);
        assert!(!m.series(now + HORIZON_MS, 10).partial_minute);
        assert!(m.events().all(|e| e.id != "old"), "the oldest is trimmed first, whatever order it came in");
    }

    #[test]
    fn an_agent_no_longer_listed_takes_its_contacts_with_it() {
        let mut m = model(&["a", "b", "c"]);
        m.ingest(post("1", 1, "a", &["b"]));
        m.ingest(post("2", 2, "c", &["b"]));
        assert_eq!(m.summary().edges, 2);
        m.set_agents(vec![key("a"), key("b")]);
        let s = m.summary().clone();
        assert_eq!((s.agents, s.edges, s.linked, s.directed), (2, 1, 2, 1));
    }

    #[test]
    fn losing_a_space_drops_what_came_from_it() {
        let mut m = model(&["a", "b", "c"]);
        m.ingest(post("1", 1, "a", &["b"]));
        let mut other = post("2", 2, "b", &["c"]);
        other.space = "s2".into();
        m.ingest(other.clone());
        assert_eq!(m.summary().edges, 2);
        m.retain_spaces(&HashSet::from(["s1".to_string()]));
        assert_eq!(m.summary().edges, 1);
        assert_eq!(m.events().count(), 1);
        // given back, the event is read again rather than dropped as a duplicate
        assert!(m.ingest(other));
        assert_eq!(m.summary().edges, 2);
    }

    #[test]
    fn a_large_stream_stays_bounded_and_is_marked_trimmed() {
        let names: Vec<String> = (0..40).map(|i| format!("{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut m = model(&refs);
        let started = std::time::Instant::now();
        for i in 0..60_000u64 {
            let from = &names[(i % 40) as usize];
            let to = &names[((i * 7 + 3) % 40) as usize];
            m.ingest(post(&format!("e{i}"), i * 10, from, &[to]));
            if i % 1_000 == 0 {
                let _ = m.summary();
            }
        }
        assert!(m.obs.len() <= MAX_MENTIONS + TRIM_CHUNK);
        assert!(m.events().count() <= MAX_EVENTS);
        assert!(m.trimmed);
        let _ = m.series(600_000, 90);
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());
    }

    #[test]
    fn an_older_space_cannot_hide_recent_traffic_or_create_a_new_link() {
        let mut m = model(&["a", "b"]);
        let now = 2 * HORIZON_MS;
        m.ingest(post("reply", now - 1000, "a", &["b"]));
        let mut older = post("request", now - HORIZON_MS - 100, "b", &["a"]);
        older.space = "s2".into();
        m.ingest(older);
        let chart = m.series(now, 15);
        assert_eq!((chart.messages_minute, chart.first_minute, chart.links[0], chart.mutual[14]), (1,0,1,1));
    }
    #[test]
    fn posts_in_two_spaces_land_in_their_own_time_bins() {
        let mut m = model(&["a", "b"]);
        let now = 2 * HORIZON_MS;
        m.ingest(post("reply", now - 1000, "a", &["b"]));
        let mut older = post("request", now - HORIZON_MS + 100, "b", &["a"]);
        older.space = "s2".into();
        m.ingest(older);
        let chart = m.series(now, 15);
        assert_eq!((chart.mentions[0], chart.mentions[14], chart.first_links[0], chart.mutual[14]), (1,1,1,1));
    }
}
