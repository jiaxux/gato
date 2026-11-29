//! Cross-platform filesystem watcher (FSEvents on macOS, inotify on Linux)
//! monitoring shared Gato config, session stores, chat logs, and agent hook
//! sidecars, emitting debounced Tauri events to the frontend.
//!
//! Blocks cleanly on `rx.recv()` while idle (zero periodic wakeups), ignores
//! `EventKind::Access(_)` and muxd/log/lock sidecars, caps continuous debounce
//! delay at 500ms, and loads `config.toml` at most once per config reload.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::config_reader;
use crate::models::ThemePalette;
use crate::pty_pool::SharedPtyPool;

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(120);
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Serialize)]
pub struct SessionsChangedEvent {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatChangedEvent {
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigChangedEvent {
    pub theme: ThemePalette,
    pub default_profile: String,
}

/// Keeps the OS file watcher alive for the lifetime of the Tauri application,
/// dropping the inner watcher on `Drop` so the background thread exits cleanly.
pub struct WatcherGuard {
    watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.watcher.lock() {
            *slot = None;
        }
    }
}

/// Tracks both the raw and canonicalized path of a watched directory so macOS
/// FSEvents paths (e.g. `/private/tmp/aoe-hooks-<euid>` for `/tmp/...`, or
/// symlinked `~/.config/gato/themes`) always match `classify_event`.
#[derive(Debug, Clone)]
struct WatchedDir {
    raw: PathBuf,
    canonical: Option<PathBuf>,
}

impl WatchedDir {
    fn new(raw: PathBuf) -> Self {
        let canonical = resolve_canonical_dir(&raw);
        Self { raw, canonical }
    }

    #[cfg(test)]
    fn with_canonical(raw: PathBuf, canonical: Option<PathBuf>) -> Self {
        Self { raw, canonical }
    }

    fn refresh_canonical(&mut self) {
        self.canonical = resolve_canonical_dir(&self.raw);
    }

    fn matches(&self, path: &Path) -> bool {
        path.starts_with(&self.raw)
            || self
                .canonical
                .as_deref()
                .is_some_and(|canon| path.starts_with(canon))
    }
}

/// Canonicalize `dir` if it exists, or canonicalize its parent and join the
/// leaf component so `/tmp/aoe-hooks-<euid>` resolves to `/private/tmp/...`
/// on macOS even before the directory is created.
fn resolve_canonical_dir(dir: &Path) -> Option<PathBuf> {
    if let Ok(canon) = dir.canonicalize() {
        return Some(canon);
    }
    let parent = dir.parent()?;
    let name = dir.file_name()?;
    let canon_parent = parent.canonicalize().ok()?;
    Some(canon_parent.join(name))
}

fn hooks_dir_path() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let euid = unsafe { libc::geteuid() };
        Some(PathBuf::from(format!("/tmp/aoe-hooks-{euid}")))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[derive(Default)]
struct DirtyFlags {
    sessions_reason: Option<&'static str>,
    chat_profile: Option<Option<String>>,
    config: bool,
    first_event: Option<Instant>,
    last_event: Option<Instant>,
}

impl DirtyFlags {
    fn is_dirty(&self) -> bool {
        self.sessions_reason.is_some() || self.chat_profile.is_some() || self.config
    }

    fn mark_time(&mut self, now: Instant) {
        if self.first_event.is_none() {
            self.first_event = Some(now);
        }
        self.last_event = Some(now);
    }

    fn time_until_flush(&self) -> Option<Duration> {
        if !self.is_dirty() {
            return None;
        }
        let last = self.last_event?;
        let first = self.first_event.unwrap_or(last);
        let since_last = DEBOUNCE_WINDOW.saturating_sub(last.elapsed());
        let since_first = MAX_DEBOUNCE_WAIT.saturating_sub(first.elapsed());
        Some(since_last.min(since_first))
    }

    fn clear(&mut self) {
        self.sessions_reason = None;
        self.chat_profile = None;
        self.config = false;
        self.first_event = None;
        self.last_event = None;
    }
}

fn is_ignored_sidecar(file_name: &str) -> bool {
    file_name.ends_with(".lock")
        || file_name.ends_with(".lock.start")
        || file_name.ends_with(".tmp")
        || file_name.ends_with(".vt")
        || file_name.ends_with("-wal")
        || file_name.ends_with("-shm")
        || file_name == crate::session_snapshots::DESKTOP_STATE_DIR
        || file_name.starts_with("debug.log")
        || file_name.starts_with("mux.sock")
        || file_name.starts_with("muxd.log")
}

fn is_desktop_state_path(path: &Path) -> bool {
    path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s == crate::session_snapshots::DESKTOP_STATE_DIR)
    })
}

