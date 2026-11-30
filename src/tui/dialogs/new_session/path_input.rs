use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{Path, PathBuf};
use tui_input::backend::crossterm::EventHandler;
use tui_input::Input;

use super::NewSessionDialog;
use crate::tui::components::longest_common_prefix;

pub(in crate::tui::dialogs) struct PathGhostCompletion {
    pub(super) input_snapshot: String,
    pub(super) cursor_snapshot: usize,
    pub(super) ghost_text: String,
}

/// Single-entry cache of sorted subdirectory names for the last scanned parent
/// directory, avoiding a full `read_dir` + per-entry `stat` on every keystroke
/// within the same parent directory.
#[derive(Default)]
pub(super) struct PathDirCache {
    cached: Option<(PathBuf, Vec<String>)>,
}

impl PathDirCache {
    fn subdirs_for(&mut self, base_dir: &Path) -> Option<&[String]> {
        let hit = self
            .cached
            .as_ref()
            .is_some_and(|(cached_dir, _)| cached_dir == base_dir);
        if !hit {
            let entries = std::fs::read_dir(base_dir).ok()?;
            let mut dirs = Vec::new();
            for entry in entries.flatten() {
                if !entry_is_dir(&entry) {
                    continue;
                }
                let file_name = entry.file_name();
                if let Some(name) = file_name.to_str() {
                    dirs.push(name.to_string());
                }
            }
            dirs.sort();
            self.cached = Some((base_dir.to_path_buf(), dirs));
        }
        self.cached.as_ref().map(|(_, dirs)| dirs.as_slice())
    }
}

fn entry_is_dir(entry: &std::fs::DirEntry) -> bool {
    match entry.file_type() {
        Ok(ft) if ft.is_dir() => true,
        Ok(ft) if ft.is_symlink() => entry.path().is_dir(),
        Ok(_) => false,
        Err(_) => entry.path().is_dir(),
    }
}

fn char_to_byte_idx(value: &str, char_idx: usize) -> usize {
    value
        .char_indices()
        .nth(char_idx)
        .map(|(idx, _)| idx)
        .unwrap_or(value.len())
}

/// Replace the home directory prefix with `~` for display.
pub(super) fn collapse_tilde(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy();
        if let Some(rest) = path.strip_prefix(home_str.as_ref()) {
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('/') {
                return format!("~{}", rest);
            }
        }
    }
    path.to_string()
}

/// Expand a leading `~` or `~/...` to the user's home directory.
/// Cross-platform via `dirs::home_dir()` (handles `USERPROFILE` on Windows).
///
/// Returns the input unchanged when the path does not start with `~`, or
/// when no home directory is available.
pub(super) fn expand_tilde(path: &str) -> String {
    if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.to_string_lossy().to_string();
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().to_string();
        }
    }
    path.to_string()
}

fn path_completion_base(parent_prefix: &str) -> Option<PathBuf> {
    if parent_prefix.is_empty() {
        return Some(PathBuf::from("."));
    }

    let trimmed = parent_prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        return Some(PathBuf::from("/"));
    }

    if trimmed == "~" {
        return dirs::home_dir();
    }

    if let Some(stripped) = trimmed.strip_prefix("~/") {
        return dirs::home_dir().map(|home| home.join(stripped));
    }

    Some(PathBuf::from(trimmed))
}

/// Compute a path ghost completion for any Input field, reusing cached
/// subdirectory listings when the parent directory has not changed.
/// Returns None if no completion is available.
pub(super) fn compute_path_ghost(
    input: &Input,
    cache: &mut PathDirCache,
) -> Option<PathGhostCompletion> {
    let value = input.value().to_string();
    let char_len = value.chars().count();
    let cursor_char = input.cursor().min(char_len);

    if cursor_char < char_len {
        return None;
    }

    let cursor_byte = char_to_byte_idx(&value, cursor_char);
    let segment_start = value[..cursor_byte].rfind('/').map_or(0, |idx| idx + 1);
    let parent_prefix = &value[..segment_start];
    let current_segment = &value[segment_start..cursor_byte];

    let base_dir = path_completion_base(parent_prefix)?;
    let include_hidden = current_segment.starts_with('.');
    let dirs = cache.subdirs_for(&base_dir)?;

    let matches: Vec<String> = dirs
        .iter()
        .filter(|name| {
            (include_hidden || !name.starts_with('.')) && name.starts_with(current_segment)
        })
        .cloned()
        .collect();

    if matches.is_empty() {
        return None;
    }

    let ghost_text = if matches.len() == 1 {
        let remainder = &matches[0][current_segment.len()..];
        format!("{}/", remainder)
    } else {
        let common_prefix = longest_common_prefix(&matches);
        if common_prefix.len() > current_segment.len() {
            common_prefix[current_segment.len()..].to_string()
        } else {
            let remainder = &matches[0][current_segment.len()..];
            format!("{}/", remainder)
        }
    };

    if ghost_text.is_empty() {
        return None;
    }

    Some(PathGhostCompletion {
        input_snapshot: value,
        cursor_snapshot: cursor_char,
        ghost_text,
    })
}

