//! Unified TUI Agent Chat modal.
//!
//! Lazy-loads durable profile chat history (`<profile_dir>/chat.jsonl`) and
//! active peers on open (zero background I/O while closed), shows a color-coded
//! message feed with vim scrolling, and provides an inline quick-compose bar
//! targeting any peer or `@all (broadcast)`.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::*;
use tui_input::backend::crossterm::EventHandler;
use tui_input::Input;
use unicode_width::UnicodeWidthChar;

use crate::session::chat::{ChatKind, ChatMessage, PeerSummary, HUMAN_SENDER_ID};
use crate::tui::components::render_text_field_with_ghost;
use crate::tui::styles::Theme;

/// Compose destination selectable via `Tab` / `Shift+Tab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentChatTarget {
    Peer {
        id: String,
        title: String,
        tool: String,
    },
    BroadcastAll,
}

impl AgentChatTarget {
    pub fn label(&self) -> String {
        match self {
            Self::BroadcastAll => "@all (broadcast)".to_string(),
            Self::Peer { title, tool, .. } => {
                if tool.is_empty() {
                    title.clone()
                } else {
                    format!("{title} ({tool})")
                }
            }
        }
    }

    pub fn peer_id(&self) -> Option<&str> {
        match self {
            Self::Peer { id, .. } => Some(id.as_str()),
            Self::BroadcastAll => None,
        }
    }
}