fn classify_event(
    themes_dir: &WatchedDir,
    hooks_dir: Option<&WatchedDir>,
    event: &Event,
    dirty: &mut DirtyFlags,
) {
    // Ignore read/open access notifications completely.
    if matches!(event.kind, EventKind::Access(_)) {
        return;
    }

    let now = Instant::now();
    for path in &event.paths {
        if is_desktop_state_path(path) {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        if is_ignored_sidecar(file_name) {
            continue;
        }

        if let Some(hdir) = hooks_dir {
            if hdir.matches(path) {
                dirty.sessions_reason = Some("hooks");
                dirty.mark_time(now);
                continue;
            }
        }

        if file_name == "chat.jsonl" || file_name == "chat_cursors.json" {
            let profile = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(str::to_string);
            dirty.chat_profile = Some(profile);
            // Chat badges also show on sidebar session cards.
            if dirty.sessions_reason.is_none() {
                dirty.sessions_reason = Some("chat");
            }
            dirty.mark_time(now);
        } else if file_name == "sessions.json"
            || file_name == "groups.json"
            || file_name == "workspace-ordering.json"
        {
            dirty.sessions_reason = Some("sessions");
            dirty.mark_time(now);
        } else if file_name == "config.toml"
            || file_name == "init.lua"
            || (themes_dir.matches(path) && file_name.ends_with(".toml"))
        {
            dirty.config = true;
            dirty.mark_time(now);
        } else if file_name == "state.toml" {
            // `state.toml` tracks UI collapse/recent SSH state — never force a full theme reload.
            if dirty.sessions_reason.is_none() {
                dirty.sessions_reason = Some("state");
            }
            dirty.mark_time(now);
        }
    }
}

fn try_watch_dir(
    watcher: &mut RecommendedWatcher,
    dir: &Path,
    mode: RecursiveMode,
    label: &str,
) -> bool {
    if !dir.exists() {
        return false;
    }
    match watcher.watch(dir, mode) {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!(path = %dir.display(), error = %e, "Failed to watch {label}");
            false
        }
    }
}