impl NewSessionDialog {
    pub(super) fn handle_path_shortcuts(&mut self, key: KeyEvent) -> bool {
        if self.focused_field != self.path_field() {
            return false;
        }

        // Right arrow at end of input with ghost: accept ghost text
        if key.code == KeyCode::Right && key.modifiers == KeyModifiers::NONE {
            let cursor = self.path.cursor();
            let char_len = self.path.value().chars().count();
            if cursor >= char_len && self.path_ghost.is_some() {
                self.accept_path_ghost();
                return true;
            }
            return false;
        }

        // End key at end of input with ghost: accept ghost text
        if key.code == KeyCode::End && key.modifiers == KeyModifiers::NONE {
            let cursor = self.path.cursor();
            let char_len = self.path.value().chars().count();
            if cursor >= char_len && self.path_ghost.is_some() {
                self.accept_path_ghost();
                return true;
            }
            return false;
        }

        if matches!(key.code, KeyCode::Home)
            || (key.code == KeyCode::Char('a') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.move_path_cursor_to(0);
            self.error_message = None;
            self.path_invalid_flash_until = None;
            self.recompute_path_ghost();
            return true;
        }

        if (key.code == KeyCode::Left && key.modifiers.contains(KeyModifiers::CONTROL))
            || (key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::ALT))
        {
            self.move_path_cursor_to_previous_segment();
            self.error_message = None;
            self.path_invalid_flash_until = None;
            self.recompute_path_ghost();
            return true;
        }

