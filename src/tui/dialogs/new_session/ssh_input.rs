//! SSH host ghost autocomplete and fuzzy `~/.ssh/config` picker helpers for `NewSessionDialog`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_input::Input;

use super::NewSessionDialog;
use crate::session::ssh_config::SshHostEntry;

/// Fish-shell-style inline ghost completion for the Remote (SSH) Host input.
pub(super) struct SshHostGhostCompletion {
    input_snapshot: String,
    cursor_snapshot: usize,
    ghost_text: String,
    full_value: String,
}

impl SshHostGhostCompletion {
    pub(super) fn ghost_text(&self) -> &str {
        &self.ghost_text
    }
}

/// Compute a ghost completion for the SSH host input against discovered entries
/// (recent hosts ranked first, followed by `~/.ssh/config` aliases).
///
/// Only suggests when the input is non-empty and the cursor is at the end.
pub(super) fn compute_ssh_host_ghost(
    input: &Input,
    entries: &[SshHostEntry],
) -> Option<SshHostGhostCompletion> {
    if entries.is_empty() {
        return None;
    }

    let value = input.value();
    if value.is_empty() {
        return None;
    }

    let char_len = value.chars().count();
    let cursor_char = input.cursor().min(char_len);
    if cursor_char < char_len {
        return None;
    }

    let lower_val = value.to_ascii_lowercase();

    // Prefer exact-case prefix match first, then case-insensitive prefix match,
    // preserving the priority order of `entries` (recent hosts before config).
    let candidate = entries
        .iter()
        .find(|e| e.alias.chars().count() > char_len && e.alias.starts_with(value))
        .or_else(|| {
            entries.iter().find(|e| {
                e.alias.chars().count() > char_len
                    && e.alias.to_ascii_lowercase().starts_with(&lower_val)
            })
        })?;

    let ghost_text: String = candidate.alias.chars().skip(char_len).collect();
    if ghost_text.is_empty() {
        return None;
    }

    Some(SshHostGhostCompletion {
        input_snapshot: value.to_string(),
        cursor_snapshot: cursor_char,
        ghost_text,
        full_value: candidate.alias.clone(),
    })
}

/// Map a selected [`ListPicker`] label back to its raw SSH host alias.
pub(super) fn resolve_picked_ssh_host(label: &str, entries: &[SshHostEntry]) -> String {
    if let Some(entry) = entries.iter().find(|e| e.picker_label() == label) {
        return entry.alias.clone();
    }
    label
        .split("  (")
        .next()
        .unwrap_or(label)
        .trim()
        .to_string()
}

impl NewSessionDialog {
    /// Lazily load SSH hosts from `~/.ssh/config` merged with recent hosts.
    pub(super) fn ensure_ssh_hosts_loaded(&mut self) {
        if self.ssh_hosts_loaded {
            return;
        }
        self.ssh_host_entries =
            crate::session::ssh_config::discover_ssh_hosts(&self.recent_ssh_hosts);
        self.ssh_hosts_loaded = true;
    }

    pub(super) fn handle_ssh_host_shortcuts(
        &mut self,
        key: KeyEvent,
        ssh_host_field: usize,
    ) -> bool {
        if self.focused_field != ssh_host_field {
            return false;
        }

        // Right arrow or End at end of input with ghost: accept ghost text.
        if matches!(key.code, KeyCode::Right | KeyCode::End) && key.modifiers == KeyModifiers::NONE
        {
            let cursor = self.ssh_host.cursor();
            let char_len = self.ssh_host.value().chars().count();
            if cursor >= char_len && self.ssh_host_ghost.is_some() {
                self.accept_ssh_host_ghost();
                return true;
            }
            return false;
        }

        false
    }

    pub(super) fn recompute_ssh_host_ghost(&mut self) {
        if !self.remote_ssh {
            self.ssh_host_ghost = None;
            return;
        }
        self.ensure_ssh_hosts_loaded();
        self.ssh_host_ghost = compute_ssh_host_ghost(&self.ssh_host, &self.ssh_host_entries);
    }

    pub(super) fn accept_ssh_host_ghost(&mut self) -> bool {
        let Some(ghost) = self.ssh_host_ghost.take() else {
            return false;
        };

        let value = self.ssh_host.value();
        let cursor_char = self.ssh_host.cursor().min(value.chars().count());
        if ghost.input_snapshot != value || ghost.cursor_snapshot != cursor_char {
            return false;
        }

        self.ssh_host = Input::new(ghost.full_value);
        self.error_message = None;
        self.recompute_ssh_host_ghost();
        true
    }

    pub(super) fn clear_ssh_host_ghost(&mut self) {
        self.ssh_host_ghost = None;
    }

    pub(super) fn ssh_host_ghost_text(&self) -> Option<&str> {
        self.ssh_host_ghost.as_ref().map(|g| g.ghost_text())
    }

    pub(super) fn open_ssh_host_picker(&mut self) {
        self.ensure_ssh_hosts_loaded();
        if self.ssh_host_entries.is_empty() {
            self.error_message = Some(
                "No SSH hosts found in ~/.ssh/config or recent history. Type a host directly (e.g. user@host)."
                    .to_string(),
            );
            return;
        }
        let labels: Vec<String> = self
            .ssh_host_entries
            .iter()
            .map(SshHostEntry::picker_label)
            .collect();
        self.error_message = None;
        self.ssh_host_picker.activate(labels);
    }

    pub(super) fn apply_picked_ssh_host(&mut self, label: &str) {
        let alias = resolve_picked_ssh_host(label, &self.ssh_host_entries);
        self.ssh_host = Input::new(alias);
        self.error_message = None;
        self.clear_ssh_host_ghost();
    }
}
