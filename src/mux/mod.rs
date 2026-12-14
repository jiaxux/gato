//! Native `tmux`-free terminal multiplexer (`gato __muxd`).
//!
//! Replaces `tmux` with a persistent, detached local PTY multiplexer daemon
//! backed by a pluggable [`vt_backend::VtBackend`] (`libghostty-vt` via runtime
//! FFI when available, with an in-process `vt100` fallback that compiles and
//! runs everywhere offline).
//!
//! Backend selection precedence:
//! 1. `GATO_MUX=native|tmux` environment variable override
//! 2. Configured value set via [`set_configured_backend`] (from `[mux] backend`)
//! 3. Default [`MuxBackendKind::Native`]

pub mod attach;
pub mod client;
pub mod daemon;
pub mod ghostty_vt;
pub mod keys;
pub mod protocol;
pub mod tmux_shim;
pub mod vt_backend;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::mux::vt_backend::VtEngineMode;

/// Default maximum scrollback lines retained per native mux pane.
pub const DEFAULT_SCROLLBACK_LINES: usize = 2000;
const MIN_SCROLLBACK_LINES: usize = 100;

/// Environment variable selecting the multiplexer backend (`native` or `tmux`).
pub const GATO_MUX_ENV: &str = "GATO_MUX";

/// Environment variable overriding the native mux daemon Unix socket path.
pub const GATO_MUX_SOCKET_ENV: &str = "GATO_MUX_SOCKET";

/// Environment variable injected into every pane spawned by `gato __muxd`
/// carrying its mux session name (used by `gato chat` and `gato session`
/// auto-detection without needing `$TMUX_PANE`).
pub const GATO_MUX_SESSION_ENV: &str = "GATO_MUX_SESSION";

/// Environment variable overriding the fullscreen detach key (`ctrl-b`, `ctrl-a`,
/// or `ctrl-backslash`).
pub const GATO_MUX_DETACH_KEY_ENV: &str = "GATO_MUX_DETACH_KEY";

/// Conservative upper bound on Unix domain socket path bytes so `bind(2)` never
/// trips macOS's 104-byte `sockaddr_un.sun_path` limit.
const MAX_UNIX_SOCKET_PATH_BYTES: usize = 96;

/// Active multiplexer backend implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxBackendKind {
    /// Built-in detached PTY multiplexer daemon (`gato __muxd`).
    #[default]
    Native,
    /// Legacy external `tmux` server fallback.
    Tmux,
}

impl MuxBackendKind {
    /// Parse a case-insensitive backend name (`"native"` or `"tmux"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" | "ghostty" | "pty" => Some(Self::Native),
            "tmux" => Some(Self::Tmux),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Tmux => "tmux",
        }
    }
}

static CONFIGURED_BACKEND: RwLock<Option<MuxBackendKind>> = RwLock::new(None);
static CONFIGURED_VT_ENGINE: RwLock<Option<VtEngineMode>> = RwLock::new(None);
static CONFIGURED_DETACH_KEY: RwLock<Option<String>> = RwLock::new(None);
static CONFIGURED_SCROLLBACK_LINES: AtomicUsize = AtomicUsize::new(DEFAULT_SCROLLBACK_LINES);

/// Install the multiplexer backend loaded from user config (`[mux] backend`).
/// The `GATO_MUX` environment variable still takes precedence when set.
pub fn set_configured_backend(kind: MuxBackendKind) {
    if let Ok(mut guard) = CONFIGURED_BACKEND.write() {
        *guard = Some(kind);
    }
}

/// Resolve the active multiplexer backend.
///
/// Under `#[cfg(test)]`, defaults to [`MuxBackendKind::Tmux`] so unit tests in
/// `src/tmux/*` do not attempt to spawn `current_exe() __muxd` against the
/// `libtest` runner binary; tests can still opt into native mode explicitly via
/// `GATO_MUX=native` or [`set_configured_backend`].
pub fn active_backend() -> MuxBackendKind {
    if let Ok(raw) = std::env::var(GATO_MUX_ENV) {
        if let Some(kind) = MuxBackendKind::parse(&raw) {
            return kind;
        }
    }
    if let Ok(guard) = CONFIGURED_BACKEND.read() {
        if let Some(kind) = *guard {
            return kind;
        }
    }
    #[cfg(test)]
    {
        MuxBackendKind::Tmux
    }
    #[cfg(not(test))]
    {
        MuxBackendKind::default()
    }
}

