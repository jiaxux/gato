//! Attach-project picker: choose a registered project to add to a session
//! that already exists (#3103).
//!
//! Offers the project registry rather than a free-form path prompt, which is
//! the same source the new-session dialog's extra-repo picker draws from, so a
//! repo you can start a session on is a repo you can attach. A path that is not
//! registered is still reachable through `aoe session add-project <path>`.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::*;

use super::DialogResult;
use crate::session::Project;
use crate::tui::styles::Theme;

pub struct AttachProjectDialog {
    /// Registered projects, minus the ones this session already has.
    options: Vec<Project>,
    selected: usize,
    /// Session the pick applies to, so the caller does not have to re-resolve
    /// the selection against a list that may have moved underneath it.
    session_id: String,
    session_title: String,
    list_area: Rect,
    dialog_area: Rect,
    /// Index of the first option painted in `list_area`. Persisted across
    /// frames so the viewport only moves when the selection would leave it,
    /// and so mouse rows map back to the option actually drawn there.
    scroll_offset: usize,
}

/// Smallest adjustment of `offset` that keeps `selected` inside a viewport of
/// `height` rows over `len` items (and never scrolls past the last page).
fn keep_visible(offset: usize, selected: usize, len: usize, height: usize) -> usize {
    if height == 0 || len == 0 {
        return 0;
    }
    let mut offset = offset.min(len.saturating_sub(height));
    if selected < offset {
        offset = selected;
    } else if selected >= offset + height {
        offset = selected + 1 - height;
    }
    offset
}

