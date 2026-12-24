//! Direct, read-only views of the operator's brief, agents' worktrees, and standing owed schedules.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    Brief,
    Worktrees,
    Owed,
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
            View::Owed => {
                let now = snap.schedules_at_ms;
                let offset = local_offset_s(now);
                let alerts = snap.schedules.iter().filter(|s| s.attention(now).is_some()).count();
                let severe = snap.schedules.iter().any(|s| matches!(s.attention(now), Some("failed" | "lost" | "stopped" | "needs_review")));
                let mut header = vec![Span::styled(
                    format!("OWED  ·  {} repeating", snap.schedules.len()),
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )];
                if alerts > 0 {
                    header.push(Span::styled(
                        format!("  ·  ▲ {alerts} need attention"),
                        Style::default().fg(if severe { Color::Red } else { Color::Yellow }).add_modifier(Modifier::BOLD),
                    ));
                }
                rows.push(Line::from(header));
                if snap.schedules.is_empty() {
                    rows.push(Line::default());
                    rows.push(line("No standing repeating schedules.", Color::Gray));
                    rows.push(line("Standing agents arm routines with subscribe(..., repeat: true).", Color::DarkGray));
                } else {
                    let mut ordered: Vec<&kernel::agent::Schedule> = snap.schedules.iter().collect();
                    ordered.sort_by_key(|s| {
                        let prio = match s.attention(now) {
                            Some("failed" | "lost" | "stopped" | "needs_review") => 0u8,
                            Some("capped" | "overdue") => 1u8,
                            _ => 2u8,
                        };
                        (prio, s.next.unwrap_or(u64::MAX))
                    });
                    for s in ordered {
                        rows.push(Line::default());
                        let short = &s.by[..s.by.len().min(8)];
                        let name = match &s.label {
                            Some(l) if !l.is_empty() => format!("{} {short}", prompt::for_terminal(l)),
                            _ => short.to_string(),
                        };
                        let (badge, badge_color) = match s.attention(now) {
                            Some("stopped") => ("! STOPPED (unarmed)".to_string(), Color::Red),
                            Some("needs_review") => ("! NEEDS REVIEW".to_string(), Color::Red),
                            Some("failed") => ("! FAILED".to_string(), Color::Red),
                            Some("lost") => ("! LOST".to_string(), Color::Red),
                            Some("capped") => ("! CAPPED".to_string(), Color::Yellow),
                            Some("overdue") => {
                                let over = s.overdue_ms(now).map(fmt_dur_ms).unwrap_or_else(|| "0s".into());
                                (format!("▲ OVERDUE {over}"), Color::Yellow)
                            }
                            _ if s.last_how.as_deref() == Some("open") => ("● running".to_string(), Color::Green),
                            _ => ("✓ ok".to_string(), Color::Green),
                        };
                        let title = Line::from(vec![
                            Span::styled(name, Style::default().fg(Color::LightMagenta).add_modifier(Modifier::BOLD)),
                            Span::raw("  "),
                            Span::styled(badge, Style::default().fg(badge_color).add_modifier(Modifier::BOLD)),
                        ]);
                        rows.extend(wrap_styled_line(title, width));

                        let trigger = match (s.every, s.filter.is_some()) {
                            (Some(ms), true) => format!("every {} + filter", fmt_dur_ms(ms)),
                            (Some(ms), false) => format!("every {}", fmt_dur_ms(ms)),
                            (None, true) => "on filter".into(),
                            (None, false) => "—".into(),
                        };
                        let last = match (s.last_fired, s.last_how.as_deref()) {
                            (Some(ms), Some(how)) => format!("{} ({how})", feed_stamp(Some(ms), now, offset)),
                            (Some(ms), None) => feed_stamp(Some(ms), now, offset),
                            (None, _) => "never".into(),
                        };
                        let next = if s.stopped {
                            "stopped by agent".into()
                        } else if s.needs_review {
                            "after a person's wake".into()
                        } else if s.last_how.as_deref() == Some("open") {
                            "running now".into()
                        } else if let Some(over) = s.overdue_ms(now) {
                            format!("overdue by {}", fmt_dur_ms(over))
                        } else if let Some(n) = s.next {
                            format!("in {}", fmt_dur_ms(n.saturating_sub(now)))
                        } else {
                            "—".into()
                        };
                        text_rows(&mut rows, &format!("{trigger}  ·  last {last}  ·  next {next}"), width);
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
