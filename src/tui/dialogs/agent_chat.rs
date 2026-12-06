//! Unified TUI Agent Chat modal.
//!
//! Lazy-loads durable profile chat history (`<profile_dir>/chat.jsonl`) and
//! active peers on open (zero background I/O while closed), shows a color-coded
//! message feed with vim scrolling, and provides an inline quick-compose bar
//! targeting any peer or `@all (broadcast)`.

use std::collections::{HashMap, HashSet};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::*;
use tui_input::backend::crossterm::EventHandler;
use tui_input::Input;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::session::chat::{ChatKind, ChatMessage, PeerSummary, HUMAN_SENDER_ID};
use crate::tui::components::{render_text_field_with_ghost, truncate_to_width};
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
    OpenLazygit,
    Refresh,
    Send {
        target: AgentChatTarget,
        body: String,
        reply_to: Option<u64>,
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
    InlineCode,
    GatoCommand,
    MessageRef,
    Mention,
    FilePath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StyledSegment {
    tone: SpanTone,
    text: String,
}

#[derive(Debug, Clone)]
struct CachedFeedLine {
    msg_seq: Option<u64>,
    rail_tone: Option<SpanTone>,
    is_header: bool,
    segments: Vec<StyledSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplyContext {
    seq: u64,
    sender_title: String,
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
    focused_msg_seq: Option<u64>,
    active_thread_seqs: HashSet<u64>,
    reply_to: Option<ReplyContext>,
    pending_reply_to: Option<ReplyContext>,
    loading: bool,
    sending: bool,
    status: Option<(StatusTone, String)>,
    scroll: usize,
    visible_rows: usize,
    wrap_width: usize,
    revision: u64,
    cached_revision: u64,
    wrapped: Vec<CachedFeedLine>,
    /// Ordered `(msg_seq, start_line, end_line_inclusive)` index rebuilt alongside `wrapped`.
    msg_ranges: Vec<(u64, usize, usize)>,
    follow_tail: bool,
    dialog_area: Rect,
    feed_area: Rect,
    target_area: Rect,
    reply_chip_area: Rect,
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
            focused_msg_seq: None,
            active_thread_seqs: HashSet::new(),
            reply_to: None,
            pending_reply_to: None,
            loading: true,
            sending: false,
            status: None,
            scroll: 0,
            visible_rows: 1,
            wrap_width: 0,
            revision: 1,
            cached_revision: 0,
            wrapped: Vec::new(),
            msg_ranges: Vec::new(),
            follow_tail: true,
            dialog_area: Rect::default(),
            feed_area: Rect::default(),
            target_area: Rect::default(),
            reply_chip_area: Rect::default(),
            input_area: Rect::default(),
        };
        let preferred_peer = dialog.focused_session.as_ref().map(|(id, _)| id.clone());
        dialog.rebuild_targets(preferred_peer.as_deref(), true);
        dialog
    }

    pub fn profile(&self) -> &str {
        &self.profile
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

    pub fn focused_msg_seq(&self) -> Option<u64> {
        self.focused_msg_seq
    }

    pub fn reply_to_seq(&self) -> Option<u64> {
        self.reply_to.as_ref().map(|ctx| ctx.seq)
    }

    pub fn is_in_active_thread(&self, seq: u64) -> bool {
        self.active_thread_seqs.contains(&seq)
    }

    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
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
        self.reconcile_focus_and_thread();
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
                self.pending_reply_to = None;
                self.status = Some((StatusTone::Success, msg));
                self.follow_tail = true;
            }
            Err(err) => {
                if self.compose_input.value().is_empty() && !draft_on_error.is_empty() {
                    self.compose_input = Input::new(draft_on_error);
                }
                if self.reply_to.is_none() {
                    self.reply_to = self.pending_reply_to.take();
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

    fn select_target_by_peer_id(&mut self, peer_id: &str) -> bool {
        if let Some(pos) = self
            .targets
            .iter()
            .position(|t| t.peer_id() == Some(peer_id))
        {
            self.selected_target = pos;
            return true;
        }
        false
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

    fn reconcile_focus_and_thread(&mut self) {
        if let Some(seq) = self.focused_msg_seq {
            let still_visible = self.filtered_messages().iter().any(|m| m.seq == seq);
            if !still_visible {
                self.focused_msg_seq = None;
            }
        }
        self.recompute_active_thread();
    }

    fn recompute_active_thread(&mut self) {
        self.active_thread_seqs.clear();
        let Some(focused) = self.focused_msg_seq else {
            return;
        };
        let visible = self.filtered_messages();
        self.active_thread_seqs = compute_thread_set(&visible, focused);
    }

    fn ensure_focused_visible(&mut self) {
        let Some(focused) = self.focused_msg_seq else {
            return;
        };
        let Some(&(_, start_row, end_row)) = self.msg_ranges.iter().find(|(s, _, _)| *s == focused)
        else {
            return;
        };
        let visible = self.visible_rows.max(1);
        if start_row < self.scroll {
            self.scroll = start_row;
        } else if end_row >= self.scroll + visible {
            let needed = (end_row + 1).saturating_sub(visible);
            // Keep the message header visible if a single message is taller than the viewport.
            self.scroll = needed.min(start_row);
        }
        self.scroll = self.scroll.min(self.max_scroll());
        self.follow_tail = self.scroll == self.max_scroll();
    }

    fn set_focused_message(&mut self, seq: Option<u64>, auto_scroll: bool) {
        if self.focused_msg_seq != seq {
            self.focused_msg_seq = seq;
            self.recompute_active_thread();
        }
        if auto_scroll {
            self.ensure_focused_visible();
        }
    }

    fn move_focus(&mut self, delta: isize) {
        let seqs: Vec<u64> = self.filtered_messages().iter().map(|m| m.seq).collect();
        if seqs.is_empty() {
            self.scroll_by(delta);
            return;
        }

        let next_seq = match self.focused_msg_seq {
            Some(cur) => {
                if let Some(pos) = seqs.iter().position(|&s| s == cur) {
                    let next_pos = if delta < 0 {
                        pos.saturating_sub(delta.unsigned_abs())
                    } else {
                        pos.saturating_add(delta as usize).min(seqs.len() - 1)
                    };
                    seqs[next_pos]
                } else if delta < 0 {
                    *seqs.last().unwrap()
                } else {
                    seqs[0]
                }
            }
            None => {
                if delta < 0 {
                    if self.follow_tail || self.scroll >= self.max_scroll() {
                        *seqs.last().unwrap()
                    } else {
                        // Pick the bottom-most message currently intersecting the viewport.
                        let view_end = self.scroll + self.visible_rows.max(1);
                        self.msg_ranges
                            .iter()
                            .rev()
                            .find(|(_, start, _)| *start < view_end)
                            .map(|(s, _, _)| *s)
                            .unwrap_or(*seqs.last().unwrap())
                    }
                } else if self.scroll == 0 {
                    seqs[0]
                } else {
                    // Pick the top-most message currently intersecting the viewport.
                    self.msg_ranges
                        .iter()
                        .find(|(_, _, end)| *end >= self.scroll)
                        .map(|(s, _, _)| *s)
                        .unwrap_or(seqs[0])
                }
            }
        };

        self.set_focused_message(Some(next_seq), true);
    }

    fn begin_reply_to_seq(&mut self, seq: u64) {
        let msg = self
            .filtered_messages()
            .into_iter()
            .find(|m| m.seq == seq)
            .or_else(|| self.messages.iter().find(|m| m.seq == seq))
            .cloned();
        let Some(msg) = msg else {
            self.compose_focused = true;
            return;
        };

        if msg.from_id != HUMAN_SENDER_ID {
            self.select_target_by_peer_id(&msg.from_id);
        } else if let Some(to_id) = msg.to_id.as_deref() {
            self.select_target_by_peer_id(to_id);
        } else if let Some(pos) = self
            .targets
            .iter()
            .position(|t| matches!(t, AgentChatTarget::BroadcastAll))
        {
            self.selected_target = pos;
        }

        self.reply_to = Some(ReplyContext {
            seq: msg.seq,
            sender_title: msg.from_title,
        });
        self.compose_focused = true;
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
        if self.reply_chip_area.width > 0 && self.reply_chip_area.contains(pos) {
            self.reply_to = None;
            return AgentChatAction::Continue;
        }
        if self.target_area.contains(pos) {
            self.cycle_target(true);
            return AgentChatAction::Continue;
        }
        if self.input_area.contains(pos) {
            self.compose_focused = true;
            return AgentChatAction::Continue;
        }
        if self.feed_area.contains(pos) {
            let line_idx = self
                .scroll
                .saturating_add(row.saturating_sub(self.feed_area.y) as usize);
            if let Some(seq) = self.wrapped.get(line_idx).and_then(|line| line.msg_seq) {
                self.compose_focused = false;
                self.set_focused_message(Some(seq), false);
            }
            return AgentChatAction::Continue;
        }
        AgentChatAction::Continue
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AgentChatAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Ctrl+Y acts as a crisp open/close toggle (mirroring Ctrl+K on the palette).
        if ctrl && !alt && matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return AgentChatAction::Close;
        }
        // Ctrl+G (or raw ASCII BEL 0x07) opens the floating interactive lazygit
        // popup right over Agent Chat (works in both feed browsing and compose mode).
        if crate::tui::lazygit_popup::is_ctrl_g_key(key) {
            return AgentChatAction::OpenLazygit;
        }

        if self.compose_focused {
            return self.handle_compose_key(key);
        }

        match key.code {
            KeyCode::Esc => AgentChatAction::Close,
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_focus(-1);
                AgentChatAction::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_focus(1);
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
                let first_seq = self.filtered_messages().first().map(|m| m.seq);
                self.set_focused_message(first_seq, false);
                AgentChatAction::Continue
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.scroll = self.max_scroll();
                self.follow_tail = true;
                let last_seq = self.filtered_messages().last().map(|m| m.seq);
                self.set_focused_message(last_seq, false);
                AgentChatAction::Continue
            }
            KeyCode::Char('f' | 'F') => {
                if self.focused_session.is_some() {
                    self.filter_to_focused = !self.filter_to_focused;
                    self.follow_tail = true;
                    self.reconcile_focus_and_thread();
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
            KeyCode::Char('s' | 'S') => {
                self.reply_to = None;
                self.compose_focused = true;
                AgentChatAction::Continue
            }
            KeyCode::Char('p' | 'P') => {
                let target_seq = self
                    .focused_msg_seq
                    .or_else(|| self.filtered_messages().last().map(|m| m.seq));
                if let Some(seq) = target_seq {
                    self.set_focused_message(Some(seq), true);
                    self.begin_reply_to_seq(seq);
                } else {
                    self.reply_to = None;
                    self.compose_focused = true;
                }
                AgentChatAction::Continue
            }
            KeyCode::Enter => {
                if let Some(seq) = self.focused_msg_seq {
                    self.begin_reply_to_seq(seq);
                } else {
                    self.reply_to = None;
                    self.compose_focused = true;
                }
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
                if self.reply_to.is_some() {
                    self.reply_to = None;
                } else {
                    self.compose_focused = false;
                }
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
                let reply_ctx = self.reply_to.take();
                let reply_to = reply_ctx.as_ref().map(|ctx| ctx.seq);
                self.pending_reply_to = reply_ctx;
                self.compose_input.reset();
                self.sending = true;
                self.status = Some((
                    StatusTone::Info,
                    match reply_to {
                        Some(seq) => format!("Replying to #{seq} → {target_label}…"),
                        None => format!("Sending to {target_label}…"),
                    },
                ));
                AgentChatAction::Send {
                    target,
                    body,
                    reply_to,
                }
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
            self.feed_area = Rect::default();
            self.target_area = Rect::default();
            self.reply_chip_area = Rect::default();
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
            let esc_lbl = if self.reply_to.is_some() {
                " clear reply "
            } else {
                " back "
            };
            Line::from(vec![
                Span::styled(" Tab ", cap_style),
                Span::styled(" target  ", lbl_style),
                Span::styled(" Enter ", cap_style),
                Span::styled(" send  ", lbl_style),
                Span::styled(" Esc ", cap_style),
                Span::styled(esc_lbl, lbl_style),
            ])
        } else if self.focused_msg_seq.is_some() {
            Line::from(vec![
                Span::styled(" j/k ", cap_style),
                Span::styled(" msg  ", lbl_style),
                Span::styled(" Enter/p ", cap_style),
                Span::styled(" reply  ", lbl_style),
                Span::styled(" s ", cap_style),
                Span::styled(" compose  ", lbl_style),
                Span::styled(" f ", cap_style),
                Span::styled(" filter  ", lbl_style),
                Span::styled(" r ", cap_style),
                Span::styled(" refresh  ", lbl_style),
                Span::styled(" Esc ", cap_style),
                Span::styled(" close ", lbl_style),
            ])
        } else {
            Line::from(vec![
                Span::styled(" j/k ", cap_style),
                Span::styled(" focus  ", lbl_style),
                Span::styled(" p ", cap_style),
                Span::styled(" reply  ", lbl_style),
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
        constraints.push(Constraint::Length(1)); // compose target / reply chip row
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
        self.feed_area = feed_area;
        self.target_area = target_area;
        self.reply_chip_area = Rect::default();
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
        if let Some(focused_seq) = self.focused_msg_seq {
            let thread_len = self.active_thread_seqs.len();
            let thread_note = if thread_len > 1 {
                format!(" · Thread #{focused_seq} ({thread_len})")
            } else {
                format!(" · Focus #{focused_seq}")
            };
            header_spans.push(Span::styled(
                thread_note,
                Style::default().fg(theme.waiting).bg(card_bg).bold(),
            ));
        }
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

        // 3. Scrollable color-coded message feed (cached per `(revision, wrap_width)` — zero per-frame tokenizing!)
        let prev_visible_rows = self.visible_rows;
        self.visible_rows = feed_area.height.max(1) as usize;
        let wrap_width = feed_area.width.max(1) as usize;
        let needs_rebuild = self.cached_revision != self.revision || self.wrap_width != wrap_width;
        if needs_rebuild || self.visible_rows != prev_visible_rows {
            let followed = self.follow_tail;
            if needs_rebuild {
                self.rebuild_feed(wrap_width);
            }
            if followed {
                self.scroll = self.max_scroll();
            } else {
                self.scroll = self.scroll.min(self.max_scroll());
                if self.focused_msg_seq.is_some() {
                    self.ensure_focused_visible();
                }
            }
        }

        let has_focus = self.focused_msg_seq.is_some();
        let visible_lines: Vec<Line<'_>> = self
            .wrapped
            .iter()
            .skip(self.scroll)
            .take(self.visible_rows)
            .map(|row| {
                let is_focused = row.msg_seq.is_some() && row.msg_seq == self.focused_msg_seq;
                let is_in_thread = row
                    .msg_seq
                    .is_some_and(|seq| self.active_thread_seqs.contains(&seq));
                let is_dimmed = has_focus && row.msg_seq.is_some() && !is_in_thread;
                let row_bg = if is_focused && row.is_header {
                    theme.pill_bg()
                } else {
                    card_bg
                };

                let mut spans = Vec::with_capacity(row.segments.len() + 2);
                if let Some(rail_tone) = row.rail_tone {
                    let mut rail_style = style_for_tone(rail_tone, theme, row_bg);
                    if is_dimmed {
                        rail_style = rail_style
                            .remove_modifier(Modifier::BOLD)
                            .add_modifier(Modifier::DIM);
                    } else if is_in_thread {
                        rail_style = rail_style.add_modifier(Modifier::BOLD);
                    }
                    spans.push(Span::styled("┃", rail_style));
                    spans.push(Span::styled(" ", Style::default().bg(row_bg)));
                }
                for seg in &row.segments {
                    let mut style = style_for_tone(seg.tone, theme, row_bg);
                    if is_dimmed {
                        style = style
                            .bg(card_bg)
                            .remove_modifier(Modifier::BOLD)
                            .add_modifier(Modifier::DIM);
                    }
                    spans.push(Span::styled(seg.text.as_str(), style));
                }
                Line::from(spans).style(Style::default().bg(row_bg))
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

        // 6. Inline quick-compose target row (+ active reply chip when replying)
        let target_label = self.selected_target().label();
        let target_style = if self.compose_focused {
            Style::default().fg(theme.accent).bg(theme.pill_bg()).bold()
        } else {
            Style::default().fg(theme.title).bg(theme.pill_bg())
        };
        let target_prefix = format!("[{target_label}]");
        let mut target_spans = vec![
            Span::styled("To: ", Style::default().fg(theme.dimmed).bg(card_bg)),
            Span::styled(target_prefix.clone(), target_style),
        ];
        if let Some(reply_ctx) = &self.reply_to {
            let used_cols = "To: ".width() + target_prefix.width() + 2;
            let avail_chip = (target_area.width as usize).saturating_sub(used_cols);
            let chip_lead = format!(" ↳ Reply to #{} (", reply_ctx.seq);
            let chip_tail = ") · Esc clear ";
            let sender_budget = avail_chip
                .saturating_sub(chip_lead.width() + chip_tail.width())
                .max(4);
            let sender_display = truncate_to_width(&reply_ctx.sender_title, sender_budget);
            let chip_main = format!("{chip_lead}{sender_display})");
            let chip_hint = " · Esc clear ";
            let chip_w = (chip_main.width() + chip_hint.width()).min(avail_chip) as u16;
            if chip_w > 0 && target_area.height > 0 {
                self.reply_chip_area = Rect::new(
                    target_area.x.saturating_add(used_cols as u16),
                    target_area.y,
                    chip_w,
                    1,
                );
            } else {
                self.reply_chip_area = Rect::default();
            }
            target_spans.push(Span::styled("  ", Style::default().bg(card_bg)));
            target_spans.push(Span::styled(
                chip_main,
                Style::default()
                    .fg(theme.running)
                    .bg(theme.pill_bg())
                    .bold(),
            ));
            target_spans.push(Span::styled(
                chip_hint,
                Style::default().fg(theme.dimmed).bg(theme.pill_bg()),
            ));
        } else {
            target_spans.push(Span::styled("  ", Style::default().bg(card_bg)));
            target_spans.push(Span::styled(" Tab ", cap_style));
            target_spans.push(Span::styled(" switch", lbl_style));
        }
        frame.render_widget(
            Paragraph::new(Line::from(target_spans)).style(Style::default().bg(card_bg)),
            target_area,
        );

        // 7. Inline quick-compose input (bordered well when space allows)
        let placeholder = if self.compose_focused {
            None
        } else if self.focused_msg_seq.is_some() {
            Some("Press [Enter]/[p] to reply or [s] to compose…")
        } else {
            Some("Press [s] or [Enter] to compose…")
        };
        let ghost = if self.compose_focused && self.compose_input.value().is_empty() {
            if let Some(reply_ctx) = &self.reply_to {
                Some(format!("Reply to #{}…, Enter to send", reply_ctx.seq))
            } else {
                Some("Type a message, Enter to send…".to_string())
            }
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
                ghost.as_deref(),
                theme,
            );
        }
    }

    fn rebuild_feed(&mut self, width: usize) {
        let mut wrapped = std::mem::take(&mut self.wrapped);
        wrapped.clear();
        let mut msg_ranges = std::mem::take(&mut self.msg_ranges);
        msg_ranges.clear();
        let messages = self.filtered_messages();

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
                wrapped.push(CachedFeedLine {
                    msg_seq: None,
                    rail_tone: None,
                    is_header: false,
                    segments: vec![StyledSegment {
                        tone: SpanTone::Dimmed,
                        text: row,
                    }],
                });
            }
            self.wrapped = wrapped;
            self.msg_ranges = msg_ranges;
            self.wrap_width = width;
            self.cached_revision = self.revision;
            return;
        }

        // Reserve 2 columns for the colored per-agent left rail (`┃ `).
        let body_width = width.saturating_sub(2).max(1);
        for msg in messages {
            let start_line = wrapped.len();
            let ts = msg.ts.with_timezone(&chrono::Local).format("%H:%M:%S");
            let from_tone = actor_tone(&msg.from_id);
            let to_tone = match msg.to_id.as_deref() {
                None => SpanTone::BroadcastBadge,
                Some(to_id) => actor_tone(to_id),
            };
            let (badge_text, badge_tone) = match msg.kind {
                ChatKind::Ask => ("[ask]", SpanTone::AskBadge),
                ChatKind::Reply => ("[reply]", SpanTone::ReplyBadge),
                ChatKind::Broadcast => ("[all]", SpanTone::BroadcastBadge),
                ChatKind::Message => ("[msg]", SpanTone::MessageBadge),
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
            ];
            if let Some(parent) = msg.reply_to {
                header_segments.push(StyledSegment {
                    tone: SpanTone::ReplyBadge,
                    text: format!("↳ #{parent} "),
                });
            }
            header_segments.push(StyledSegment {
                tone: from_tone,
                text: msg.from_title.clone(),
            });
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

            wrapped.push(CachedFeedLine {
                msg_seq: Some(msg.seq),
                rail_tone: Some(from_tone),
                is_header: true,
                segments: header_segments,
            });

            let mut pushed_body = false;
            for logical_line in msg.body.lines() {
                pushed_body = true;
                if logical_line.is_empty() {
                    wrapped.push(CachedFeedLine {
                        msg_seq: Some(msg.seq),
                        rail_tone: Some(from_tone),
                        is_header: false,
                        segments: Vec::new(),
                    });
                    continue;
                }
                let tokens = tokenize_inline_body(logical_line);
                for wrapped_row in wrap_styled_segments(tokens, body_width) {
                    wrapped.push(CachedFeedLine {
                        msg_seq: Some(msg.seq),
                        rail_tone: Some(from_tone),
                        is_header: false,
                        segments: wrapped_row,
                    });
                }
            }
            if !pushed_body {
                wrapped.push(CachedFeedLine {
                    msg_seq: Some(msg.seq),
                    rail_tone: Some(from_tone),
                    is_header: false,
                    segments: Vec::new(),
                });
            }

            let end_line = wrapped.len().saturating_sub(1);
            msg_ranges.push((msg.seq, start_line, end_line));

            wrapped.push(CachedFeedLine {
                msg_seq: None,
                rail_tone: None,
                is_header: false,
                segments: Vec::new(),
            });
        }

        // Remove trailing blank spacer so `follow_tail` lands cleanly on the last message line.
        if wrapped
            .last()
            .is_some_and(|line| line.msg_seq.is_none() && line.segments.is_empty())
        {
            wrapped.pop();
        }

        self.wrapped = wrapped;
        self.msg_ranges = msg_ranges;
        self.wrap_width = width;
        self.cached_revision = self.revision;
    }
}

/// Compute the active thread set for `focused_seq`: includes `focused_seq`, its
/// parent/ancestor `reply_to` chain, all replies referencing `focused_seq`, and
/// any messages sharing the same root `reply_to`.
fn compute_thread_set(messages: &[&ChatMessage], focused_seq: u64) -> HashSet<u64> {
    let parent_map: HashMap<u64, Option<u64>> =
        messages.iter().map(|m| (m.seq, m.reply_to)).collect();

    let resolve_root = |start: u64| -> u64 {
        let mut cur = start;
        let max_hops = parent_map.len().min(64) + 1;
        for _ in 0..max_hops {
            match parent_map.get(&cur).copied().flatten() {
                Some(parent) if parent != cur => cur = parent,
                _ => break,
            }
        }
        cur
    };

    let target_root = resolve_root(focused_seq);
    let mut set = HashSet::new();
    set.insert(focused_seq);
    for msg in messages {
        if resolve_root(msg.seq) == target_root {
            set.insert(msg.seq);
        }
    }
    set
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

fn style_for_tone(tone: SpanTone, theme: &Theme, row_bg: Color) -> Style {
    match tone {
        SpanTone::Dimmed => Style::default().fg(theme.dimmed).bg(row_bg),
        SpanTone::Text => Style::default().fg(theme.text).bg(row_bg),
        SpanTone::Human => Style::default().fg(theme.title).bg(row_bg).bold(),
        SpanTone::Peer(slot) => {
            let color = match slot {
                0 => theme.accent,
                1 => theme.running,
                2 => theme.branch,
                3 => theme.waiting,
                _ => theme.group,
            };
            Style::default().fg(color).bg(row_bg).bold()
        }
        SpanTone::AskBadge => Style::default().fg(theme.waiting).bg(row_bg).bold(),
        SpanTone::ReplyBadge => Style::default().fg(theme.running).bg(row_bg).bold(),
        SpanTone::BroadcastBadge => Style::default().fg(theme.branch).bg(row_bg).bold(),
        SpanTone::MessageBadge => Style::default().fg(theme.dimmed).bg(row_bg),
        SpanTone::InlineCode => Style::default().fg(theme.branch).bg(theme.keycap_bg()),
        SpanTone::GatoCommand => Style::default().fg(theme.accent).bg(row_bg).bold(),
        SpanTone::MessageRef => Style::default().fg(theme.waiting).bg(row_bg).bold(),
        SpanTone::Mention => Style::default().fg(theme.sandbox).bg(row_bg).bold(),
        SpanTone::FilePath => Style::default()
            .fg(theme.terminal_active)
            .bg(row_bg)
            .underlined(),
    }
}

/// Fast single-pass, zero-regex inline highlighter for chat message bodies.
///
/// Distinguishes:
/// - `` `inline code` `` -> [`SpanTone::InlineCode`]
/// - `gato chat ...` commands -> [`SpanTone::GatoCommand`]
/// - `#123` message references -> [`SpanTone::MessageRef`]
/// - `@peer` mentions -> [`SpanTone::Mention`]
/// - File paths (`src/foo/bar.rs:42`, `web/src/App.tsx`, `./Cargo.toml`) -> [`SpanTone::FilePath`]
fn tokenize_inline_body(text: &str) -> Vec<StyledSegment> {
    if text.is_empty() {
        return Vec::new();
    }

    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut plain_start = 0usize;
    let mut i = 0usize;

    let flush_plain = |out: &mut Vec<StyledSegment>, start: usize, end: usize| {
        if start < end {
            out.push(StyledSegment {
                tone: SpanTone::Text,
                text: text[start..end].to_string(),
            });
        }
    };

    while i < len {
        let b = bytes[i];

        // 1. Inline code: `...`
        if b == b'`' {
            if let Some(rel_close) = text[i + 1..].find('`') {
                if rel_close > 0 {
                    let end = i + 1 + rel_close + 1;
                    flush_plain(&mut out, plain_start, i);
                    out.push(StyledSegment {
                        tone: SpanTone::InlineCode,
                        text: text[i..end].to_string(),
                    });
                    i = end;
                    plain_start = i;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        // 2. `gato chat ...` commands
        if b == b'g' && is_cmd_start_boundary(bytes, i) {
            if let Some(end) = match_gato_command(text, i) {
                flush_plain(&mut out, plain_start, i);
                out.push(StyledSegment {
                    tone: SpanTone::GatoCommand,
                    text: text[i..end].to_string(),
                });
                i = end;
                plain_start = i;
                continue;
            }
        }

        // 3. `#123` message refs
        if b == b'#' && is_ref_start_boundary(bytes, i) {
            if let Some(end) = match_message_ref(bytes, i) {
                flush_plain(&mut out, plain_start, i);
                out.push(StyledSegment {
                    tone: SpanTone::MessageRef,
                    text: text[i..end].to_string(),
                });
                i = end;
                plain_start = i;
                continue;
            }
        }

        // 4. `@peer` mentions
        if b == b'@' && is_mention_start_boundary(bytes, i) {
            if let Some(end) = match_mention(bytes, i) {
                flush_plain(&mut out, plain_start, i);
                out.push(StyledSegment {
                    tone: SpanTone::Mention,
                    text: text[i..end].to_string(),
                });
                i = end;
                plain_start = i;
                continue;
            }
        }

        // 5. File paths (e.g. `src/foo/bar.rs:42`, `web/src/App.tsx`, `./Cargo.toml`)
        if is_path_start_byte(b) && is_path_start_boundary(bytes, i) {
            if let Some(end) = match_file_path(text, i) {
                flush_plain(&mut out, plain_start, i);
                out.push(StyledSegment {
                    tone: SpanTone::FilePath,
                    text: text[i..end].to_string(),
                });
                i = end;
                plain_start = i;
                continue;
            }
        }

        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }

    flush_plain(&mut out, plain_start, len);
    out
}

fn is_cmd_start_boundary(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = bytes[i - 1];
    !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-' | b'/' | b'.'))
}

fn is_ref_start_boundary(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = bytes[i - 1];
    !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'/' | b'.' | b'-' | b'&' | b':'))
}

fn is_mention_start_boundary(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = bytes[i - 1];
    !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'-' | b'/' | b'+'))
}

fn is_path_start_boundary(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = bytes[i - 1];
    // Never treat `://` in URLs (`https://host/a.rs`) as a start boundary for `//host/a.rs`.
    if prev == b':' && bytes.get(i..i + 2) == Some(b"//") {
        return false;
    }
    prev.is_ascii_whitespace()
        || matches!(
            prev,
            b'(' | b'[' | b'<' | b'"' | b'\'' | b',' | b';' | b'=' | b':' | b'{'
        )
        || prev >= 0x80
}

fn is_path_start_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/' | b'~' | b'_')
}

fn match_gato_command(text: &str, start: usize) -> Option<usize> {
    const PREFIX: &str = "gato chat";
    let rest = &text[start..];
    if !rest.starts_with(PREFIX) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut end = start + PREFIX.len();
    // Ensure `gato chat` isn't followed immediately by word chars (e.g. `gato chatter`).
    if end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        return None;
    }

    // Consume an optional known subcommand (`ask`, `reply`, `send`, `peers`, etc.).
    let subcmd = next_space_token(text, end);
    let mut expects_peer_arg = false;
    if let Some((tok_start, tok_end)) = subcmd {
        let tok = &text[tok_start..tok_end];
        if matches!(
            tok,
            "ask"
                | "reply"
                | "send"
                | "broadcast"
                | "peers"
                | "read"
                | "history"
                | "list"
                | "inbox"
                | "wait"
                | "tail"
                | "status"
                | "clear"
                | "help"
        ) {
            end = tok_end;
            expects_peer_arg = matches!(tok, "ask" | "send");
        }
    }

    // Consume flags, numeric args, peer target right after `ask`/`send`, and quoted payloads.
    for _ in 0..8 {
        if end >= bytes.len() || !matches!(bytes[end], b' ' | b'\t') {
            break;
        }
        let mut ws_end = end;
        while ws_end < bytes.len() && matches!(bytes[ws_end], b' ' | b'\t') {
            ws_end += 1;
        }
        if ws_end >= bytes.len() {
            break;
        }
        let next_b = bytes[ws_end];

        // Quoted payload: `"..."` or `'...'`
        if next_b == b'"' || next_b == b'\'' {
            if let Some(rel_close) = text[ws_end + 1..].find(next_b as char) {
                end = ws_end + 1 + rel_close + 1;
                expects_peer_arg = false;
                continue;
            }
            break;
        }

        // Scan bare token up to whitespace or closing delimiter.
        let tok_end = scan_cmd_arg_end(bytes, ws_end);
        if tok_end == ws_end {
            break;
        }
        let tok = &text[ws_end..tok_end];

        // Flag (`--to`, `--unread`, `-n`, `--limit=20`)
        if tok.starts_with('-') && tok.len() >= 2 {
            end = tok_end;
            let takes_value = matches!(
                tok,
                "--to"
                    | "--from"
                    | "--group"
                    | "--limit"
                    | "--timeout"
                    | "--reply-to"
                    | "-n"
                    | "-t"
            );
            if takes_value {
                if let Some((val_start, val_end)) = next_space_token(text, end) {
                    let val = &text[val_start..val_end];
                    if !val.is_empty() && !val.starts_with('-') {
                        end = val_end;
                    }
                }
            }
            continue;
        }

        // Numeric arg (e.g. `gato chat reply 12`)
        if tok.bytes().all(|c| c.is_ascii_digit()) {
            end = tok_end;
            expects_peer_arg = false;
            continue;
        }

        // Peer target slug right after `ask` / `send` (avoid swallowing prose stopwords).
        if expects_peer_arg
            && tok
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'@'))
            && !matches!(
                tok,
                "to" | "and" | "or" | "then" | "for" | "in" | "with" | "about" | "the" | "a"
            )
        {
            end = tok_end;
            expects_peer_arg = false;
            continue;
        }

        break;
    }

    Some(end)
}

fn next_space_token(text: &str, pos: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if pos >= bytes.len() || !matches!(bytes[pos], b' ' | b'\t') {
        return None;
    }
    let mut start = pos;
    while start < bytes.len() && matches!(bytes[start], b' ' | b'\t') {
        start += 1;
    }
    if start >= bytes.len() {
        return None;
    }
    let end = scan_cmd_arg_end(bytes, start);
    (end > start).then_some((start, end))
}

fn scan_cmd_arg_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_whitespace() || matches!(b, b')' | b']' | b'}' | b',' | b';' | b'`') {
            break;
        }
        end += 1;
    }
    while end > start && matches!(bytes[end - 1], b'.' | b':' | b'!' | b'?') {
        end -= 1;
    }
    end
}

