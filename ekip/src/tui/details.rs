//! Direct, read-only views of the operator's brief and the agents' worktrees.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    Brief,
    Worktrees,
}

pub(super) struct Panel {
    pub view: View,
    top: usize,
    height: usize,
    cursor: kernel::Cursor,
    briefs: Vec<(String, Vec<String>)>,
    posts: VecDeque<(String, String)>,
    loading: bool,
    unavailable: bool,
}

fn line(text: impl Into<String>, color: Color) -> Line<'static> {
    Line::from(Span::styled(text.into(), Style::default().fg(color)))
}

fn text_rows(rows: &mut Vec<Line<'static>>, text: &str, width: usize) {
    for raw in text.lines() {
        for mut part in wrap_styled_line(Line::from(raw.to_owned()), width.saturating_sub(2).max(1)) {
            part.spans.insert(0, Span::styled("│ ", Style::default().fg(Color::DarkGray)));
            rows.push(part);
        }
    }
}

impl Panel {
    pub(super) fn new(view: View) -> Self {
        Self {
            view, top: 0, height: 0, cursor: kernel::Cursor::default(),
            briefs: Vec::new(), posts: VecDeque::new(), loading: true, unavailable: false,
        }
    }

    /// Page while visible. A long run should not delay a keypress while we catch up.
    pub(super) fn poll(&mut self, reader: &kernel::Session, who: &Who) {
        if self.view != View::Brief { return; }
        let Some(me) = &who.me else { self.loading = false; return };
        let filter = Filter { by: vec![me.clone()], ..Filter::default() };
        let Ok((events, next)) = reader.query(&filter, &self.cursor, 200) else {
            self.unavailable = true;
            return;
        };
        self.unavailable = false;
        self.loading = events.len() == 200;
        self.cursor = next;
        let now = kernel::kernel::wall_clock();
        let offset = local_offset_s(now);
        for f in events {
            let e = f.event;
            if &e.by != me { continue; }
            let mut stamp = stamp_of(f.origin, f.tainted);
            if !stamp.is_empty() {
                stamp = format!(" [{stamp}]");
            }
            if e.space == kernel::KERNEL_SPACE {
                // Only show the operator's own spawn instructions. Never echo
                // arbitrary kernel records (grants, private settings, etc.).
                if let kernel::Body::Text(raw) = e.body {
                    if let Ok(kernel::Op::Agent { key, seed, .. }) = serde_json::from_str(&raw) {
                        let seed = prompt::for_terminal(&seed);
                        let name = format!("{}{stamp}", who.name(&key));
                        if let Some((_, names)) = self.briefs.iter_mut().find(|(s, _)| *s == seed) {
                            names.push(name);
                        } else {
                            self.briefs.push((seed, vec![name]));
                        }
                    }
                }
                continue;
            }
            let meta = format!("{}  #{}{stamp}", feed_stamp(Some(e.at.0), now, offset), prompt::for_terminal(&who.names.space(&e.space)));
            let text = match e.body {
                kernel::Body::Text(t) => prompt::for_terminal(&t),
                kernel::Body::Blob(_) => format!("attachment · {}", &e.id[..8]),
            };
            self.posts.push_front((meta, text));
            self.posts.truncate(20);
        }
    }

