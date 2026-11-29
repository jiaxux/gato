//! Zero-friction single-view modal for instructing one agent session to talk
//! directly to another sibling session via `gato chat`.
//!
//! Opened directly from the right-click context menu ("Chat with agent...") or
//! the `Ctrl+K` command palette ("Chat with another agent..."). Opens instantly
//! with zero memory loading and zero idle-only checks, working uniformly across
//! every agent tool (Antigravity, Claude, Codex, Gemini, OpenCode, Cursor, ACP,
//! and sandboxed sessions).

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::*;
use tui_input::backend::crossterm::EventHandler;
use tui_input::{Input, InputRequest};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::components::render_text_field_with_ghost;
use crate::tui::styles::Theme;

/// Compact session descriptor displayed in [`AskAgentDialog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskAgentPeer {
    pub id: String,
    pub title: String,
    pub tool: String,
    pub status: String,
    /// `"live"` or `"archived"` (trashed sessions are excluded).
    pub state: String,
}

/// High-level actions emitted by [`AskAgentDialog`] to `HomeView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskAgentAction {
    Continue,
    Close,
    OpenChatLog,
    Submit {
        source_id: String,
        source_title: String,
        target_id: String,
        target_title: String,
        goal: String,
    },
}

const PLACEHOLDER: &str = "e.g. ask this chat to learn how xxx works";
const EMPTY_PEERS_HINT: &str = "No other sessions in this profile yet (Ctrl+Y for chat log).";

pub struct AskAgentDialog {
    profile: String,
    anchor: AskAgentPeer,
    peers: Vec<AskAgentPeer>,
    selected_peer: usize,
    peer_scroll: usize,
    visible_peer_rows: usize,
    /// When `false`: tell `anchor` -> ask `peers[selected_peer]`.
    /// When `true`:  tell `peers[selected_peer]` -> ask `anchor`.
    flipped: bool,
    prompt_input: Input,
    sending: bool,
    error: Option<String>,
    hovered_peer: Option<usize>,
    dialog_area: Rect,
    direction_area: Rect,
    list_area: Rect,
    /// `(screen_row, peer_index)` pairs captured during the last `render`.
    peer_row_hits: Vec<(u16, usize)>,
}