/// High-level actions emitted by [`AgentChatDialog`] to `HomeView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentChatAction {
    Continue,
    Close,
    Refresh,
    Send {
        target: AgentChatTarget,
        body: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusTone {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpanTone {
    Dimmed,
    Text,
    Human,
    Peer(usize),
    AskBadge,
    ReplyBadge,
    BroadcastBadge,
    MessageBadge,
}

#[derive(Debug, Clone)]
struct StyledSegment {
    tone: SpanTone,
    text: String,
}

#[derive(Debug, Clone)]
struct CachedFeedLine {
    segments: Vec<StyledSegment>,
}

pub struct AgentChatDialog {
    profile: String,
    focused_session: Option<(String, String)>,
    filter_to_focused: bool,
    peers: Vec<PeerSummary>,
    messages: Vec<ChatMessage>,
    targets: Vec<AgentChatTarget>,
    selected_target: usize,
    compose_focused: bool,
    compose_input: Input,
    loading: bool,
    sending: bool,
    status: Option<(StatusTone, String)>,
    scroll: usize,
    visible_rows: usize,
    wrap_width: usize,
    revision: u64,
    cached_revision: u64,
    wrapped: Vec<CachedFeedLine>,
    follow_tail: bool,
    dialog_area: Rect,
    target_area: Rect,
    input_area: Rect,
}

impl AgentChatDialog {
    /// Construct a dialog in lazy-loading state for `profile`.
    ///
    /// `initial_peers` optionally seeds the compose target cycle immediately
    /// from in-memory `HomeView` instances before the background
    /// `chat::list_peers` + `chat::list_messages` load finishes.
    pub fn new(
        profile: String,
        focused_session: Option<(String, String)>,
        filter_to_focused: bool,
        initial_peers: Vec<PeerSummary>,
    ) -> Self {
        let filter_active = filter_to_focused && focused_session.is_some();
        let mut dialog = Self {
            profile,
            focused_session,
            filter_to_focused: filter_active,
            peers: initial_peers,
            messages: Vec::new(),
            targets: Vec::new(),
            selected_target: 0,
            compose_focused: false,
            compose_input: Input::default(),
            loading: true,
            sending: false,
            status: None,
            scroll: 0,
            visible_rows: 1,
            wrap_width: 0,
            revision: 1,
            cached_revision: 0,
            wrapped: Vec::new(),
            follow_tail: true,
            dialog_area: Rect::default(),
            target_area: Rect::default(),
            input_area: Rect::default(),
        };
        let preferred_peer = dialog.focused_session.as_ref().map(|(id, _)| id.clone());
        dialog.rebuild_targets(preferred_peer.as_deref(), true);
        dialog
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn focused_session_id(&self) -> Option<&str> {
        self.focused_session.as_ref().map(|(id, _)| id.as_str())
    }

    pub fn is_composing(&self) -> bool {
        self.compose_focused
    }

    pub fn is_filtered(&self) -> bool {
        self.filter_to_focused && self.focused_session.is_some()
    }

    pub fn selected_target(&self) -> &AgentChatTarget {
        self.targets
            .get(self.selected_target)
            .unwrap_or(&AgentChatTarget::BroadcastAll)
    }

    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub fn set_info_status(&mut self, message: impl Into<String>) {
        self.status = Some((StatusTone::Info, message.into()));
    }

    pub fn apply_loaded(&mut self, peers: Vec<PeerSummary>, messages: Vec<ChatMessage>) {
        let current_peer = self.selected_target().peer_id().map(str::to_string);
        let was_broadcast = matches!(self.selected_target(), AgentChatTarget::BroadcastAll);
        self.peers = peers;
        self.messages = messages;
        self.loading = false;
        if let Some(peer_id) = current_peer.as_deref() {
            self.rebuild_targets(Some(peer_id), false);
        } else if was_broadcast {
            self.rebuild_targets(None, false);
        } else {
            let preferred = self.focused_session.as_ref().map(|(id, _)| id.clone());
            self.rebuild_targets(preferred.as_deref(), true);
        }
        self.bump_revision();
    }

    pub fn apply_load_error(&mut self, error: String) {
        self.loading = false;
        self.status = Some((StatusTone::Error, format!("Failed to load chat: {error}")));
        self.bump_revision();
    }

    pub fn finish_send(&mut self, result: Result<String, String>, draft_on_error: String) {
        self.sending = false;
        match result {
            Ok(msg) => {
                self.status = Some((StatusTone::Success, msg));
                self.follow_tail = true;
            }
            Err(err) => {
                if self.compose_input.value().is_empty() && !draft_on_error.is_empty() {
                    self.compose_input = Input::new(draft_on_error);
                }
                self.status = Some((StatusTone::Error, format!("Send failed: {err}")));
            }
        }
    }

    fn rebuild_targets(&mut self, preferred_peer_id: Option<&str>, prefer_focused_fallback: bool) {
        let mut next: Vec<AgentChatTarget> = self
            .peers
            .iter()
            .filter(|peer| peer.state != "trashed")
            .map(|peer| AgentChatTarget::Peer {
                id: peer.id.clone(),
                title: peer.title.clone(),
                tool: peer.tool.clone(),
            })
            .collect();
        next.push(AgentChatTarget::BroadcastAll);

        let selected = if let Some(target_id) = preferred_peer_id {
            next.iter()
                .position(|t| t.peer_id() == Some(target_id))
                .unwrap_or(next.len().saturating_sub(1))
        } else if prefer_focused_fallback {
            self.focused_session
                .as_ref()
                .and_then(|(id, _)| next.iter().position(|t| t.peer_id() == Some(id.as_str())))
                .unwrap_or(next.len().saturating_sub(1))
        } else {
            next.len().saturating_sub(1)
        };

        self.targets = next;
        self.selected_target = selected;
    }

    fn cycle_target(&mut self, forward: bool) {
        if self.targets.is_empty() {
            return;
        }
        let len = self.targets.len();
        self.selected_target = if forward {
            (self.selected_target + 1) % len
        } else {
            (self.selected_target + len - 1) % len
        };
    }

    fn filtered_message_count(&self) -> usize {
        if let (true, Some((peer_id, _))) = (self.filter_to_focused, self.focused_session.as_ref())
        {
            self.messages
                .iter()
                .filter(|m| {
                    m.from_id == *peer_id
                        || m.to_id.as_deref() == Some(peer_id.as_str())
                        || m.to_id.is_none()
                })
                .count()
        } else {
            self.messages.len()
        }
    }

    fn filtered_messages(&self) -> Vec<&ChatMessage> {
        if let (true, Some((peer_id, _))) = (self.filter_to_focused, self.focused_session.as_ref())
        {
            self.messages
                .iter()
                .filter(|m| {
                    m.from_id == *peer_id
                        || m.to_id.as_deref() == Some(peer_id.as_str())
                        || m.to_id.is_none()
                })
                .collect()
        } else {
            self.messages.iter().collect()
        }
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    fn max_scroll(&self) -> usize {
        self.wrapped.len().saturating_sub(self.visible_rows)
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = if delta < 0 {
            self.scroll.saturating_sub(delta.unsigned_abs())
        } else {
            self.scroll.saturating_add(delta as usize)
        }
        .min(self.max_scroll());
        self.follow_tail = self.scroll == self.max_scroll();
    }

    pub fn scroll_wheel(&mut self, down: bool) {
        self.scroll_by(if down { 3 } else { -3 });
    }

    pub fn handle_paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.compose_focused = true;
        super::paste_into_input(&mut self.compose_input, text);
    }

    pub fn handle_click(&mut self, col: u16, row: u16) -> AgentChatAction {
        let pos = Position::from((col, row));
        if self.dialog_area.width > 0 && !self.dialog_area.contains(pos) {
            return AgentChatAction::Close;
        }
        if self.target_area.contains(pos) {
            self.cycle_target(true);
            return AgentChatAction::Continue;
        }
        if self.input_area.contains(pos) {
            self.compose_focused = true;
            return AgentChatAction::Continue;
        }
        AgentChatAction::Continue
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AgentChatAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // Ctrl+Y acts as a crisp open/close toggle (mirroring Ctrl+K on the palette).
        if ctrl && matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return AgentChatAction::Close;
        }

        if self.compose_focused {
            return self.handle_compose_key(key);
        }

        match key.code {
            KeyCode::Esc => AgentChatAction::Close,
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_by(-1);
                AgentChatAction::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_by(1);
                AgentChatAction::Continue
            }
            KeyCode::PageUp => {
                self.scroll_by(-(self.visible_rows.max(2) as isize / 2));
                AgentChatAction::Continue
            }
            KeyCode::PageDown => {
                self.scroll_by(self.visible_rows.max(2) as isize / 2);
                AgentChatAction::Continue
            }
            KeyCode::Char('u') if !ctrl => {
                self.scroll_by(-(self.visible_rows.max(2) as isize / 2));
                AgentChatAction::Continue
            }
            KeyCode::Char('u' | 'U') if ctrl => {
                self.scroll_by(-(self.visible_rows.max(2) as isize / 2));
                AgentChatAction::Continue
            }
            KeyCode::Char('d' | 'D') if ctrl => {
                self.scroll_by(self.visible_rows.max(2) as isize / 2);
                AgentChatAction::Continue
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.scroll = 0;
                self.follow_tail = false;
                AgentChatAction::Continue
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.scroll = self.max_scroll();
                self.follow_tail = true;
                AgentChatAction::Continue
            }
            KeyCode::Char('f' | 'F') => {
                if self.focused_session.is_some() {
                    self.filter_to_focused = !self.filter_to_focused;
                    self.follow_tail = true;
                    self.bump_revision();
                } else {
                    self.status = Some((
                        StatusTone::Info,
                        "Select a session to filter by peer".to_string(),
                    ));
                }
                AgentChatAction::Continue
            }
            KeyCode::Char('r' | 'R') => {
                self.loading = true;
                self.status = Some((StatusTone::Info, "Refreshing chat feed…".to_string()));
                AgentChatAction::Refresh
            }
            KeyCode::Char('s' | 'S') | KeyCode::Enter => {
                self.compose_focused = true;
                AgentChatAction::Continue
            }
            KeyCode::Tab => {
                self.cycle_target(true);
                AgentChatAction::Continue
            }
            KeyCode::BackTab => {
                self.cycle_target(false);
                AgentChatAction::Continue
            }
            _ => AgentChatAction::Continue,
        }
    }

    fn handle_compose_key(&mut self, key: KeyEvent) -> AgentChatAction {
        match key.code {
            KeyCode::Esc => {
                self.compose_focused = false;
                AgentChatAction::Continue
            }
            KeyCode::Tab => {
                self.cycle_target(true);
                AgentChatAction::Continue
            }
            KeyCode::BackTab => {
                self.cycle_target(false);
                AgentChatAction::Continue
            }
            KeyCode::PageUp => {
                self.scroll_by(-(self.visible_rows.max(2) as isize / 2));
                AgentChatAction::Continue
            }
            KeyCode::PageDown => {
                self.scroll_by(self.visible_rows.max(2) as isize / 2);
                AgentChatAction::Continue
            }
            KeyCode::Enter => {
                if self.sending {
                    self.status = Some((StatusTone::Info, "Sending previous message…".to_string()));
                    return AgentChatAction::Continue;
                }
                let body = self.compose_input.value().trim().to_string();
                if body.is_empty() {
                    self.status = Some((
                        StatusTone::Info,
                        "Type a message before pressing Enter".to_string(),
                    ));
                    return AgentChatAction::Continue;
                }
                let target = self.selected_target().clone();
                let target_label = target.label();
                self.compose_input.reset();
                self.sending = true;
                self.status = Some((StatusTone::Info, format!("Sending to {target_label}…")));
                AgentChatAction::Send { target, body }
            }
            _ => {
                self.compose_input.handle_event(&Event::Key(key));
                AgentChatAction::Continue
            }
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        if area.width < 12 || area.height < 8 {
            self.dialog_area = Rect::default();
            self.target_area = Rect::default();
            self.input_area = Rect::default();
            return;
        }

        let card_bg = theme.sidebar_bg();
        let target_w = ((u32::from(area.width) * 84) / 100) as u16;
        let max_w = area.width.saturating_sub(4).max(1).min(area.width);
        let width = target_w.clamp(48, 118).min(max_w);

        let target_h = ((u32::from(area.height) * 82) / 100) as u16;
        let max_h = area.height.saturating_sub(2).max(1).min(area.height);
        let height = target_h.clamp(14, 44).min(max_h);

        let dialog_area = super::centered_rect(area, width, height);
        self.dialog_area = dialog_area;

        // Subtle backdrop dim behind the floating card.
        {
            let buf = frame.buffer_mut();
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    let cell = &mut buf[(x, y)];
                    cell.set_style(cell.style().add_modifier(Modifier::DIM));
                }
            }
        }
        frame.render_widget(Clear, dialog_area);

        let visible_count = self.filtered_message_count();
        let filter_label = match (self.filter_to_focused, self.focused_session.as_ref()) {
            (true, Some((_, title))) => format!("Session: {title}"),
            _ => "All".to_string(),
        };
        let title = format!(
            " Agent Chat · {} · {} ({}) ",
            self.profile, filter_label, visible_count
        );

        let cap_style = Style::default()
            .fg(theme.help_key)
            .bg(theme.keycap_bg())
            .bold();
        let lbl_style = Style::default().fg(theme.dimmed).bg(card_bg);
        let bottom_hints = if self.compose_focused {
            Line::from(vec![
                Span::styled(" Tab ", cap_style),
                Span::styled(" target  ", lbl_style),
                Span::styled(" Enter ", cap_style),
                Span::styled(" send  ", lbl_style),
                Span::styled(" Esc ", cap_style),
                Span::styled(" back ", lbl_style),
            ])
        } else {
            Line::from(vec![
                Span::styled(" j/k ", cap_style),
                Span::styled(" scroll  ", lbl_style),
                Span::styled(" f ", cap_style),
                Span::styled(" filter  ", lbl_style),
                Span::styled(" r ", cap_style),
                Span::styled(" refresh  ", lbl_style),
                Span::styled(" s/Enter ", cap_style),
                Span::styled(" compose  ", lbl_style),
                Span::styled(" Esc ", cap_style),
                Span::styled(" close ", lbl_style),
            ])
        }
        .right_aligned();

        let block = Block::default()
            .style(Style::default().bg(card_bg))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent).bg(card_bg))
            .title(title)
            .title_style(Style::default().fg(theme.title).bold())
            .title_bottom(bottom_hints);
        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let has_status = self.status.is_some();
        let boxed_compose = inner.height >= 12;
        let h_margin = if inner.width >= 60 { 2 } else { 1 };

        let mut constraints = Vec::with_capacity(7);
        constraints.push(Constraint::Length(1)); // header summary
        constraints.push(Constraint::Length(1)); // top dotted divider
        constraints.push(Constraint::Min(1)); // message feed
        constraints.push(Constraint::Length(1)); // bottom dotted divider
        if has_status {
            constraints.push(Constraint::Length(1)); // feedback/status line
        }
        constraints.push(Constraint::Length(1)); // compose target row
        constraints.push(Constraint::Length(if boxed_compose { 3 } else { 1 })); // compose input

        let chunks = Layout::vertical(constraints)
            .horizontal_margin(h_margin)
            .split(inner);

        let mut idx = 0;
        let header_area = chunks[idx];
        idx += 1;
        let top_sep_area = chunks[idx];
        idx += 1;
        let feed_area = chunks[idx];
        idx += 1;
        let bot_sep_area = chunks[idx];
        idx += 1;
        let status_area = if has_status {
            let rect = chunks[idx];
            idx += 1;
            Some(rect)
        } else {
            None
        };
        let target_area = chunks[idx];
        idx += 1;
        let input_area = chunks[idx];
        self.target_area = target_area;
        self.input_area = input_area;

        // 1. Header bar with Kanagawa pill badge
        let peer_count = self.peers.len();
        let mut header_spans = vec![
            Span::styled(
                if self.is_filtered() {
                    " [Filter: session] "
                } else {
                    " [All profile] "
                },
                Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
            ),
            Span::styled(" ", Style::default().bg(card_bg)),
            Span::styled(
                format!(
                    "{} {} · {} {}",
                    peer_count,
                    if peer_count == 1 { "peer" } else { "peers" },
                    visible_count,
                    if visible_count == 1 { "msg" } else { "msgs" }
                ),
                Style::default().fg(theme.dimmed).bg(card_bg),
            ),
        ];
        if self.loading {
            header_spans.push(Span::styled(
                " · Loading…",
                Style::default().fg(theme.waiting).bg(card_bg),
            ));
        } else if self.sending {
            header_spans.push(Span::styled(
                " · Sending…",
                Style::default().fg(theme.waiting).bg(card_bg),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(header_spans)).style(Style::default().bg(card_bg)),
            header_area,
        );

        // 2. Top dotted Kanagawa separator
        let sep = "┄".repeat(top_sep_area.width as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                sep.as_str(),
                Style::default().fg(theme.chrome_border()).bg(card_bg),
            ))),
            top_sep_area,
        );

        // 3. Scrollable color-coded message feed
        self.visible_rows = feed_area.height.max(1) as usize;
        let wrap_width = feed_area.width.max(1) as usize;
        if self.cached_revision != self.revision || self.wrap_width != wrap_width {
            let followed = self.follow_tail;
            self.rebuild_feed(wrap_width);
            if followed {
                self.scroll = self.max_scroll();
            } else {
                self.scroll = self.scroll.min(self.max_scroll());
            }
        }

        let visible_lines: Vec<Line<'static>> = self
            .wrapped
            .iter()
            .skip(self.scroll)
            .take(self.visible_rows)
            .map(|row| {
                let spans: Vec<Span<'static>> = row
                    .segments
                    .iter()
                    .map(|seg| {
                        Span::styled(
                            seg.text.clone(),
                            style_for_tone(seg.tone, theme).bg(card_bg),
                        )
                    })
                    .collect();
                Line::from(spans)
            })
            .collect();
        frame.render_widget(
            Paragraph::new(visible_lines).style(Style::default().bg(card_bg)),
            feed_area,
        );

        // 4. Bottom dotted separator
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                sep,
                Style::default().fg(theme.chrome_border()).bg(card_bg),
            ))),
            bot_sep_area,
        );

        // 5. Status / feedback line
        if let (Some(rect), Some((tone, text))) = (status_area, self.status.as_ref()) {
            let style = match tone {
                StatusTone::Info => Style::default().fg(theme.dimmed).bg(card_bg),
                StatusTone::Success => Style::default().fg(theme.running).bg(card_bg),
                StatusTone::Error => Style::default().fg(theme.error).bg(card_bg),
            };
            frame.render_widget(Paragraph::new(text.as_str()).style(style), rect);
        }

        // 6. Inline quick-compose target row
        let target_label = self.selected_target().label();
        let target_style = if self.compose_focused {
            Style::default().fg(theme.accent).bg(theme.pill_bg()).bold()
        } else {
            Style::default().fg(theme.title).bg(theme.pill_bg())
        };
        let target_line = Line::from(vec![
            Span::styled("To: ", Style::default().fg(theme.dimmed).bg(card_bg)),
            Span::styled(format!("[{target_label}]"), target_style),
            Span::styled("  ", Style::default().bg(card_bg)),
            Span::styled(" Tab ", cap_style),
            Span::styled(" switch", lbl_style),
        ]);
        frame.render_widget(
            Paragraph::new(target_line).style(Style::default().bg(card_bg)),
            target_area,
        );

        // 7. Inline quick-compose input (bordered well when space allows)
        let placeholder = if self.compose_focused {
            None
        } else {
            Some("Press [s] or [Enter] to compose…")
        };
        let ghost = if self.compose_focused && self.compose_input.value().is_empty() {
            Some("Type a message, Enter to send…")
        } else {
            None
        };
        let field_rect = if boxed_compose {
            let border_fg = if self.compose_focused {
                theme.accent
            } else {
                theme.chrome_border()
            };
            let compose_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(border_fg).bg(card_bg))
                .style(Style::default().bg(theme.background));
            let inner_well = compose_block.inner(input_area);
            frame.render_widget(compose_block, input_area);
            inner_well
        } else {
            input_area
        };
        if field_rect.width > 0 && field_rect.height > 0 {
            render_text_field_with_ghost(
                frame,
                field_rect,
                ">",
                &self.compose_input,
                self.compose_focused,
                placeholder,
                ghost,
                theme,
            );
        }
    }

    fn rebuild_feed(&mut self, width: usize) {
        self.wrapped.clear();
        let messages: Vec<ChatMessage> = self.filtered_messages().into_iter().cloned().collect();

        if messages.is_empty() {
            let empty_msg = if self.loading {
                "Loading chat history…".to_string()
            } else if let (true, Some((_, title))) =
                (self.filter_to_focused, self.focused_session.as_ref())
            {
                format!(
                    "No messages involving '{title}' yet. Press [f] for all profile messages or [s] to send one."
                )
            } else {
                format!(
                    "No chat messages in profile '{}' yet. Press [s] or [Enter] to compose, or run `gato chat` from any agent session.",
                    self.profile
                )
            };
            for row in wrap_text(&empty_msg, width) {
                self.wrapped.push(CachedFeedLine {
                    segments: vec![StyledSegment {
                        tone: SpanTone::Dimmed,
                        text: row,
                    }],
                });
            }
            self.wrap_width = width;
            self.cached_revision = self.revision;
            return;
        }

        let body_width = width.saturating_sub(2).max(1);
        for msg in &messages {
            let ts = msg.ts.with_timezone(&chrono::Local).format("%H:%M:%S");
            let from_tone = actor_tone(&msg.from_id);
            let to_tone = match msg.to_id.as_deref() {
                None => SpanTone::BroadcastBadge,
                Some(to_id) => actor_tone(to_id),
            };
            let (badge_text, badge_tone) = match msg.kind {
                ChatKind::Ask => ("[ask]".to_string(), SpanTone::AskBadge),
                ChatKind::Reply => match msg.reply_to {
                    Some(parent) => (format!("[reply #{parent}]"), SpanTone::ReplyBadge),
                    None => ("[reply]".to_string(), SpanTone::ReplyBadge),
                },
                ChatKind::Broadcast => ("[all]".to_string(), SpanTone::BroadcastBadge),
                ChatKind::Message => ("[msg]".to_string(), SpanTone::MessageBadge),
            };

            let mut header_segments = vec![
                StyledSegment {
                    tone: SpanTone::Dimmed,
                    text: format!("#{} {ts} ", msg.seq),
                },
                StyledSegment {
                    tone: badge_tone,
                    text: format!("{badge_text} "),
                },
                StyledSegment {
                    tone: from_tone,
                    text: msg.from_title.clone(),
                },
            ];
            if !msg.from_tool.is_empty() {
                header_segments.push(StyledSegment {
                    tone: SpanTone::Dimmed,
                    text: format!(" ({})", msg.from_tool),
                });
            }
            header_segments.push(StyledSegment {
                tone: SpanTone::Dimmed,
                text: " -> ".to_string(),
            });
            header_segments.push(StyledSegment {
                tone: to_tone,
                text: msg.to_title.clone(),
            });
            if !msg.delivered {
                header_segments.push(StyledSegment {
                    tone: SpanTone::Dimmed,
                    text: " (inbox)".to_string(),
                });
            }

            self.wrapped.push(CachedFeedLine {
                segments: header_segments,
            });

            for row in wrap_text(&msg.body, body_width) {
                self.wrapped.push(CachedFeedLine {
                    segments: vec![StyledSegment {
                        tone: SpanTone::Text,
                        text: format!("  {row}"),
                    }],
                });
            }

            self.wrapped.push(CachedFeedLine {
                segments: Vec::new(),
            });
        }

        // Remove trailing blank spacer so `follow_tail` lands cleanly on the last message line.
        if self
            .wrapped
            .last()
            .is_some_and(|line| line.segments.is_empty())
        {
            self.wrapped.pop();
        }

        self.wrap_width = width;
        self.cached_revision = self.revision;
    }
}