fn match_message_ref(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start + 1;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    let digits = end - (start + 1);
    if digits == 0 || digits > 6 {
        return None;
    }
    if end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        return None;
    }
    Some(end)
}

fn match_mention(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start + 1;
    if end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        return None;
    }
    end += 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-' | b'.'))
    {
        end += 1;
    }
    while end > start + 1 && bytes[end - 1] == b'.' {
        end -= 1;
    }
    (end > start + 1).then_some(end)
}

fn match_file_path(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut end = start;
    // Exclude `:` from the main path-body scan so `:` start boundaries cannot
    // cause O(N²) re-scanning on colon-heavy inputs (e.g. `a:a:a:...` or hex dumps).
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'~' | b'+') {
            end += 1;
        } else {
            break;
        }
    }
    // Optionally consume up to two `:digits` (`:line` or `:line:col`) suffixes,
    // bounding cross-colon lookahead to O(1) per token.
    for _ in 0..2 {
        if end + 1 < bytes.len() && bytes[end] == b':' && bytes[end + 1].is_ascii_digit() {
            let mut next = end + 1;
            while next < bytes.len() && bytes[next].is_ascii_digit() {
                next += 1;
            }
            if next < bytes.len() && (bytes[next].is_ascii_alphanumeric() || bytes[next] == b'_') {
                break;
            }
            end = next;
        } else {
            break;
        }
    }
    // Trim trailing sentence punctuation (`src/app.rs.` -> `src/app.rs`).
    while end > start && matches!(bytes[end - 1], b'.' | b':') {
        end -= 1;
    }
    let candidate = &text[start..end];
    if candidate.len() < 3 || candidate.contains("://") || !candidate.contains('/') {
        return None;
    }

    // Separate optional `:line` or `:line:col` suffix.
    let path_part = strip_line_col_suffix(candidate);
    let trimmed = path_part.trim_end_matches('/');
    if trimmed.is_empty() || !trimmed.contains('/') {
        // Allow explicit known-dir trailing slash like `src/tui/dialogs/`.
        if !path_part.ends_with('/') || !has_known_path_prefix(path_part) {
            return None;
        }
    }

    // Reject pure numeric dates/ratios like `2026/11/29`.
    if trimmed
        .split('/')
        .filter(|seg| !seg.is_empty())
        .all(|seg| seg.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }

    let last_seg = trimmed.rsplit('/').next().unwrap_or("");
    let has_extension = last_seg.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 10
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && ext.bytes().any(|b| b.is_ascii_alphabetic())
    });
    let explicit_prefix = path_part.starts_with("./")
        || path_part.starts_with("../")
        || path_part.starts_with("~/")
        || path_part.starts_with('/');

    if has_extension
        || has_known_path_prefix(path_part)
        || (explicit_prefix && !last_seg.is_empty())
    {
        Some(end)
    } else {
        None
    }
}