impl AskAgentDialog {
    pub fn new(profile: String, anchor: AskAgentPeer, peers: Vec<AskAgentPeer>) -> Self {
        let mut filtered: Vec<AskAgentPeer> = peers
            .into_iter()
            .filter(|p| p.id != anchor.id && p.state != "trashed")
            .collect();
        filtered.sort_by(|a, b| {
            state_rank(&a.state)
                .cmp(&state_rank(&b.state))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        Self {
            profile,
            anchor,
            peers: filtered,
            selected_peer: 0,
            peer_scroll: 0,
            visible_peer_rows: 1,
            flipped: false,
            prompt_input: Input::default(),
            sending: false,
            error: None,
            hovered_peer: None,
            dialog_area: Rect::default(),
            direction_area: Rect::default(),
            list_area: Rect::default(),
            peer_row_hits: Vec::new(),
        }
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn anchor(&self) -> &AskAgentPeer {
        &self.anchor
    }

    pub fn peers(&self) -> &[AskAgentPeer] {
        &self.peers
    }

    pub fn selected_peer_index(&self) -> usize {
        self.selected_peer
    }

    pub fn is_flipped(&self) -> bool {
        self.flipped
    }

    pub fn is_sending(&self) -> bool {
        self.sending
    }

    pub fn prompt_value(&self) -> &str {
        self.prompt_input.value()
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Return `(source, target)` for the current selection and flip state:
    /// `source` receives the task instructing it to ask `target`.
    pub fn resolved_pair(&self) -> Option<(&AskAgentPeer, &AskAgentPeer)> {
        let peer = self.peers.get(self.selected_peer)?;
        if self.flipped {
            Some((peer, &self.anchor))
        } else {
            Some((&self.anchor, peer))
        }
    }

    /// Record a delivery failure while keeping the modal open and preserving
    /// the user's draft prompt so they can retry or adjust it immediately.
    pub fn finish_error(&mut self, error: String) {
        self.sending = false;
        self.error = Some(error);
    }

    fn ensure_selected_visible(&mut self) {
        let rows = self.visible_peer_rows.max(1);
        if self.selected_peer < self.peer_scroll {
            self.peer_scroll = self.selected_peer;
        } else if self.selected_peer >= self.peer_scroll + rows {
            self.peer_scroll = self.selected_peer + 1 - rows;
        }
        let max_scroll = self.peers.len().saturating_sub(rows);
        self.peer_scroll = self.peer_scroll.min(max_scroll);
    }

    fn move_peer(&mut self, delta: isize) {
        if self.peers.is_empty() || self.sending {
            return;
        }
        let max_idx = self.peers.len() - 1;
        let next = if delta < 0 {
            self.selected_peer.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected_peer
                .saturating_add(delta as usize)
                .min(max_idx)
        };
        if next != self.selected_peer {
            self.selected_peer = next;
            self.error = None;
            self.ensure_selected_visible();
        }
    }

    pub fn scroll_wheel(&mut self, down: bool) {
        self.move_peer(if down { 1 } else { -1 });
    }

    pub fn handle_paste(&mut self, text: &str) {
        if text.is_empty() || self.sending || self.peers.is_empty() {
            return;
        }
        super::paste_into_input(&mut self.prompt_input, text);
        self.error = None;
    }

    pub fn handle_hover(&mut self, col: u16, row: u16) -> bool {
        let pos = Position::from((col, row));
        let next = if self.list_area.contains(pos) {
            self.peer_row_hits
                .iter()
                .find(|(r, _)| *r == row)
                .map(|(_, idx)| *idx)
        } else {
            None
        };
        if self.hovered_peer == next {
            return false;
        }
        self.hovered_peer = next;
        true
    }

    pub fn handle_click(&mut self, col: u16, row: u16) -> AskAgentAction {
        let pos = Position::from((col, row));
        if self.dialog_area.width > 0 && !self.dialog_area.contains(pos) {
            return AskAgentAction::Close;
        }
        if self.sending {
            return AskAgentAction::Continue;
        }
        if self.direction_area.contains(pos) && !self.peers.is_empty() {
            self.flipped = !self.flipped;
            self.error = None;
            return AskAgentAction::Continue;
        }
        if self.list_area.contains(pos) {
            if let Some((_, idx)) = self.peer_row_hits.iter().find(|(r, _)| *r == row) {
                self.selected_peer = *idx;
                self.error = None;
                self.ensure_selected_visible();
                return AskAgentAction::Continue;
            }
        }
        AskAgentAction::Continue
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AskAgentAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // Ctrl+Y jumps straight to the full Agent Chat log viewer.
        if ctrl && matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return AskAgentAction::OpenChatLog;
        }

        match key.code {
            KeyCode::Esc => AskAgentAction::Close,
            KeyCode::Tab | KeyCode::BackTab => {
                if !self.sending && !self.peers.is_empty() {
                    self.flipped = !self.flipped;
                    self.error = None;
                }
                AskAgentAction::Continue
            }
            // Arrow keys ALWAYS navigate the peer list even while typing.
            KeyCode::Up => {
                self.move_peer(-1);
                AskAgentAction::Continue
            }
            KeyCode::Down => {
                self.move_peer(1);
                AskAgentAction::Continue
            }
            KeyCode::PageUp => {
                self.move_peer(-(self.visible_peer_rows.max(1) as isize));
                AskAgentAction::Continue
            }
            KeyCode::PageDown => {
                self.move_peer(self.visible_peer_rows.max(1) as isize);
                AskAgentAction::Continue
            }
            KeyCode::Enter => {
                if self.sending {
                    return AskAgentAction::Continue;
                }
                let Some((source, target)) = self.resolved_pair() else {
                    self.error = Some("No other sessions in this profile to chat with".to_string());
                    return AskAgentAction::Continue;
                };
                let goal = self.prompt_input.value().trim().to_string();
                if goal.is_empty() {
                    self.error = Some("Type what you want the agent to ask or learn".to_string());
                    return AskAgentAction::Continue;
                }
                let action = AskAgentAction::Submit {
                    source_id: source.id.clone(),
                    source_title: source.title.clone(),
                    target_id: target.id.clone(),
                    target_title: target.title.clone(),
                    goal,
                };
                self.sending = true;
                self.error = None;
                action
            }
            KeyCode::Char('u' | 'U') if ctrl => {
                if !self.sending && !self.peers.is_empty() {
                    self.prompt_input.handle(InputRequest::DeleteLine);
                    self.error = None;
                }
                AskAgentAction::Continue
            }
            KeyCode::Char('w' | 'W') if ctrl => {
                if !self.sending && !self.peers.is_empty() {
                    self.prompt_input.handle(InputRequest::DeletePrevWord);
                    self.error = None;
                }
                AskAgentAction::Continue
            }
            KeyCode::Backspace if alt => {
                if !self.sending && !self.peers.is_empty() {
                    self.prompt_input.handle(InputRequest::DeletePrevWord);
                    self.error = None;
                }
                AskAgentAction::Continue
            }
            _ => {
                if !self.sending && !self.peers.is_empty() {
                    let prev_len = self.prompt_input.value().len();
                    self.prompt_input.handle_event(&Event::Key(key));
                    if self.prompt_input.value().len() != prev_len {
                        self.error = None;
                    }
                }
                AskAgentAction::Continue
            }
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        if area.width < 12 || area.height < 8 {
            self.dialog_area = Rect::default();
            self.direction_area = Rect::default();
            self.list_area = Rect::default();
            self.peer_row_hits.clear();
            return;
        }

        let has_feedback = self.sending || self.error.is_some();
        let card_bg = theme.sidebar_bg();

        // Generous Kanagawa modal sizing: ~74% width (up to 92 cols) and
        // ~68% height (up to 28 rows), clamped cleanly on smaller terminals.
        let target_w = ((u32::from(area.width) * 74) / 100) as u16;
        let max_w = area.width.saturating_sub(4).max(1).min(area.width);
        let width = target_w.clamp(52, 92).min(max_w);

        let target_h = ((u32::from(area.height) * 68) / 100) as u16;
        let max_h = area.height.saturating_sub(2).max(1).min(area.height);
        let height = target_h.clamp(16, 28).min(max_h);

        let dialog_area = super::centered_rect(area, width, height);
        self.dialog_area = dialog_area;
        self.peer_row_hits.clear();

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

        let peer_count_badge = if self.peers.is_empty() {
            " solo ".to_string()
        } else if self.peers.len() == 1 {
            " 1 peer ".to_string()
        } else {
            format!(" {} peers ", self.peers.len())
        };
        let outer_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent).bg(card_bg))
            .style(Style::default().bg(card_bg))
            .title_top(Line::from(vec![
                Span::styled(" Chat with Agent ", Style::default().fg(theme.title).bold()),
                Span::styled("· ", Style::default().fg(theme.chrome_border())),
                Span::styled(
                    format!("{} ", self.profile),
                    Style::default().fg(theme.secondary_text()),
                ),
            ]))
            .title_top(
                Line::from(Span::styled(
                    peer_count_badge,
                    Style::default().fg(theme.dimmed),
                ))
                .right_aligned(),
            );
        let inner = outer_block.inner(dialog_area);
        frame.render_widget(outer_block, dialog_area);

        if inner.width < 8 || inner.height < 6 {
            self.direction_area = Rect::default();
            self.list_area = Rect::default();
            return;
        }

        let spacious = inner.height >= 14;
        let h_margin = if inner.width >= 56 { 2 } else { 1 };
        let composer_height: u16 = if inner.height >= 16 { 5 } else { 3 };

        let mut constraints = Vec::with_capacity(8);
        if spacious {
            constraints.push(Constraint::Length(1)); // top breathing room
        }
        constraints.push(Constraint::Length(1)); // From → To badge bar
        constraints.push(Constraint::Length(1)); // dotted section divider + label
        constraints.push(Constraint::Min(3)); // bordered peer picker box
        constraints.push(Constraint::Length(composer_height)); // composer box
        if has_feedback {
            constraints.push(Constraint::Length(1)); // inline sending / error line
        }
        constraints.push(Constraint::Length(1)); // keycap footer hints

        let chunks = Layout::vertical(constraints)
            .horizontal_margin(h_margin)
            .split(inner);

        let mut idx = 0;
        if spacious {
            idx += 1;
        }
        let direction_area = chunks[idx];
        idx += 1;
        let divider_area = chunks[idx];
        idx += 1;
        let peer_box_area = chunks[idx];
        idx += 1;
        let input_box_area = chunks[idx];
        idx += 1;
        let feedback_area = if has_feedback {
            let rect = chunks[idx];
            idx += 1;
            Some(rect)
        } else {
            None
        };
        let footer_area = chunks[idx];

        self.direction_area = direction_area;

        // 1. Sleek Kanagawa `From → To` direction badge row
        if let Some((source, target)) = self.resolved_pair() {
            let flip_key = " Tab ";
            let flip_label = " flip";
            let flip_width = flip_key.width() + flip_label.width();
            let avail = direction_area.width as usize;
            let fixed_overhead = "Tell ".width() + " → ask ".width() + flip_width + 2;
            let name_budget = avail.saturating_sub(fixed_overhead);
            let half = (name_budget / 2).max(6);
            let src_title = truncate_cols(&source.title, half);
            let dst_title = truncate_cols(
                &target.title,
                name_budget.saturating_sub(src_title.width()).max(6),
            );
            let left_width =
                "Tell ".width() + src_title.width() + " → ask ".width() + dst_title.width();
            let pad = avail.saturating_sub(left_width + flip_width).max(1);

            let dir_line = Line::from(vec![
                Span::styled("Tell ", Style::default().fg(theme.dimmed).bg(card_bg)),
                Span::styled(
                    src_title,
                    Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
                ),
                Span::styled(" → ask ", Style::default().fg(theme.dimmed).bg(card_bg)),
                Span::styled(
                    dst_title,
                    Style::default().fg(theme.title).bg(theme.pill_bg()).bold(),
                ),
                Span::styled(" ".repeat(pad), Style::default().bg(card_bg)),
                Span::styled(
                    flip_key,
                    Style::default()
                        .fg(theme.help_key)
                        .bg(theme.keycap_bg())
                        .bold(),
                ),
                Span::styled(flip_label, Style::default().fg(theme.dimmed).bg(card_bg)),
            ]);
            frame.render_widget(
                Paragraph::new(dir_line).style(Style::default().bg(card_bg)),
                direction_area,
            );
        } else {
            let solo = Line::from(vec![
                Span::styled("Session ", Style::default().fg(theme.dimmed).bg(card_bg)),
                Span::styled(
                    self.anchor.title.as_str(),
                    Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
                ),
            ]);
            frame.render_widget(
                Paragraph::new(solo).style(Style::default().bg(card_bg)),
                direction_area,
            );
        }

        // Compute peer box geometry before drawing section divider so scroll range is exact.
        let peer_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.chrome_border()).bg(card_bg))
            .style(Style::default().bg(card_bg));
        let list_area = peer_block.inner(peer_box_area);
        self.list_area = list_area;
        self.visible_peer_rows = list_area.height.max(1) as usize;
        self.ensure_selected_visible();

        // 2. Clean dotted Kanagawa section divider (`Select peer (N) ┄┄┄┄`)
        let section_label = if self.flipped {
            "Select asker"
        } else {
            "Select peer"
        };
        let count_suffix = if self.peers.len() > self.visible_peer_rows {
            let first = self.peer_scroll + 1;
            let last = (self.peer_scroll + self.visible_peer_rows).min(self.peers.len());
            let mut arrows = String::new();
            if self.peer_scroll > 0 {
                arrows.push('▲');
            }
            if last < self.peers.len() {
                arrows.push('▼');
            }
            format!(" · {first}–{last} of {} {arrows}", self.peers.len())
        } else if !self.peers.is_empty() {
            format!(" ({})", self.peers.len())
        } else {
            String::new()
        };
        let used_hdr = section_label.width() + count_suffix.width() + 1;
        let rule_len = (divider_area.width as usize).saturating_sub(used_hdr);
        let divider_line = Line::from(vec![
            Span::styled(
                section_label,
                Style::default().fg(theme.secondary_text()).bold(),
            ),
            Span::styled(count_suffix, Style::default().fg(theme.dimmed)),
            Span::styled(" ", Style::default().bg(card_bg)),
            Span::styled(
                "┄".repeat(rule_len),
                Style::default().fg(theme.chrome_border()),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(divider_line).style(Style::default().bg(card_bg)),
            divider_area,
        );

        // 3. Peer picker box with crisp `▎` selection rail & `session_selection` fill
        frame.render_widget(peer_block, peer_box_area);
        if list_area.width > 0 && list_area.height > 0 {
            if self.peers.is_empty() {
                let pad_top = list_area.height.saturating_sub(2) / 2;
                let mut empty_lines = vec![Line::from(""); pad_top as usize];
                empty_lines.push(Line::from(Span::styled(
                    EMPTY_PEERS_HINT,
                    Style::default().fg(theme.dimmed),
                )));
                frame.render_widget(
                    Paragraph::new(empty_lines)
                        .alignment(Alignment::Center)
                        .style(Style::default().bg(card_bg))
                        .wrap(Wrap { trim: true }),
                    list_area,
                );
            } else {
                let avail_w = list_area.width as usize;
                for (offset, (peer_idx, peer)) in self
                    .peers
                    .iter()
                    .enumerate()
                    .skip(self.peer_scroll)
                    .take(self.visible_peer_rows)
                    .enumerate()
                {
                    let screen_row = list_area.y.saturating_add(offset as u16);
                    self.peer_row_hits.push((screen_row, peer_idx));
                    let row_rect = Rect::new(list_area.x, screen_row, list_area.width, 1);

                    let is_selected = peer_idx == self.selected_peer;
                    let is_hovered = self.hovered_peer == Some(peer_idx) && !is_selected;
                    let row_bg = if is_selected {
                        theme.session_selection
                    } else if is_hovered {
                        theme.selection
                    } else {
                        card_bg
                    };
                    let archived_suffix = if peer.state == "archived" {
                        " [archived]"
                    } else {
                        ""
                    };
                    let meta = format!(" · {} · {}{}", peer.tool, peer.status, archived_suffix);
                    let prefix = if is_selected {
                        "▎ "
                    } else if is_hovered {
                        "▏ "
                    } else {
                        "  "
                    };
                    let dot = "● ";
                    let title_budget = avail_w
                        .saturating_sub(prefix.width() + dot.width() + meta.width() + 1)
                        .max(6);
                    let title_text = truncate_cols(&peer.title, title_budget);
                    let dot_color = status_color(&peer.status, &peer.state, theme);

                    let (rail_style, title_style, meta_style) = if is_selected {
                        (
                            Style::default().fg(theme.accent).bg(row_bg).bold(),
                            Style::default().fg(theme.title).bg(row_bg).bold(),
                            Style::default().fg(theme.secondary_text()).bg(row_bg),
                        )
                    } else if is_hovered {
                        (
                            Style::default().fg(theme.dimmed).bg(row_bg),
                            Style::default().fg(theme.title).bg(row_bg).bold(),
                            Style::default().fg(theme.dimmed).bg(row_bg),
                        )
                    } else {
                        let title_fg = if peer.state == "archived" {
                            theme.dimmed
                        } else {
                            theme.text
                        };
                        (
                            Style::default().fg(theme.dimmed).bg(row_bg),
                            Style::default().fg(title_fg).bg(row_bg),
                            Style::default().fg(theme.dimmed).bg(row_bg),
                        )
                    };

                    let mut spans = vec![
                        Span::styled(prefix, rail_style),
                        Span::styled(dot, Style::default().fg(dot_color).bg(row_bg)),
                        Span::styled(title_text, title_style),
                        Span::styled(meta, meta_style),
                    ];
                    let used: usize = spans.iter().map(|s| s.content.width()).sum();
                    let pad = avail_w.saturating_sub(used);
                    if pad > 0 {
                        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
                    }
                    frame.render_widget(
                        Paragraph::new(Line::from(spans)).style(Style::default().bg(row_bg)),
                        row_rect,
                    );
                }
            }
        }

        // 4. Distinct focused Kanagawa composer box (`Message / goal`)
        let can_type = !self.peers.is_empty() && !self.sending;
        let input_border_color = if self.error.is_some() {
            theme.error
        } else if can_type {
            theme.accent
        } else {
            theme.chrome_border()
        };
        let input_bg = theme.background;
        let mut input_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(input_border_color).bg(card_bg))
            .style(Style::default().bg(input_bg))
            .title_top(Line::from(Span::styled(
                " Message / goal ",
                Style::default()
                    .fg(if can_type { theme.title } else { theme.dimmed })
                    .bold(),
            )));
        if input_box_area.width >= 52 && can_type {
            input_block = input_block.title_top(
                Line::from(Span::styled(
                    " Ctrl+U clear · Ctrl+W word ",
                    Style::default().fg(theme.dimmed),
                ))
                .right_aligned(),
            );
        }
        let input_inner = input_block.inner(input_box_area);
        frame.render_widget(input_block, input_box_area);

        if input_inner.height > 0 && input_inner.width > 0 {
            // Paint clean dark input well and center the text field vertically
            // when the composer box has comfortable 3-row breathing room.
            let field_y = input_inner
                .y
                .saturating_add(input_inner.height.saturating_sub(1) / 2);
            let h_pad = u16::from(input_inner.width >= 16);
            let field_rect = Rect::new(
                input_inner.x.saturating_add(h_pad),
                field_y,
                input_inner.width.saturating_sub(h_pad * 2),
                1,
            );
            let ghost = if can_type && self.prompt_input.value().is_empty() {
                Some(PLACEHOLDER)
            } else {
                None
            };
            let inactive_placeholder = if !can_type && self.prompt_input.value().is_empty() {
                Some(PLACEHOLDER)
            } else {
                None
            };
            render_text_field_with_ghost(
                frame,
                field_rect,
                ">",
                &self.prompt_input,
                can_type,
                inactive_placeholder,
                ghost,
                theme,
            );
        }

        // 5. Optional inline sending / error feedback line
        if let Some(rect) = feedback_area {
            if self.sending {
                let target_msg = self
                    .resolved_pair()
                    .map(|(s, t)| format!("◌ Sending chat task to '{}' → '{}'…", s.title, t.title))
                    .unwrap_or_else(|| "◌ Sending chat task…".to_string());
                frame.render_widget(
                    Paragraph::new(target_msg)
                        .style(Style::default().fg(theme.waiting).bg(card_bg)),
                    rect,
                );
            } else if let Some(err) = &self.error {
                frame.render_widget(
                    Paragraph::new(format!("✕ {err}"))
                        .style(Style::default().fg(theme.error).bg(card_bg)),
                    rect,
                );
            }
        }

        // 6. Kanagawa keycap footer hints
        let cap_style = Style::default()
            .fg(theme.help_key)
            .bg(theme.keycap_bg())
            .bold();
        let lbl_style = Style::default().fg(theme.dimmed).bg(card_bg);
        let footer_line = Line::from(vec![
            Span::styled(" ↑↓ ", cap_style),
            Span::styled(" peer  ", lbl_style),
            Span::styled(" Tab ", cap_style),
            Span::styled(" flip  ", lbl_style),
            Span::styled(" Enter ", cap_style),
            Span::styled(" send  ", lbl_style),
            Span::styled(" Ctrl+Y ", cap_style),
            Span::styled(" log  ", lbl_style),
            Span::styled(" Esc ", cap_style),
            Span::styled(" cancel", lbl_style),
        ]);
        frame.render_widget(
            Paragraph::new(footer_line)
                .alignment(Alignment::Center)
                .style(Style::default().bg(card_bg)),
            footer_area,
        );
    }
}

fn state_rank(state: &str) -> u8 {
    match state {
        "live" => 0,
        "archived" => 1,
        _ => 2,
    }
}

fn status_color(status: &str, state: &str, theme: &Theme) -> Color {
    if state == "archived" {
        return theme.dimmed;
    }
    match status {
        "running" | "starting" => theme.running,
        "waiting" => theme.waiting,
        "idle" => theme.idle,
        "error" => theme.error,
        _ => theme.dimmed,
    }
}

fn truncate_cols(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if text.width() <= max_cols {
        return text.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn peer(id: &str, title: &str, tool: &str, status: &str, state: &str) -> AskAgentPeer {
        AskAgentPeer {
            id: id.to_string(),
            title: title.to_string(),
            tool: tool.to_string(),
            status: status.to_string(),
            state: state.to_string(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn render_dialog(dialog: &mut AskAgentDialog) -> String {
        let backend = TestBackend::new(90, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = Theme::default();
        terminal
            .draw(|f| dialog.render(f, f.area(), &theme))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn sorts_live_before_archived_and_excludes_anchor_and_trashed() {
        let anchor = peer("a1", "aoe-smooth", "antigravity", "idle", "live");
        let peers = vec![
            anchor.clone(),
            peer("t1", "deleted-chat", "claude", "stopped", "trashed"),
            peer("ar1", "alpha-archived", "codex", "stopped", "archived"),
            peer("l2", "zeta-live", "claude", "running", "live"),
            peer("l1", "beta-live", "antigravity", "idle", "live"),
        ];
        let dialog = AskAgentDialog::new("main".into(), anchor, peers);
        let titles: Vec<&str> = dialog.peers().iter().map(|p| p.title.as_str()).collect();
        assert_eq!(titles, vec!["beta-live", "zeta-live", "alpha-archived"]);
    }

    #[test]
    fn arrow_navigation_and_mouse_click_select_peer_while_typing() {
        let anchor = peer("a1", "frontend", "antigravity", "running", "live");
        let peers = vec![
            peer("b1", "backend", "claude", "idle", "live"),
            peer("c1", "infra", "codex", "waiting", "live"),
            peer("d1", "mobile", "gemini", "idle", "live"),
        ];
        let mut dialog = AskAgentDialog::new("main".into(), anchor, peers);
        render_dialog(&mut dialog);

        // Type directly into the always-focused prompt input.
        for ch in "learn routing".chars() {
            assert_eq!(
                dialog.handle_key(key(KeyCode::Char(ch))),
                AskAgentAction::Continue
            );
        }
        assert_eq!(dialog.prompt_value(), "learn routing");

        // Up/Down moves peer selection even while prompt has text!
        assert_eq!(dialog.selected_peer_index(), 0);
        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(dialog.selected_peer_index(), 1);
        assert_eq!(dialog.resolved_pair().unwrap().1.title, "infra");
        assert_eq!(dialog.prompt_value(), "learn routing");

        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(dialog.selected_peer_index(), 2);
        assert_eq!(dialog.resolved_pair().unwrap().1.title, "mobile");

        // Clamps at bottom, then Up moves back.
        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(dialog.selected_peer_index(), 2);
        dialog.handle_key(key(KeyCode::Up));
        assert_eq!(dialog.selected_peer_index(), 1);

        // Mouse click on the first peer row selects index 0.
        let (first_row, first_idx) = dialog.peer_row_hits[0];
        assert_eq!(first_idx, 0);
        let click_col = dialog.dialog_area.x + 4;
        assert_eq!(
            dialog.handle_click(click_col, first_row),
            AskAgentAction::Continue
        );
        assert_eq!(dialog.selected_peer_index(), 0);
        assert_eq!(dialog.resolved_pair().unwrap().1.title, "backend");

        // Wheel down moves selection to index 1.
        dialog.scroll_wheel(true);
        assert_eq!(dialog.selected_peer_index(), 1);
    }

    #[test]
    fn tab_flips_direction_and_enter_submits_resolved_pair() {
        let anchor = peer("a1", "aoe-test", "antigravity", "running", "live");
        let peers = vec![peer("b1", "rss-attention", "antigravity", "idle", "live")];
        let mut dialog = AskAgentDialog::new("main".into(), anchor, peers);

        // Default direction: Tell aoe-test -> ask rss-attention.
        let (src, dst) = dialog.resolved_pair().unwrap();
        assert_eq!(src.id, "a1");
        assert_eq!(dst.id, "b1");

        // Tab flips to: Tell rss-attention -> ask aoe-test.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Tab)),
            AskAgentAction::Continue
        );
        assert!(dialog.is_flipped());
        let (src, dst) = dialog.resolved_pair().unwrap();
        assert_eq!(src.id, "b1");
        assert_eq!(dst.id, "a1");

        let rendered = render_dialog(&mut dialog);
        assert!(
            rendered.contains("Tell rss-attention → ask aoe-test"),
            "{rendered}"
        );

        // Clicking direction header flips back.
        let dir_x = dialog.direction_area.x + 2;
        let dir_y = dialog.direction_area.y;
        dialog.handle_click(dir_x, dir_y);
        assert!(!dialog.is_flipped());

        // Type prompt, exercise Ctrl+W and paste, then Enter submits.
        for ch in "learn attention bogus".chars() {
            dialog.handle_key(key(KeyCode::Char(ch)));
        }
        dialog.handle_key(ctrl_key('w'));
        assert_eq!(dialog.prompt_value(), "learn attention ");
        dialog.handle_paste("ranking\nlogic");
        assert_eq!(dialog.prompt_value(), "learn attention rankinglogic");

        // Ctrl+U clears the line; type fresh prompt and submit.
        dialog.handle_key(ctrl_key('u'));
        assert_eq!(dialog.prompt_value(), "");
        for ch in "ask this chat to learn xxx".chars() {
            dialog.handle_key(key(KeyCode::Char(ch)));
        }

        let submitted = dialog.handle_key(key(KeyCode::Enter));
        assert_eq!(
            submitted,
            AskAgentAction::Submit {
                source_id: "a1".into(),
                source_title: "aoe-test".into(),
                target_id: "b1".into(),
                target_title: "rss-attention".into(),
                goal: "ask this chat to learn xxx".into(),
            }
        );
        assert!(dialog.is_sending());

        // Failure keeps draft intact and shows inline error.
        dialog.finish_error("session offline".into());
        assert!(!dialog.is_sending());
        assert_eq!(dialog.prompt_value(), "ask this chat to learn xxx");
        assert_eq!(dialog.error_message(), Some("session offline"));
    }

    #[test]
    fn empty_peer_list_shows_friendly_hint_and_blocks_submit() {
        let anchor = peer("a1", "solo-session", "antigravity", "idle", "live");
        let mut dialog = AskAgentDialog::new("main".into(), anchor, vec![]);

        let rendered = render_dialog(&mut dialog);
        assert!(
            rendered.contains("No other sessions in this profile yet"),
            "{rendered}"
        );

        // Navigation and Tab are safe no-ops; Enter refuses cleanly without submitting.
        assert_eq!(
            dialog.handle_key(key(KeyCode::Down)),
            AskAgentAction::Continue
        );
        assert_eq!(
            dialog.handle_key(key(KeyCode::Up)),
            AskAgentAction::Continue
        );
        assert_eq!(
            dialog.handle_key(key(KeyCode::Tab)),
            AskAgentAction::Continue
        );
        assert_eq!(
            dialog.handle_key(key(KeyCode::Enter)),
            AskAgentAction::Continue
        );
        assert!(dialog.error_message().is_some());
        assert!(!dialog.is_sending());
    }

    #[test]
    fn ctrl_y_switches_to_chat_log_and_esc_or_outside_click_closes() {
        let anchor = peer("a1", "alpha", "claude", "idle", "live");
        let peers = vec![peer("b1", "beta", "codex", "idle", "live")];
        let mut dialog = AskAgentDialog::new("main".into(), anchor, peers);
        render_dialog(&mut dialog);

        assert_eq!(
            dialog.handle_key(ctrl_key('y')),
            AskAgentAction::OpenChatLog
        );
        assert_eq!(dialog.handle_key(key(KeyCode::Esc)), AskAgentAction::Close);
        // Click outside dialog rect closes it.
        assert_eq!(dialog.handle_click(0, 0), AskAgentAction::Close);
    }

    #[test]
    fn spacious_modal_sizing_scrolling_and_tiny_terminal_safety() {
        let render_at = |dialog: &mut AskAgentDialog, w: u16, h: u16| {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            let theme = crate::tui::styles::load_theme("kanagawa-wave");
            terminal
                .draw(|f| dialog.render(f, f.area(), &theme))
                .unwrap();
            terminal.backend().buffer().clone()
        };

        let anchor = peer("a1", "aoe-test", "antigravity", "running", "live");
        let peers = vec![
            peer("b1", "backend", "claude", "idle", "live"),
            peer("c1", "infra", "codex", "waiting", "live"),
            peer("d1", "mobile", "gemini", "idle", "live"),
            peer("e1", "web", "opencode", "idle", "live"),
        ];
        let mut dialog = AskAgentDialog::new("main".into(), anchor.clone(), peers);

        // Generous sizing on a 120x40 terminal: ~74% width (88 <= 92), ~68% height (27).
        let _ = render_at(&mut dialog, 120, 40);
        assert_eq!(dialog.dialog_area.width, 88);
        assert_eq!(dialog.dialog_area.height, 27);
        assert_eq!(dialog.peer_row_hits.len(), 4);

        // Caps comfortably at 92 cols on ultra-wide terminals.
        let _ = render_at(&mut dialog, 160, 48);
        assert_eq!(dialog.dialog_area.width, 92);
        assert_eq!(dialog.dialog_area.height, 28);

        // Overflowing peer list renders scroll range indicator and scrolls cleanly.
        let many_peers: Vec<AskAgentPeer> = (1..=20)
            .map(|i| {
                peer(
                    &format!("p{i}"),
                    &format!("peer-{i:02}"),
                    "claude",
                    "idle",
                    "live",
                )
            })
            .collect();
        let mut scrolling = AskAgentDialog::new("main".into(), anchor, many_peers);
        let buf_top = render_at(&mut scrolling, 120, 30);
        let visible = scrolling.visible_peer_rows;
        assert!(visible < 20 && visible >= 4, "visible={visible}");
        assert_eq!(scrolling.peer_row_hits.len(), visible);
        let top_text: String = (scrolling.dialog_area.y..scrolling.dialog_area.bottom())
            .map(|y| {
                (scrolling.dialog_area.x..scrolling.dialog_area.right())
                    .map(|x| buf_top[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            top_text.contains(&format!("1–{visible} of 20")),
            "{top_text}"
        );

        for _ in 0..visible {
            scrolling.handle_key(key(KeyCode::Down));
        }
        let buf_scrolled = render_at(&mut scrolling, 120, 30);
        let scrolled_text: String = (scrolling.dialog_area.y..scrolling.dialog_area.bottom())
            .map(|y| {
                (scrolling.dialog_area.x..scrolling.dialog_area.right())
                    .map(|x| buf_scrolled[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            scrolled_text.contains(&format!("2–{} of 20", visible + 1)),
            "{scrolled_text}"
        );

        // Tiny terminals clamp cleanly without panicking.
        for (w, h) in [(8, 5), (24, 10), (40, 14)] {
            let _ = render_at(&mut scrolling, w, h);
        }
    }

    #[test]
    fn kanagawa_card_backdrop_dim_rounded_border_and_selection_rail() {
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let anchor = peer("a1", "aoe-test", "antigravity", "running", "live");
        let peers = vec![
            peer("b1", "backend", "claude", "idle", "live"),
            peer("c1", "infra", "codex", "waiting", "live"),
        ];
        let mut dialog = AskAgentDialog::new("main".into(), anchor, peers);

        let backend = TestBackend::new(100, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                let b = f.buffer_mut();
                for y in 0..area.height {
                    for x in 0..area.width {
                        b[(x, y)].set_symbol(".");
                    }
                }
                dialog.render(f, f.area(), &theme);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rect = dialog.dialog_area;

        // Generous sizing on 100x32: 74x21 centered.
        assert_eq!(rect.width, 74);
        assert_eq!(rect.height, 21);

        // Backdrop outside the modal is dimmed.
        assert!(buf[(0, 0)].modifier.contains(Modifier::DIM));

        // Rounded Kanagawa corners with accent border & sidebar_bg card surface.
        assert_eq!(buf[(rect.x, rect.y)].symbol(), "╭");
        assert_eq!(buf[(rect.right() - 1, rect.y)].symbol(), "╮");
        assert_eq!(buf[(rect.x, rect.bottom() - 1)].symbol(), "╰");
        assert_eq!(buf[(rect.right() - 1, rect.bottom() - 1)].symbol(), "╯");
        assert_eq!(buf[(rect.x, rect.y)].fg, theme.accent);
        assert_eq!(buf[(rect.x, rect.y)].bg, theme.sidebar_bg());

        // Selected peer row renders `▎` rail and `session_selection` fill.
        let (first_row, _) = dialog.peer_row_hits[0];
        let rail_cell = &buf[(dialog.list_area.x, first_row)];
        assert_eq!(rail_cell.symbol(), "▎");
        assert_eq!(rail_cell.bg, theme.session_selection);

        // Clicking outside `dialog_area` closes the modal.
        assert_eq!(
            dialog.handle_click(rect.right(), rect.y + 2),
            AskAgentAction::Close
        );
    }
}