    pub(super) fn key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.top = self.top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.top = self.top.saturating_add(1),
            KeyCode::PageUp => self.top = self.top.saturating_sub(self.height.max(1)),
            KeyCode::PageDown => self.top = self.top.saturating_add(self.height.max(1)),
            KeyCode::Home => self.top = 0,
            KeyCode::End => self.top = usize::MAX,
            _ => {}
        }
    }

    pub(super) fn mouse(&mut self, hits: &HitTargets, m: MouseEvent) -> bool {
        match m.kind {
            MouseEventKind::ScrollUp => self.top = self.top.saturating_sub(3),
            MouseEventKind::ScrollDown => self.top = self.top.saturating_add(3),
            MouseEventKind::Down(MouseButton::Left) => {
                return hits.close_details.is_some_and(|r| contains(r, m.column, m.row));
            }
            _ => {}
        }
        false
    }

    fn rows(&self, snap: &Snapshot, width: usize) -> Vec<Line<'static>> {
        let mut rows = Vec::new();
        if self.view == View::Brief && (self.loading || self.unavailable) {
            rows.push(line(if self.unavailable { "History unavailable" } else { "Reading history…" }, Color::Yellow));
        }
        match self.view {
            View::Brief => {
                rows.push(line("BRIEF", Color::Cyan));
                if self.briefs.is_empty() {
                    rows.push(line("No starting instructions from you.", Color::Gray));
                }
                for (seed, names) in &self.briefs {
                    rows.extend(wrap_styled_line(line(names.join("  ·  "), Color::LightMagenta), width));
                    text_rows(&mut rows, seed, width);
                    rows.push(Line::default());
                }
                rows.push(line("YOUR MESSAGES  ·  latest 20", Color::Cyan));
                if self.posts.is_empty() {
                    rows.push(line("No messages from you yet.", Color::Gray));
                }
                for (meta, text) in &self.posts {
                    rows.extend(wrap_styled_line(line(meta, Color::Yellow), width));
                    text_rows(&mut rows, text, width);
                    rows.push(Line::default());
                }
            }
            View::Worktrees => {
                rows.push(line("WORKTREES", Color::Cyan));
                if snap.trees.is_empty() {
                    rows.push(line("No worktrees yet.", Color::Gray));
                }
                for t in &snap.threads {

                    rows.push(Line::default());
                    rows.extend(wrap_styled_line(line(&t.label, Color::LightMagenta), width));
                    rows.extend(wrap_styled_line(line(format_agent_meta(t), Color::Gray), width));
                    if let Some(live) = snap.live.iter().find(|l| l.key == t.key) {
                        let stats = format!("{}s  ·  {}  ·  {}  ·  {}", t.elapsed_s, activity_count(live.turns, "turn"), activity_count(t.tool_calls, "tool"), context_label(&live.progress));
                        rows.extend(wrap_styled_line(line(stats, Color::Gray), width));
                    }
                    let Some(record) = snap.trees.get(&t.key) else { continue };
                    let status = if record.path.is_some() { "worktree" } else { "released" };
                    let branch = record.branch_now().unwrap_or("branch removed");
                    rows.extend(wrap_styled_line(line(format!("⑂ {}  ·  {status}", prompt::for_terminal(branch)), Color::Green), width));
                    if let Some(path) = &record.path {
                        text_rows(&mut rows, &prompt::for_terminal(&path.display().to_string()), width);
                    }
                    for (label, rev) in [("base", &record.base), ("saved", &record.saved)] {
                        if let Some(hash) = rev {
                            text_rows(&mut rows, &format!("{label}  {}", prompt::for_terminal(hash)), width);
                        }
                    }
                    for kept in &record.kept {
                        text_rows(&mut rows, &format!("kept  {}", prompt::for_terminal(kept)), width);
                    }
                }
            }
        }
        rows
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, snap: &Snapshot, hits: &mut HitTargets) {
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(Style::default().fg(Color::DarkGray));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 2 || inner.width == 0 { return; }
        let body = Rect::new(inner.x, inner.y, inner.width, inner.height - 1);
        self.height = body.height as usize;
        let rows = self.rows(snap, inner.width as usize);
        self.top = self.top.min(rows.len().saturating_sub(self.height));
        let end = (self.top + self.height).min(rows.len());
        let hint = format!(" Esc close   ·   ↑↓ scroll   {end}/{}", rows.len());
        f.render_widget(Paragraph::new(rows.into_iter().skip(self.top).take(self.height).collect::<Vec<_>>()), body);
        let footer = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        hits.close_details = Some(Rect { width: inner.width.min(10), ..footer });
        f.render_widget(Paragraph::new(line(hint, Color::Cyan)), footer);
    }
}