/// True when the built-in tmux-free native multiplexer is active.
pub fn is_native() -> bool {
    active_backend() == MuxBackendKind::Native
}

/// True when the active multiplexer backend can operate on this host.
///
/// The native backend requires no external binaries on Unix; the legacy `tmux`
/// backend delegates to [`crate::tmux::is_tmux_available`].
pub fn is_available() -> bool {
    match active_backend() {
        MuxBackendKind::Native => cfg!(unix),
        MuxBackendKind::Tmux => crate::tmux::is_tmux_available(),
    }
}

/// Install the VT engine preference loaded from user config (`[mux] vt_engine`).
pub fn set_configured_vt_engine(mode: VtEngineMode) {
    if let Ok(mut guard) = CONFIGURED_VT_ENGINE.write() {
        *guard = Some(mode);
    }
}

/// Resolve the active VT engine mode (`GATO_VT_BACKEND` env > config > `Auto`).
pub fn active_vt_engine() -> VtEngineMode {
    let configured = CONFIGURED_VT_ENGINE
        .read()
        .ok()
        .and_then(|g| *g)
        .unwrap_or(VtEngineMode::Auto);
    let configured_str = match configured {
        VtEngineMode::Auto => "auto",
        VtEngineMode::Ghostty => "ghostty",
        VtEngineMode::Vt100 => "vt100",
    };
    VtEngineMode::from_env_or_str(Some(configured_str))
}

/// Install the detach key preference loaded from user config (`[mux] detach_key`).
pub fn set_configured_detach_key(key: String) {
    if let Ok(mut guard) = CONFIGURED_DETACH_KEY.write() {
        *guard = Some(key);
    }
}

/// Install the scrollback depth loaded from user config (`[mux] scrollback_lines`).
pub fn set_configured_scrollback_lines(lines: usize) {
    CONFIGURED_SCROLLBACK_LINES.store(lines.max(MIN_SCROLLBACK_LINES), Ordering::Release);
}

/// Configured scrollback depth in lines for newly spawned native mux panes.
pub fn configured_scrollback_lines() -> usize {
    CONFIGURED_SCROLLBACK_LINES
        .load(Ordering::Acquire)
        .max(MIN_SCROLLBACK_LINES)
}

/// Raw configured detach key identifier (`"ctrl-b"`, `"ctrl-a"`, or `"ctrl-backslash"`).
pub fn configured_detach_key() -> String {
    if let Ok(raw) = std::env::var(GATO_MUX_DETACH_KEY_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_ascii_lowercase();
        }
    }
    if let Ok(guard) = CONFIGURED_DETACH_KEY.read() {
        if let Some(ref key) = *guard {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                return trimmed.to_ascii_lowercase();
            }
        }
    }
    "ctrl-b".to_string()
}

/// Human-readable detach keybinding hint for UI banners and dialogs
/// (e.g. `"Ctrl+b d"`, `"Ctrl+a d"`, or `"Ctrl+\\"`).
pub fn detach_key_display() -> String {
    attach::DetachKey::parse(&configured_detach_key())
        .display_label()
        .to_string()
}

/// Short prefix label matching [`crate::tmux::tmux_prefix_display`] (e.g. `"Ctrl+b"`).
pub fn detach_prefix_display() -> &'static str {
    attach::DetachKey::parse(&configured_detach_key()).prefix_label()
}

/// Resolve the Unix domain socket path for `gato __muxd`.
///
/// Precedence:
/// 1. `GATO_MUX_SOCKET` environment override (e2e/custom isolation)
/// 2. Under `#[cfg(test)]`: per-PID `/tmp/gato-test-mux-<pid>.sock` so unit
///    tests never collide with a live user daemon
/// 3. `<app_dir>/mux.sock`, falling back to `/tmp/gato[-dev]-mux-<euid>.sock`
///    when the app-dir path exceeds macOS's `sun_path` budget
pub fn socket_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os(GATO_MUX_SOCKET_ENV) {
        if !explicit.is_empty() {
            return PathBuf::from(explicit);
        }
    }

    #[cfg(test)]
    {
        PathBuf::from(format!("/tmp/gato-test-mux-{}.sock", std::process::id()))
    }

    #[cfg(not(test))]
    {
        if let Ok(app_dir) = crate::session::get_app_dir() {
            let candidate = app_dir.join("mux.sock");
            if candidate.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
                return candidate;
            }
        }
        fallback_tmp_socket_path()
    }
}

