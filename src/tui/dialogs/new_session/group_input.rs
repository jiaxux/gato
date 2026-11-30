use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::Input;

use super::NewSessionDialog;
use crate::tui::components::GroupGhostCompletion;

impl NewSessionDialog {
    pub(super) fn handle_group_shortcuts(&mut self, key: KeyEvent, group_field: usize) -> bool {
        if self.focused_field != group_field {
            return false;
        }

        // Right arrow at end of input with ghost: accept ghost text
        if key.code == KeyCode::Right && key.modifiers == KeyModifiers::NONE {
            let cursor = self.group.cursor();
            let char_len = self.group.value().chars().count();
            if cursor >= char_len && self.group_ghost.is_some() {
                self.accept_group_ghost();
                return true;
            }
            return false;
        }

        // End key at end of input with ghost: accept ghost text
        if key.code == KeyCode::End && key.modifiers == KeyModifiers::NONE {
            let cursor = self.group.cursor();
            let char_len = self.group.value().chars().count();
            if cursor >= char_len && self.group_ghost.is_some() {
                self.accept_group_ghost();
                return true;
            }
            return false;
        }

        false
    }

    pub(super) fn recompute_group_ghost(&mut self) {
        self.group_ghost = GroupGhostCompletion::compute(&self.group, &self.existing_groups);
    }

    pub(super) fn accept_group_ghost(&mut self) {
        if let Some(ghost) = self.group_ghost.take() {
            if let Some(new_value) = ghost.accept(&self.group) {
                self.group = Input::new(new_value);
                self.recompute_group_ghost();
            }
        }
    }

    pub(super) fn clear_group_ghost(&mut self) {
        self.group_ghost = None;
    }

    pub(super) fn group_ghost_text(&self) -> Option<&str> {
        self.group_ghost.as_ref().map(|g| g.ghost_text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_input::backend::crossterm::EventHandler;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn dialog_with_groups(groups: Vec<&str>) -> NewSessionDialog {
        let mut dialog = NewSessionDialog::new_with_tools(vec!["claude"], "/tmp".into());
        dialog.existing_groups = groups.into_iter().map(str::to_string).collect();
        dialog
    }

    #[test]
    fn recompute_and_clear_group_ghost() {
        let mut dialog = dialog_with_groups(vec!["work", "work/frontend", "personal"]);
        dialog.group = Input::new("per".into());
        dialog.recompute_group_ghost();
        assert_eq!(dialog.group_ghost_text(), Some("sonal"));

        dialog.clear_group_ghost();
        assert_eq!(dialog.group_ghost_text(), None);
    }

    #[test]
    fn right_and_end_accept_group_ghost_only_when_focused_at_end() {
        let mut dialog = dialog_with_groups(vec!["work", "work/frontend", "personal"]);
        let group_field = dialog.form_fields().group;
        let title_field = dialog.form_fields().title;

        dialog.group = Input::new("per".into());
        dialog.recompute_group_ghost();
        assert_eq!(dialog.group_ghost_text(), Some("sonal"));

        // Ignored when another field is focused.
        dialog.focused_field = title_field;
        assert!(!dialog.handle_group_shortcuts(key(KeyCode::Right), group_field));
        assert_eq!(dialog.group.value(), "per");

        // Ignored when modifiers are held.
        dialog.focused_field = group_field;
        assert!(!dialog.handle_group_shortcuts(
            KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT),
            group_field
        ));
        assert_eq!(dialog.group.value(), "per");

        // Ignored when cursor is not at end of input.
        dialog
            .group
            .handle_event(&crossterm::event::Event::Key(key(KeyCode::Left)));
        assert!(!dialog.handle_group_shortcuts(key(KeyCode::Right), group_field));
        assert!(!dialog.handle_group_shortcuts(key(KeyCode::End), group_field));
        // Move cursor back to end and accept with Right.
        dialog
            .group
            .handle_event(&crossterm::event::Event::Key(key(KeyCode::Right)));
        assert!(dialog.handle_group_shortcuts(key(KeyCode::Right), group_field));
        assert_eq!(dialog.group.value(), "personal");
        assert_eq!(dialog.group_ghost_text(), None);
    }

    #[test]
    fn end_key_accepts_group_ghost_and_recomputes_nested_ghost() {
        let mut dialog = dialog_with_groups(vec!["work", "work/frontend"]);
        let group_field = dialog.form_fields().group;
        dialog.focused_field = group_field;
        dialog.group = Input::new("wo".into());
        dialog.recompute_group_ghost();
        assert_eq!(dialog.group_ghost_text(), Some("rk"));

        assert!(dialog.handle_group_shortcuts(key(KeyCode::End), group_field));
        assert_eq!(dialog.group.value(), "work");
        // Exact match "work" shares prefix "work" with "work/frontend", so ghost
        // clears until the user enters the '/' separator.
        assert_eq!(dialog.group_ghost_text(), None);

        dialog
            .group
            .handle_event(&crossterm::event::Event::Key(key(KeyCode::Char('/'))));
        dialog.recompute_group_ghost();
        assert_eq!(dialog.group_ghost_text(), Some("frontend"));

        assert!(dialog.handle_group_shortcuts(key(KeyCode::Right), group_field));
        assert_eq!(dialog.group.value(), "work/frontend");
    }

    #[test]
    fn accept_group_ghost_without_ghost_is_noop() {
        let mut dialog = dialog_with_groups(vec!["work"]);
        let group_field = dialog.form_fields().group;
        dialog.focused_field = group_field;
        dialog.group = Input::new("zzz".into());
        dialog.recompute_group_ghost();
        assert_eq!(dialog.group_ghost_text(), None);
        assert!(!dialog.handle_group_shortcuts(key(KeyCode::Right), group_field));
        dialog.accept_group_ghost();
        assert_eq!(dialog.group.value(), "zzz");
    }
}
