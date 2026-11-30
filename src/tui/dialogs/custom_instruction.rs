//! Custom instruction editor dialog with multi-line text area and Save/Cancel buttons

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::*;
use ratatui_textarea::TextArea;
use std::cell::RefCell;

use super::DialogResult;
use crate::tui::components::set_textarea_cursor_position;
use crate::tui::styles::Theme;

pub struct CustomInstructionDialog {
    focused_zone: usize,   // 0 = text area, 1 = button row
    focused_button: usize, // 0 = Save, 1 = Cancel
    /// `RefCell` so `render(&self)` can apply the theme/focus styles in place
    /// instead of cloning the whole buffer (lines + undo history) per frame.
    /// `TextArea` already holds `Cell`/`RefCell` internally, so this adds no
    /// new `!Sync` constraint.
    text_area: RefCell<TextArea<'static>>,
}

impl CustomInstructionDialog {
    pub fn new(current_value: Option<String>) -> Self {
        let text = current_value.clone().unwrap_or_default();
        let lines: Vec<String> = if text.is_empty() {
            vec![String::new()]
        } else {
            text.lines().map(|l| l.to_string()).collect()
        };

        let mut text_area = TextArea::new(lines);
        text_area.set_cursor_line_style(Style::default());

        Self {
            focused_zone: 0,
            focused_button: 0,
            text_area: RefCell::new(text_area),
        }
    }

    fn get_text(&self) -> String {
        self.text_area.borrow().lines().join("\n")
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Option<String>> {
        match key.code {
            KeyCode::Esc => DialogResult::Cancel,

            KeyCode::Tab | KeyCode::BackTab => {
                self.focused_zone = if self.focused_zone == 0 { 1 } else { 0 };
                DialogResult::Continue
            }

            KeyCode::Enter if self.focused_zone == 1 => {
                if self.focused_button == 0 {
                    // Save
                    let text = self.get_text();
                    let value = if text.trim().is_empty() {
                        None
                    } else {
                        Some(text)
                    };
                    DialogResult::Submit(value)
                } else {
                    // Cancel
                    DialogResult::Cancel
                }
            }

            KeyCode::Left if self.focused_zone == 1 => {
                self.focused_button = 0;
                DialogResult::Continue
            }
            KeyCode::Right if self.focused_zone == 1 => {
                self.focused_button = 1;
                DialogResult::Continue
            }

            _ if self.focused_zone == 0 => {
                self.text_area.get_mut().input(key);
                DialogResult::Continue
            }

            _ => DialogResult::Continue,
        }
    }

    pub fn handle_paste(&mut self, text: &str) {
        if self.focused_zone == 0 {
            self.text_area.get_mut().insert_str(text);
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        // Widen to u32: `area.width * 70` overflows u16 past ~936 columns.
        let dialog_width = ((u32::from(area.width) * 70 / 100) as u16)
            .max(40)
            .min(area.width);
        let dialog_height = ((u32::from(area.height) * 60 / 100) as u16)
            .max(10)
            .min(area.height);
        let dialog_area = super::centered_rect(area, dialog_width, dialog_height);

        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(" Edit Custom Instruction ")
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),    // Text area
                Constraint::Length(3), // Button row
                Constraint::Length(1), // Hint bar
            ])
            .split(inner);

