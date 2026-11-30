//! Tool picker dialog: quick list of configured tool sessions.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::*;

use super::{centered_rect, DialogResult};
use crate::session::config::ToolSessionConfig;
use crate::tui::styles::Theme;

pub struct ToolPickerDialog {
    items: Vec<ToolPickerEntry>,
    cursor: usize,
    dialog_area: Rect,
    list_area: Rect,
    /// List state persisted across frames: ratatui scrolls `offset` to keep
    /// the selection visible, and mouse rows must map through that same
    /// offset to resolve the item actually drawn on that row.
    list_state: ListState,
}

struct ToolPickerEntry {
    name: String,
    command: String,
    hotkey: String,
    background: bool,
}

impl ToolPickerDialog {
    pub fn new(tools: &std::collections::HashMap<String, ToolSessionConfig>) -> Self {
        let mut items: Vec<ToolPickerEntry> = tools
            .iter()
            .map(|(name, config)| ToolPickerEntry {
                name: name.clone(),
                command: config.command.clone(),
                hotkey: config.hotkey.clone().unwrap_or_default(),
                background: config.background,
            })
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            items,
            cursor: 0,
            dialog_area: Rect::default(),
            list_area: Rect::default(),
            list_state: ListState::default(),
        }
    }

    fn row_to_idx(&self, col: u16, row: u16) -> Option<usize> {
        let pos = ratatui::layout::Position::from((col, row));
        if !self.list_area.contains(pos) {
            return None;
        }
        let idx = self.list_state.offset() + (row - self.list_area.y) as usize;
        if idx >= self.items.len() {
            return None;
        }
        Some(idx)
    }

    pub fn handle_click(&mut self, col: u16, row: u16) -> DialogResult<String> {
        if !self
            .dialog_area
            .contains(ratatui::layout::Position::from((col, row)))
        {
            return DialogResult::Cancel;
        }
        let Some(idx) = self.row_to_idx(col, row) else {
            return DialogResult::Continue;
        };
        self.cursor = idx;
        DialogResult::Submit(self.items[idx].name.clone())
    }

    pub fn handle_hover(&mut self, col: u16, row: u16) -> bool {
        let Some(idx) = self.row_to_idx(col, row) else {
            return false;
        };
        if self.cursor == idx {
            return false;
        }
        self.cursor = idx;
        true
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult<String> {
        match key.code {
            KeyCode::Esc | KeyCode::Char(';') => DialogResult::Cancel,
            KeyCode::Enter => {
                if let Some(entry) = self.items.get(self.cursor) {
                    DialogResult::Submit(entry.name.clone())
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                }
                DialogResult::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.cursor + 1 < self.items.len() {
                    self.cursor += 1;
                }
                DialogResult::Continue
            }
            KeyCode::Home => {
                self.cursor = 0;
                DialogResult::Continue
            }
            KeyCode::End => {
                self.cursor = self.items.len().saturating_sub(1);
                DialogResult::Continue
            }
            _ => DialogResult::Continue,
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let width = 50u16.min(area.width.saturating_sub(4));
        // +2 for borders, +1 for the footer hint row.
        let height = (self.items.len().min(u16::MAX as usize) as u16)
            .saturating_add(3)
            .min(area.height.saturating_sub(4));
        let dialog_area = centered_rect(area, width, height);
        self.dialog_area = dialog_area;

        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .title(" Tool Sessions ")
            .title_style(Style::default().fg(theme.title))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.accent))
            .style(Style::default().bg(theme.background));

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(inner);
        let list_area = chunks[0];
        let footer_area = chunks[1];
        self.list_area = list_area;

        let items: Vec<ListItem> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let hotkey_part = if entry.hotkey.is_empty() {
                    String::new()
                } else {
                    format!("  [{}]", entry.hotkey)
                };
                let background_part = if entry.background { "  [bg]" } else { "" };
                let line = Line::from(vec![
                    Span::styled(
                        &entry.name,
                        Style::default().fg(if i == self.cursor {
                            theme.accent
                        } else {
                            theme.text
                        }),
                    ),
                    Span::styled(background_part, Style::default().fg(theme.hint)),
                    Span::styled(
                        format!("  {}", entry.command),
                        Style::default().fg(theme.dimmed),
                    ),
                    Span::styled(hotkey_part, Style::default().fg(theme.hint)),
                ]);
                ListItem::new(line)
            })
            .collect();

        let list = List::new(items).highlight_style(
            Style::default()
                .bg(theme.selection)
                .add_modifier(Modifier::BOLD),
        );

        self.list_state.select(Some(self.cursor));
        frame.render_stateful_widget(list, list_area, &mut self.list_state);

        let footer = Line::from(vec![
            Span::styled("↑↓", Style::default().fg(theme.hint)),
            Span::raw(" navigate  "),
            Span::styled("Enter", Style::default().fg(theme.hint)),
            Span::raw(" open  "),
            Span::styled("Esc", Style::default().fg(theme.hint)),
            Span::raw(" close"),
        ]);
        frame.render_widget(Paragraph::new(footer), footer_area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::styles::load_theme;
    use crossterm::event::KeyModifiers;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::collections::HashMap;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn dialog(n: usize) -> ToolPickerDialog {
        let tools: HashMap<String, ToolSessionConfig> = (0..n)
            .map(|i| {
                (
                    format!("tool{i:02}"),
                    ToolSessionConfig {
                        command: format!("cmd{i}"),
                        hotkey: None,
                        background: false,
                    },
                )
            })
            .collect();
        ToolPickerDialog::new(&tools)
    }

    fn render(d: &mut ToolPickerDialog, w: u16, h: u16) -> Vec<String> {
        let theme = load_theme("empire");
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| d.render(f, f.area(), &theme)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect()
    }

    fn row_of(screen: &[String], name: &str) -> Option<u16> {
        screen
            .iter()
            .position(|l| l.contains(name))
            .map(|r| r as u16)
    }

    #[test]
    fn items_sorted_and_keys_navigate() {
        let mut d = dialog(3);
        assert_eq!(d.items[0].name, "tool00");
        d.handle_key(key(KeyCode::End));
        assert_eq!(d.cursor, 2);
        d.handle_key(key(KeyCode::Down));
        assert_eq!(d.cursor, 2);
        d.handle_key(key(KeyCode::Home));
        d.handle_key(key(KeyCode::Up));
        assert_eq!(d.cursor, 0);
        match d.handle_key(key(KeyCode::Enter)) {
            DialogResult::Submit(name) => assert_eq!(name, "tool00"),
            _ => panic!("expected submit"),
        }
        assert!(matches!(
            d.handle_key(key(KeyCode::Esc)),
            DialogResult::Cancel
        ));
    }

    #[test]
    fn scrolled_click_and_hover_map_to_drawn_item() {
        let mut d = dialog(30);
        d.handle_key(key(KeyCode::End));
        // 14 rows tall: dialog height 10, list area 7 rows.
        let screen = render(&mut d, 60, 14);
        assert!(d.list_state.offset() > 0, "list must have scrolled");
        assert!(row_of(&screen, "tool29").is_some(), "selection visible");
        assert!(row_of(&screen, "tool00").is_none());

        let row = row_of(&screen, "tool25").expect("tool25 drawn");
        let col = d.list_area.x + 1;
        assert!(d.handle_hover(col, row));
        assert_eq!(d.cursor, 25, "hover maps through the scroll offset");

        let row = row_of(&screen, "tool27").expect("tool27 drawn");
        match d.handle_click(col, row) {
            DialogResult::Submit(name) => assert_eq!(name, "tool27"),
            _ => panic!("expected submit"),
        }
        assert!(matches!(d.handle_click(0, 0), DialogResult::Cancel));
    }

    #[test]
    fn unscrolled_click_maps_directly() {
        let mut d = dialog(3);
        let screen = render(&mut d, 60, 20);
        assert_eq!(d.list_state.offset(), 0);
        let row = row_of(&screen, "tool01").unwrap();
        match d.handle_click(d.list_area.x, row) {
            DialogResult::Submit(name) => assert_eq!(name, "tool01"),
            _ => panic!("expected submit"),
        }
    }

    #[test]
    fn tiny_areas_do_not_panic() {
        for n in [0, 1, 30] {
            for (w, h) in [(0, 0), (1, 1), (10, 5)] {
                let mut d = dialog(n);
                d.handle_key(key(KeyCode::End));
                render(&mut d, w, h);
                let _ = d.handle_click(0, 0);
                let _ = d.handle_hover(0, 0);
            }
        }
    }
}