        false
    }

    fn move_path_cursor_to(&mut self, target_char_idx: usize) {
        let char_len = self.path.value().chars().count();
        let target = target_char_idx.min(char_len);
        let current = self.path.cursor().min(char_len);

        if target < current {
            for _ in 0..(current - target) {
                self.path
                    .handle_event(&crossterm::event::Event::Key(KeyEvent::new(
                        KeyCode::Left,
                        KeyModifiers::NONE,
                    )));
            }
        } else if target > current {
            for _ in 0..(target - current) {
                self.path
                    .handle_event(&crossterm::event::Event::Key(KeyEvent::new(
                        KeyCode::Right,
                        KeyModifiers::NONE,
                    )));
            }
        }
    }

    fn move_path_cursor_to_previous_segment(&mut self) {
        let chars: Vec<char> = self.path.value().chars().collect();
        let mut cursor = self.path.cursor().min(chars.len());
        if cursor == 0 {
            return;
        }

        while cursor > 0 && chars[cursor - 1] == '/' {
            cursor -= 1;
        }
        while cursor > 0 && chars[cursor - 1] != '/' {
            cursor -= 1;
        }

        self.move_path_cursor_to(cursor);
    }

    fn set_path_value_with_cursor(&mut self, value: String, cursor_char_idx: usize) {
        self.path = Input::new(value);
        let total_chars = self.path.value().chars().count();
        let target = cursor_char_idx.min(total_chars);
        let left_steps = total_chars.saturating_sub(target);

        for _ in 0..left_steps {
            self.path
                .handle_event(&crossterm::event::Event::Key(KeyEvent::new(
                    KeyCode::Left,
                    KeyModifiers::NONE,
                )));
        }
    }

    pub(super) fn recompute_path_ghost(&mut self) {
        self.path_ghost = compute_path_ghost(&self.path, &mut self.path_dir_cache);
    }

    pub(super) fn recompute_workspace_repo_ghost(&mut self) {
        self.workspace_repo_ghost = self
            .workspace_repo_editing_input
            .as_ref()
            .and_then(|input| compute_path_ghost(input, &mut self.path_dir_cache));
    }

    pub(super) fn accept_path_ghost(&mut self) -> bool {
        let ghost = match self.path_ghost.take() {
            Some(g) => g,
            None => return false,
        };

        let value = self.path.value().to_string();
        let cursor_char = self.path.cursor().min(value.chars().count());

        // Staleness check
        if ghost.input_snapshot != value || ghost.cursor_snapshot != cursor_char {
            return false;
        }

        let mut new_value = value;
        new_value.push_str(&ghost.ghost_text);
        let new_cursor = new_value.chars().count();
        self.set_path_value_with_cursor(new_value, new_cursor);
        self.error_message = None;
        self.path_invalid_flash_until = None;
        self.recompute_path_ghost();
        true
    }

    pub(super) fn clear_path_ghost(&mut self) {
        self.path_ghost = None;
    }

    pub(super) fn ghost_text(&self) -> Option<&str> {
        self.path_ghost.as_ref().map(|g| g.ghost_text.as_str())
    }

    pub(super) fn is_path_invalid_flash_active(&self) -> bool {
        self.path_invalid_flash_until.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_expand_tilde_passthrough_for_absolute_path() {
        assert_eq!(expand_tilde("/abs/path"), "/abs/path");
        assert_eq!(expand_tilde("relative/path"), "relative/path");
    }

    #[test]
    fn test_expand_tilde_unrecognized_dollar_prefix_passthrough() {
        // `$HOME` is intentionally not handled: path inputs use `~`, not
        // shell-style variable references.
        assert_eq!(expand_tilde("$HOME/foo"), "$HOME/foo");
    }

    #[test]
    fn test_path_dir_cache_reuses_same_parent_and_refreshes_on_change() {
        let dir_a = tempfile::tempdir().expect("tempdir a");
        let dir_b = tempfile::tempdir().expect("tempdir b");
        std::fs::create_dir(dir_a.path().join("alpha")).expect("mkdir alpha");
        std::fs::write(dir_a.path().join("alpha-file"), "file").expect("write file");
        std::fs::create_dir(dir_b.path().join("beta")).expect("mkdir beta");

        let mut cache = PathDirCache::default();

        // First scan populates cache for dir_a.
        let inp1 = Input::new(format!("{}/a", dir_a.path().display()));
        let g1 = compute_path_ghost(&inp1, &mut cache).expect("should match alpha");
        assert_eq!(g1.ghost_text, "lpha/");

        // Create a new sibling directory in dir_a after caching.
        std::fs::create_dir(dir_a.path().join("apricot")).expect("mkdir apricot");

        // Same parent dir -> cache hit: still sees only the cached listing
        // (`alpha`), without re-reading disk.
        let inp2 = Input::new(format!("{}/ap", dir_a.path().display()));
        assert!(
            compute_path_ghost(&inp2, &mut cache).is_none(),
            "same parent dir should reuse cached subdirs instead of re-reading disk"
        );
        let inp3 = Input::new(format!("{}/al", dir_a.path().display()));
        let g3 = compute_path_ghost(&inp3, &mut cache).expect("cached alpha still matches");
        assert_eq!(g3.ghost_text, "pha/");

        // Switching to a different parent dir replaces the cache entry.
        let inp_b = Input::new(format!("{}/b", dir_b.path().display()));
        let gb = compute_path_ghost(&inp_b, &mut cache).expect("should match beta");
        assert_eq!(gb.ghost_text, "eta/");

        // Returning to dir_a misses the cache and refreshes from disk, now seeing `apricot`.
        let g_refresh =
            compute_path_ghost(&inp2, &mut cache).expect("refreshed dir_a sees apricot");
        assert_eq!(g_refresh.ghost_text, "ricot/");
    }

    #[test]
    fn test_path_dir_cache_handles_hidden_dirs_without_rereading() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join(".secret")).expect("mkdir .secret");
        std::fs::create_dir(dir.path().join("visible")).expect("mkdir visible");

        let mut cache = PathDirCache::default();

        // Initial scan with non-hidden prefix still caches hidden dirs too.
        let inp_vis = Input::new(format!("{}/v", dir.path().display()));
        let gv = compute_path_ghost(&inp_vis, &mut cache).expect("should match visible");
        assert_eq!(gv.ghost_text, "isible/");

        // Remove `.secret` on disk: if it came from cache, `.s` still resolves.
        std::fs::remove_dir(dir.path().join(".secret")).expect("rmdir .secret");

        let inp_hid = Input::new(format!("{}/.s", dir.path().display()));
        let gh = compute_path_ghost(&inp_hid, &mut cache).expect("hidden dir served from cache");
        assert_eq!(gh.ghost_text, "ecret/");

        // Empty segment excludes hidden dirs when non-hidden exist.
        let inp_empty = Input::new(format!("{}/", dir.path().display()));
        let ge = compute_path_ghost(&inp_empty, &mut cache).expect("matches visible");
        assert_eq!(ge.ghost_text, "visible/");
    }

    #[cfg(unix)]
    #[test]
    fn test_path_dir_cache_follows_dir_symlinks_and_skips_file_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target_dir = tempfile::tempdir().expect("target dir");
        let target_file = dir.path().join("plain.txt");
        std::fs::write(&target_file, "hi").expect("write file");

        symlink(target_dir.path(), dir.path().join("link-dir")).expect("symlink dir");
        symlink(&target_file, dir.path().join("link-file")).expect("symlink file");

        let mut cache = PathDirCache::default();
        let inp = Input::new(format!("{}/link-", dir.path().display()));
        let ghost = compute_path_ghost(&inp, &mut cache).expect("symlink to dir should match");
        assert_eq!(
            ghost.ghost_text, "dir/",
            "only directory symlinks should be completed, not file symlinks"
        );
    }
}