        // Text area
        let textarea_border_color = if self.focused_zone == 0 {
            theme.accent
        } else {
            theme.border
        };
        let textarea_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(textarea_border_color));
        let textarea_inner = textarea_block.inner(chunks[0]);

        let mut text_area = self.text_area.borrow_mut();
        text_area.set_block(textarea_block);
        text_area.set_style(Style::default().fg(theme.text));
        if self.focused_zone == 0 {
            text_area.set_cursor_style(Style::default().fg(theme.background).bg(theme.accent));
        } else {
            text_area.set_cursor_style(Style::default());
        }

        frame.render_widget(&*text_area, chunks[0]);
        if self.focused_zone == 0 {
            set_textarea_cursor_position(frame, textarea_inner, &text_area);
        }
        drop(text_area);

        // Button row
        let button_area = chunks[1];
        // The buttons sit on the middle row of the 3-row slot; on a squashed
        // dialog the slot can be shorter, so stay inside it (and skip the
        // row entirely when it has no height).
        let button_row = Rect {
            x: button_area.x,
            y: button_area.y + button_area.height.min(2) / 2,
            width: button_area.width,
            height: button_area.height.min(1),
        };
        let button_layout = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Fill(1),
                Constraint::Length(10),
                Constraint::Length(2),
                Constraint::Length(10),
                Constraint::Fill(1),
            ])
            .split(button_row);

        let save_style = if self.focused_zone == 1 && self.focused_button == 0 {
            Style::default()
                .fg(theme.background)
                .bg(theme.accent)
                .bold()
        } else {
            Style::default().fg(theme.text)
        };

        let cancel_style = if self.focused_zone == 1 && self.focused_button == 1 {
            Style::default().fg(theme.background).bg(theme.error).bold()
        } else {
            Style::default().fg(theme.text)
        };

        frame.render_widget(
            Paragraph::new("  Save  ")
                .style(save_style)
                .alignment(Alignment::Center),
            button_layout[1],
        );
        frame.render_widget(
            Paragraph::new(" Cancel ")
                .style(cancel_style)
                .alignment(Alignment::Center),
            button_layout[3],
        );

        // Hint bar
        let hint = Line::from(vec![
            Span::styled("Tab", Style::default().fg(theme.hint)),
            Span::raw(" switch focus  "),
            Span::styled("Enter", Style::default().fg(theme.hint)),
            Span::raw(" edit/confirm  "),
            Span::styled("Esc", Style::default().fg(theme.hint)),
            Span::raw(" cancel"),
        ]);
        frame.render_widget(Paragraph::new(hint), chunks[2]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    fn shift_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    #[test]
    fn test_new_with_some_text_prepopulates() {
        let dialog = CustomInstructionDialog::new(Some("hello world".to_string()));
        assert_eq!(dialog.get_text(), "hello world");
        assert_eq!(dialog.focused_zone, 0);
        assert_eq!(dialog.focused_button, 0);
    }

    #[test]
    fn test_new_with_none_starts_empty() {
        let dialog = CustomInstructionDialog::new(None);
        assert_eq!(dialog.get_text(), "");
    }

    #[test]
    fn test_new_with_multiline_text() {
        let dialog = CustomInstructionDialog::new(Some("line1\nline2\nline3".to_string()));
        assert_eq!(dialog.get_text(), "line1\nline2\nline3");
    }

    #[test]
    fn test_tab_toggles_focused_zone() {
        let mut dialog = CustomInstructionDialog::new(None);
        assert_eq!(dialog.focused_zone, 0);

        dialog.handle_key(key(KeyCode::Tab));
        assert_eq!(dialog.focused_zone, 1);

        dialog.handle_key(key(KeyCode::Tab));
        assert_eq!(dialog.focused_zone, 0);
    }

    #[test]
    fn test_shift_tab_toggles_in_reverse() {
        let mut dialog = CustomInstructionDialog::new(None);
        assert_eq!(dialog.focused_zone, 0);

        dialog.handle_key(shift_key(KeyCode::Tab));
        assert_eq!(dialog.focused_zone, 1);

        dialog.handle_key(shift_key(KeyCode::Tab));
        assert_eq!(dialog.focused_zone, 0);
    }

    #[test]
    fn test_escape_returns_cancel_from_zone_0() {
        let mut dialog = CustomInstructionDialog::new(None);
        dialog.focused_zone = 0;
        let result = dialog.handle_key(key(KeyCode::Esc));
        assert!(matches!(result, DialogResult::Cancel));
    }

    #[test]
    fn test_escape_returns_cancel_from_zone_1() {
        let mut dialog = CustomInstructionDialog::new(None);
        dialog.focused_zone = 1;
        let result = dialog.handle_key(key(KeyCode::Esc));
        assert!(matches!(result, DialogResult::Cancel));
    }

    #[test]
    fn test_enter_in_zone_0_does_not_submit() {
        let mut dialog = CustomInstructionDialog::new(None);
        dialog.focused_zone = 0;
        let result = dialog.handle_key(key(KeyCode::Enter));
        assert!(matches!(result, DialogResult::Continue));
    }

    #[test]
    fn test_enter_on_save_button_returns_submit() {
        let mut dialog = CustomInstructionDialog::new(Some("test text".to_string()));
        dialog.focused_zone = 1;
        dialog.focused_button = 0;
        let result = dialog.handle_key(key(KeyCode::Enter));
        match result {
            DialogResult::Submit(Some(text)) => assert_eq!(text, "test text"),
            _ => panic!("Expected Submit(Some(...))"),
        }
    }

    #[test]
    fn test_enter_on_cancel_button_returns_cancel() {
        let mut dialog = CustomInstructionDialog::new(Some("test text".to_string()));
        dialog.focused_zone = 1;
        dialog.focused_button = 1;
        let result = dialog.handle_key(key(KeyCode::Enter));
        assert!(matches!(result, DialogResult::Cancel));
    }

    #[test]
    fn test_left_right_in_button_row_toggles_focused_button() {
        let mut dialog = CustomInstructionDialog::new(None);
        dialog.focused_zone = 1;
        assert_eq!(dialog.focused_button, 0);

        dialog.handle_key(key(KeyCode::Right));
        assert_eq!(dialog.focused_button, 1);

        dialog.handle_key(key(KeyCode::Left));
        assert_eq!(dialog.focused_button, 0);
    }

    #[test]
    fn test_submit_with_empty_text_returns_none() {
        let mut dialog = CustomInstructionDialog::new(None);
        dialog.focused_zone = 1;
        dialog.focused_button = 0;
        let result = dialog.handle_key(key(KeyCode::Enter));
        match result {
            DialogResult::Submit(None) => {}
            _ => panic!("Expected Submit(None)"),
        }
    }

    #[test]
    fn test_submit_with_whitespace_only_returns_none() {
        let mut dialog = CustomInstructionDialog::new(Some("   \n  ".to_string()));
        dialog.focused_zone = 1;
        dialog.focused_button = 0;
        let result = dialog.handle_key(key(KeyCode::Enter));
        match result {
            DialogResult::Submit(None) => {}
            _ => panic!("Expected Submit(None) for whitespace-only text"),
        }
    }

    #[test]
    fn test_submit_with_nonempty_text_returns_some() {
        let mut dialog = CustomInstructionDialog::new(Some("custom instruction".to_string()));
        dialog.focused_zone = 1;
        dialog.focused_button = 0;
        let result = dialog.handle_key(key(KeyCode::Enter));
        match result {
            DialogResult::Submit(Some(text)) => assert_eq!(text, "custom instruction"),
            _ => panic!("Expected Submit(Some(...))"),
        }
    }

    #[test]
    fn render_tiny_and_wide_viewports_do_not_panic() {
        use crate::tui::styles::load_theme;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let theme = load_theme("empire");
        let dialog = CustomInstructionDialog::new(Some("hello\nworld".to_string()));
        for (w, h) in [(0, 0), (1, 1), (10, 5), (1000, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| dialog.render(f, f.area(), &theme))
                .unwrap();
        }
    }
}