fn strip_line_col_suffix(token: &str) -> &str {
    let mut base = token;
    for _ in 0..2 {
        if let Some((head, tail)) = base.rsplit_once(':') {
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                base = head;
                continue;
            }
        }
        break;
    }
    base
}

fn has_known_path_prefix(path: &str) -> bool {
    const ROOTS: [&str; 16] = [
        "src/",
        "web/",
        "tests/",
        "docs/",
        "skills/",
        "themes/",
        "scripts/",
        "crates/",
        "packages/",
        "bin/",
        "lib/",
        "app/",
        "cmd/",
        "pkg/",
        "internal/",
        "config/",
    ];
    ROOTS
        .iter()
        .any(|prefix| path.starts_with(prefix) && path.len() > prefix.len())
}

fn wrap_styled_segments(segments: Vec<StyledSegment>, width: usize) -> Vec<Vec<StyledSegment>> {
    let width = width.max(1);
    let mut rows: Vec<Vec<StyledSegment>> = Vec::new();
    let mut cur_row: Vec<StyledSegment> = Vec::new();
    let mut cur_width = 0usize;

    for seg in segments {
        let mut chunk = String::new();
        for ch in seg.text.chars() {
            let cw = ch.width().unwrap_or(0);
            if cur_width + cw > width && (cur_width > 0 || !chunk.is_empty()) {
                if !chunk.is_empty() {
                    cur_row.push(StyledSegment {
                        tone: seg.tone,
                        text: std::mem::take(&mut chunk),
                    });
                }
                rows.push(std::mem::take(&mut cur_row));
                cur_width = 0;
            }
            chunk.push(ch);
            cur_width += cw;
        }
        if !chunk.is_empty() {
            cur_row.push(StyledSegment {
                tone: seg.tone,
                text: chunk,
            });
        }
    }

    if !cur_row.is_empty() || rows.is_empty() {
        rows.push(cur_row);
    }
    rows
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

    #[allow(clippy::too_many_arguments)]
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

    fn render_buffer(dialog: &mut AgentChatDialog, width: u16, height: u16) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        terminal
            .draw(|frame| {
                dialog.render(frame, frame.area(), &theme);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_to_string(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn render_to_string(dialog: &mut AgentChatDialog, width: u16, height: u16) -> String {
        buffer_to_string(&render_buffer(dialog, width, height))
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
        assert_eq!(dialog.focused_msg_seq(), None);

        // `g` jumps to top & focuses #1; `j`/`k` step message focus & auto-scroll; `G` jumps to tail.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('g'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.scroll, 0);
        assert_eq!(dialog.focused_msg_seq(), Some(1));
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('j'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.focused_msg_seq(), Some(2));
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('k'))),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.focused_msg_seq(), Some(1));
        assert_eq!(dialog.scroll, 0);

        // Stepping down past the visible viewport auto-scrolls to keep the focused message in view.
        for _ in 0..8 {
            dialog.handle_key(key(KeyCode::Char('j')));
        }
        assert_eq!(dialog.focused_msg_seq(), Some(9));
        assert!(
            dialog.scroll > 0,
            "auto-scroll should advance when focusing #9"
        );

        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('g'))),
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
        assert_eq!(dialog.focused_msg_seq(), Some(20));

        // `r` requests refresh, `Esc` / `Ctrl+Y` close, `Ctrl+G` opens lazygit.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('r'))),
            AgentChatAction::Refresh
        );
        assert_eq!(
            dialog.handle_key(ctrl_key('g')),
            AgentChatAction::OpenLazygit
        );
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('\x07'))),
            AgentChatAction::OpenLazygit
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(
                KeyCode::Char('g'),
                KeyModifiers::CONTROL | KeyModifiers::ALT
            )),
            AgentChatAction::Continue
        );
        dialog.compose_focused = true;
        assert_eq!(
            dialog.handle_key(ctrl_key('g')),
            AgentChatAction::OpenLazygit
        );
        dialog.compose_focused = false;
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

        // Typing + Enter sends to selected peer with `reply_to: None`.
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
                reply_to: None,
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
                reply_to: None,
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
    fn render_includes_badges_rails_thread_connectors_and_compose_bar() {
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
        assert!(screen.contains("┃"), "missing colored left rail:\n{screen}");
        assert!(screen.contains("[ask]"), "missing [ask] badge:\n{screen}");
        assert!(
            screen.contains("[reply]"),
            "missing [reply] badge:\n{screen}"
        );
        assert!(
            screen.contains("↳ #1"),
            "missing ↳ #1 thread connector:\n{screen}"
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

    #[test]
    fn inline_syntax_tokenizer_highlights_code_commands_refs_mentions_and_paths() {
        let body = "Hey @backend, check `cargo test` in src/foo/bar.rs:42 and web/src/App.tsx for #123 or run gato chat reply 12 \"done\" (not alice@example.com or yes/no or https://a.co/x.rs).";
        let tokens = tokenize_inline_body(body);

        let reconstructed: String = tokens.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(reconstructed, body);

        assert!(
            tokens
                .iter()
                .any(|t| t.tone == SpanTone::Mention && t.text == "@backend"),
            "expected @backend mention in {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.tone == SpanTone::InlineCode && t.text == "`cargo test`"),
            "expected inline code in {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.tone == SpanTone::FilePath && t.text == "src/foo/bar.rs:42"),
            "expected rust path:line in {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.tone == SpanTone::FilePath && t.text == "web/src/App.tsx"),
            "expected web path in {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.tone == SpanTone::MessageRef && t.text == "#123"),
            "expected #123 ref in {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.tone == SpanTone::GatoCommand && t.text == "gato chat reply 12 \"done\""),
            "expected gato chat command in {tokens:?}"
        );
        // Negative guards: emails, prose slashes, URLs stay plain text.
        assert!(
            !tokens
                .iter()
                .any(|t| t.tone == SpanTone::Mention && t.text.contains("example.com")),
            "email must not highlight as mention: {tokens:?}"
        );
        assert!(
            !tokens
                .iter()
                .any(|t| t.tone == SpanTone::FilePath && t.text == "yes/no"),
            "prose slash must not highlight as file path: {tokens:?}"
        );
        assert!(
            !tokens
                .iter()
                .any(|t| t.tone == SpanTone::FilePath && t.text.contains("a.co")),
            "URL must not highlight any slice as file path: {tokens:?}"
        );

        // Styled wrapping preserves tones across line splits and handles Unicode cleanly.
        let wrapped = wrap_styled_segments(
            tokenize_inline_body("看 @backend 的 src/tui/dialogs/agent_chat.rs:42"),
            16,
        );
        assert!(wrapped.len() >= 2);
        let rejoined: String = wrapped
            .iter()
            .flat_map(|row| row.iter().map(|seg| seg.text.as_str()))
            .collect();
        assert_eq!(rejoined, "看 @backend 的 src/tui/dialogs/agent_chat.rs:42");
        assert!(wrapped
            .iter()
            .flatten()
            .any(|seg| seg.tone == SpanTone::FilePath));
    }

    #[test]
    fn inline_tokenizer_stays_linear_on_64k_colon_runs_and_rejects_url_paths() {
        // Pathological 64 KiB colon-heavy inputs must finish in linear time (O(N)),
        // not O(N²), and preserve exact text round-trip.
        for payload in [
            "a:".repeat(32_000),
            "1:".repeat(32_000),
            format!("{} file:src/foo/bar.rs:42:7", "ab:".repeat(20_000)),
        ] {
            let started = std::time::Instant::now();
            let tokens = tokenize_inline_body(&payload);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_millis(250),
                "tokenize_inline_body took {elapsed:?} on {} bytes (expected linear O(N))",
                payload.len()
            );
            let rejoined: String = tokens.iter().map(|t| t.text.as_str()).collect();
            assert_eq!(rejoined, payload);
        }

        // Prefix `file:` still yields `src/foo/bar.rs:42:7` as a FilePath.
        let prefixed = tokenize_inline_body("file:src/foo/bar.rs:42:7");
        assert!(
            prefixed
                .iter()
                .any(|t| t.tone == SpanTone::FilePath && t.text == "src/foo/bar.rs:42:7"),
            "expected colon-prefixed path:line:col in {prefixed:?}"
        );

        // Full URL must never re-match `//host/a.rs` as a FilePath.
        let url_tokens = tokenize_inline_body("see https://host/a.rs and http://example.com/b.ts");
        assert!(
            !url_tokens.iter().any(|t| t.tone == SpanTone::FilePath),
            "URLs must not produce FilePath tokens: {url_tokens:?}"
        );
    }

    #[test]
    fn active_thread_highlighting_dims_unrelated_messages_and_keeps_thread_bright() {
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
                    "THREAD_ROOT_ONE",
                ),
                msg(
                    2,
                    "c",
                    "worker",
                    Some("a"),
                    "backend",
                    ChatKind::Message,
                    None,
                    "UNRELATED_TWO",
                ),
                msg(
                    3,
                    "b",
                    "frontend",
                    Some("a"),
                    "backend",
                    ChatKind::Reply,
                    Some(1),
                    "THREAD_REPLY_THREE",
                ),
                msg(
                    4,
                    "a",
                    "backend",
                    Some("b"),
                    "frontend",
                    ChatKind::Reply,
                    Some(3),
                    "THREAD_NESTED_FOUR",
                ),
            ],
        );

        // Render initially unfocused: no message body cell is dimmed.
        let _ = render_buffer(&mut dialog, 100, 30);
        assert_eq!(dialog.focused_msg_seq(), None);

        // Focus #3 via `g`, `j`, `j` (#1 -> #2 -> #3) -> thread set should be {1, 3, 4}, excluding #2.
        dialog.handle_key(key(KeyCode::Char('g')));
        dialog.handle_key(key(KeyCode::Char('j')));
        dialog.handle_key(key(KeyCode::Char('j')));
        assert_eq!(dialog.focused_msg_seq(), Some(3));
        assert!(dialog.is_in_active_thread(1));
        assert!(dialog.is_in_active_thread(3));
        assert!(dialog.is_in_active_thread(4));
        assert!(!dialog.is_in_active_thread(2));

        let buf = render_buffer(&mut dialog, 100, 30);
        let find_marker_row = |needle: &str| -> u16 {
            (dialog.feed_area.y..dialog.feed_area.bottom())
                .find(|&y| {
                    let row: String = (dialog.feed_area.x..dialog.feed_area.right())
                        .map(|x| buf[(x, y)].symbol())
                        .collect();
                    row.contains(needle)
                })
                .unwrap_or_else(|| {
                    panic!(
                        "marker {needle:?} not found in:\n{}",
                        buffer_to_string(&buf)
                    )
                })
        };

        let root_y = find_marker_row("THREAD_ROOT_ONE");
        let unrelated_y = find_marker_row("UNRELATED_TWO");
        let reply_y = find_marker_row("THREAD_REPLY_THREE");
        let nested_y = find_marker_row("THREAD_NESTED_FOUR");

        // Active-thread rails are bright & bold; unrelated message rail & body are DIM.
        let rail_x = dialog.feed_area.x;
        assert_eq!(buf[(rail_x, root_y)].symbol(), "┃");
        assert!(buf[(rail_x, root_y)].modifier.contains(Modifier::BOLD));
        assert!(!buf[(rail_x, root_y)].modifier.contains(Modifier::DIM));

        assert_eq!(buf[(rail_x, reply_y)].symbol(), "┃");
        assert!(buf[(rail_x, reply_y)].modifier.contains(Modifier::BOLD));
        assert!(!buf[(rail_x, reply_y)].modifier.contains(Modifier::DIM));

        assert_eq!(buf[(rail_x, nested_y)].symbol(), "┃");
        assert!(!buf[(rail_x, nested_y)].modifier.contains(Modifier::DIM));

        assert_eq!(buf[(rail_x, unrelated_y)].symbol(), "┃");
        assert!(buf[(rail_x, unrelated_y)].modifier.contains(Modifier::DIM));
        assert!(buf[(rail_x + 3, unrelated_y)]
            .modifier
            .contains(Modifier::DIM));

        // Clicking unrelated message #2 row switches focus to #2.
        assert_eq!(
            dialog.handle_click(rail_x + 3, unrelated_y),
            AgentChatAction::Continue
        );
        assert_eq!(dialog.focused_msg_seq(), Some(2));
        assert!(dialog.is_in_active_thread(2));
        assert!(!dialog.is_in_active_thread(1));
    }

    #[test]
    fn one_keystroke_reply_targets_sender_shows_chip_and_populates_reply_to() {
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
                    "Need review on src/app.rs",
                ),
                msg(
                    2,
                    "b",
                    "frontend",
                    Some("a"),
                    "backend",
                    ChatKind::Message,
                    None,
                    "Looking now",
                ),
            ],
        );
        let _ = render_to_string(&mut dialog, 100, 24);

        // Initially targeted to focused session `a` (backend).
        assert_eq!(dialog.selected_target().peer_id(), Some("a"));

        // Press `k` to focus latest message #2 (from `b` / frontend), then Enter for 1-key reply!
        dialog.handle_key(key(KeyCode::Char('k')));
        assert_eq!(dialog.focused_msg_seq(), Some(2));
        dialog.handle_key(key(KeyCode::Enter));
        assert!(dialog.is_composing());
        assert_eq!(dialog.selected_target().peer_id(), Some("b"));
        assert_eq!(dialog.reply_to_seq(), Some(2));

        let screen = render_to_string(&mut dialog, 100, 24);
        assert!(
            screen.contains("↳ Reply to #2 (frontend) · Esc clear"),
            "expected reply chip in compose header:\n{screen}"
        );

        // Esc once clears reply_to while staying in compose mode; `p` from browse mode re-enters reply.
        dialog.handle_key(key(KeyCode::Esc));
        assert_eq!(dialog.reply_to_seq(), None);
        assert!(dialog.is_composing());
        dialog.handle_key(key(KeyCode::Esc));
        assert!(!dialog.is_composing());

        dialog.handle_key(key(KeyCode::Char('p')));
        assert!(dialog.is_composing());
        assert_eq!(dialog.reply_to_seq(), Some(2));
        assert_eq!(dialog.selected_target().peer_id(), Some("b"));

        for ch in "thanks!".chars() {
            dialog.handle_key(key(KeyCode::Char(ch)));
        }
        assert_eq!(
            dialog.handle_key(key(KeyCode::Enter)),
            AgentChatAction::Send {
                target: AgentChatTarget::Peer {
                    id: "b".to_string(),
                    title: "frontend".to_string(),
                    tool: "codex".to_string(),
                },
                body: "thanks!".to_string(),
                reply_to: Some(2),
            }
        );
        assert_eq!(dialog.reply_to_seq(), None);
    }

    #[test]
    fn height_only_resize_updates_follow_tail_and_clamps_scroll() {
        let mut dialog = AgentChatDialog::new("default".to_string(), None, false, Vec::new());
        let msgs: Vec<ChatMessage> = (1..=25)
            .map(|i| {
                msg(
                    i,
                    "a",
                    "backend",
                    Some("b"),
                    "frontend",
                    ChatKind::Message,
                    None,
                    &format!("message line number {i}"),
                )
            })
            .collect();
        dialog.apply_loaded(
            vec![
                peer("a", "backend", "claude"),
                peer("b", "frontend", "codex"),
            ],
            msgs,
        );

        // Initial render at 80x16 follows tail.
        let _ = render_buffer(&mut dialog, 80, 16);
        assert!(dialog.follow_tail);
        let tail_at_16 = dialog.max_scroll();
        assert_eq!(dialog.scroll, tail_at_16);
        assert!(tail_at_16 > 0);

        // Height-only resize taller (same width 80): follow_tail keeps scroll at new tail.
        let _ = render_buffer(&mut dialog, 80, 28);
        assert_eq!(dialog.scroll, dialog.max_scroll());
        assert!(dialog.scroll < tail_at_16);

        // Height-only resize shorter (same width 80): follow_tail tracks deeper tail.
        let _ = render_buffer(&mut dialog, 80, 14);
        assert_eq!(dialog.scroll, dialog.max_scroll());

        // Scroll slightly up so follow_tail = false, then resize much taller so
        // max_scroll drops below previous scroll; scroll must clamp without width change.
        dialog.scroll_by(-1);
        assert!(!dialog.follow_tail);
        let before_grow = dialog.scroll;
        let _ = render_buffer(&mut dialog, 80, 50);
        assert!(dialog.scroll <= dialog.max_scroll());
        assert!(dialog.scroll < before_grow);
    }

    #[test]
    fn reply_chip_area_is_empty_when_target_area_has_zero_height_and_tiny_viewports_do_not_panic() {
        let mut dialog = AgentChatDialog::new("default".to_string(), None, false, Vec::new());
        dialog.apply_loaded(
            vec![peer("a", "backend", "claude")],
            vec![msg(
                1,
                "a",
                "backend",
                None,
                "all",
                ChatKind::Broadcast,
                None,
                "hello",
            )],
        );
        // Set active reply context to exercise the reply chip layout path.
        dialog.reply_to = Some(ReplyContext {
            seq: 1,
            sender_title: "backend".to_string(),
        });

        for (w, h) in [(0, 0), (1, 1), (10, 5)] {
            let _ = render_buffer(&mut dialog, w, h);
            if h <= 1 {
                assert_eq!(
                    dialog.reply_chip_area,
                    Rect::default(),
                    "reply_chip_area must be empty on {w}x{h}"
                );
            }
        }
    }
}
