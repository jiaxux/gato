//! Read-only session-memory viewer and Vim-first share target picker.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::*;
use unicode_width::UnicodeWidthChar;

use crate::session::memory::SessionMemory;
use crate::tui::styles::Theme;

pub enum MemoryDialogResult {
    Continue,
    Cancel,
    Share,
}

pub struct SessionMemoryDialog {
    request_id: u64,
    session_id: String,
    title: String,
    memory: Option<SessionMemory>,
    error: Option<String>,
    scroll: usize,
    visible_rows: usize,
    wrap_width: usize,
    wrapped: Vec<String>,
}

impl SessionMemoryDialog {
    pub fn loading(request_id: u64, session_id: String, title: String) -> Self {
        Self {
            request_id,
            session_id,
            title,
            memory: None,
            error: None,
            scroll: 0,
            visible_rows: 1,
            wrap_width: 0,
            wrapped: Vec::new(),
        }
    }

    pub fn request_id(&self) -> u64 {
        self.request_id
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn memory(&self) -> Option<&SessionMemory> {
        self.memory.as_ref()
    }

    pub fn finish(&mut self, result: Result<SessionMemory, String>) {
        match result {
            Ok(memory) => {
                self.memory = Some(memory);
                self.error = None;
            }
            Err(error) => {
                self.memory = None;
                self.error = Some(error);
            }
        }
        self.scroll = 0;
        self.wrap_width = 0;
        self.wrapped.clear();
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
    }

    pub fn scroll_wheel(&mut self, down: bool) {
        self.scroll_by(if down { 3 } else { -3 });
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> MemoryDialogResult {
        match key.code {
            KeyCode::Esc => MemoryDialogResult::Cancel,
            KeyCode::Char('s' | 'S') if self.memory.is_some() => MemoryDialogResult::Share,
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_by(-1);
                MemoryDialogResult::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_by(1);
                MemoryDialogResult::Continue
            }
            KeyCode::PageUp | KeyCode::Char('u') => {
                self.scroll_by(-(self.visible_rows.max(2) as isize / 2));
                MemoryDialogResult::Continue
            }
            KeyCode::PageDown | KeyCode::Char('d') => {
                self.scroll_by(self.visible_rows.max(2) as isize / 2);
                MemoryDialogResult::Continue
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.scroll = 0;
                MemoryDialogResult::Continue
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.scroll = self.max_scroll();
                MemoryDialogResult::Continue
            }
            KeyCode::Enter if self.error.is_some() => MemoryDialogResult::Cancel,
            _ => MemoryDialogResult::Continue,
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let width = area.width.saturating_sub(4).clamp(24, 104);
        let height = area.height.saturating_sub(2).clamp(9, 38);
        let dialog_area = super::centered_rect(area, width, height);
        frame.render_widget(Clear, dialog_area);

        let footer = if self.memory.is_some() {
            Line::from(vec![
                Span::styled(" j/k", Style::default().fg(theme.accent)),
                Span::styled(" scroll  ", Style::default().fg(theme.dimmed)),
                Span::styled("s", Style::default().fg(theme.accent)),
                Span::styled(" share  ", Style::default().fg(theme.dimmed)),
                Span::styled("Esc", Style::default().fg(theme.accent)),
                Span::styled(" close ", Style::default().fg(theme.dimmed)),
            ])
        } else {
            Line::from(vec![
                Span::styled(" Esc", Style::default().fg(theme.accent)),
                Span::styled(" close ", Style::default().fg(theme.dimmed)),
            ])
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(format!(" Context · {} ", self.title))
            .title_style(Style::default().fg(theme.title).bold())
            .title_bottom(footer.right_aligned());
        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)])
            .margin(1)
            .split(inner);
        let source = match (&self.memory, &self.error) {
            (Some(memory), _) => format!("{} · bounded read-only snapshot", memory.source.label()),
            (None, Some(_)) => "memory unavailable".to_string(),
            _ => "loading on demand…".to_string(),
        };
        frame.render_widget(
            Paragraph::new(source).style(Style::default().fg(theme.dimmed)),
            chunks[0],
        );

        let body = if let Some(memory) = &self.memory {
            memory.content.as_str()
        } else if let Some(error) = &self.error {
            error.as_str()
        } else {
            "Reading the selected session without blocking the TUI…"
        };
        let wrap_width = chunks[1].width.max(1) as usize;
        if self.wrap_width != wrap_width {
            self.wrap_width = wrap_width;
            self.wrapped = wrap_text(body, wrap_width);
        }
        self.visible_rows = chunks[1].height.max(1) as usize;
        self.scroll = self.scroll.min(self.max_scroll());
        let visible: Vec<Line> = self
            .wrapped
            .iter()
            .skip(self.scroll)
            .take(self.visible_rows)
            .map(|line| Line::from(line.clone()))
            .collect();
        frame.render_widget(
            Paragraph::new(visible).style(Style::default().fg(theme.text)),
            chunks[1],
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryTarget {
    pub id: String,
    pub title: String,
    pub tool: String,
}

pub enum MemoryTargetResult {
    Continue,
    Cancel,
    Selected(String),
}

/// Most rows the share picker asks for; a shorter terminal gets fewer.
const MAX_TARGET_ROWS: usize = 10;

pub struct MemoryTargetDialog {
    items: Vec<MemoryTarget>,
    selected: usize,
    /// Rows the last render actually had room for (at least 1, so paging
    /// always moves).
    visible_rows: usize,
    /// First item row shown; kept across frames so moving the selection
    /// inside the window does not jump the list.
    offset: usize,
}

/// Scroll offset that keeps `selected` inside a `visible`-row window,
/// moving the previous `offset` as little as possible.
fn keep_visible(offset: usize, selected: usize, visible: usize, len: usize) -> usize {
    let visible = visible.max(1);
    let mut offset = offset.min(len.saturating_sub(visible));
    if selected < offset {
        offset = selected;
    } else if selected >= offset + visible {
        offset = selected + 1 - visible;
    }
    offset
}

impl MemoryTargetDialog {
    pub fn new(items: Vec<MemoryTarget>) -> Self {
        Self {
            items,
            selected: 0,
            visible_rows: 1,
            offset: 0,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> MemoryTargetResult {
        match key.code {
            KeyCode::Esc => MemoryTargetResult::Cancel,
            KeyCode::Enter => self
                .items
                .get(self.selected)
                .map(|item| MemoryTargetResult::Selected(item.id.clone()))
                .unwrap_or(MemoryTargetResult::Cancel),
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                MemoryTargetResult::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + 1).min(self.items.len() - 1);
                }
                MemoryTargetResult::Continue
            }
            KeyCode::PageUp | KeyCode::Char('u') => {
                self.selected = self.selected.saturating_sub(self.visible_rows.max(1));
                MemoryTargetResult::Continue
            }
            KeyCode::PageDown | KeyCode::Char('d') => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + self.visible_rows).min(self.items.len() - 1);
                }
                MemoryTargetResult::Continue
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.selected = 0;
                MemoryTargetResult::Continue
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.selected = self.items.len().saturating_sub(1);
                MemoryTargetResult::Continue
            }
            _ => MemoryTargetResult::Continue,
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let wanted = self.items.len().clamp(1, MAX_TARGET_ROWS);
        let width = area.width.saturating_sub(4).clamp(28, 68);
        let height = (wanted as u16 + 4).min(area.height.max(1));
        let dialog_area = super::centered_rect(area, width, height);
        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(" Share context with… ")
            .title_style(Style::default().fg(theme.title).bold())
            .title_bottom(
                Line::from(vec![
                    Span::styled(" j/k", Style::default().fg(theme.accent)),
                    Span::styled(" move  ", Style::default().fg(theme.dimmed)),
                    Span::styled("Enter", Style::default().fg(theme.accent)),
                    Span::styled(" send  ", Style::default().fg(theme.dimmed)),
                    Span::styled("Esc", Style::default().fg(theme.accent)),
                    Span::styled(" back ", Style::default().fg(theme.dimmed)),
                ])
                .right_aligned(),
            );
        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        // A short terminal clamps the dialog below its wanted height, so the
        // row budget is whatever the inner area really has, never the
        // wanted count (rows past it would be clipped invisibly).
        let visible = wanted.min(inner.height as usize);
        self.visible_rows = visible.max(1);
        if self.items.is_empty() {
            frame.render_widget(
                Paragraph::new("No other session is available.")
                    .style(Style::default().fg(theme.dimmed)),
                inner,
            );
            return;
        }

        if visible == 0 {
            return;
        }
        self.selected = self.selected.min(self.items.len() - 1);
        self.offset = keep_visible(self.offset, self.selected, visible, self.items.len());
        let offset = self.offset;
        let lines: Vec<Line> = self
            .items
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible)
            .map(|(index, item)| {
                let marker = if index == self.selected { "› " } else { "  " };
                let style = if index == self.selected {
                    Style::default()
                        .fg(theme.background)
                        .bg(theme.accent)
                        .bold()
                } else {
                    Style::default().fg(theme.text)
                };
                Line::from(format!("{marker}{} · {}", item.title, item.tool)).style(style)
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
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
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn target_picker_supports_complete_vim_navigation() {
        let mut dialog = MemoryTargetDialog::new(vec![
            MemoryTarget {
                id: "a".into(),
                title: "A".into(),
                tool: "claude".into(),
            },
            MemoryTarget {
                id: "b".into(),
                title: "B".into(),
                tool: "codex".into(),
            },
        ]);
        assert!(matches!(
            dialog.handle_key(key(KeyCode::Char('j'))),
            MemoryTargetResult::Continue
        ));
        assert!(matches!(
            dialog.handle_key(key(KeyCode::Enter)),
            MemoryTargetResult::Selected(id) if id == "b"
        ));
        assert!(matches!(
            dialog.handle_key(key(KeyCode::Esc)),
            MemoryTargetResult::Cancel
        ));
    }

    fn targets(n: usize) -> Vec<MemoryTarget> {
        (0..n)
            .map(|i| MemoryTarget {
                id: format!("id{i}"),
                title: format!("T{i}"),
                tool: "claude".into(),
            })
            .collect()
    }

    fn render_target(dialog: &mut MemoryTargetDialog, w: u16, h: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = Theme::default();
        terminal
            .draw(|f| dialog.render(f, f.area(), &theme))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer.content().iter().map(|c| c.symbol()).collect()
    }

    fn render_memory(dialog: &mut SessionMemoryDialog, w: u16, h: u16) {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = Theme::default();
        terminal
            .draw(|f| dialog.render(f, f.area(), &theme))
            .unwrap();
    }

    #[test]
    fn renders_at_tiny_sizes_without_panicking() {
        for (w, h) in [(0, 0), (1, 1), (10, 5), (3, 2), (28, 4), (80, 6), (120, 40)] {
            for n in [0, 1, 3, 25] {
                let mut picker = MemoryTargetDialog::new(targets(n));
                picker.selected = n.saturating_sub(1);
                render_target(&mut picker, w, h);
                assert!(picker.visible_rows >= 1);
            }
            let mut viewer = SessionMemoryDialog::loading(1, "s".into(), "t".into());
            render_memory(&mut viewer, w, h);
            viewer.finish(Err("boom ".repeat(50)));
            render_memory(&mut viewer, w, h);
            viewer.handle_key(key(KeyCode::Char('G')));
            render_memory(&mut viewer, w, h);
        }
    }

    #[test]
    fn visible_rows_follow_the_real_inner_height() {
        let mut picker = MemoryTargetDialog::new(targets(25));
        // Tall terminal: the wanted 10 rows fit.
        render_target(&mut picker, 80, 40);
        assert_eq!(picker.visible_rows, MAX_TARGET_ROWS);
        // 8 rows tall: dialog clamps to 8, inner (minus borders) is 6.
        render_target(&mut picker, 80, 8);
        assert_eq!(picker.visible_rows, 6);
        // Few items: rows shrink to the item count.
        let mut small = MemoryTargetDialog::new(targets(3));
        render_target(&mut small, 80, 40);
        assert_eq!(small.visible_rows, 3);
    }

    #[test]
    fn selection_stays_visible_on_a_short_terminal() {
        let mut picker = MemoryTargetDialog::new(targets(25));
        render_target(&mut picker, 80, 8); // 6 visible rows
        for _ in 0..9 {
            picker.handle_key(key(KeyCode::Char('j')));
        }
        let screen = render_target(&mut picker, 80, 8);
        assert!(screen.contains("› T9"), "selected row must be drawn");
        assert_eq!(picker.offset, 4);
        // Moving up inside the window keeps the window still.
        picker.handle_key(key(KeyCode::Char('k')));
        let screen = render_target(&mut picker, 80, 8);
        assert!(screen.contains("› T8"));
        assert_eq!(picker.offset, 4);
        // Paging uses the real row count.
        picker.handle_key(key(KeyCode::Char('G')));
        let screen = render_target(&mut picker, 80, 8);
        assert!(screen.contains("› T24"));
        picker.handle_key(key(KeyCode::Char('u')));
        assert_eq!(picker.selected, 24 - 6);
        let screen = render_target(&mut picker, 80, 8);
        assert!(screen.contains("› T18"));
    }

    #[test]
    fn keep_visible_moves_minimally() {
        assert_eq!(keep_visible(0, 0, 5, 10), 0);
        assert_eq!(keep_visible(0, 7, 5, 10), 3);
        assert_eq!(keep_visible(3, 4, 5, 10), 3);
        assert_eq!(keep_visible(3, 1, 5, 10), 1);
        assert_eq!(keep_visible(9, 2, 5, 3), 0);
        assert_eq!(keep_visible(0, 0, 0, 0), 0);
    }
}
