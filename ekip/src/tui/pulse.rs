//! Pulse: one full-screen view of what the swarm is doing now, who is in contact, and what
//! evidence supports that picture. Ctrl+L enters it from chat and leaves it from anywhere.
//!
//! It reads only what the terminal's reader may read, in the spaces the chat lists (never the
//! kernel's records or an agent's journal), incrementally with a cursor per space. Drawing
//! reads nothing: it renders what `poll` reduced. Pulse never writes to the log.
pub(super) mod model;

use super::*;
use model::{EventMeta, Model, Sample, Series, HORIZON_MS};
use ratatui::buffer::Buffer;
use std::collections::BTreeMap;

/// Events read per poll, over all spaces: a long log is caught up over several polls.
const READ_PER_POLL: usize = 2_000;
const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dest {
    Agents,
    Topology,
    Events,
}

const DESTS: [(Dest, &str); 3] = [(Dest::Agents, "Agents"), (Dest::Topology, "Topology"), (Dest::Events, "Events")];

/// At most one transient surface, drawn in place of the table, never over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Surface {
    None,
    Detail,
    Help,
    /// Customize charts, with the slot being changed.
    Customize(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Chart {
    Sessions,
    Messages,
    Usage,
    ContextEnd,
    ContextNow,
    Tools,
    Ends,
    Mentions,
    Involved,
    Links,
}

const CHARTS: [Chart; 10] = [Chart::Sessions, Chart::Messages, Chart::Usage, Chart::ContextEnd, Chart::ContextNow, Chart::Tools, Chart::Ends, Chart::Mentions, Chart::Involved, Chart::Links];

impl Chart {
    fn name(self) -> &'static str {
        match self {
            Chart::Sessions => "Sessions",
            Chart::Messages => "Messages",
            Chart::Usage => "Settled usage",
            Chart::ContextEnd => "Context at close",
            Chart::ContextNow => "Context now",
            Chart::Tools => "Tools at close",
            Chart::Ends => "Session ends",
            Chart::Mentions => "Mentions",
            Chart::Involved => "Senders + recipients",
            Chart::Links => "Links to date",
        }
    }
}

/// What a key did to Pulse, for the chat around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Stay,
    Close,
    Quit,
}

#[derive(Default)]
struct Hits {
    nav: Vec<(Rect, Dest)>,
    rows: Vec<(Rect, String)>,
    back: Option<Rect>,
}

pub(super) struct PulseView {
    pub open: bool,
    pub dest: Dest,
    pub surface: Surface,
    sel_agent: Option<String>,
    sel_route: Option<(String, String)>,
    sel_event: Option<String>,
    agent_slots: [Chart; 6],
    topo_slots: [Chart; 3],
    pub model: Model,
    cursors: BTreeMap<String, kernel::kernel::HistoryPosition>,
    next_space: usize,
    visible: HashSet<String>,
    /// Spaces the reader was refused: what came from them was dropped.
    refused: usize,
    /// Older events are still being read.
    pub catching_up: bool,
    names: HashMap<String, String>,
    hits: Hits,
    cache: HashMap<usize, (u64, u64, Series)>,
    /// The clock the last poll ran at: drawing uses it, never the wall clock.
    now: u64,
}

impl Default for PulseView {
    fn default() -> Self {
        PulseView {
            open: false,
            dest: Dest::Agents,
            surface: Surface::None,
            sel_agent: None,
            sel_route: None,
            sel_event: None,
            agent_slots: [Chart::Sessions, Chart::Messages, Chart::Usage, Chart::ContextEnd, Chart::Tools, Chart::Ends],
            topo_slots: [Chart::Mentions, Chart::Involved, Chart::Links],
            model: Model::default(),
            cursors: BTreeMap::new(),
            next_space: 0,
            visible: HashSet::new(),
            refused: 0,
            catching_up: false,
            names: HashMap::new(),
            hits: Hits::default(),
            cache: HashMap::new(),
            now: 0,
        }
    }
}

/// An event as Pulse keeps it: who, where, when and whom it names. Never what it says.
pub(super) fn meta_of(f: &kernel::Found, space_name: &str, agents: &HashMap<&str, Option<&str>>) -> EventMeta {
    let e = &f.event;
    let mut to = Vec::new();
    let mut other = 0;
    for tag in e.tags.iter().filter(|t| kernel::lens::is_mention(t)) {
        let key = &tag[1..];
        if agents.contains_key(key) {
            if key != e.by && !to.iter().any(|t: &String| t == key) {
                to.push(key.to_string());
            }
        } else if key != e.by {
            other += 1;
        }
    }
    EventMeta {
        id: e.id.clone(),
        at: e.at.0,
        space: e.space.clone(),
        space_name: space_name.to_string(),
        by: e.by.clone(),
        by_agent: agents.contains_key(e.by.as_str()),
        // send_last_words signs as the agent. No distinct event type exists,
        // so match the fixed envelope and the one tag naming its spawner.
        notice: e.refs.is_empty() && e.tags.len() == 1
            && matches!(&e.body, kernel::Body::Text(s) if s.starts_with(prompt::LAST_WORDS))
            && agents.get(e.by.as_str()).copied().flatten().is_some_and(|parent| e.tags[0] == kernel::lens::mention(parent)),
        to,
        other_mentions: other,
        file: matches!(e.body, kernel::Body::Blob(_)),
        tags: e.tags.len(),
        refs: e.refs.len(),
        stamp: stamp_of(f.origin, f.tainted),
        tainted: f.tainted || f.origin == Origin::Outside,
    }
}