#[cfg(not(test))]
fn fallback_tmp_socket_path() -> PathBuf {
    let prefix = if cfg!(debug_assertions) {
        "gato-dev-mux"
    } else {
        "gato-mux"
    };
    #[cfg(unix)]
    let uid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let uid = 0u32;
    PathBuf::from(format!("/tmp/{prefix}-{uid}.sock"))
}

/// Compute the daemon singleton lockfile path for a given socket path.
pub fn lock_path_for(socket: &Path) -> PathBuf {
    let mut os = socket.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Compute the daemon PID file path for a given socket path.
pub fn pid_path_for(socket: &Path) -> PathBuf {
    let mut os = socket.as_os_str().to_os_string();
    os.push(".pid");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_kind_parse_handles_aliases() {
        assert_eq!(
            MuxBackendKind::parse("native"),
            Some(MuxBackendKind::Native)
        );
        assert_eq!(
            MuxBackendKind::parse("NATIVE"),
            Some(MuxBackendKind::Native)
        );
        assert_eq!(MuxBackendKind::parse("tmux"), Some(MuxBackendKind::Tmux));
        assert_eq!(MuxBackendKind::parse("invalid"), None);
    }

    #[test]
    fn lock_and_pid_paths_derive_from_socket() {
        let sock = Path::new("/tmp/gato-test.sock");
        assert_eq!(
            lock_path_for(sock),
            PathBuf::from("/tmp/gato-test.sock.lock")
        );
        assert_eq!(pid_path_for(sock), PathBuf::from("/tmp/gato-test.sock.pid"));
    }

    #[test]
    fn test_socket_path_stays_within_macos_sun_path_budget() {
        let path = socket_path();
        assert!(
            path.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES,
            "socket path too long: {}",
            path.display()
        );
    }

    #[test]
    fn scrollback_lines_config_clamps_minimum_and_updates() {
        let prev = configured_scrollback_lines();
        set_configured_scrollback_lines(10);
        assert_eq!(configured_scrollback_lines(), MIN_SCROLLBACK_LINES);
        set_configured_scrollback_lines(4096);
        assert_eq!(configured_scrollback_lines(), 4096);
        set_configured_scrollback_lines(prev);
    }

    #[test]
    fn unit_test_default_backend_is_tmux_unless_overridden() {
        if std::env::var(GATO_MUX_ENV).is_err()
            && CONFIGURED_BACKEND.read().ok().and_then(|g| *g).is_none()
        {
            assert_eq!(active_backend(), MuxBackendKind::Tmux);
            assert!(!is_native());
        }
    }

    #[test]
    #[serial_test::serial]
    fn detach_display_helpers_match_detach_key_from_str_for_all_aliases() {
        let prev_env = std::env::var_os(GATO_MUX_DETACH_KEY_ENV);
        let prev_cfg = CONFIGURED_DETACH_KEY.read().ok().and_then(|g| g.clone());
        unsafe {
            std::env::remove_var(GATO_MUX_DETACH_KEY_ENV);
        }

        let aliases = [
            "ctrl-b",
            "ctrl+b",
            "c-b",
            "ctrl+b d",
            "ctrl-b d",
            "ctrl-a",
            "ctrl+a",
            "c-a",
            "ctrl+a d",
            "ctrl-a d",
            "ctrl-backslash",
            "ctrl+\\",
            "ctrl-\\",
            "c-\\",
            "backslash",
        ];
        for raw in aliases {
            set_configured_detach_key(raw.to_string());
            let parsed: attach::DetachKey = raw.parse().expect("valid detach key alias");
            assert_eq!(
                detach_key_display(),
                parsed.display_label(),
                "display mismatch for '{raw}'"
            );
            assert_eq!(
                detach_prefix_display(),
                parsed.prefix_label(),
                "prefix mismatch for '{raw}'"
            );
        }

        if let Ok(mut guard) = CONFIGURED_DETACH_KEY.write() {
            *guard = prev_cfg;
        }
        if let Some(val) = prev_env {
            unsafe {
                std::env::set_var(GATO_MUX_DETACH_KEY_ENV, val);
            }
        }
    }
}