fn actor_tone(id: &str) -> SpanTone {
    if id == HUMAN_SENDER_ID {
        return SpanTone::Human;
    }
    let hash = id.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    });
    SpanTone::Peer(hash % 5)
}

fn style_for_tone(tone: SpanTone, theme: &Theme) -> Style {
    match tone {
        SpanTone::Dimmed => Style::default().fg(theme.dimmed),
        SpanTone::Text => Style::default().fg(theme.text),
        SpanTone::Human => Style::default().fg(theme.title).bold(),
        SpanTone::Peer(slot) => {
            let color = match slot {
                0 => theme.accent,
                1 => theme.running,
                2 => theme.branch,
                3 => theme.waiting,
                _ => theme.group,
            };
            Style::default().fg(color).bold()
        }
        SpanTone::AskBadge => Style::default().fg(theme.waiting).bold(),
        SpanTone::ReplyBadge => Style::default().fg(theme.running).bold(),
        SpanTone::BroadcastBadge => Style::default().fg(theme.branch).bold(),
        SpanTone::MessageBadge => Style::default().fg(theme.dimmed),
    }
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            rows.push(String::new());
            continue;
        }
        let mut row = String::new();
        let mut row_width = 0usize;
        for ch in line.chars() {
            let char_width = ch.width().unwrap_or(0);
            if row_width + char_width > width && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                row_width = 0;
            }
            row.push(ch);
            row_width += char_width;
        }
        rows.push(row);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn peer(id: &str, title: &str, tool: &str) -> PeerSummary {
        PeerSummary {
            id: id.to_string(),
            title: title.to_string(),
            tool: tool.to_string(),
            status: "idle".to_string(),
            state: "live".to_string(),
            group: String::new(),
            path: "/repo".to_string(),
            is_self: false,
            is_structured: false,
            unread: 0,
        }
    }

    fn msg(
        seq: u64,
        from_id: &str,
        from_title: &str,
        to_id: Option<&str>,
        to_title: &str,
        kind: ChatKind,
        reply_to: Option<u64>,
        body: &str,
    ) -> ChatMessage {
        ChatMessage {
            seq,
            ts: Utc::now(),
            from_id: from_id.to_string(),
            from_title: from_title.to_string(),
            from_tool: "claude".to_string(),
            to_id: to_id.map(str::to_string),
            to_group: None,
            to_title: to_title.to_string(),
            reply_to,
            kind,
            body: body.to_string(),
            delivered: true,
        }
    }

    fn render_to_string(dialog: &mut AgentChatDialog, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = Theme::default();
        terminal
            .draw(|frame| {
                dialog.render(frame, frame.area(), &theme);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn browse_mode_vim_scroll_and_controls() {
        let peers = vec![
            peer("a", "backend", "claude"),
            peer("b", "frontend", "codex"),
        ];
        let mut dialog = AgentChatDialog::new(
            "main".to_string(),
            Some(("a".to_string(), "backend".to_string())),
            false,
            peers.clone(),
        );
        let messages: Vec<ChatMessage> = (1..=20)
            .map(|seq| {
                msg(
                    seq,
                    "a",
                    "backend",
                    Some("b"),
                    "frontend",
                    ChatKind::Message,
                    None,
                    &format!("Message number {seq}"),
                )
            })
            .collect();
        dialog.apply_loaded(peers, messages);

        // Render once to compute wrap cache + visible rows.
        let _ = render_to_string(&mut dialog, 80, 20);
        let bottom = dialog.scroll;
        assert!(bottom > 0, "20 messages should overflow a 20-row modal");

        // `g` jumps to top, `j` moves down, `k` moves up, `G` jumps to tail.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('g'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.scroll, 0);
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('j'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.scroll, 1);
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('k'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.scroll, 0);
        assert_eq!(
            dialog.handle_key(key(KeyCode::PageDown)),
            AgentChatAction::Continue
        );
        assert!(dialog.scroll > 0);
        assert_eq!(
            dialog.handle_key(key(KeyCode::PageUp)),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.scroll, 0);
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('G'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.scroll, bottom);

        // `r` requests refresh, `Esc` / `Ctrl+Y` close.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('r'))),
            AgentChatAction::Refresh
        );
        assert_eq!(dialog.handle_key(key(KeyCode::Esc)), AgentChatAction::Close);
        assert_eq!(dialog.handle_key(ctrl_key('y')), AgentChatAction::Close);
    }

    #[test]
    fn compose_mode_focus_cycle_send_and_escape() {
        let peers = vec![
            peer("a", "backend", "claude"),
            peer("b", "frontend", "codex"),
        ];
        let mut dialog = AgentChatDialog::new(
            "main".to_string(),
            Some(("a".to_string(), "backend".to_string())),
            true,
            peers,
        );
        assert!(!dialog.is_composing());
        assert_eq!(dialog.selected_target().peer_id(), Some("a"));

        // `s` focuses compose input.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('s'))),
            AgentChatAction::Continue
        );
        assert!(dialog.is_composing());

        // `Tab` cycles through peers and `@all (broadcast)`.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Tab)),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.selected_target().peer_id(), Some("b"));
        assert_eq!(
            dialog.handle_key(key(KeyCode::Tab)),
            AgentChatAction::Continue
        );
        assert_eq!(*dialog.selected_target(), AgentChatTarget::BroadcastAll);
        assert_eq!(
            dialog.handle_key(key(KeyCode::BackTab)),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.selected_target().peer_id(), Some("b"));

        // Typing + Enter sends to selected peer.
        for ch in "hello peer".chars() {
            assert_eq!(
                dialog.handle_key(key(KeyCode::Char(ch))),
                AgentChatAction::Continue
            );
        }
        assert_eq!(
            dialog.handle_key(key(KeyCode::Enter)),
            AgentChatAction::Send {
                target: AgentChatTarget::Peer {
                    id: "b".to_string(),
                    title: "frontend".to_string(),
                    tool: "codex".to_string(),
                },
                body: "hello peer".to_string(),
            }
        );
        assert!(dialog.sending);

        // First Esc exits compose mode; second Esc closes the modal.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Esc)),
            AgentChatAction::Continue
        );
        assert!(!dialog.is_composing());
        assert_eq!(dialog.handle_key(key(KeyCode::Esc)), AgentChatAction::Close);
    }

    #[test]
    fn filter_toggles_between_all_and_focused_session() {
        let peers = vec![
            peer("a", "backend", "claude"),
            peer("b", "frontend", "codex"),
            peer("c", "worker", "gemini"),
        ];
        let mut dialog = AgentChatDialog::new(
            "main".to_string(),
            Some(("a".to_string(), "backend".to_string())),
            false,
            peers.clone(),
        );
        dialog.apply_loaded(
            peers,
            vec![
                msg(
                    1,
                    "a",
                    "backend",
                    Some("b"),
                    "frontend",
                    ChatKind::Ask,
                    None,
                    "from a",
                ),
                msg(
                    2,
                    "b",
                    "frontend",
                    Some("c"),
                    "worker",
                    ChatKind::Message,
                    None,
                    "b to c",
                ),
                msg(
                    3,
                    "c",
                    "worker",
                    None,
                    "@all",
                    ChatKind::Broadcast,
                    None,
                    "for all",
                ),
            ],
        );

        assert!(!dialog.is_filtered());
        assert_eq!(dialog.filtered_messages().len(), 3);

        // Toggle `f` -> focused on session `a` (keeps #1 from a and #3 broadcast, hides #2 b->c).
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('f'))),
            AgentChatAction::Continue
        );
        assert!(dialog.is_filtered());
        let seqs: Vec<u64> = dialog.filtered_messages().iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![1, 3]);

        // Toggle `f` again -> back to all 3 messages.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('f'))),
            AgentChatAction::Continue
        );
        assert!(!dialog.is_filtered());
        assert_eq!(dialog.filtered_messages().len(), 3);
    }

    #[test]
    fn send_error_restores_draft_and_shows_error_status() {
        let mut dialog = AgentChatDialog::new("main".to_string(), None, false, Vec::new());
        dialog.handle_key(key(KeyCode::Enter)); // focus compose
        assert!(dialog.is_composing());
        dialog.handle_paste("check build\nnow");
        assert_eq!(
            dialog.handle_key(key(KeyCode::Enter)),
            AgentChatAction::Send {
                target: AgentChatTarget::BroadcastAll,
                body: "check buildnow".to_string(),
            }
        );
        assert_eq!(dialog.compose_input.value(), "");

        dialog.finish_send(
            Err("pane not running".to_string()),
            "check buildnow".to_string(),
        );
        assert!(!dialog.sending);
        assert_eq!(dialog.compose_input.value(), "check buildnow");
        assert!(matches!(
            dialog.status.as_ref(),
            Some((StatusTone::Error, s)) if s.contains("pane not running")
        ));
    }

    #[test]
    fn render_includes_badges_and_compose_bar() {
        let peers = vec![
            peer("a", "backend", "claude"),
            peer("b", "frontend", "codex"),
        ];
        let mut dialog = AgentChatDialog::new(
            "main".to_string(),
            Some(("a".to_string(), "backend".to_string())),
            false,
            peers.clone(),
        );
        dialog.apply_loaded(
            peers,
            vec![
                msg(
                    1,
                    "a",
                    "backend",
                    Some("b"),
                    "frontend",
                    ChatKind::Ask,
                    None,
                    "API ready?",
                ),
                msg(
                    2,
                    "b",
                    "frontend",
                    Some("a"),
                    "backend",
                    ChatKind::Reply,
                    Some(1),
                    "Yes, live.",
                ),
                msg(
                    3,
                    HUMAN_SENDER_ID,
                    "user",
                    None,
                    "@all",
                    ChatKind::Broadcast,
                    None,
                    "Ship it",
                ),
            ],
        );

        let screen = render_to_string(&mut dialog, 100, 28);
        assert!(screen.contains("Agent Chat · main"), "screen:\n{screen}");
        assert!(screen.contains("[ask]"), "missing [ask] badge:\n{screen}");
        assert!(
            screen.contains("[reply #1]"),
            "missing [reply] badge:\n{screen}"
        );
        assert!(screen.contains("[all]"), "missing [all] badge:\n{screen}");
        assert!(
            screen.contains("backend (claude) -> frontend"),
            "missing route:\n{screen}"
        );
        assert!(screen.contains("API ready?"), "missing body:\n{screen}");
        assert!(
            screen.contains("To: [backend (claude)]"),
            "missing compose target:\n{screen}"
        );

        // Narrow terminal must also render without panicking.
        let _ = render_to_string(&mut dialog, 36, 12);
    }
}