impl PulseView {
    pub(super) fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.surface = Surface::None;
        }
    }

    /// Read what is new in the spaces Pulse may show and reduce it, then the snapshot's
    /// sessions and live readings. Bounded per call.
    pub(super) fn poll(&mut self, reader: &kernel::Session, snap: &Snapshot, now: u64) {
        self.poll_with_budget(reader, snap, now, READ_PER_POLL);
    }

    fn poll_with_budget(&mut self, reader: &kernel::Session, snap: &Snapshot, now: u64, mut budget: usize) {
        self.now = now;
        let ctx: Vec<f64> = snap.live.iter().filter_map(|l| live_ctx(&l.progress)).collect();
        self.model.sample(Sample {
            at: now,
            open: snap.live.len(),
            ctx_max: ctx.iter().copied().reduce(f64::max),
            ctx_known: ctx.len(),
            tool_calls: snap.live.iter().map(|l| l.tool_calls).sum(),
            live_estimate: snap.live.iter().map(|l| l.budget_estimate.unwrap_or(0)).sum(),
        });
        if !self.open {
            return;
        }
        self.model.set_sessions(snap.pulse_sessions.clone());
        let agents: HashMap<_, _> = snap.threads.iter().map(|t| (t.key.as_str(), t.parent.as_deref())).collect();
        self.model.set_agents(agents.keys().map(|a| a.to_string()).collect());
        self.names = snap.threads.iter().map(|t| (t.key.clone(), t.label.clone())).collect();
        let listed: Vec<(&str, &str)> = snap.spaces.iter().filter(|s| !s.id.is_empty()).map(|s| (s.id.as_str(), s.name.as_str())).collect();
        let mut visible: HashSet<String> = HashSet::new();
        let mut catching_up = false;
        let mut refused = 0;
        let start = self.next_space;
        for offset in 0..listed.len() {
            let index = (start + offset) % listed.len();
            let (id, name) = listed[index];
            let empty = kernel::kernel::HistoryPosition::default();
            let cursor = self.cursors.get(id).unwrap_or(&empty);
            match reader.history_page(id, cursor, budget) {
                Ok(page) => {
                    visible.insert(id.to_string());
                    if page.reset {
                        // A single undo can reset several spaces. Keep pages
                        // already reloaded during this poll, including new grants.
                        let mut keep: HashSet<_> = self.visible.union(&visible).cloned().collect();
                        keep.remove(id);
                        self.model.retain_spaces(&keep);
                        self.cache.clear();
                    }
                    catching_up |= page.more;
                    if page.scanned == 0 {
                        if page.reset { self.cursors.remove(id); }
                        continue;
                    }
                    budget -= page.scanned;
                    if budget == 0 {
                        self.next_space = index + 1;
                    }
                    for f in &page.events {
                        self.model.ingest(meta_of(f, name, &agents));
                    }
                    self.cursors.insert(id.to_string(), page.position);
                }
                Err(_) => refused += 1,
            }
        }
        self.model.settle();
        if visible != self.visible {
            // a space it may no longer show: what came from it is dropped, its cursor too
            if self.visible.iter().any(|s| !visible.contains(s)) {
                self.model.retain_spaces(&visible);
                self.cursors.retain(|s, _| visible.contains(s));
                self.cache.clear();
            }
            self.visible = visible;
        }
        self.refused = refused;
        self.catching_up = catching_up;
    }

    fn name(&self, key: &str) -> String {
        self.names.get(key).cloned().unwrap_or_else(|| key.chars().take(8).collect())
    }

    fn series(&mut self, columns: usize) -> Series {
        let generation = self.model.generation;
        let second = self.now / 1000;
        if let Some((g, s, cached)) = self.cache.get(&columns) {
            if *g == generation && *s == second {
                return cached.clone();
            }
        }
        let s = self.model.series(self.now, columns);
        if self.cache.len() > 16 {
            self.cache.clear();
        }
        self.cache.insert(columns, (generation, second, s.clone()));
        s
    }

    // ------------------------------------------------------------------ keys and mouse

    /// A key while Pulse is open. Nothing here reaches the composer.
    pub(super) fn key(&mut self, key: KeyEvent, snap: &Snapshot) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            return match key.code {
                KeyCode::Char('c') | KeyCode::Char('q') => Action::Quit,
                KeyCode::Char('l') => {
                    self.open = false;
                    Action::Close
                }
                _ => Action::Stay,
            };
        }
        if let Surface::Customize(slot) = self.surface {
            let count = self.slots().len();
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('c') => self.surface = Surface::None,
                KeyCode::Up | KeyCode::Char('k') => self.surface = Surface::Customize(slot.saturating_sub(1)),
                KeyCode::Down | KeyCode::Char('j') => self.surface = Surface::Customize((slot + 1).min(count - 1)),
                KeyCode::Left | KeyCode::Char('h') => self.cycle_chart(slot, -1),
                KeyCode::Right | KeyCode::Char('l') => self.cycle_chart(slot, 1),
                _ => {}
            }
            return Action::Stay;
        }
        match key.code {
            KeyCode::Esc => {
                if self.surface != Surface::None {
                    self.surface = Surface::None;
                } else {
                    self.open = false;
                    return Action::Close;
                }
            }
            KeyCode::Char('1') => self.go(Dest::Agents),
            KeyCode::Char('2') => self.go(Dest::Topology),
            KeyCode::Char('3') => self.go(Dest::Events),
            KeyCode::Tab => self.go(match self.dest {
                Dest::Agents => Dest::Topology,
                Dest::Topology => Dest::Events,
                Dest::Events => Dest::Agents,
            }),
            KeyCode::BackTab => self.go(match self.dest {
                Dest::Agents => Dest::Events,
                Dest::Topology => Dest::Agents,
                Dest::Events => Dest::Topology,
            }),
            KeyCode::Up | KeyCode::Char('k') => self.step(snap, -1),
            KeyCode::Down | KeyCode::Char('j') => self.step(snap, 1),
            KeyCode::PageUp => self.step(snap, -10),
            KeyCode::PageDown => self.step(snap, 10),
            KeyCode::Home if self.dest == Dest::Events && self.surface != Surface::Detail => self.sel_event = None,
            KeyCode::Home => self.step(snap, isize::MIN / 2),
            KeyCode::End => self.step(snap, isize::MAX / 2),
            KeyCode::Enter => {
                self.surface = if self.surface == Surface::Detail { Surface::None } else { Surface::Detail };
            }
            KeyCode::Char('?') => {
                self.surface = if self.surface == Surface::Help { Surface::None } else { Surface::Help };
            }
            KeyCode::Char('c') if self.dest != Dest::Events => self.surface = Surface::Customize(0),
            _ => {}
        }
        Action::Stay
    }

    fn go(&mut self, dest: Dest) {
        if self.dest != dest {
            self.dest = dest;
            self.surface = Surface::None;
        }
    }

    fn slots(&self) -> &[Chart] {
        match self.dest {
            Dest::Topology => &self.topo_slots,
            _ => &self.agent_slots,
        }
    }

    fn cycle_chart(&mut self, slot: usize, delta: isize) {
        let slots: &mut [Chart] = match self.dest {
            Dest::Topology => &mut self.topo_slots,
            _ => &mut self.agent_slots,
        };
        let Some(current) = slots.get(slot).copied() else { return };
        let at = CHARTS.iter().position(|c| *c == current).unwrap_or(0) as isize;
        let next = (at + delta).rem_euclid(CHARTS.len() as isize) as usize;
        slots[slot] = CHARTS[next];
        self.cache.clear();
    }

    /// The rows the current destination lists, by identity, in the order drawn.
    fn row_ids(&self, snap: &Snapshot) -> Vec<String> {
        match self.dest {
            Dest::Agents => snap.threads.iter().map(|t| t.key.clone()).collect(),
            Dest::Topology => self.model.routes().iter().map(|((a, b), _)| format!("{a}>{b}")).collect(),
            Dest::Events => self.model.events().rev().map(|e| e.id.clone()).collect(),
        }
    }

    fn selected_id(&self) -> Option<String> {
        match self.dest {
            Dest::Agents => self.sel_agent.clone(),
            Dest::Topology => self.sel_route.as_ref().map(|(a, b)| format!("{a}>{b}")),
            Dest::Events => self.sel_event.clone(),
        }
    }

    fn select(&mut self, id: String) {
        match self.dest {
            Dest::Agents => self.sel_agent = Some(id),
            Dest::Topology => self.sel_route = id.split_once('>').map(|(a, b)| (a.to_string(), b.to_string())),
            Dest::Events => self.sel_event = Some(id),
        }
    }

    /// Keep a selection on a row that exists: the first row when there is none yet, or when
    /// the selected one is gone.
    fn ensure_selection(&mut self, snap: &Snapshot) {
        let ids = self.row_ids(snap);
        if self.dest == Dest::Events && self.surface != Surface::Detail {
            if self.sel_event.as_ref().is_some_and(|id| !ids.contains(id)) {
                self.sel_event = None;
            }
            return;
        }
        if self.selected_id().is_none_or(|s| !ids.contains(&s)) {
            if let Some(first) = ids.first() {
                self.select(first.clone());
            }
        }
    }

    /// Move the selection by `delta` rows. It is kept by identity, so new rows do not move it.
    fn step(&mut self, snap: &Snapshot, delta: isize) {
        let ids = self.row_ids(snap);
        if ids.is_empty() {
            return;
        }
        let at = self.selected_id().and_then(|s| ids.iter().position(|i| *i == s));
        let next = match at {
            Some(i) => (i as isize).saturating_add(delta).clamp(0, ids.len() as isize - 1) as usize,
            None if self.dest == Dest::Events => delta.clamp(0, ids.len() as isize - 1) as usize,
            None => 0,
        };
        self.select(ids[next].clone());
    }

    /// A mouse event while Pulse is open. Nothing here reaches the chat.
    pub(super) fn mouse(&mut self, m: MouseEvent, snap: &Snapshot) -> Action {
        let (x, y) = (m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp => self.step(snap, -3),
            MouseEventKind::ScrollDown => self.step(snap, 3),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(dest) = self.hits.nav.iter().find_map(|(r, d)| contains(*r, x, y).then_some(*d)) {
                    self.go(dest);
                } else if self.hits.back.is_some_and(|r| contains(r, x, y)) {
                    self.open = false;
                    return Action::Close;
                } else if let Some(id) = self.hits.rows.iter().find_map(|(r, id)| contains(*r, x, y).then(|| id.clone())) {
                    if self.selected_id().as_deref() == Some(id.as_str()) {
                        self.surface = if self.surface == Surface::Detail { Surface::None } else { Surface::Detail };
                    } else {
                        self.select(id);
                    }
                }
            }
            _ => {}
        }
        Action::Stay
    }
}

fn live_ctx(p: &body::Progress) -> Option<f64> {
    match (p.context_used, p.context_window) {
        (Some(used), Some(window)) if window > 0 => Some((used as f64 / window as f64).min(1.0)),
        _ => None,
    }
}

// ---------------------------------------------------------------------- small text helpers

fn width_of(s: &str) -> usize {
    Span::raw(s).width()
}

/// `s` cut to `w` columns, with an ellipsis when it was longer.
fn fit(s: &str, w: usize) -> String {
    if width_of(s) <= w {
        return s.to_string();
    }
    if w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = char_width(c);
        if used + cw + 1 > w {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

fn num(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_999 => format!("{:.1}k", n as f64 / 1e3),
        10_000..=999_999 => format!("{:.0}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn pct(f: Option<f64>) -> String {
    f.map_or_else(|| "-".to_string(), |f| format!("{:.0}%", f * 100.0))
}

fn ratio(a: usize, b: usize) -> String {
    if b == 0 { "-".to_string() } else { format!("{a}/{b}") }
}

fn ago(now: u64, at: Option<u64>) -> String {
    let Some(at) = at else { return "-".into() };
    let s = now.saturating_sub(at) / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn duration(s: u64) -> String {
    if s < 60 { format!("{s}s") } else if s < 3600 { format!("{}m{:02}", s / 60, s % 60) } else { format!("{}h{:02}", s / 3600, (s % 3600) / 60) }
}

fn clock(at: u64) -> String {
    let local = (at / 1000) as i64 + local_offset_s(at);
    let day = local.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", day / 3600, (day % 3600) / 60, day % 60)
}

fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, w: usize, style: Style) {
    if w == 0 || y >= buf.area.bottom() || x >= buf.area.right() {
        return;
    }
    let w = w.min((buf.area.right() - x) as usize);
    buf.set_stringn(x, y, fit(s, w), w, style);
}

/// `s` right-aligned so it ends at column `right` (exclusive).
fn put_right(buf: &mut Buffer, right: u16, y: u16, s: &str, w: usize, style: Style) {
    let s = fit(s, w);
    let sw = width_of(&s) as u16;
    put(buf, right.saturating_sub(sw), y, &s, sw as usize, style);
}

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

fn label_style() -> Style {
    Style::default().fg(Color::Gray)
}

fn strong() -> Style {
    Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
}

/// A one-row gauge: filled cells in `color`, the rest dim. `None` is drawn as unavailable,
/// not as zero.
fn gauge(buf: &mut Buffer, x: u16, y: u16, w: usize, frac: Option<f64>, color: Color) {
    match frac {
        Some(f) => {
            let filled = ((f.clamp(0.0, 1.0) * w as f64).round() as usize).min(w);
            put(buf, x, y, &"━".repeat(filled), filled, Style::default().fg(color));
            put(buf, x + filled as u16, y, &"━".repeat(w - filled), w - filled, dim());
        }
        None => put(buf, x, y, &"┄".repeat(w), w, dim()),
    }
}

/// Bars of one cell each, every column the same width, from the bottom of `area`. `base` is
/// drawn under the bar in `second`; `missing` marks columns with nothing known as `?`.
#[allow(clippy::too_many_arguments)]
fn bars(buf: &mut Buffer, area: Rect, stride: usize, values: &[f64], scale: f64, color: Color, base: Option<(&[f64], Color)>, missing: &[bool]) {
    let rows = area.height as usize;
    if rows == 0 || values.is_empty() {
        return;
    }
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let n = values.len();
    for (i, v) in values.iter().enumerate() {
        let from_right = (n - 1 - i) * stride;
        let Some(x) = (area.right() as usize).checked_sub(1 + from_right).filter(|x| *x >= area.x as usize) else { continue };
        let x = x as u16;
        let bottom = area.bottom() - 1;
        if missing.get(i).copied().unwrap_or(false) && *v <= 0.0 {
            put(buf, x, bottom, "?", 1, Style::default().fg(Color::Yellow));
            continue;
        }
        let eighths = |v: f64| ((v / scale).clamp(0.0, 1.0) * (rows * 8) as f64).round() as usize;
        let mut total = eighths(*v);
        if *v > 0.0 {
            total = total.max(1);
        }
        let low = base.map_or(0, |(b, _)| eighths(b.get(i).copied().unwrap_or(0.0)).min(total));
        if total == 0 {
            put(buf, x, bottom, "▁", 1, dim());
            continue;
        }
        for j in 0..total.div_ceil(8) {
            let y = bottom - j as u16;
            let (cell_lo, cell_hi) = (j * 8, j * 8 + 8);
            let second = base.map(|(_, c)| c).unwrap_or(color);
            let (symbol, style) = if cell_hi <= low {
                (BLOCKS[8], Style::default().fg(second))
            } else if cell_lo < low && total >= cell_hi {
                // the lower part in the base's colour, the rest of the cell the bar's: full width
                (BLOCKS[low - cell_lo], Style::default().fg(second).bg(color))
            } else {
                (BLOCKS[(total - cell_lo).min(8)], Style::default().fg(color))
            };
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(symbol).set_style(style);
            }
        }
    }
}

// ---------------------------------------------------------------------- drawing

/// Draw Pulse over the whole frame.
pub(super) fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let snap = &app.snap;
    let p = &mut app.pulse;
    p.hits = Hits::default();
    p.ensure_selection(snap);
    let buf = f.buffer_mut();
    if area.height == 0 || area.width == 0 {
        return;
    }
    draw_nav(buf, area, p, snap, app.unread_main);
    if area.height < 3 {
        return;
    }
    let foot = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    draw_footer(buf, foot, p);
    if area.height < 8 || area.width < 40 {
        put(buf, area.x + 1, area.y + 1, "Pulse needs a larger terminal. Esc or Ctrl+L returns to chat.", area.width as usize - 1, label_style());
        return;
    }
    let status = Rect::new(area.x, area.bottom() - 2, area.width, 1);
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 3);
    let line = match p.dest {
        Dest::Agents => draw_agents(buf, body, p, snap, app.hide_tools),
        Dest::Topology => draw_topology(buf, body, p),
        Dest::Events => draw_events(buf, body, p),
    };
    put(buf, status.x + 1, status.y, &line, status.width as usize - 2, dim());
}