/// Start watching `<app_dir>`, `<app_dir>/profiles/`, `<app_dir>/themes/`, and
/// `/tmp/aoe-hooks-<euid>/`. Dynamically attaches late-created `profiles/`,
/// `themes/`, and `hooks_dir` watches if they did not yet exist at startup.
pub fn start_watcher(
    app_handle: AppHandle,
    app_dir: PathBuf,
    pty_pool: SharedPtyPool,
) -> WatcherGuard {
    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();

    let mut watcher = match notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    }) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "Failed to create filesystem watcher");
            return WatcherGuard {
                watcher: Arc::new(Mutex::new(None)),
            };
        }
    };

    if app_dir.exists() {
        if let Err(e) = watcher.watch(&app_dir, RecursiveMode::NonRecursive) {
            tracing::warn!(path = %app_dir.display(), error = %e, "Failed to watch app_dir");
        }
    }

    let profiles_dir = app_dir.join("profiles");
    let mut profiles_watched = try_watch_dir(
        &mut watcher,
        &profiles_dir,
        RecursiveMode::Recursive,
        "profiles_dir",
    );

    let mut themes_dir = WatchedDir::new(app_dir.join("themes"));
    let mut themes_watched = try_watch_dir(
        &mut watcher,
        &themes_dir.raw,
        RecursiveMode::NonRecursive,
        "themes_dir",
    );

    let mut hooks_dir = hooks_dir_path().map(WatchedDir::new);
    let mut hooks_watched = hooks_dir.as_ref().is_some_and(|hdir| {
        try_watch_dir(
            &mut watcher,
            &hdir.raw,
            RecursiveMode::Recursive,
            "hooks_dir",
        )
    });

    let shared_watcher = Arc::new(Mutex::new(Some(watcher)));
    let watcher_weak = Arc::downgrade(&shared_watcher);

    let app_dir_bg = app_dir.clone();
    let _ = thread::Builder::new()
        .name("gato-fs-watcher".to_string())
        .spawn(move || {
            let mut dirty = DirtyFlags::default();
            loop {
                let recv_outcome = match dirty.time_until_flush() {
                    // Clean: block indefinitely with ZERO periodic idle wakeups.
                    None => match rx.recv() {
                        Ok(item) => Ok(item),
                        Err(_) => break,
                    },
                    // Dirty: wait only for remaining debounce/max-wait window.
                    Some(wait) if wait.is_zero() => Err(mpsc::RecvTimeoutError::Timeout),
                    Some(wait) => rx.recv_timeout(wait),
                };

                match recv_outcome {
                    Ok(Ok(event)) => {
                        // Lazily attach watches for dirs created after startup (e.g.
                        // `/tmp/aoe-hooks-<euid>` after reboot or `profiles/`/`themes/`
                        // on a fresh install).
                        if (!profiles_watched && profiles_dir.exists())
                            || (!themes_watched && themes_dir.raw.exists())
                            || (!hooks_watched
                                && hooks_dir.as_ref().is_some_and(|h| h.raw.exists()))
                        {
                            if let Some(w_arc) = watcher_weak.upgrade() {
                                if let Ok(mut guard) = w_arc.lock() {
                                    if let Some(ref mut w) = *guard {
                                        if !profiles_watched && profiles_dir.exists() {
                                            profiles_watched = try_watch_dir(
                                                w,
                                                &profiles_dir,
                                                RecursiveMode::Recursive,
                                                "profiles_dir",
                                            );
                                        }
                                        if !themes_watched && themes_dir.raw.exists() {
                                            themes_watched = try_watch_dir(
                                                w,
                                                &themes_dir.raw,
                                                RecursiveMode::NonRecursive,
                                                "themes_dir",
                                            );
                                            if themes_watched {
                                                themes_dir.refresh_canonical();
                                            }
                                        }
                                        if !hooks_watched {
                                            if let Some(ref mut hdir) = hooks_dir {
                                                if hdir.raw.exists() {
                                                    hooks_watched = try_watch_dir(
                                                        w,
                                                        &hdir.raw,
                                                        RecursiveMode::Recursive,
                                                        "hooks_dir",
                                                    );
                                                    if hooks_watched {
                                                        hdir.refresh_canonical();
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        classify_event(&themes_dir, hooks_dir.as_ref(), &event, &mut dirty);
                    }
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "Watcher event error");
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }

                if let Some(rem) = dirty.time_until_flush() {
                    if rem.is_zero() {
                        if let Some(reason) = dirty.sessions_reason {
                            let _ = app_handle.emit(
                                "gato:sessions-changed",
                                SessionsChangedEvent {
                                    reason: reason.to_string(),
                                },
                            );
                        }
                        if let Some(profile) = dirty.chat_profile.take() {
                            let _ =
                                app_handle.emit("gato:chat-changed", ChatChangedEvent { profile });
                        }
                        if dirty.config {
                            pty_pool.invalidate_caches();
                            let snap = config_reader::load_config_snapshot(&app_dir_bg);
                            let theme =
                                config_reader::load_active_theme_from_snapshot(&app_dir_bg, &snap);
                            let _ = app_handle.emit(
                                "gato:config-changed",
                                ConfigChangedEvent {
                                    theme,
                                    default_profile: snap.default_profile,
                                },
                            );
                        }
                        dirty.clear();
                    }
                }
            }
        });

    WatcherGuard {
        watcher: shared_watcher,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, ModifyKind};

    #[test]
    fn ignores_access_events_mux_sidecars_and_state_toml_config_reload() {
        let themes_dir = WatchedDir::with_canonical(
            PathBuf::from("/tmp/gato/themes"),
            Some(PathBuf::from("/private/tmp/gato/themes")),
        );
        let hooks_dir = WatchedDir::with_canonical(
            PathBuf::from("/tmp/aoe-hooks-501"),
            Some(PathBuf::from("/private/tmp/aoe-hooks-501")),
        );

        // Sidecars ignored.
        assert!(is_ignored_sidecar("mux.sock"));
        assert!(is_ignored_sidecar("mux.sock.lock"));
        assert!(is_ignored_sidecar("mux.sock.lock.start"));
        assert!(is_ignored_sidecar("muxd.log"));
        assert!(!is_ignored_sidecar("config.toml"));

        let mut dirty = DirtyFlags::default();

        // Access events are ignored completely.
        let access_ev = Event {
            kind: EventKind::Access(AccessKind::Any),
            paths: vec![PathBuf::from("/tmp/gato/config.toml")],
            attrs: Default::default(),
        };
        classify_event(&themes_dir, Some(&hooks_dir), &access_ev, &mut dirty);
        assert!(!dirty.is_dirty());

        // Non-.toml files under themes/ are ignored.
        let readme_ev = Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths: vec![themes_dir.raw.join("README.md")],
            attrs: Default::default(),
        };
        classify_event(&themes_dir, Some(&hooks_dir), &readme_ev, &mut dirty);
        assert!(!dirty.is_dirty());

        // state.toml marks sessions dirty ("state"), NOT config!
        let state_ev = Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths: vec![PathBuf::from("/tmp/gato/state.toml")],
            attrs: Default::default(),
        };
        classify_event(&themes_dir, Some(&hooks_dir), &state_ev, &mut dirty);
        assert!(!dirty.config);
        assert_eq!(dirty.sessions_reason, Some("state"));

        // config.toml marks config dirty.
        let cfg_ev = Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths: vec![PathBuf::from("/tmp/gato/config.toml")],
            attrs: Default::default(),
        };
        classify_event(&themes_dir, Some(&hooks_dir), &cfg_ev, &mut dirty);
        assert!(dirty.config);
    }

    #[test]
    fn matches_macos_canonical_private_tmp_hooks_and_symlinked_themes() {
        let themes_dir = WatchedDir::with_canonical(
            PathBuf::from("/Users/dev/.config/gato/themes"),
            Some(PathBuf::from("/Users/dev/dotfiles/gato/themes")),
        );
        let hooks_dir = WatchedDir::with_canonical(
            PathBuf::from("/tmp/aoe-hooks-501"),
            Some(PathBuf::from("/private/tmp/aoe-hooks-501")),
        );

        let mut dirty = DirtyFlags::default();

        // FSEvents delivers `/private/tmp/aoe-hooks-501/...` on macOS.
        let hook_ev = Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths: vec![PathBuf::from("/private/tmp/aoe-hooks-501/abc12345/status")],
            attrs: Default::default(),
        };
        classify_event(&themes_dir, Some(&hooks_dir), &hook_ev, &mut dirty);
        assert_eq!(dirty.sessions_reason, Some("hooks"));
        assert!(!dirty.config);

        // Symlinked custom theme `.toml` delivered via canonical target path.
        let theme_ev = Event {
            kind: EventKind::Modify(ModifyKind::Any),
            paths: vec![PathBuf::from("/Users/dev/dotfiles/gato/themes/nord.toml")],
            attrs: Default::default(),
        };
        classify_event(&themes_dir, Some(&hooks_dir), &theme_ev, &mut dirty);
        assert!(dirty.config);
    }

    #[test]
    fn ignores_desktop_state_snapshots_completely() {
        let themes_dir = WatchedDir::with_canonical(
            PathBuf::from("/tmp/gato/themes"),
            Some(PathBuf::from("/private/tmp/gato/themes")),
        );
        let hooks_dir = WatchedDir::with_canonical(
            PathBuf::from("/tmp/aoe-hooks-501"),
            Some(PathBuf::from("/private/tmp/aoe-hooks-501")),
        );
        let mut dirty = DirtyFlags::default();

        let snap_events = [
            PathBuf::from("/tmp/gato/desktop-state"),
            PathBuf::from("/tmp/gato/desktop-state/snapshots"),
            PathBuf::from("/tmp/gato/desktop-state/snapshots/sess1234-agent.vt"),
            PathBuf::from("/tmp/gato/desktop-state/snapshots/.sess1234-agent.vt.123.1.tmp"),
            PathBuf::from("/tmp/gato/desktop-state/sessions.json"),
        ];

        for path in snap_events {
            let ev = Event {
                kind: EventKind::Modify(ModifyKind::Any),
                paths: vec![path],
                attrs: Default::default(),
            };
            classify_event(&themes_dir, Some(&hooks_dir), &ev, &mut dirty);
            assert!(
                !dirty.is_dirty(),
                "desktop-state writes must never mark watcher dirty"
            );
        }
    }
}
