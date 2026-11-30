//! Read-only access to Claude Code's user settings.
//!
//! Used to detect when the user has opted into Claude Code's fullscreen
//! (alt-screen) renderer via `/tui fullscreen`, so the web client can
//! skip mobile workarounds that target the default main-screen renderer.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::session::lua_config::FileStamp;

struct CachedTuiFullscreen {
    path: PathBuf,
    stamp: FileStamp,
    value: bool,
}

static TUI_FULLSCREEN_CACHE: Mutex<Option<CachedTuiFullscreen>> = Mutex::new(None);

#[cfg(test)]
static DISK_READ_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn user_settings_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("settings.json"))
}

/// True when the user has set Claude Code's `tui` setting to `"fullscreen"`
/// in `~/.claude/settings.json`. Any other value, missing file, or parse
/// error returns false.
pub fn read_tui_fullscreen() -> bool {
    user_settings_path()
        .map(|p| read_tui_fullscreen_at(&p))
        .unwrap_or(false)
}

fn read_tui_fullscreen_at(path: &Path) -> bool {
    let stamp = FileStamp::for_path(path);
    {
        let mut guard = TUI_FULLSCREEN_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(cached) = guard.as_mut() {
            if cached.path == path && cached.stamp.matches_and_upgrade(&stamp, path) {
                return cached.value;
            }
        }
    }

    let value = if !stamp.exists {
        false
    } else {
        #[cfg(test)]
        DISK_READ_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::read_to_string(path)
            .ok()
            .and_then(|contents| serde_json::from_str::<serde_json::Value>(&contents).ok())
            .is_some_and(|v| v.get("tui").and_then(|t| t.as_str()) == Some("fullscreen"))
    };

    {
        let mut guard = TUI_FULLSCREEN_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *guard = Some(CachedTuiFullscreen {
            path: path.to_path_buf(),
            stamp,
            value,
        });
    }

    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn write_settings(contents: &str) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        f
    }

    #[test]
    fn missing_file_returns_false() {
        let path = std::path::Path::new("/nonexistent/aoe-test/settings.json");
        assert!(!read_tui_fullscreen_at(path));
    }

    #[test]
    fn fullscreen_returns_true() {
        let f = write_settings(r#"{"tui": "fullscreen"}"#);
        assert!(read_tui_fullscreen_at(f.path()));
    }

    #[test]
    fn default_returns_false() {
        let f = write_settings(r#"{"tui": "default"}"#);
        assert!(!read_tui_fullscreen_at(f.path()));
    }

    #[test]
    fn missing_key_returns_false() {
        let f = write_settings(r#"{"theme": "dark"}"#);
        assert!(!read_tui_fullscreen_at(f.path()));
    }

    #[test]
    fn malformed_json_returns_false() {
        let f = write_settings("{not valid json");
        assert!(!read_tui_fullscreen_at(f.path()));
    }

    #[test]
    fn fullscreen_among_other_keys_returns_true() {
        let f = write_settings(r#"{"theme": "dark", "tui": "fullscreen", "model": "sonnet"}"#);
        assert!(read_tui_fullscreen_at(f.path()));
    }

    #[test]
    fn non_string_tui_returns_false() {
        let f = write_settings(r#"{"tui": true}"#);
        assert!(!read_tui_fullscreen_at(f.path()));
    }

    #[test]
    #[serial_test::serial]
    fn cache_reuses_result_and_invalidates_on_change_or_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");

        std::fs::write(&path, r#"{"tui": "fullscreen"}"#).unwrap();
        let before = DISK_READ_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        assert!(read_tui_fullscreen_at(&path));
        let after_first = DISK_READ_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(after_first, before + 1);

        // Second call hits cache without re-reading disk.
        assert!(read_tui_fullscreen_at(&path));
        assert_eq!(
            DISK_READ_COUNT.load(std::sync::atomic::Ordering::Relaxed),
            after_first
        );

        // Updating contents invalidates the cache immediately (even within the racy-clean window).
        std::fs::write(&path, r#"{"tui": "default"}"#).unwrap();
        assert!(!read_tui_fullscreen_at(&path));
        assert_eq!(
            DISK_READ_COUNT.load(std::sync::atomic::Ordering::Relaxed),
            after_first + 1
        );

        // Deleting the file returns false without crashing.
        std::fs::remove_file(&path).unwrap();
        assert!(!read_tui_fullscreen_at(&path));
    }
}