fn draw_nav(buf: &mut Buffer, area: Rect, p: &mut PulseView, snap: &Snapshot, unread: usize) {
    let y = area.y;
    let w = area.width as usize;
    let mut x = area.x;
    let brand = if w >= 60 { format!(" {NAME}  Pulse ") } else { " Pulse ".to_string() };
    put(buf, x, y, &brand, w, Style::default().fg(Color::Green).add_modifier(Modifier::BOLD));
    x += width_of(&brand) as u16 + 1;
    for (i, (dest, name)) in DESTS.iter().enumerate() {
        let text = if w >= 50 { format!(" {} {name} ", i + 1) } else { format!(" {} ", i + 1) };
        let tw = width_of(&text) as u16;
        if x + tw > area.right() {
            break;
        }
        let style = if p.dest == *dest { Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD) } else { label_style() };
        put(buf, x, y, &text, tw as usize, style);
        p.hits.nav.push((Rect::new(x, y, tw, 1), *dest));
        x += tw + 1;
    }
    let mut right = Vec::new();
    if !snap.holds.is_empty() {
        right.push((format!("▲ {} held", snap.holds.len()), Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
    }
    if unread > 0 {
        right.push((format!("● {unread} new in #{}", prompt::FIRST_SPACE), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    }
    right.push(("Charts 15m".to_string(), dim()));
    let mut r = area.right().saturating_sub(1);
    for (text, style) in right.into_iter().rev() {
        let tw = width_of(&text) as u16;
        if r < x + tw + 2 {
            break;
        }
        put(buf, r - tw, y, &text, tw as usize, style);
        r -= tw + 3;
    }
}

fn draw_footer(buf: &mut Buffer, area: Rect, p: &mut PulseView) {
    let wide = area.width >= 110;
    let mut keys: Vec<(&str, &str)> = match p.surface {
        Surface::Customize(_) => vec![("↑↓", "Slot"), ("←→", "Chart"), ("Enter", "Done"), ("Esc", "Done")],
        Surface::Help => vec![("Esc", "Back"), ("?", "Close help")],
        Surface::Detail => vec![("Esc", "Back"), ("↑↓", "Select"), ("Enter", "Close")],
        Surface::None => {
            let mut k = vec![("Esc", "Chat"), ("Tab", "View"), ("↑↓", "Select"), ("Enter", "Details")];
            if p.dest != Dest::Events {
                k.push(("c", if wide { "Customize charts" } else { "Charts" }));
            }
            k.push(("?", "Help"));
            k
        }
    };
    keys.push(("Ctrl+L", "Chat"));
    let mut x = area.x + 1;
    for (i, (key, label)) in keys.iter().enumerate() {
        let need = width_of(key) + 1 + width_of(label) + 3;
        if x as usize + need > area.right() as usize {
            break;
        }
        let start = x;
        put(buf, x, area.y, key, width_of(key), label_style());
        x += width_of(key) as u16 + 1;
        put(buf, x, area.y, label, width_of(label), dim());
        x += width_of(label) as u16 + 3;
        if i == 0 && p.surface == Surface::None {
            p.hits.back = Some(Rect::new(start, area.y, x - start, 1));
        }
    }
}

/// The chart cards in `area`, `per_row` across and `rows` down, from `slots`.
fn draw_cards(buf: &mut Buffer, area: Rect, p: &mut PulseView, slots: &[Chart], per_row: usize, rows: usize, card_h: u16) {
    let mut i = 0;
    for r in 0..rows {
        let y = area.y + r as u16 * (card_h + 1);
        for c in 0..per_row {
            let Some(chart) = slots.get(i).copied() else { return };
            i += 1;
            let x0 = area.x + (area.width as usize * c / per_row) as u16;
            let x1 = area.x + (area.width as usize * (c + 1) / per_row) as u16;
            let card = Rect::new(x0 + 1, y, (x1 - x0).saturating_sub(3), card_h);
            draw_card(buf, card, p, chart);
        }
    }
}

fn draw_card(buf: &mut Buffer, area: Rect, p: &mut PulseView, chart: Chart) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let w = area.width as usize;
    // one cell a column, and a gap of one between columns when there is room for both
    let stride = if w >= 59 { 2 } else { 1 };
    let columns = w.div_ceil(stride).min(90);
    let s = p.series(columns);
    let live = p.model.latest_sample().copied().unwrap_or_default();
    let plot = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
    let legend_y = area.bottom() - 1;
    let f64s = |v: &[u64]| v.iter().map(|x| *x as f64).collect::<Vec<_>>();
    let none = vec![false; columns];
    let (value, left, right): (String, String, String) = match chart {
        Chart::Sessions => {
            let peak = s.open.iter().copied().fold(0.0, f64::max).ceil().max(1.0);
            bars(buf, plot, stride, &s.open, peak, Color::Green, None, &none);
            (format!("{} open", live.open), format!("0 to {peak:.0}"), format!("Parallel {}", pct(s.parallel)))
        }
        Chart::Messages => {
            let v = f64s(&s.messages);
            let peak = v.iter().copied().fold(0.0, f64::max);
            bars(buf, plot, stride, &v, peak, Color::Cyan, Some((&f64s(&s.messages_main), Color::Blue)), &s.messages_missing);
            let bound = if s.partial_minute { "≥" } else { "" };
            (format!("{bound}{} / min", s.messages_minute), format!("#main {bound}{}", s.main_minute), format!("Other {bound}{}", s.messages_minute - s.main_minute))
        }
        Chart::Usage => {
            let v = f64s(&s.settled);
            let peak = v.iter().copied().fold(0.0, f64::max);
            let missing: Vec<bool> = s.gaps.iter().map(|g| *g > 0).collect();
            bars(buf, plot, stride, &v, peak, Color::Yellow, None, &missing);
            let est = if s.estimated_total > 0 { format!("~{} est. apart", num(s.estimated_total)) } else { format!("Peak {}", num(peak as u64)) };
            let gaps = if s.gaps_total > 0 { format!("{} unreported", s.gaps_total) } else { format!("{} closes", s.closes) };
            (num(s.settled_total), est, gaps)
        }
        Chart::ContextEnd => {
            let v: Vec<f64> = s.ctx_close.iter().map(|c| c.unwrap_or(0.0)).collect();
            let low: Vec<f64> = v.iter().map(|c| c.min(0.8)).collect();
            let missing: Vec<bool> = s.ctx_missing.iter().map(|m| *m > 0).collect();
            bars(buf, plot, stride, &v, 1.0, Color::Red, Some((&low, Color::Magenta)), &missing);
            (format!("p90 {}", pct(s.ctx_p90)), format!("{}/{} known", s.ctx_known, s.closes), format!("{} at 80%+", s.ctx_hot))
        }
        Chart::ContextNow => {
            let v: Vec<f64> = s.ctx_live.iter().map(|c| c.unwrap_or(0.0)).collect();
            bars(buf, plot, stride, &v, 1.0, Color::Magenta, None, &none);
            let since = match p.model.sampling_since {
                Some(t) if t > s.start => format!("Since {}", &clock(t)[..5]),
                Some(_) => "Live".to_string(),
                None => "No readings".to_string(),
            };
            (format!("max {}", pct(live.ctx_max)), format!("{}/{} report", live.ctx_known, live.open), since)
        }
        Chart::Tools => {
            let v = f64s(&s.tools);
            let peak = v.iter().copied().fold(0.0, f64::max);
            let missing: Vec<bool> = s.tools_missing.iter().map(|m| *m > 0).collect();
            bars(buf, plot, stride, &v, peak, Color::Green, None, &missing);
            let gaps = if s.tools_missing_total > 0 { format!("{} not reported", s.tools_missing_total) } else { format!("{} closes", s.closes) };
            (num(s.tools_total), format!("Open now {}", live.tool_calls), gaps)
        }
        Chart::Ends => {
            let total: Vec<f64> = s.ended.iter().zip(&s.failed).map(|(a, b)| (*a + *b) as f64).collect();
            let peak = total.iter().copied().fold(0.0, f64::max);
            bars(buf, plot, stride, &total, peak, Color::Green, Some((&f64s(&s.failed), Color::Red)), &none);
            (format!("{} failed", s.failed_total), format!("{} ended", s.ended_total), "Red: not ended".to_string())
        }
        Chart::Mentions => {
            let v = f64s(&s.mentions);
            let peak = v.iter().copied().fold(0.0, f64::max);
            bars(buf, plot, stride, &v, peak, Color::Cyan, Some((&f64s(&s.first_links), Color::Green)), &none);
            (format!("{} / min", s.mentions_minute), format!("First link {}", s.first_minute), format!("Repeat {}", s.mentions_minute - s.first_minute))
        }
        Chart::Involved => {
            let v = f64s(&s.involved);
            let peak = v.iter().copied().fold(0.0, f64::max);
            bars(buf, plot, stride, &v, peak, Color::Yellow, None, &none);
            (format!("{} / min", s.involved_minute), "Unique agents".to_string(), format!("Peak {}", peak as u64))
        }
        Chart::Links => {
            let v = f64s(&s.links);
            let peak = v.iter().copied().fold(0.0, f64::max);
            bars(buf, plot, stride, &v, peak, Color::LightMagenta, Some((&f64s(&s.mutual), Color::Cyan)), &none);
            let (links, mutual) = (s.links.last().copied().unwrap_or(0), s.mutual.last().copied().unwrap_or(0));
            (links.to_string(), format!("Two-way {mutual}"), format!("One-way {}", links - mutual))
        }
    };
    let title = chart.name();
    let vw = width_of(&value);
    put(buf, area.x, area.y, title, w.saturating_sub(vw + 1), label_style().add_modifier(Modifier::BOLD));
    put_right(buf, area.right(), area.y, &value, w, strong());
    let rw = width_of(&right).min(w / 2);
    put(buf, area.x, legend_y, &left, w.saturating_sub(rw + 2), dim());
    put_right(buf, area.right(), legend_y, &right, rw, dim());
}

/// How many card rows fit above a table in a body `h` rows high, and their height.
fn card_layout(h: u16, w: u16) -> (usize, usize, u16) {
    let per_row = if w >= 120 { 3 } else if w >= 70 { 2 } else { 1 };
    if h >= 34 {
        (per_row, 2, (h / 5).clamp(7, 10))
    } else if h >= 16 {
        (per_row, 1, (h / 3).clamp(5, 8))
    } else {
        (per_row, 0, 0)
    }
}

struct Col {
    name: &'static str,
    width: u16,
    min_w: u16,
    right: bool,
}

const AGENT_COLS: [Col; 12] = [
    Col { name: "AGENT", width: 22, min_w: 0, right: false },
    Col { name: "STATE", width: 10, min_w: 0, right: false },
    Col { name: "LAST", width: 6, min_w: 0, right: true },
    Col { name: "OPEN", width: 7, min_w: 96, right: true },
    Col { name: "WAKES", width: 6, min_w: 120, right: true },
    Col { name: "TOOLS", width: 6, min_w: 104, right: true },
    Col { name: "OUT", width: 5, min_w: 88, right: true },
    Col { name: "IN", width: 5, min_w: 88, right: true },
    Col { name: "PEERS", width: 6, min_w: 0, right: true },
    Col { name: "SETTLED", width: 9, min_w: 0, right: true },
    Col { name: "EST.", width: 7, min_w: 140, right: true },
    Col { name: "CTX NOW", width: 8, min_w: 0, right: true },
];

const CTX_END_COL: Col = Col { name: "CTX END", width: 8, min_w: 112, right: true };

fn state_word(t: &ThreadRow) -> (String, Color) {
    match (t.state, t.last_failed) {
        (AgentState::Running, _) => ("running".into(), Color::Green),
        (AgentState::Pending, _) => ("pending".into(), Color::Yellow),
        (AgentState::Armed, _) => ("armed".into(), Color::Cyan),
        (AgentState::Unarmed, Some(how)) => (how.to_string(), Color::Red),
        (AgentState::Unarmed, None) => ("unarmed".into(), Color::Gray),
    }
}

fn draw_agents(buf: &mut Buffer, body: Rect, p: &mut PulseView, snap: &Snapshot, hide_tools: bool) -> String {
    let (per_row, rows, card_h) = card_layout(body.height, body.width);
    let slots = p.agent_slots;
    let charts_h = if rows > 0 { rows as u16 * (card_h + 1) } else { 0 };
    draw_cards(buf, Rect::new(body.x, body.y, body.width, charts_h), p, &slots, per_row, rows, card_h);
    let table = Rect::new(body.x, body.y + charts_h, body.width, body.height - charts_h);
    if let Some(rest) = draw_surface(buf, table, p, snap, per_row * rows, hide_tools, snap.threads.len()) {
        draw_agent_table(buf, rest, p, snap);
    }
    // the coverage line: what the picture rests on and what it lacks
    let s = p.series(30);
    let mut parts = Vec::new();
    match p.model.since {
        Some(t) if p.model.trimmed => parts.push(format!("History trimmed, from {}", &clock(t)[..5])),
        Some(t) => parts.push(format!("History from {}", &clock(t)[..5])),
        None => parts.push("No events yet".to_string()),
    }
    if let Some(t) = p.model.sampling_since {
        parts.push(format!("live readings since {}", &clock(t)[..5]));
    }
    if s.gaps_total > 0 {
        parts.push(format!("{} closes reported no usage", s.gaps_total));
    }
    let live_est: u64 = snap.threads.iter().map(|t| t.live_estimate).sum();
    if live_est > 0 {
        parts.push(format!("open sessions ~{} estimated, not settled", num(live_est)));
    }
    if p.catching_up {
        parts.push("loading history, newest events may be missing…".to_string());
    }
    if p.refused > 0 {
        parts.push(format!("{} spaces not readable", p.refused));
    }
    parts.join("  ·  ")
}

fn draw_agent_table(buf: &mut Buffer, area: Rect, p: &mut PulseView, snap: &Snapshot) {
    if area.height < 2 {
        return;
    }
    let w = area.width;
    let mut cols: Vec<&Col> = AGENT_COLS.iter().filter(|c| w >= c.min_w).collect();
    if w >= CTX_END_COL.min_w {
        cols.push(&CTX_END_COL);
    }
    let used: u16 = cols.iter().map(|c| c.width + 1).sum::<u16>() + 1;
    let timeline = w.saturating_sub(used + 2);
    let mut x = area.x + 1;
    for c in &cols {
        if c.right {
            put_right(buf, x + c.width, area.y, c.name, c.width as usize, dim().add_modifier(Modifier::BOLD));
        } else {
            put(buf, x, area.y, c.name, c.width as usize, dim().add_modifier(Modifier::BOLD));
        }
        x += c.width + 1;
    }
    if timeline >= 10 {
        put(buf, x + 1, area.y, "SESSIONS  /  15m", timeline as usize, dim().add_modifier(Modifier::BOLD));
    }
    if snap.threads.is_empty() {
        put(buf, area.x + 2, area.y + 2, "No agents yet. They appear here once spawned.", w as usize - 3, label_style());
        return;
    }
    if p.sel_agent.as_ref().is_none_or(|k| !snap.threads.iter().any(|t| &t.key == k)) {
        p.sel_agent = snap.threads.first().map(|t| t.key.clone());
    }
    let capacity = (area.height - 1) as usize;
    let idx = snap.threads.iter().position(|t| Some(&t.key) == p.sel_agent.as_ref()).unwrap_or(0);
    let begin = idx.saturating_sub(capacity / 2).min(snap.threads.len().saturating_sub(capacity));
    let now = p.now;
    let start = now.saturating_sub(HORIZON_MS);
    for (n, t) in snap.threads.iter().skip(begin).take(capacity).enumerate() {
        let y = area.y + 1 + n as u16;
        let selected = Some(&t.key) == p.sel_agent.as_ref();
        let row_style = if selected { Style::default().bg(Color::DarkGray) } else { Style::default() };
        buf.set_style(Rect::new(area.x, y, w, 1), row_style);
        p.hits.rows.push((Rect::new(area.x, y, w, 1), t.key.clone()));
        let (state, color) = state_word(t);
        let live = snap.live.iter().find(|l| l.key == t.key);
        let ctx_now = live.and_then(|l| live_ctx(&l.progress));
        let ctx_end = snap.last_ctx.get(&t.key).map(|(u, wnd)| (*u as f64 / *wnd as f64).min(1.0));
        let est = t.estimated + t.live_estimate;
        let settled = if t.unreported > 0 { format!("≥{}", num(t.tokens)) } else if t.sessions == 0 { "-".into() } else { num(t.tokens) };
        let mut x = area.x + 1;
        for c in &cols {
            let (text, style) = match c.name {
                "AGENT" => (format!("{}{}", if selected { "› " } else { "  " }, t.label), if selected { strong() } else { Style::default().fg(Color::White) }),
                "STATE" => (format!("● {state}"), Style::default().fg(color)),
                "LAST" => (ago(now, p.model.last_seen(&t.key)), label_style()),
                "OPEN" => (if t.is_running() { duration(t.elapsed_s) } else { "-".into() }, Style::default().fg(Color::White)),
                "WAKES" => (t.sessions.to_string(), Style::default().fg(Color::White)),
                "TOOLS" => (if t.is_running() { t.tool_calls.to_string() } else { "-".into() }, Style::default().fg(Color::White)),
                "OUT" => (p.model.sent(&t.key).to_string(), Style::default().fg(Color::Cyan)),
                "IN" => (p.model.received(&t.key).to_string(), Style::default().fg(Color::Cyan)),
                "PEERS" => (p.model.contacts(&t.key).to_string(), Style::default().fg(Color::LightMagenta)),
                "SETTLED" => (settled.clone(), Style::default().fg(Color::Yellow)),
                "EST." => (if est > 0 { format!("~{}", num(est)) } else { "-".into() }, dim()),
                "CTX NOW" => (pct(ctx_now), Style::default().fg(if ctx_now.unwrap_or(0.0) >= 0.8 { Color::Red } else { Color::White })),
                "CTX END" => (pct(ctx_end), Style::default().fg(if ctx_end.unwrap_or(0.0) >= 0.8 { Color::Red } else { Color::Gray })),
                _ => (String::new(), Style::default()),
            };
            if c.right {
                put_right(buf, x + c.width, y, &text, c.width as usize, style);
            } else {
                put(buf, x, y, &text, c.width as usize, style);
            }
            x += c.width + 1;
        }
        if timeline >= 10 {
            let tw = timeline as usize;
            let x0 = x + 1;
            put(buf, x0, y, &"─".repeat(tw), tw, dim());
            for s in p.model.agent_sessions(&t.key) {
                // a clock that stepped back, or a session opened this very millisecond, stays
                // inside the row
                let hi = s.closed.unwrap_or(now).clamp(start, now);
                let lo = s.opened.clamp(start, now);
                if s.closed.is_some_and(|c| c < start) {
                    continue;
                }
                let a = (((lo - start) as u128 * tw as u128 / HORIZON_MS as u128) as usize).min(tw - 1);
                let b = (((hi - start) as u128 * tw as u128).div_ceil(HORIZON_MS as u128) as usize).clamp(a + 1, tw);
                let style = Style::default().fg(if s.closed.is_none() { Color::LightGreen } else { Color::Green });
                put(buf, x0 + a as u16, y, &"▆".repeat(b - a), b - a, style);
            }
        }
    }
}

/// The transient surface, in place of the table; returns the area left for the table, if any.
fn draw_surface(buf: &mut Buffer, area: Rect, p: &mut PulseView, snap: &Snapshot, visible_slots: usize, hide_tools: bool, rows: usize) -> Option<Rect> {
    let lines: Vec<(String, Style)> = match p.surface {
        Surface::None => return Some(area),
        Surface::Customize(slot) => {
            let mut l = vec![("Customize charts  ·  ↑↓ choose a slot  ·  ←→ change its chart  ·  Enter done".to_string(), strong()), (String::new(), dim())];
            let visible = if p.dest == Dest::Topology { 3.min(visible_slots.max(1)) } else { visible_slots };
            for (i, c) in p.slots().iter().enumerate() {
                let marker = if i == slot { "›" } else { " " };
                let hidden = if i >= visible { "   (not shown at this size)" } else { "" };
                let style = if i == slot { Style::default().fg(Color::Black).bg(Color::Green) } else { Style::default().fg(Color::White) };
                l.push((format!("{marker} {}   ◂ {} ▸{hidden}", i + 1, c.name()), style));
            }
            l.push((String::new(), dim()));
            l.push(("Choices last until you quit. Charts read left to right over the last 15 minutes.".to_string(), dim()));
            l
        }
        Surface::Help => help_lines(p.dest),
        Surface::Detail if area.height < 4 => return Some(area),
        Surface::Detail => {
            let detail = match p.dest {
                Dest::Agents => agent_detail(p, snap, hide_tools),
                Dest::Topology => route_detail(p),
                Dest::Events => event_detail(p),
            };
            // the detail sits under the table, which keeps the rows it needs for the selection
            let h = (detail.len() as u16 + 1).min(area.height / 2).max(3.min(area.height));
            // the table keeps the rows it has, and the detail follows right under them
            let table_h = (area.height - h).min(rows as u16 + 1);
            let table = Rect::new(area.x, area.y, area.width, table_h);
            let pane = Rect::new(area.x, area.y + table_h, area.width, h);
            buf.set_style(Rect::new(pane.x, pane.y, pane.width, 1), Style::default());
            put(buf, pane.x + 1, pane.y, &"─".repeat(pane.width as usize - 2), pane.width as usize - 2, dim());
            for (i, (text, style)) in detail.iter().enumerate().take(h as usize - 1) {
                put(buf, pane.x + 2, pane.y + 1 + i as u16, text, pane.width as usize - 3, *style);
            }
            return Some(table);
        }
    };
    for (i, (text, style)) in lines.iter().enumerate().take(area.height as usize) {
        put(buf, area.x + 2, area.y + i as u16, text, area.width as usize - 3, *style);
    }
    None
}

fn help_lines(dest: Dest) -> Vec<(String, Style)> {
    let h = |s: &str| (s.to_string(), strong());
    let t = |s: &str| (s.to_string(), Style::default().fg(Color::White));
    let d = |s: &str| (s.to_string(), dim());
    match dest {
        Dest::Topology => vec![
            h("Topology  ·  Esc to return"),
            d("An @mention from one agent to another is a contact. A pair counts once. Mentions are observations, not proof of delivery."),
            d("People, the node, self mentions, journals and the kernel's records are left out."),
            t("Linked          agents with at least one contact, over all agents"),
            t("Two-way         pairs that mentioned each other both ways, over connected pairs"),
            t("Centralization  sum of each agent's gap to the largest degree, over (N-1)(N-2); 0% equal, 100% a star"),
            t("Hub share       directed mentions that touch the busiest agent"),
            t("Paths w/o hub   connected pairs not involving the hub that stay connected once it is removed"),
            d("A dash means the figure has no denominator yet, not zero."),
            d("Charts: Mentions per column (first links in green), unique agents in mentions, links to date (two-way in cyan)."),
            d("Rates use the last minute. Every chart covers the last 15 minutes."),
        ],
        Dest::Events => vec![
            h("Events  ·  Esc to return"),
            d("A timeline of the events Pulse may show, newest first: who wrote where, when, and whom they mention."),
            d("Metadata only: what an event says stays in chat. Reading it here acknowledges nothing and sends nothing."),
            t("KIND   post, mention (names an agent) or file"),
            t("NOTE   outside, admitted or tainted, as the chat marks them"),
        ],
        Dest::Agents => vec![
            h("Agents  ·  Esc to return"),
            t("LAST     time since the agent's last event or session"),
            t("OUT IN   mentions it sent and received; PEERS: distinct agents it is in contact with"),
            t("SETTLED  tokens closed sessions reported, on the node's budget basis; ≥ when some reported none"),
            t("EST.     context estimates and open-session estimates: never added to SETTLED"),
            t("CTX NOW  context fill of the open session; CTX END: at its last close. A dash: not reported"),
            d("Sessions open, overlap (Parallel: share of occupied time with two or more open), messages per minute,"),
            d("settled usage and context at close come from session records; Context now from live readings since Pulse began."),
            d("A ? in a chart marks a column where something closed without reporting the figure: unknown, not zero."),
            d("c  Customize charts: pick what each slot shows, for this session only."),
        ],
    }
}

fn agent_detail(p: &PulseView, snap: &Snapshot, hide_tools: bool) -> Vec<(String, Style)> {
    let Some(t) = p.sel_agent.as_ref().and_then(|k| snap.threads.iter().find(|t| &t.key == k)) else {
        return vec![("Select an agent.".into(), dim())];
    };
    let (to, from) = p.model.neighbours(&t.key);
    let list = |v: &[(String, u64)]| if v.is_empty() { "-".to_string() } else { v.iter().take(6).map(|(k, n)| format!("{}  {n}", p.name(k))).collect::<Vec<_>>().join("   ") };
    let live = snap.live.iter().find(|l| l.key == t.key);
    let tool = match (live.and_then(|l| l.last_tool.as_deref()), hide_tools) {
        (None, _) => "-".to_string(),
        (Some(_), true) => "hidden (Ctrl+O in chat shows tool names)".to_string(),
        (Some(name), false) => prompt::for_terminal(name),
    };
    let (state, color) = state_word(t);
    vec![
        (format!("{}   ● {state}   {}", t.label, format_agent_meta(t)), Style::default().fg(color).add_modifier(Modifier::BOLD)),
        (format!("Mentions  to: {}", list(&to)), Style::default().fg(Color::Cyan)),
        (format!("          from: {}", list(&from)), Style::default().fg(Color::LightMagenta)),
        (
            format!(
                "Sessions {}   settled {} {}   estimated ~{} apart   {} closes reported nothing",
                t.sessions,
                num(t.tokens),
                snap.budget_basis.label(),
                num(t.estimated + t.live_estimate),
                t.unreported
            ),
            Style::default().fg(Color::Yellow),
        ),
        (format!("Context now {}   last tool {tool}   waits: {}", pct(live.and_then(|l| live_ctx(&l.progress))), if t.waits.is_empty() { "-".to_string() } else { t.waits.join(", ") }), label_style()),
    ]
}

fn route_detail(p: &PulseView) -> Vec<(String, Style)> {
    let Some((a, b)) = &p.sel_route else { return vec![("Select a route.".into(), dim())] };
    let times = p.model.route_times(a, b, 0);
    vec![
        (format!("{}  →  {}", p.name(a), p.name(b)), strong()),
        (format!("{} mentions this way, {} back   ·   first {}   ·   last {}", p.model.route(a, b), p.model.route(b, a), times.first().map_or("-".into(), |t| clock(*t)), times.last().map_or("-".into(), |t| clock(*t))), Style::default().fg(Color::Cyan)),
        ("Mentions are what was written, not proof the other agent read them.".to_string(), dim()),
    ]
}

fn event_detail(p: &PulseView) -> Vec<(String, Style)> {
    let Some(e) = p.sel_event.as_ref().and_then(|id| p.model.event(id)) else { return vec![("Select an event.".into(), dim())] };
    let to = if e.to.is_empty() { "-".to_string() } else { e.to.iter().map(|k| p.name(k)).collect::<Vec<_>>().join(", ") };
    let by = p.name(&e.by);
    vec![
        (format!("{}  ·  #{}  ·  {by}", clock(e.at), prompt::for_terminal(&e.space_name)), strong()),
        (format!("Mentions agents: {to}   ·   others: {}   ·   {} tags   ·   {} refs   ·   {}", e.other_mentions, e.tags, e.refs, if e.file { "a file" } else { "text" }), Style::default().fg(Color::Cyan)),
        (format!("{}Metadata only: read it in chat, in #{}.", if e.stamp.is_empty() { String::new() } else { format!("Marked {}. ", e.stamp) }, prompt::for_terminal(&e.space_name)), dim()),
    ]
}

fn draw_topology(buf: &mut Buffer, body: Rect, p: &mut PulseView) -> String {
    let w = body.width as usize;
    let s = p.model.summary().clone();
    let mut y = body.y;
    let mut head = format!("{}   ·   {} agents   ·   {} links", s.shape, s.agents, s.edges);
    if w >= 100 {
        head += &format!("   ·   {} avg contacts   ·   {} density", s.avg_degree.map_or("-".into(), |d| format!("{d:.2}")), pct(s.density));
    }
    put(buf, body.x + 1, y, &head, w - 2, strong());
    if let Some(hub) = &s.hub {
        let text = if w >= 100 { format!("Hub  {}   {}/{} mentions", p.name(hub), s.hub_touching, s.directed) } else { format!("Hub  {}", p.name(hub)) };
        if width_of(&head) + width_of(&text) + 6 < w {
            put_right(buf, body.right() - 1, y, &text, w / 2, Style::default().fg(Color::LightMagenta).add_modifier(Modifier::BOLD));
        }
    }
    y += 2;
    let (before, after) = s.paths.unwrap_or((0, 0));
    let mut gauges: Vec<(&str, String, Option<f64>, Color)> = vec![
        (if w >= 110 { "Linked agents" } else { "Linked" }, ratio(s.linked, s.agents), (s.agents > 0).then_some(s.linked as f64 / s.agents as f64), Color::Green),
        (if w >= 110 { "Two-way links" } else { "Two-way" }, ratio(s.two_way, s.edges), (s.edges > 0).then_some(s.two_way as f64 / s.edges as f64), Color::Cyan),
        (if w >= 105 { "Centralization" } else { "Central" }, pct(s.centralization), s.centralization, Color::LightMagenta),
        (if w >= 78 { "Hub share" } else { "Hub" }, pct(s.hub_share), s.hub_share, Color::Yellow),
        (if w >= 110 { "Paths w/o hub" } else { "Paths" }, if before > 0 { format!("{after}/{before}") } else { "-".into() }, (before > 0).then_some(after as f64 / before as f64), Color::Green),
    ];
    if w < 88 {
        gauges.remove(2);
    }
    if w < 60 {
        gauges.truncate(3);
    }
    let count = gauges.len();
    for (i, (name, value, frac, color)) in gauges.iter().enumerate() {
        let x0 = body.x + 1 + (w - 2) as u16 * i as u16 / count as u16;
        let x1 = body.x + 1 + (w - 2) as u16 * (i as u16 + 1) / count as u16;
        let gw = (x1 - x0).saturating_sub(2) as usize;
        let vw = width_of(value);
        put(buf, x0, y, name, gw.saturating_sub(vw + 1), label_style().add_modifier(Modifier::BOLD));
        put_right(buf, x0 + gw as u16, y, value, gw, Style::default().fg(*color).add_modifier(Modifier::BOLD));
        gauge(buf, x0, y + 1, gw, *frac, *color);
    }
    y += 3;
    let rest_h = body.bottom().saturating_sub(y);
    let per_row = if w >= 106 { 3 } else if w >= 60 { 2 } else { 1 };
    let card_h = if rest_h >= 22 { (rest_h / 3).clamp(6, 10) } else if rest_h >= 14 { 5 } else { 0 };
    if card_h > 0 {
        let slots = p.topo_slots;
        draw_cards(buf, Rect::new(body.x, y, body.width, card_h), p, &slots, per_row, 1, card_h);
        y += card_h + 1;
    }
    let rest = Rect::new(body.x, y, body.width, body.bottom().saturating_sub(y));
    let routes = p.model.routes().len() + p.model.agents().len().min(6) + 2;
    if let Some(table) = draw_surface(buf, rest, p, &Snapshot::empty_for_pulse(), per_row, true, routes) {
        draw_routes(buf, table, p, &s);
    }
    match s.hub.as_ref().zip(s.paths) {
        Some((hub, (b, a))) => format!("Without {}, {a} of {b} connected peer pairs keep a path.{}", p.name(hub), if s.tainted > 0 { format!("   {} mentions from tainted events", s.tainted) } else { String::new() }),
        None => "No connected peer pairs to test without the hub yet.".to_string(),
    }
}

fn draw_routes(buf: &mut Buffer, area: Rect, p: &mut PulseView, s: &model::Summary) {
    if area.height < 2 {
        return;
    }
    let w = area.width;
    // ranked contacts on the left, directed routes on the right; stacked when narrow
    let (contacts, routes) = if w >= 150 {
        let half = w * 2 / 5;
        (Rect::new(area.x, area.y, half, area.height), Rect::new(area.x + half + 1, area.y, w - half - 1, area.height))
    } else {
        let ch = (p.model.agents().len() as u16 + 1).min(area.height / 3).min(7);
        (Rect::new(area.x, area.y, w, ch), Rect::new(area.x, area.y + ch + u16::from(ch > 0), w, area.height.saturating_sub(ch + u16::from(ch > 0))))
    };
    if contacts.height >= 2 {
        let cw = contacts.width as usize;
        put(buf, contacts.x + 1, contacts.y, "AGENT", 20, dim().add_modifier(Modifier::BOLD));
        put_right(buf, contacts.x + 32, contacts.y, "PEERS", 8, dim().add_modifier(Modifier::BOLD));
        put_right(buf, contacts.x + 40, contacts.y, "SENT", 7, dim().add_modifier(Modifier::BOLD));
        put_right(buf, contacts.x + 49, contacts.y, "RECEIVED", 8, dim().add_modifier(Modifier::BOLD));
        if cw >= 64 {
            put(buf, contacts.x + 51, contacts.y, "DEGREE CENTRALITY", cw - 52, dim().add_modifier(Modifier::BOLD));
        }
        let mut ranked: Vec<&String> = p.model.agents().iter().collect();
        ranked.sort_by(|a, b| p.model.contacts(b).cmp(&p.model.contacts(a)).then_with(|| (p.model.sent(b) + p.model.received(b)).cmp(&(p.model.sent(a) + p.model.received(a)))).then_with(|| p.name(a).cmp(&p.name(b))));
        let n1 = s.agents.saturating_sub(1);
        for (i, k) in ranked.iter().take(contacts.height as usize - 1).enumerate() {
            let y = contacts.y + 1 + i as u16;
            let d = p.model.contacts(k);
            put(buf, contacts.x + 1, y, &p.name(k), 22, Style::default().fg(Color::White));
            put_right(buf, contacts.x + 32, y, &d.to_string(), 8, Style::default().fg(Color::LightMagenta));
            put_right(buf, contacts.x + 40, y, &p.model.sent(k).to_string(), 7, Style::default().fg(Color::White));
            put_right(buf, contacts.x + 49, y, &p.model.received(k).to_string(), 8, Style::default().fg(Color::White));
            if cw >= 64 {
                let gw = cw - 52 - 6;
                gauge(buf, contacts.x + 51, y, gw, (n1 > 0).then_some(d as f64 / n1 as f64), Color::LightMagenta);
                put_right(buf, contacts.x + cw as u16 - 1, y, &pct((n1 > 0).then_some(d as f64 / n1 as f64)), 5, label_style());
            }
        }
    }
    if routes.height < 2 {
        return;
    }
    let rw = routes.width as usize;
    let all = p.model.routes();
    let x = routes.x;
    put(buf, x + 1, routes.y, "FROM", 20, dim().add_modifier(Modifier::BOLD));
    put(buf, x + 23, routes.y, "TO", 20, dim().add_modifier(Modifier::BOLD));
    put_right(buf, x + 50, routes.y, "TAGS", 6, dim().add_modifier(Modifier::BOLD));
    put_right(buf, x + 57, routes.y, "BACK", 6, dim().add_modifier(Modifier::BOLD));
    put_right(buf, x + 64, routes.y, "SHARE", 6, dim().add_modifier(Modifier::BOLD));
    let recent_w = if rw >= 100 { 30 } else { 0 };
    if recent_w > 0 {
        put(buf, routes.right() - recent_w - 1, routes.y, "RECENT  /  15m", recent_w as usize, dim().add_modifier(Modifier::BOLD));
    }
    if all.is_empty() {
        put(buf, x + 2, routes.y + 1, "No agent mentions in the visible history.", rw - 3, label_style());
        return;
    }
    let ids: Vec<(String, String)> = all.iter().map(|(k, _)| k.clone()).collect();
    if p.sel_route.as_ref().is_none_or(|r| !ids.contains(r)) {
        p.sel_route = ids.first().cloned();
    }
    let capacity = (routes.height - 1) as usize;
    let idx = ids.iter().position(|r| Some(r) == p.sel_route.as_ref()).unwrap_or(0);
    let begin = idx.saturating_sub(capacity / 2).min(ids.len().saturating_sub(capacity));
    let start = p.now.saturating_sub(HORIZON_MS);
    let ticks = if recent_w > 0 { p.model.recent_ticks(start).into_iter().map(|((a, b), v)| ((a.to_string(), b.to_string()), v)).collect() } else { HashMap::new() };
    for (n, ((a, b), count)) in all.iter().skip(begin).take(capacity).enumerate() {
        let y = routes.y + 1 + n as u16;
        let selected = p.sel_route.as_ref() == Some(&(a.clone(), b.clone()));
        if selected {
            buf.set_style(Rect::new(routes.x, y, routes.width, 1), Style::default().bg(Color::DarkGray));
        }
        p.hits.rows.push((Rect::new(routes.x, y, routes.width, 1), format!("{a}>{b}")));
        put(buf, x + 1, y, &format!("{}{}", if selected { "› " } else { "  " }, p.name(a)), 21, if selected { strong() } else { Style::default().fg(Color::White) });
        put(buf, x + 23, y, &p.name(b), 20, Style::default().fg(Color::Cyan));
        put_right(buf, x + 50, y, &count.to_string(), 6, Style::default().fg(Color::LightMagenta));
        put_right(buf, x + 57, y, &p.model.route(b, a).to_string(), 6, label_style());
        let share = (s.directed > 0).then_some(*count as f64 / s.directed as f64);
        put_right(buf, x + 64, y, &pct(share), 6, Style::default().fg(Color::White));
        let meter_w = (rw as u16).saturating_sub(66 + recent_w + 2) as usize;
        if meter_w >= 6 {
            gauge(buf, x + 66, y, meter_w, share, Color::LightMagenta);
        }
        if recent_w > 0 {
            let rx = routes.right() - recent_w - 1;
            put(buf, rx, y, &"·".repeat(recent_w as usize), recent_w as usize, dim());
            for t in ticks.get(&(a.clone(), b.clone())).into_iter().flatten() {
                let i = (((t.saturating_sub(start)) as u128 * (recent_w as u128 - 1) / HORIZON_MS as u128) as u16).min(recent_w - 1);
                put(buf, rx + i, y, "|", 1, Style::default().fg(Color::Cyan));
            }
        }
    }
}

fn draw_events(buf: &mut Buffer, body: Rect, p: &mut PulseView) -> String {
    let empty = Snapshot::empty_for_pulse();
    let count = p.model.events().len();
    let Some(area) = draw_surface(buf, body, p, &empty, 0, true, count) else { return String::new() };
    let w = area.width as usize;
    let y = area.y;
    let to_w = w.saturating_sub(1 + 9 + 13 + 23 + 9 + 12 + 2).max(8);
    put(buf, area.x + 1, y, "TIME", 8, dim().add_modifier(Modifier::BOLD));
    put(buf, area.x + 10, y, "SPACE", 12, dim().add_modifier(Modifier::BOLD));
    put(buf, area.x + 23, y, "WRITER", 22, dim().add_modifier(Modifier::BOLD));
    put(buf, area.x + 46, y, "KIND", 8, dim().add_modifier(Modifier::BOLD));
    put(buf, area.x + 55, y, "MENTIONS", to_w, dim().add_modifier(Modifier::BOLD));
    if w >= 90 {
        put(buf, area.right() - 12, y, "NOTE", 11, dim().add_modifier(Modifier::BOLD));
    }
    let total = p.model.events().len();
    if total == 0 {
        put(buf, area.x + 2, y + 1, "No events in the spaces Pulse may show yet.", w - 3, label_style());
        return "Metadata only".to_string();
    }
    let ids: Vec<String> = p.model.events().rev().map(|e| e.id.clone()).collect();
    let capacity = area.height.saturating_sub(1) as usize;
    let idx = ids.iter().position(|i| Some(i) == p.sel_event.as_ref()).unwrap_or(0);
    let begin = idx.saturating_sub(capacity / 2).min(ids.len().saturating_sub(capacity));
    let rows: Vec<EventMeta> = p.model.events().rev().skip(begin).take(capacity).cloned().collect();
    for (n, e) in rows.iter().enumerate() {
        let y = area.y + 1 + n as u16;
        let selected = ids[idx] == e.id;
        if selected {
            buf.set_style(Rect::new(area.x, y, area.width, 1), Style::default().bg(Color::DarkGray));
        }
        p.hits.rows.push((Rect::new(area.x, y, area.width, 1), e.id.clone()));
        let kind = if e.notice { "notice" } else if !e.to.is_empty() { "mention" } else if e.file { "file" } else { "post" };
        let mut to: Vec<String> = e.to.iter().map(|k| p.name(k)).collect();
        if e.other_mentions > 0 {
            to.push(format!("+{} not agents", e.other_mentions));
        }
        let by = p.name(&e.by);
        put(buf, area.x + 1, y, &clock(e.at), 8, label_style());
        put(buf, area.x + 10, y, &format!("#{}", prompt::for_terminal(&e.space_name)), 12, Style::default().fg(Color::Cyan));
        put(buf, area.x + 23, y, &format!("{}{by}", if selected { "› " } else { "" }), 22, if selected { strong() } else { Style::default().fg(Color::White) });
        put(buf, area.x + 46, y, kind, 8, Style::default().fg(if kind == "mention" { Color::LightMagenta } else { Color::Gray }));
        put(buf, area.x + 55, y, &to.join(", "), to_w, Style::default().fg(Color::White));
        if w >= 90 && !e.stamp.is_empty() {
            put(buf, area.right() - 12, y, &e.stamp, 11, Style::default().fg(Color::Yellow));
        }
    }
    format!("Metadata only  ·  newest first  ·  {total} kept{}", if p.model.trimmed { ", older ones trimmed" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn row(key: &str, label: &str, state: AgentState) -> ThreadRow {
        ThreadRow {
            label: label.into(),
            key: key.into(),
            parent: None,
            body: "scripted".into(),
            model: None,
            effort: None,
            role: None,
            state,
            elapsed_s: 42,
            tool_calls: 3,
            last_tool: Some("secret-tool".into()),
            sessions: 2,
            tokens: 12_000,
            estimated: 0,
            live_estimate: 0,
            unreported: 0,
            last_failed: None,
            waits: Vec::new(),
        }
    }

    fn key(n: char) -> String {
        n.to_string().repeat(64)
    }

    /// Run in release mode with EKIP_PULSE_TEST_EVENTS=100000 to time the
    /// same six-space fixture at scale. No external agent processes.
    #[test]
    fn pulse_indexed_history_follows_new_writers_and_undo() {
        use kernel::agent::Give;
        let root = std::env::temp_dir().join(format!("ekip-history-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let mut spaces = Vec::new();
        for name in ["main", "work", "aa", "bb", "cc", "dd"] {
            spaces.push(ada.create_space(name, kernel::Rule::Open, None).unwrap());
        }
        let grants: Vec<_> = spaces.iter().flat_map(|s| [Give::new(kernel::What::Read, Some(s), false), Give::new(kernel::What::Write, Some(s), false)]).collect();
        ada.spawn_labelled(Some("alpha"), Some("alpha"), "seed", "claude", &grants, None).unwrap();
        let b = ada.spawn_labelled(Some("beta"), Some("beta"), "seed", "claude", &grants, None).unwrap();
        let alpha = k.session(k.store.load_agent_key("alpha").unwrap());
        let n = std::env::var("EKIP_PULSE_TEST_EVENTS").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(600);
        for start in (0..n).step_by(1000) {
            k.batch(|| {
                for i in start..n.min(start + 1000) {
                    alpha.emit(&spaces[i % spaces.len()], "update", &[], &[kernel::lens::mention(&b.key)], None, None)?;
                }
                Ok(())
            }).unwrap();
        }
        let who = Who::of(&k, Some(&ada.id())).unwrap();
        let snap = build_snapshot(&k, &ada, "demo", &who, 1000).unwrap();
        let mut p = PulseView::default();
        let now = kernel::kernel::wall_clock();
        let t = Instant::now();
        for _ in 0..100 { p.poll(&ada, &snap, now); }
        let closed = t.elapsed() / 100;
        assert!(p.cursors.is_empty());
        assert_eq!(p.model.ingested, 0);
        p.toggle();
        let mut polls = 0;
        let mut worst = Duration::ZERO;
        let start = Instant::now();
        loop {
            let t = Instant::now();
            p.poll(&ada, &snap, now);
            worst = worst.max(t.elapsed());
            polls += 1;
            assert!(polls < 2000);
            if !p.catching_up { break; }
        }
        let initial = start.elapsed();
        assert_eq!(p.model.ingested, n as u64);
        let t = Instant::now();
        for _ in 0..10 { p.poll(&ada, &snap, now); }
        let idle = t.elapsed() / 10;
        println!("Pulse events={n} closed={closed:?} open_idle={idle:?} catchup={initial:?} polls={polls} worst={worst:?}");
        assert_eq!(p.model.duplicates, 0);
        let id = ada.emit(&spaces[0], "late writer", &[], &[], None, None).unwrap().id;
        p.poll(&ada, &snap, now + 1);
        assert!(p.model.event(&id).is_some());
        ada.undo(&id).unwrap();
        p.poll(&ada, &snap, now + 2);
        assert!(p.model.event(&id).is_none());
        for _ in 0..2000 {
            if !p.catching_up { break; }
            p.poll(&ada, &snap, now + 3);
        }
        assert!(!p.catching_up);
        assert_eq!(p.model.events().len(), n.min(model::MAX_EVENTS));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pulse_caps_each_poll_rotates_and_rechecks_skipped_spaces() {
        let root = std::env::temp_dir().join(format!("ekip-budget-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let reader = k.session(kernel::Identity::generate());
        let mut snap = Snapshot::empty_for_pulse();
        let limited = k.session(kernel::Identity::generate());
        for name in ["a", "b", "c"] {
            let id = ada.create_space(name, kernel::Rule::Open, None).unwrap();
            ada.grant(&reader.id(), kernel::What::Read, Some(&id), false).unwrap();
            if name != "a" {
                ada.grant(&limited.id(), kernel::What::Read, Some(&id), false).unwrap();
            }
            for message in ["one", "two"] {
                ada.emit(&id, message, &[], &[], None, None).unwrap();
            }
            snap.spaces.push(SpaceRow { id, name: name.into(), badge: String::new(), count: 2 });
        }
        let mut pulse = PulseView::default();
        let now = kernel::kernel::wall_clock();
        pulse.open = true;
        // One event per poll makes the production cap easy to exercise.
        pulse.poll_with_budget(&reader, &snap, now, 1);
        assert_eq!(pulse.model.events().count(), 1);
        assert!(pulse.catching_up);
        pulse.poll_with_budget(&reader, &snap, now + 1, 1);
        assert_eq!(pulse.model.events().count(), 2);
        assert!(pulse.model.events().any(|e| e.space_name == "b"));
        // The reader now lacks access to a, even though c takes the whole budget.
        let reader = limited;
        pulse.poll_with_budget(&reader, &snap, now + 2, 1);
        assert_eq!(pulse.refused, 1);
        assert!(!pulse.cursors.contains_key(&snap.spaces[0].id));
        assert_eq!(pulse.model.events().count(), 2);
        assert!(pulse.model.events().any(|e| e.space_name == "c"));
        assert!(pulse.model.events().all(|e| e.space_name != "a"));
        for n in 3..6 {
            pulse.poll_with_budget(&reader, &snap, now + n, 1);
        }
        assert_eq!(pulse.model.events().count(), 4);
        assert!(!pulse.catching_up);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn snap_with(threads: Vec<ThreadRow>) -> Snapshot {
        let mut s = Snapshot::empty_for_pulse();
        s.threads = threads;
        s
    }

    fn post(id: &str, at: u64, by: char, to: &[char]) -> EventMeta {
        EventMeta {
            id: id.into(),
            at,
            space: "w".into(),
            space_name: "work".into(),
            by: key(by),
            by_agent: true,
            notice: false,
            to: to.iter().map(|c| key(*c)).collect(),
            other_mentions: 0,
            file: false,
            tags: to.len(),
            refs: 0,
            stamp: String::new(),
            tainted: false,
        }
    }

    pub(crate) fn render(app: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string()).collect::<Vec<_>>().join("\n")
    }

    fn app_with_swarm() -> App {
        let mut app = super::super::tests::bare_app("");
        let names = ['h', 'a', 'b', 'c'];
        app.snap = snap_with(names.iter().map(|n| row(&key(*n), &format!("{n}-agent {}", &key(*n)[..8]), AgentState::Armed)).collect());
        let p = &mut app.pulse;
        p.now = HORIZON_MS * 4;
        p.model.set_agents(names.iter().map(|n| key(*n)).collect());
        p.names = app.snap.threads.iter().map(|t| (t.key.clone(), t.label.clone())).collect();
        let base = p.now - 300_000;
        for (i, (by, to)) in [('a', 'h'), ('b', 'h'), ('c', 'h'), ('h', 'a'), ('a', 'b')].iter().enumerate() {
            p.model.ingest(post(&format!("e{i}"), base + i as u64 * 20_000, *by, &[*to]));
        }
        p.open = true;
        app
    }

    #[test]
    fn the_nav_row_is_one_strip_with_agents_first_and_switches_by_key_and_click() {
        let mut app = app_with_swarm();
        let screen = render(&mut app, 130, 41);
        let top = screen.lines().next().unwrap();
        assert!(top.contains("1 Agents") && top.contains("2 Topology") && top.contains("3 Events"), "{top}");
        assert_eq!(screen.matches("2 Topology").count(), 1, "one strip, never a second one");
        assert_eq!(app.pulse.dest, Dest::Agents);
        let snap = snap_with(Vec::new());
        app.pulse.key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), &snap);
        assert_eq!(app.pulse.dest, Dest::Topology);
        app.pulse.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &snap);
        assert_eq!(app.pulse.dest, Dest::Events);
        let (rect, _) = app.pulse.hits.nav[0];
        app.pulse.mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: rect.x, row: rect.y, modifiers: KeyModifiers::NONE }, &snap);
        assert_eq!(app.pulse.dest, Dest::Agents);
    }

    #[test]
    fn esc_backs_out_of_one_surface_then_to_chat_and_ctrl_l_leaves_from_anywhere() {
        let mut app = app_with_swarm();
        let snap = app.snap.threads.clone();
        let snap = snap_with(snap);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.pulse.key(enter, &snap), Action::Stay);
        assert_eq!(app.pulse.surface, Surface::Detail);
        assert_eq!(app.pulse.key(esc, &snap), Action::Stay);
        assert_eq!(app.pulse.surface, Surface::None);
        assert!(app.pulse.open);
        assert_eq!(app.pulse.key(esc, &snap), Action::Close);
        assert!(!app.pulse.open);
        app.pulse.open = true;
        app.pulse.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), &snap);
        assert_eq!(app.pulse.surface, Surface::Customize(0));
        assert_eq!(app.pulse.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL), &snap), Action::Close);
        assert!(!app.pulse.open);
        assert_eq!(app.pulse.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), &snap), Action::Quit);
    }

    #[test]
    fn selection_follows_identity_when_rows_reorder() {
        let mut app = app_with_swarm();
        let mut snap = snap_with(app.snap.threads.clone());
        app.pulse.step(&snap, 0);
        app.pulse.step(&snap, 2);
        assert_eq!(app.pulse.sel_agent.as_deref(), Some(key('b').as_str()));
        snap.threads.reverse();
        app.pulse.step(&snap, 0);
        assert_eq!(app.pulse.sel_agent.as_deref(), Some(key('b').as_str()), "kept by key, not by row");
        app.pulse.step(&snap, 1);
        assert_eq!(app.pulse.sel_agent.as_deref(), Some(key('a').as_str()));
    }

    #[test]
    fn customize_charts_changes_a_slot_in_place_and_says_its_name() {
        let mut app = app_with_swarm();
        let snap = snap_with(app.snap.threads.clone());
        app.pulse.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE), &snap);
        let screen = render(&mut app, 130, 41);
        assert!(screen.contains("Customize charts"), "{screen}");
        assert!(!screen.contains("Meters"));
        app.pulse.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &snap);
        assert_eq!(app.pulse.agent_slots[0], Chart::Messages);
        app.pulse.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &snap);
        assert_eq!(app.pulse.surface, Surface::None);
        assert!(render(&mut app, 130, 41).contains("c Customize charts"));
        assert!(render(&mut app, 80, 24).contains("c Charts"));
    }

    #[test]
    fn every_reference_size_and_a_tiny_one_render_with_the_nav_and_a_way_out() {
        for dest in [Dest::Agents, Dest::Topology, Dest::Events] {
            for (w, h) in [(189, 54), (130, 41), (80, 24), (60, 16), (30, 6), (12, 2)] {
                let mut app = app_with_swarm();
                app.pulse.dest = dest;
                let screen = render(&mut app, w, h);
                let top = screen.lines().next().unwrap_or("");
                assert!(top.contains("Pulse") || top.contains('1'), "{dest:?} {w}x{h}: {top}");
                if h >= 3 {
                    assert!(screen.contains("Chat"), "{dest:?} {w}x{h} lost its way back:\n{screen}");
                }
            }
        }
    }

    #[test]
    fn topology_draws_five_gauges_and_names_the_hub_without_inventing_figures() {
        let mut app = app_with_swarm();
        app.pulse.dest = Dest::Topology;
        let screen = render(&mut app, 189, 54);
        for g in ["Linked agents", "Two-way links", "Centralization", "Hub share", "Paths w/o hub"] {
            assert!(screen.contains(g), "{g} missing:\n{screen}");
        }
        assert!(screen.contains("Hub  h-agent"), "{screen}");
        assert!(screen.contains("4/4"), "every agent linked:\n{screen}");
        assert!(screen.contains("1/4"), "one two-way pair of four:\n{screen}");
        let narrow = render(&mut app, 80, 24);
        assert!(!narrow.contains("Central"), "a narrow screen drops a gauge rather than crowding them");
        let mut empty = super::super::tests::bare_app("");
        empty.pulse.open = true;
        empty.pulse.dest = Dest::Topology;
        let screen = render(&mut empty, 130, 41);
        assert!(screen.contains("No agent mentions in the visible history."));
        assert!(screen.contains("No connected peer pairs"));
    }

    #[test]
    fn events_are_metadata_only_and_details_replace_part_of_the_table() {
        let mut app = app_with_swarm();
        app.pulse.dest = Dest::Events;
        let snap = snap_with(app.snap.threads.clone());
        app.pulse.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &snap);
        let screen = render(&mut app, 130, 41);
        assert!(screen.contains("Metadata only"), "{screen}");
        assert!(screen.contains("mention"));
        // the agents table never shows the private tool name unless the chat shows them
        app.pulse.dest = Dest::Agents;
        app.pulse.surface = Surface::Detail;
        let screen = render(&mut app, 130, 41);
        assert!(!screen.contains("secret-tool"), "{screen}");
    }

    #[test]
    fn a_session_opened_at_or_after_the_clock_and_a_detail_on_eight_rows_do_not_panic() {
        let mut app = app_with_swarm();
        let now = app.pulse.now;
        app.snap.threads[0].state = AgentState::Running;
        app.pulse.model.set_sessions(vec![
            model::SessionMark { agent: key('h'), opened: now, ..model::SessionMark::default() },
            model::SessionMark { agent: key('a'), opened: now + 60_000, ..model::SessionMark::default() },
            model::SessionMark { agent: key('b'), opened: now - 10, closed: Some(now + 5), how: Some("ended"), ..model::SessionMark::default() },
        ]);
        for (w, h) in [(189, 54), (130, 41), (80, 24)] {
            render(&mut app, w, h);
        }
        for dest in [Dest::Agents, Dest::Topology, Dest::Events] {
            app.pulse.dest = dest;
            app.pulse.surface = Surface::Detail;
            for h in 8..14 {
                render(&mut app, 80, h);
            }
        }
    }

    #[test]
    fn an_unavailable_figure_is_a_dash_not_a_zero() {
        let mut empty = super::super::tests::bare_app("");
        empty.pulse.open = true;
        let screen = render(&mut empty, 130, 41);
        assert!(screen.contains("No agents yet"), "{screen}");
        assert!(screen.contains("Parallel -"), "{screen}");
        assert!(screen.contains("p90 -"), "{screen}");
    }

    /// Representative renders from the real drawing code, at the reference sizes. Written to
    /// the folder `EKIP_PULSE_RENDERS` names, when it is set: `cargo test pulse_renders`.
    #[test]
    fn pulse_renders_at_reference_sizes() {
        let Some(dir) = std::env::var_os("EKIP_PULSE_RENDERS") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (dest, name) in [(Dest::Agents, "agents"), (Dest::Topology, "topology"), (Dest::Events, "events")] {
            for (w, h) in [(189, 54), (130, 41), (80, 24)] {
                let mut app = demo_app();
                app.pulse.dest = dest;
                std::fs::write(dir.join(format!("{name}-{w}x{h}.txt")), render(&mut app, w, h) + "\n").unwrap();
            }
        }
        let mut app = demo_app();
        app.pulse.surface = Surface::Customize(1);
        std::fs::write(dir.join("customize-130x41.txt"), render(&mut app, 130, 41) + "\n").unwrap();
        app.pulse.surface = Surface::Detail;
        std::fs::write(dir.join("agent-detail-130x41.txt"), render(&mut app, 130, 41) + "\n").unwrap();
    }

    /// A synthetic swarm: a hub, six peers, a cross-link and a reply, sessions and live readings.
    fn demo_app() -> App {
        let mut app = super::super::tests::bare_app("");
        let names = ['h', 'a', 'b', 'c', 'd', 'e', 'f'];
        let words = ["lead", "builder", "checker", "writer", "tester", "critic", "planner"];
        let now = 1_797_000_000_000u64;
        app.snap = snap_with(
            names
                .iter()
                .zip(words)
                .enumerate()
                .map(|(i, (n, w))| {
                    let mut t = row(&key(*n), &format!("{w} {}", &key(*n)[..8]), if i < 3 { AgentState::Running } else { AgentState::Armed });
                    t.tokens = 4_000 * (i as u64 + 1);
                    t.unreported = (i == 4) as usize;
                    t.live_estimate = if i < 3 { 1_500 } else { 0 };
                    t
                })
                .collect(),
        );
        let p = &mut app.pulse;
        p.now = now;
        p.model.set_agents(names.iter().map(|n| key(*n)).collect());
        p.names = app.snap.threads.iter().map(|t| (t.key.clone(), t.label.clone())).collect();
        let mut sessions = Vec::new();
        let mut id = 0;
        for minute in 0..15u64 {
            let at = now - HORIZON_MS + minute * 60_000;
            for (i, leaf) in ['a', 'b', 'c', 'd', 'e', 'f'].iter().enumerate() {
                if (minute + i as u64).is_multiple_of(3) {
                    id += 1;
                    p.model.ingest(post(&format!("e{id}"), at + i as u64 * 7_000, *leaf, &['h']));
                }
            }
            if minute.is_multiple_of(4) {
                id += 1;
                p.model.ingest(post(&format!("e{id}"), at + 30_000, 'h', &['a']));
                id += 1;
                p.model.ingest(post(&format!("e{id}"), at + 40_000, 'b', &['c']));
            }
            let agent = key(names[(minute % 7) as usize]);
            sessions.push(model::SessionMark {
                agent,
                opened: at,
                closed: Some(at + 50_000),
                how: Some(if minute == 9 { "failed" } else { "ended" }),
                settled: (minute != 6).then_some(2_000 + minute * 300),
                estimated: 0,
                unreported: minute == 6,
                ctx_end: (minute != 3).then_some(40_000 + minute * 9_000),
                ctx_window: Some(200_000),
                tools: Some(5 + minute),
            });
            p.model.sample(model::Sample { at: at + 20_000, open: 2, ctx_max: Some(0.2 + minute as f64 * 0.04), ctx_known: 2, tool_calls: minute * 3, live_estimate: 1_500 });
        }
        for n in ['h', 'a', 'b'] {
            sessions.push(model::SessionMark { agent: key(n), opened: now - 200_000, ..model::SessionMark::default() });
        }
        p.model.set_sessions(sessions);
        p.open = true;
        app
    }
}