impl AttachProjectDialog {
    pub fn new(session_id: String, session_title: String, options: Vec<Project>) -> Self {
        Self {
            options,
            selected: 0,
            session_id,
            session_title,
            list_area: Rect::default(),
            dialog_area: Rect::default(),
            scroll_offset: 0,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Whether there is anything to pick. An empty registry (or one whose every
    /// entry is already attached) renders as guidance instead of an empty list.
    pub fn is_empty(&self) -> bool {
        self.options.is_empty()
    }

    fn row_to_idx(&self, col: u16, row: u16) -> Option<usize> {
        if !self
            .list_area
            .contains(ratatui::layout::Position::from((col, row)))
        {
            return None;
        }
        let i = self.scroll_offset + (row - self.list_area.y) as usize;
        if i >= self.options.len() {
            return None;
        }
        Some(i)
    }

    pub fn handle_click(&mut self, col: u16, row: u16) -> DialogResult<Project> {
        if !self
            .dialog_area
            .contains(ratatui::layout::Position::from((col, row)))
        {
            return DialogResult::Cancel;
        }
        let Some(idx) = self.row_to_idx(col, row) else {
            return DialogResult::Continue;
        };
        self.selected = idx;
        DialogResult::Submit(self.options[idx].clone())
    }

    pub fn handle_hover(&mut self, col: u16, row: u16) -> bool {
        let Some(idx) = self.row_to_idx(col, row) else {
            return false;
        };
        if self.selected == idx {
            return false;
        }
        self.selected = idx;
        true
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Project> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => DialogResult::Cancel,
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
                DialogResult::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < self.options.len() {
                    self.selected += 1;
                }
                DialogResult::Continue
            }
            KeyCode::Enter => match self.options.get(self.selected) {
                Some(project) => DialogResult::Submit(project.clone()),
                None => DialogResult::Cancel,
            },
            _ => DialogResult::Continue,
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let widest = self
            .options
            .iter()
            .map(|p| p.name.chars().count() + p.path.chars().count())
            .max()
            .unwrap_or(0)
            .min(u16::MAX as usize) as u16;
        let dialog_width: u16 = widest.saturating_add(10).clamp(40, 72);
        // Two extra rows over the list: the restart warning and the key hint.
        // Clamp before the cast so huge registries cannot wrap the `u16`.
        let dialog_height: u16 = self.options.len().clamp(3, 14) as u16 + 6;

        let dialog_area = super::centered_rect(area, dialog_width, dialog_height);
        self.dialog_area = dialog_area;
        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(format!(" Add Project to {} ", self.session_title))
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .margin(1)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner);
        self.list_area = chunks[0];

        if self.options.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    "No other registered projects. Add one with 'p' on the home screen, or run \
                     'gato session add-project <session> <path>'.",
                )
                .style(Style::default().fg(theme.text))
                .wrap(Wrap { trim: true }),
                chunks[0],
            );
            // No rows, so clicks must not resolve to an index.
            self.list_area = Rect::default();
        } else {
            let visible = chunks[0].height as usize;
            self.scroll_offset = keep_visible(
                self.scroll_offset,
                self.selected,
                self.options.len(),
                visible,
            );
            let mut lines: Vec<Line> = Vec::new();
            for (i, p) in self
                .options
                .iter()
                .enumerate()
                .skip(self.scroll_offset)
                .take(visible)
            {
                let is_selected = i == self.selected;
                let prefix = if is_selected { "> " } else { "  " };
                let name_style = if is_selected {
                    Style::default().fg(theme.accent).bold()
                } else {
                    Style::default().fg(theme.text)
                };
                lines.push(Line::from(vec![
                    Span::styled(prefix, name_style),
                    Span::styled(p.name.clone(), name_style),
                    Span::styled(format!("  {}", p.path), Style::default().fg(theme.hint)),
                ]));
            }
            frame.render_widget(Paragraph::new(lines), chunks[0]);
        }

        // The agent has to be respawned to see the new root, so say so before the
        // key that does it: attaching stops the session's ACP worker and starts a
        // fresh one on the same conversation.
        frame.render_widget(
            Paragraph::new("Stops and restarts the agent (conversation is kept)")
                .style(Style::default().fg(theme.waiting)),
            chunks[1],
        );

        let hint = Line::from(vec![
            Span::styled("Enter", Style::default().fg(theme.hint)),
            Span::raw(" attach  "),
            Span::styled("Esc", Style::default().fg(theme.hint)),
            Span::raw(" close"),
        ]);
        frame.render_widget(Paragraph::new(hint), chunks[2]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::ProjectScope;
    use crate::tui::styles::load_theme;
    use crossterm::event::KeyModifiers;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn projects(n: usize) -> Vec<Project> {
        (0..n)
            .map(|i| {
                Project::new(
                    format!("proj{i:02}"),
                    format!("/p/{i}"),
                    ProjectScope::Global,
                )
            })
            .collect()
    }

    fn dialog(n: usize) -> AttachProjectDialog {
        AttachProjectDialog::new("sid".into(), "Sess".into(), projects(n))
    }

    fn render(d: &mut AttachProjectDialog, w: u16, h: u16) -> String {
        let theme = load_theme("empire");
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| d.render(f, f.area(), &theme)).unwrap();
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

    /// Screen row on which `name` is drawn, if visible.
    fn row_of(screen: &str, name: &str) -> Option<u16> {
        screen
            .lines()
            .position(|l| l.contains(name))
            .map(|r| r as u16)
    }

    #[test]
    fn navigation_clamps_at_both_ends() {
        let mut d = dialog(3);
        d.handle_key(key(KeyCode::Up));
        assert_eq!(d.selected, 0);
        d.handle_key(key(KeyCode::Down));
        d.handle_key(key(KeyCode::Char('j')));
        d.handle_key(key(KeyCode::Down));
        assert_eq!(d.selected, 2);
        d.handle_key(key(KeyCode::Char('k')));
        assert_eq!(d.selected, 1);
    }

    #[test]
    fn enter_submits_selected_and_esc_cancels() {
        let mut d = dialog(3);
        d.handle_key(key(KeyCode::Down));
        match d.handle_key(key(KeyCode::Enter)) {
            DialogResult::Submit(p) => assert_eq!(p.name, "proj01"),
            _ => panic!("expected submit"),
        }
        assert!(matches!(
            d.handle_key(key(KeyCode::Esc)),
            DialogResult::Cancel
        ));
        assert_eq!(d.session_id(), "sid");
    }

    #[test]
    fn empty_dialog_enter_cancels_and_clicks_map_nowhere() {
        let mut d = dialog(0);
        assert!(d.is_empty());
        assert!(matches!(
            d.handle_key(key(KeyCode::Enter)),
            DialogResult::Cancel
        ));
        render(&mut d, 80, 24);
        assert_eq!(d.list_area, Rect::default());
        let (x, y) = (d.dialog_area.x + 2, d.dialog_area.y + 2);
        assert!(matches!(d.handle_click(x, y), DialogResult::Continue));
    }

    #[test]
    fn scrolling_keeps_selected_visible() {
        let mut d = dialog(30);
        let screen = render(&mut d, 80, 40);
        assert!(row_of(&screen, "proj00").is_some());
        assert!(row_of(&screen, "proj29").is_none(), "list is capped");
        for _ in 0..29 {
            d.handle_key(key(KeyCode::Down));
        }
        let screen = render(&mut d, 80, 40);
        let row = row_of(&screen, "proj29").expect("selected row must be drawn");
        assert!(screen
            .lines()
            .nth(row as usize)
            .unwrap()
            .contains("> proj29"));
        assert!(row_of(&screen, "proj00").is_none());
        assert!(d.scroll_offset > 0);
        // Moving back up past the viewport top scrolls back.
        for _ in 0..29 {
            d.handle_key(key(KeyCode::Up));
        }
        let screen = render(&mut d, 80, 40);
        assert!(row_of(&screen, "> proj00").is_some());
        assert_eq!(d.scroll_offset, 0);
    }

    #[test]
    fn click_and_hover_map_through_scroll_offset() {
        let mut d = dialog(30);
        for _ in 0..25 {
            d.handle_key(key(KeyCode::Down));
        }
        let screen = render(&mut d, 80, 40);
        let row = row_of(&screen, "proj20").expect("proj20 visible after scroll");
        let col = d.list_area.x + 1;
        assert!(d.handle_hover(col, row));
        assert_eq!(d.selected, 20);
        assert!(!d.handle_hover(col, row), "same row is not a change");
        match d.handle_click(col, row) {
            DialogResult::Submit(p) => assert_eq!(p.name, "proj20"),
            _ => panic!("expected submit"),
        }
        // Outside the dialog cancels.
        assert!(matches!(d.handle_click(0, 0), DialogResult::Cancel));
    }

    #[test]
    fn keep_visible_math() {
        assert_eq!(keep_visible(0, 0, 0, 5), 0);
        assert_eq!(keep_visible(3, 2, 10, 0), 0);
        assert_eq!(keep_visible(0, 4, 10, 5), 0);
        assert_eq!(keep_visible(0, 5, 10, 5), 1);
        assert_eq!(keep_visible(4, 2, 10, 5), 2);
        // Offset past the last page is pulled back.
        assert_eq!(keep_visible(9, 9, 10, 5), 5);
    }

    #[test]
    fn tiny_areas_do_not_panic() {
        for n in [0, 1, 30] {
            for (w, h) in [(0, 0), (1, 1), (10, 5)] {
                let mut d = dialog(n);
                d.handle_key(key(KeyCode::Down));
                render(&mut d, w, h);
                let _ = d.handle_click(0, 0);
                let _ = d.handle_hover(0, 0);
            }
        }
    }
}
