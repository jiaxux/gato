//! Zero-lag cross-platform 3-backend terminal engine (`NativeMux` + `Tmux` + `DirectPty`).
//!
//! Supported backends (auto-selected cleanly per session):
//! 1. **`NativeMux` (`gato __muxd`)**: Connects directly over `<app_dir>/mux.sock`
//!    using Gato's `feat/ghostty-mux` binary framing (`FRAME_CONTROL` / `FRAME_RAW`).
//!    Zero `tmux`, zero `portable-pty` double-PTY overhead, instant `Snapshot`
//!    rehydration, full sharing with terminal `gato` and `gato serve`.
//! 2. **`Tmux` (Legacy)**: Attaches via `portable-pty` + `tmux [-L/-S] attach-session`
//!    for 100% dual-instance compatibility with any live tmux-backed Gato session.
//! 3. **`DirectPty` (Zero-tmux standalone)**: Spawns Lazygit, paired shells, SSH,
//!    and local agents directly in native `portable-pty` when `tmux` and `muxd`
//!    are absent or `GATO_DESKTOP_MUX=direct` is selected.
//!
//! Concurrency & performance invariants:
//! - Per-PTY writer/resize mutexes are decoupled from `PoolState` so `pty_write`
//!   and `pty_resize` never hold the global pool lock across blocking I/O.
//! - PTY output is coalesced into 6ms / 64 KiB batches (flushing immediately when
//!   idle > 16ms for 0ms interactive keystroke latency) and skips base64 encoding
//!   entirely when no channel is attached.
//! - `DirectPty`-owned processes live in a dedicated map immune to the 8-slot
//!   attach-client LRU eviction — switching tabs never kills user processes.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use tauri::ipc::Channel;
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc as tokio_mpsc, oneshot as tokio_oneshot};

use crate::config_reader;
use crate::env_path;
use crate::models::{GatoConfigSnapshot, MuxBackendKind, PtyAttachResult, PtyEvent, PtyPaneKind};
use crate::mux_native;
use crate::session_snapshots;

pub const MAX_WARM_PTYS: usize = 8;
const REPLAY_RING_CAP: usize = 96 * 1024;
const COALESCE_WINDOW: Duration = Duration::from_millis(6);
const COALESCE_MAX_BYTES: usize = 64 * 1024;
const INTERACTIVE_IDLE_THRESHOLD: Duration = Duration::from_millis(16);
const CONFIG_CACHE_TTL: Duration = Duration::from_secs(5);
const MUX_META_CACHE_TTL: Duration = Duration::from_millis(500);
const TMUX_SOCKET_CACHE_TTL: Duration = Duration::from_secs(30);
const TMUX_LIST_CACHE_TTL: Duration = Duration::from_millis(1500);

pub const DESKTOP_MUX_ENV: &str = "GATO_DESKTOP_MUX";
pub const TMUX_SOCKET_ENV: &str = "AOE_TMUX_SOCKET";
pub const DEFAULT_ISOLATED_SOCKET_NAME: &str = "aoe";
pub const SESSION_PREFIX: &str = "aoe_";
pub const TERMINAL_PREFIX: &str = "aoe_term_";
pub const CONTAINER_TERMINAL_PREFIX: &str = "aoe_cterm_";
pub const TOOL_PREFIX: &str = "aoe_tool_";

/// High-level backend preference resolved from env + `[mux] backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxPreference {
    Auto,
    Native,
    Tmux,
    Direct,
}

impl MuxPreference {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "native" | "ghostty" | "muxd" | "pty" => Some(Self::Native),
            "tmux" => Some(Self::Tmux),
            "direct" => Some(Self::Direct),
            _ => None,
        }
    }
}

/// Pure preference resolution (`GATO_DESKTOP_MUX` > `GATO_MUX` > `[mux] backend` > `Auto`).
pub fn resolve_mux_preference_with(
    desktop_env: Option<&str>,
    gato_mux_env: Option<&str>,
    config_backend: Option<&str>,
) -> MuxPreference {
    if let Some(pref) = desktop_env.and_then(MuxPreference::parse) {
        return pref;
    }
    if let Some(pref) = gato_mux_env.and_then(MuxPreference::parse) {
        return pref;
    }
    if let Some(pref) = config_backend.and_then(MuxPreference::parse) {
        return pref;
    }
    MuxPreference::Auto
}

pub fn resolve_mux_preference(cfg: &GatoConfigSnapshot) -> MuxPreference {
    let desktop_env = std::env::var(DESKTOP_MUX_ENV).ok();
    let gato_mux_env = std::env::var(mux_native::GATO_MUX_ENV).ok();
    resolve_mux_preference_with(
        desktop_env.as_deref(),
        gato_mux_env.as_deref(),
        cfg.mux_backend.as_deref(),
    )
}

/// Resolve the absolute executable path to `tmux`, searching both current `PATH`
/// and standard macOS/Linux user & Homebrew directories so LaunchServices GUI
/// bundles (`PATH=/usr/bin:/bin:/usr/sbin:/sbin`) still locate `/opt/homebrew/bin/tmux`.
/// Avoids permanently caching `None` before the async login-shell PATH probe completes.
pub fn resolve_tmux_binary() -> Option<PathBuf> {
    static TMUX_BIN: RwLock<Option<Option<PathBuf>>> = RwLock::new(None);
    if let Ok(guard) = TMUX_BIN.read() {
        if let Some(ref cached) = *guard {
            if cached.is_some() || env_path::is_login_shell_probe_complete() {
                return cached.clone();
            }
        }
    }
    let resolved = env_path::resolve_binary("tmux");
    if resolved.is_some() || env_path::is_login_shell_probe_complete() {
        if let Ok(mut guard) = TMUX_BIN.write() {
            *guard = Some(resolved.clone());
        }
    }
    resolved
}

/// Controls whether [`PtyPool::attach_with_mode`] only attaches already-live
/// backend panes (fast path before `ensure_session` HTTP) or falls back to dead
/// `remain-on-exit` panes / standalone `DirectPty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachMode {
    LiveOnly,
    Full,
}

/// Cached once-per-process check for whether `tmux` exists on this machine.
pub fn tmux_available() -> bool {
    resolve_tmux_binary().is_some()
}

/// Status summary surfaced during `bootstrap()`.
#[derive(Debug, Clone)]
pub struct MuxStatusSnapshot {
    pub mux_backend: String,
    pub mux_socket: Option<String>,
    pub mux_vt_engine: Option<String>,
    pub mux_daemon_running: bool,
    pub tmux_available: bool,
    pub tmux_socket: Option<String>,
}

/// Complete parameters passed to [`PtyPool::attach`].
#[derive(Debug, Clone)]
pub struct AttachRequest {
    pub session_id: String,
    pub title: String,
    pub working_dir: String,
    pub pane_kind: PtyPaneKind,
    /// Terminal tab index (0 = primary shell, 1..N = additional shell tabs).
    pub terminal_index: u32,
    pub cols: u16,
    pub rows: u16,
    pub tool: Option<String>,
    pub yolo_mode: bool,
    pub ssh_host: Option<String>,
    pub ssh_remote_tmux: bool,
    pub profile: Option<String>,
    /// Pre-built remote command for synced remote-machine sessions (executed via
    /// `ssh -t ... -- <dest> <remote_attach_cmd>` in direct PTY mode).
    pub remote_attach_cmd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxSocket {
    Path(PathBuf),
    Name(String),
    Default,
}

impl TmuxSocket {
    pub fn display_label(&self) -> String {
        match self {
            Self::Path(p) => format!("-S {}", p.display()),
            Self::Name(n) => format!("-L {n}"),
            Self::Default => "default".to_string(),
        }
    }

    pub fn apply_to_command(&self, cmd: &mut Command) {
        match self {
            Self::Path(p) => {
                cmd.arg("-S").arg(p);
            }
            Self::Name(n) => {
                cmd.arg("-L").arg(n);
            }
            Self::Default => {}
        }
    }

    pub fn apply_to_pty_command(&self, cmd: &mut CommandBuilder) {
        match self {
            Self::Path(p) => {
                cmd.arg("-S");
                cmd.arg(p.to_string_lossy().as_ref());
            }
            Self::Name(n) => {
                cmd.arg("-L");
                cmd.arg(n);
            }
            Self::Default => {}
        }
    }
}

/// Pure tmux socket selection matching `src/tmux/mod.rs::resolve_release_socket`.
pub fn resolve_socket_choice(
    env_override: Option<&str>,
    configured_socket_name: Option<&str>,
    default_has_live_aoe_sessions: bool,
) -> TmuxSocket {
    if let Some(path) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return TmuxSocket::Path(PathBuf::from(path));
    }
    if let Some(trimmed) = configured_socket_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if trimmed.eq_ignore_ascii_case("default") {
            return TmuxSocket::Default;
        }
        if !trimmed.contains('/') && !trimmed.contains('\\') {
            return TmuxSocket::Name(trimmed.to_string());
        }
        return TmuxSocket::Default;
    }
    if default_has_live_aoe_sessions {
        TmuxSocket::Default
    } else {
        TmuxSocket::Name(DEFAULT_ISOLATED_SOCKET_NAME.to_string())
    }
}

/// When neither `AOE_TMUX_SOCKET` nor `[tmux] socket_name` is explicitly set,
/// return the alternate standard Gato tmux socket (`default` <-> `-L aoe`) so
/// attaching never misses a live session hosted on the other standard server.
pub fn alternate_standard_socket(
    primary: &TmuxSocket,
    has_explicit_override: bool,
) -> Option<TmuxSocket> {
    if has_explicit_override {
        return None;
    }
    match primary {
        TmuxSocket::Default => Some(TmuxSocket::Name(DEFAULT_ISOLATED_SOCKET_NAME.to_string())),
        TmuxSocket::Name(name) if name == DEFAULT_ISOLATED_SOCKET_NAME => Some(TmuxSocket::Default),
        _ => None,
    }
}

/// Probe tmux's default socket (with `TMUX` unset) for any live `aoe_*` session.
fn default_socket_has_aoe_sessions() -> bool {
    let Some(tmux_bin) = resolve_tmux_binary() else {
        return false;
    };
    let Ok(output) = Command::new(&tmux_bin)
        .env_remove("TMUX")
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.lines().any(|l| l.starts_with(SESSION_PREFIX))
}

/// Resolve the active tmux socket using an already-loaded config snapshot.
pub fn resolve_tmux_socket_from_config(cfg: &GatoConfigSnapshot) -> TmuxSocket {
    let env_val = std::env::var(TMUX_SOCKET_ENV).ok();
    let probe_default = env_val.as_deref().map(str::trim).is_none_or(str::is_empty)
        && cfg.tmux_socket_name.is_none();
    let has_legacy = if probe_default {
        default_socket_has_aoe_sessions()
    } else {
        false
    };
    resolve_socket_choice(
        env_val.as_deref(),
        cfg.tmux_socket_name.as_deref(),
        has_legacy,
    )
}

/// Resolve the active tmux socket for this host & config.
pub fn resolve_tmux_socket(app_dir: &Path) -> TmuxSocket {
    let cfg = config_reader::load_config_snapshot(app_dir);
    resolve_tmux_socket_from_config(&cfg)
}

/// Short 8-char ID suffix used at the end of Gato mux/tmux session names.
pub fn id_suffix(session_id: &str) -> String {
    let short: String = session_id.chars().take(8).collect();
    format!("_{short}")
}

/// Short ID suffix with optional `_t<index>` tail for additional paired terminals
/// (matching `src/tmux/terminal_session.rs::PairedTerminal::name_suffix`).
pub fn id_suffix_indexed(session_id: &str, terminal_index: u32) -> String {
    let base = id_suffix(session_id);
    if terminal_index == 0 {
        base
    } else {
        format!("{base}_t{terminal_index}")
    }
}

/// Sanitize a session title into mux/tmux-safe characters (max 20 chars),
/// matching `src/tmux/session.rs::sanitize_session_name`.
pub fn sanitize_session_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(20)
        .collect();
    if cleaned.is_empty() {
        "session".to_string()
    } else {
        cleaned
    }
}

/// Match a live mux/tmux session name against a Gato session ID and pane kind
/// (index 0 for terminals).
pub fn match_live_tmux_session<'a>(
    live_names: impl IntoIterator<Item = &'a str>,
    session_id: &str,
    pane_kind: PtyPaneKind,
) -> Option<String> {
    match_live_tmux_session_indexed(live_names, session_id, pane_kind, 0)
}

/// Match a live mux/tmux session name against a Gato session ID, pane kind, and
/// `terminal_index` (`_{id8}` for index 0, `_{id8}_t{index}` for index >= 1).
pub fn match_live_tmux_session_indexed<'a>(
    live_names: impl IntoIterator<Item = &'a str>,
    session_id: &str,
    pane_kind: PtyPaneKind,
    terminal_index: u32,
) -> Option<String> {
    let suffix = match pane_kind {
        PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal => {
            id_suffix_indexed(session_id, terminal_index)
        }
        PtyPaneKind::Agent | PtyPaneKind::Lazygit => id_suffix(session_id),
    };
    for name in live_names {
        let matched = match pane_kind {
            PtyPaneKind::Agent => {
                name.starts_with(SESSION_PREFIX)
                    && !name.starts_with(TERMINAL_PREFIX)
                    && !name.starts_with(CONTAINER_TERMINAL_PREFIX)
                    && !name.starts_with(TOOL_PREFIX)
                    && name.ends_with(&suffix)
            }
            PtyPaneKind::Terminal => name.starts_with(TERMINAL_PREFIX) && name.ends_with(&suffix),
            PtyPaneKind::ContainerTerminal => {
                name.starts_with(CONTAINER_TERMINAL_PREFIX) && name.ends_with(&suffix)
            }
            PtyPaneKind::Lazygit => {
                name.starts_with(&format!("{TOOL_PREFIX}lazygit_")) && name.ends_with(&suffix)
            }
        };
        if matched {
            return Some(name.to_string());
        }
    }
    None
}

fn list_live_tmux_sessions_uncached(socket: &TmuxSocket) -> Vec<String> {
    let Some(tmux_bin) = resolve_tmux_binary() else {
        return Vec::new();
    };
    let mut cmd = Command::new(&tmux_bin);
    socket.apply_to_command(&mut cmd);
    cmd.env_remove("TMUX")
        .args(["list-sessions", "-F", "#{session_name}"]);
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn tmux_session_has_live_pane(socket: &TmuxSocket, tmux_session: &str) -> bool {
    let Some(tmux_bin) = resolve_tmux_binary() else {
        return false;
    };
    let mut cmd = Command::new(&tmux_bin);
    socket.apply_to_command(&mut cmd);
    cmd.env_remove("TMUX").args([
        "list-panes",
        "-t",
        &format!("={tmux_session}"),
        "-F",
        "#{pane_dead}",
    ]);
    let Ok(out) = cmd.output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.trim() == "0")
}

fn send_tmux_refresh_client_async(socket: TmuxSocket, tmux_session: String) {
    let Some(tmux_bin) = resolve_tmux_binary() else {
        return;
    };
    thread::spawn(move || {
        let mut cmd = Command::new(&tmux_bin);
        socket.apply_to_command(&mut cmd);
        let _ = cmd
            .env_remove("TMUX")
            .args(["refresh-client", "-t", &format!("={tmux_session}")])
            .output();
    });
}

pub fn make_pty_key(session_id: &str, pane_kind: PtyPaneKind) -> String {
    make_pty_key_indexed(session_id, pane_kind, 0)
}

pub fn make_pty_key_indexed(
    session_id: &str,
    pane_kind: PtyPaneKind,
    terminal_index: u32,
) -> String {
    if matches!(
        pane_kind,
        PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal
    ) && terminal_index > 0
    {
        format!("{session_id}:{}:t{terminal_index}", pane_kind.as_str())
    } else {
        format!("{session_id}:{}", pane_kind.as_str())
    }
}

pub fn parse_pty_key(key: &str) -> Option<(&str, &str)> {
    let (prefix, last) = key.rsplit_once(':')?;
    if last.starts_with('t') && last.len() > 1 && last[1..].bytes().all(|b| b.is_ascii_digit()) {
        if let Some((sid, kind_part)) = prefix.rsplit_once(':') {
            if matches!(kind_part, "terminal" | "container_terminal") {
                return Some((sid, &key[sid.len() + 1..]));
            }
        }
    }
    Some((prefix, last))
}

// ============================================================================
// Ring Buffer & Output Coalescer
// ============================================================================

fn push_replay_ring(ring_ref: &Mutex<VecDeque<u8>>, chunk: &[u8]) {
    if chunk.is_empty() {
        return;
    }
    if let Ok(mut ring) = ring_ref.lock() {
        if chunk.len() >= REPLAY_RING_CAP {
            ring.clear();
            ring.extend(&chunk[chunk.len() - REPLAY_RING_CAP..]);
        } else {
            let overflow = (ring.len() + chunk.len()).saturating_sub(REPLAY_RING_CAP);
            if overflow > 0 {
                ring.drain(..overflow);
            }
            ring.extend(chunk);
        }
    }
}

fn snapshot_replay_ring(ring_ref: &Mutex<VecDeque<u8>>) -> Vec<u8> {
    let Ok(ring) = ring_ref.lock() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(ring.len());
    let (a, b) = ring.as_slices();
    out.extend_from_slice(a);
    out.extend_from_slice(b);
    out
}

enum StreamItem {
    Chunk(Vec<u8>),
    SwapChannel {
        channel: Channel<PtyEvent>,
        replay: Vec<u8>,
        ack: tokio_oneshot::Sender<()>,
    },
    Exited(String),
}

#[derive(Clone)]
enum OutputSink {
    Coalesced(tokio_mpsc::Sender<StreamItem>),
    Direct(Arc<Mutex<Option<Channel<PtyEvent>>>>),
}

impl OutputSink {
    fn new(
        rt_handle: Option<TokioHandle>,
        active_channel: Arc<Mutex<Option<Channel<PtyEvent>>>>,
    ) -> Self {
        let Some(rt) = rt_handle else {
            return Self::Direct(active_channel);
        };
        let (tx, mut rx) = tokio_mpsc::channel::<StreamItem>(128);
        let ch_ref = Arc::clone(&active_channel);

        rt.spawn(async move {
            let mut last_flush = Instant::now()
                .checked_sub(INTERACTIVE_IDLE_THRESHOLD)
                .unwrap_or_else(Instant::now);

            let flush_batch = |batch: &mut Vec<u8>, last_flush: &mut Instant| {
                if batch.is_empty() {
                    return;
                }
                // Clone the Channel handle under the lock and release immediately so
                // neither base64 encoding nor WebView IPC ever holds `active_channel`.
                let ch = ch_ref.lock().ok().and_then(|g| g.clone());
                if let Some(ch) = ch {
                    let encoded = BASE64.encode(&batch);
                    let _ = ch.send(PtyEvent::Data { data: encoded });
                }
                batch.clear();
                if batch.capacity() > COALESCE_MAX_BYTES * 2 {
                    batch.shrink_to(COALESCE_MAX_BYTES);
                }
                *last_flush = Instant::now();
            };

            let send_exit = |reason: String| {
                let ch = ch_ref.lock().ok().and_then(|g| g.clone());
                if let Some(ch) = ch {
                    let _ = ch.send(PtyEvent::Exited { reason });
                }
            };

            let apply_swap = |batch: &mut Vec<u8>,
                              last_flush: &mut Instant,
                              channel: Channel<PtyEvent>,
                              replay: Vec<u8>,
                              ack: tokio_oneshot::Sender<()>| {
                // Discard any pre-swap bytes queued for the prior channel; the
                // authoritative replay supersedes them and must arrive strictly first.
                batch.clear();
                if let Ok(mut guard) = ch_ref.lock() {
                    *guard = Some(channel.clone());
                }
                if !replay.is_empty() {
                    let encoded = BASE64.encode(&replay);
                    let _ = channel.send(PtyEvent::Data { data: encoded });
                }
                *last_flush = Instant::now();
                let _ = ack.send(());
            };

            let mut batch: Vec<u8> = Vec::with_capacity(16 * 1024);

            while let Some(item) = rx.recv().await {
                match item {
                    StreamItem::Exited(reason) => {
                        flush_batch(&mut batch, &mut last_flush);
                        send_exit(reason);
                        return;
                    }
                    StreamItem::SwapChannel {
                        channel,
                        replay,
                        ack,
                    } => {
                        apply_swap(&mut batch, &mut last_flush, channel, replay, ack);
                    }
                    StreamItem::Chunk(first) => {
                        batch.extend_from_slice(&first);

                        // Interactive zero-latency fast path: if idle >= 16ms and no
                        // follow-up chunk is already queued, flush immediately!
                        if last_flush.elapsed() >= INTERACTIVE_IDLE_THRESHOLD {
                            match rx.try_recv() {
                                Ok(StreamItem::Chunk(more)) => {
                                    batch.extend_from_slice(&more);
                                }
                                Ok(StreamItem::SwapChannel {
                                    channel,
                                    replay,
                                    ack,
                                }) => {
                                    apply_swap(&mut batch, &mut last_flush, channel, replay, ack);
                                    continue;
                                }
                                Ok(StreamItem::Exited(reason)) => {
                                    flush_batch(&mut batch, &mut last_flush);
                                    send_exit(reason);
                                    return;
                                }
                                Err(tokio_mpsc::error::TryRecvError::Empty) => {
                                    flush_batch(&mut batch, &mut last_flush);
                                    continue;
                                }
                                Err(tokio_mpsc::error::TryRecvError::Disconnected) => {
                                    flush_batch(&mut batch, &mut last_flush);
                                    return;
                                }
                            }
                        }

                        // Burst coalescing: accumulate up to 64 KiB or 6ms.
                        let deadline = tokio::time::Instant::now() + COALESCE_WINDOW;
                        while batch.len() < COALESCE_MAX_BYTES {
                            match tokio::time::timeout_at(deadline, rx.recv()).await {
                                Ok(Some(StreamItem::Chunk(more))) => {
                                    batch.extend_from_slice(&more);
                                }
                                Ok(Some(StreamItem::SwapChannel {
                                    channel,
                                    replay,
                                    ack,
                                })) => {
                                    apply_swap(&mut batch, &mut last_flush, channel, replay, ack);
                                    break;
                                }
                                Ok(Some(StreamItem::Exited(reason))) => {
                                    flush_batch(&mut batch, &mut last_flush);
                                    send_exit(reason);
                                    return;
                                }
                                Ok(None) => {
                                    flush_batch(&mut batch, &mut last_flush);
                                    return;
                                }
                                Err(_) => break,
                            }
                        }

                        flush_batch(&mut batch, &mut last_flush);
                    }
                }
            }
        });

        Self::Coalesced(tx)
    }

    /// Atomically install a new frontend channel and deliver `replay` strictly
    /// before any subsequent live PTY output chunks can be emitted.
    fn attach_channel(&self, channel: Channel<PtyEvent>, replay: Vec<u8>) {
        match self {
            Self::Coalesced(tx) => {
                let (ack_tx, ack_rx) = tokio_oneshot::channel();
                if tx
                    .blocking_send(StreamItem::SwapChannel {
                        channel,
                        replay,
                        ack: ack_tx,
                    })
                    .is_ok()
                {
                    let _ = ack_rx.blocking_recv();
                }
            }
            Self::Direct(ch) => {
                if let Ok(mut guard) = ch.lock() {
                    *guard = Some(channel.clone());
                }
                if !replay.is_empty() {
                    let _ = channel.send(PtyEvent::Data {
                        data: BASE64.encode(&replay),
                    });
                }
            }
        }
    }

    fn emit_chunk(&self, ch_ref: &Mutex<Option<Channel<PtyEvent>>>, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        // Skip allocation/base64 entirely when no frontend channel is attached.
        let has_listener = ch_ref.lock().map(|g| g.is_some()).unwrap_or(false);
        if !has_listener {
            return;
        }
        match self {
            Self::Coalesced(tx) => {
                let _ = tx.blocking_send(StreamItem::Chunk(chunk.to_vec()));
            }
            Self::Direct(ch) => {
                let target = ch.lock().ok().and_then(|g| g.clone());
                if let Some(c) = target {
                    let _ = c.send(PtyEvent::Data {
                        data: BASE64.encode(chunk),
                    });
                }
            }
        }
    }

    fn emit_exited(&self, reason: String) {
        match self {
            Self::Coalesced(tx) => {
                let _ = tx.blocking_send(StreamItem::Exited(reason));
            }
            Self::Direct(ch) => {
                let target = ch.lock().ok().and_then(|g| g.clone());
                if let Some(c) = target {
                    let _ = c.send(PtyEvent::Exited { reason });
                }
            }
        }
    }
}

// ============================================================================
// Decoupled Per-PTY Transport & Warm Pool
// ============================================================================

enum WarmTransport {
    #[cfg(unix)]
    NativeMux {
        socket_path: PathBuf,
        session_name: String,
        writer: Mutex<std::os::unix::net::UnixStream>,
    },
    Tmux {
        socket: TmuxSocket,
        session_name: String,
        master: Mutex<Box<dyn MasterPty + Send>>,
        writer: Mutex<Box<dyn Write + Send>>,
        child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    },
    DirectPty {
        master: Mutex<Box<dyn MasterPty + Send>>,
        writer: Mutex<Box<dyn Write + Send>>,
        child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    },
}

impl WarmTransport {
    fn write_bytes(&self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        match self {
            #[cfg(unix)]
            Self::NativeMux { writer, .. } => {
                let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
                mux_native::write_raw_sync(&mut *stream, data)
            }
            Self::Tmux { writer, .. } | Self::DirectPty { writer, .. } => {
                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                w.write_all(data).and_then(|_| w.flush())?;
                Ok(())
            }
        }
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let cols = cols.max(20);
        let rows = rows.max(5);
        match self {
            #[cfg(unix)]
            Self::NativeMux {
                session_name,
                writer,
                ..
            } => {
                let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
                mux_native::write_control_sync(
                    &mut *stream,
                    &mux_native::ClientReq::Resize {
                        name: session_name.clone(),
                        cols,
                        rows,
                        role: mux_native::ClientRole::Fullscreen,
                        owner: None,
                    },
                )
            }
            Self::Tmux { master, .. } | Self::DirectPty { master, .. } => {
                let m = master.lock().unwrap_or_else(|e| e.into_inner());
                m.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .context("failed to resize PTY")
            }
        }
    }

    fn trigger_warm_refresh(&self) {
        if let Self::Tmux {
            socket,
            session_name,
            ..
        } = self
        {
            send_tmux_refresh_client_async(socket.clone(), session_name.clone());
        }
    }

    /// Fetch an authoritative VT rehydration snapshot for warm `NativeMux`
    /// re-attach so fullscreen TUIs recover exact screen + alternate-screen
    /// mode even after >96 KiB of prior output.
    fn capture_native_rehydration(&self) -> Option<Vec<u8>> {
        match self {
            #[cfg(unix)]
            Self::NativeMux {
                socket_path,
                session_name,
                ..
            } => {
                let snap = mux_native::capture_vt_snapshot(socket_path, session_name).ok()?;
                Some(mux_native::build_rehydration_bytes(
                    &snap.vt_bytes,
                    snap.alternate_screen,
                ))
            }
            Self::Tmux { .. } | Self::DirectPty { .. } => None,
        }
    }

    /// Reap an exited child process when its PTY reader hits EOF so exited
    /// `DirectPty` / `Tmux` children never linger as OS zombie processes.
    fn reap_exited_child(&self) {
        let child_mutex = match self {
            Self::Tmux { child, .. } | Self::DirectPty { child, .. } => child,
            #[cfg(unix)]
            Self::NativeMux { .. } => return,
        };
        for _ in 0..20 {
            let done = {
                let mut guard = child_mutex.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut() {
                    None => true,
                    Some(c) => match c.try_wait() {
                        Ok(Some(_)) | Err(_) => {
                            *guard = None;
                            true
                        }
                        Ok(None) => false,
                    },
                }
            };
            if done {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Cleanly detach an attach client (never kills server-side `muxd` or `tmux` sessions).
    fn detach_client(&self) {
        match self {
            #[cfg(unix)]
            Self::NativeMux { writer, .. } => {
                if let Ok(mut stream) = writer.lock() {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(80)));
                    let _ = mux_native::write_control_sync(
                        &mut *stream,
                        &mux_native::ClientReq::Detach,
                    );
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            }
            Self::Tmux { child, .. } => {
                if let Some(mut c) = child.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
            Self::DirectPty { .. } => {
                // DirectPty children are owned by Desktop — never kill on passive detach!
            }
        }
    }

    /// Explicitly terminate a Desktop-owned `DirectPty` child process.
    fn terminate_direct_child(&self) {
        if let Self::DirectPty { child, .. } = self {
            if let Some(mut c) = child.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

struct WarmPty {
    key: String,
    backend: MuxBackendKind,
    session_name: String,
    transport: Arc<WarmTransport>,
    sink: OutputSink,
    active_channel: Arc<Mutex<Option<Channel<PtyEvent>>>>,
    replay_ring: Arc<Mutex<VecDeque<u8>>>,
    alive: Arc<AtomicBool>,
    suppress_snapshot_save: Arc<AtomicBool>,
}

impl WarmPty {
    fn snapshot_bytes(&self, prefer_native_rehydration: bool) -> Vec<u8> {
        if prefer_native_rehydration {
            if let Some(rehyd) = self.transport.capture_native_rehydration() {
                if !rehyd.is_empty() {
                    return rehyd;
                }
            }
        }
        snapshot_replay_ring(&self.replay_ring)
    }

    fn save_snapshot_async_if_enabled(&self, app_dir: &Path, prefer_native_rehydration: bool) {
        if self.suppress_snapshot_save.load(Ordering::Acquire) {
            return;
        }
        let Some((sid, kind)) = parse_pty_key(&self.key) else {
            return;
        };
        let bytes = self.snapshot_bytes(prefer_native_rehydration);
        if !bytes.is_empty() {
            session_snapshots::save_snapshot_async(
                app_dir.to_path_buf(),
                sid.to_string(),
                kind,
                bytes,
            );
        }
    }

    fn detach_client(self) {
        if let Ok(mut ch) = self.active_channel.lock() {
            *ch = None;
        }
        self.transport.detach_client();
    }

    fn terminate_owned(self) {
        if let Ok(mut ch) = self.active_channel.lock() {
            *ch = None;
        }
        match self.backend {
            MuxBackendKind::Direct => self.transport.terminate_direct_child(),
            MuxBackendKind::Native | MuxBackendKind::Tmux => self.transport.detach_client(),
        }
    }
}

struct PoolState {
    /// Attach clients (`NativeMux` and `Tmux`), subject to 8-slot LRU eviction.
    entries: HashMap<String, WarmPty>,
    lru: VecDeque<String>,
    /// Desktop-owned `DirectPty` processes — IMMUNE to LRU eviction!
    direct_entries: HashMap<String, WarmPty>,
}

impl PoolState {
    fn touch(&mut self, key: &str) {
        self.lru.retain(|k| k != key);
        self.lru.push_back(key.to_string());
    }

    fn evict_if_needed(&mut self, app_dir: &Path) {
        while self.entries.len() >= MAX_WARM_PTYS {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if let Some(pty) = self.entries.remove(&oldest) {
                tracing::debug!(key = %oldest, "Evicting oldest warm attach client from LRU pool");
                let app_dir_owned = app_dir.to_path_buf();
                thread::spawn(move || {
                    pty.save_snapshot_async_if_enabled(&app_dir_owned, true);
                    pty.detach_client();
                });
            }
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut WarmPty> {
        if self.entries.contains_key(key) {
            self.entries.get_mut(key)
        } else {
            self.direct_entries.get_mut(key)
        }
    }

    fn get(&self, key: &str) -> Option<&WarmPty> {
        self.entries
            .get(key)
            .or_else(|| self.direct_entries.get(key))
    }
}

type CachedMuxMeta = (Instant, PathBuf, Option<Vec<mux_native::PaneStatusMeta>>);

pub struct PtyPool {
    app_dir: PathBuf,
    state: Mutex<PoolState>,
    config_cache: Mutex<Option<(Instant, GatoConfigSnapshot)>>,
    mux_meta_cache: Mutex<Option<CachedMuxMeta>>,
    tmux_socket_cache: Mutex<Option<(Instant, TmuxSocket)>>,
    tmux_sessions_cache: Mutex<Option<(Instant, TmuxSocket, Vec<String>)>>,
}

impl PtyPool {
    pub fn new(app_dir: PathBuf) -> Self {
        Self {
            app_dir,
            state: Mutex::new(PoolState {
                entries: HashMap::new(),
                lru: VecDeque::new(),
                direct_entries: HashMap::new(),
            }),
            config_cache: Mutex::new(None),
            mux_meta_cache: Mutex::new(None),
            tmux_socket_cache: Mutex::new(None),
            tmux_sessions_cache: Mutex::new(None),
        }
    }

    /// Clear cached config, muxd metadata, and tmux probes (called when `config.toml` changes).
    pub fn invalidate_caches(&self) {
        if let Ok(mut g) = self.config_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.mux_meta_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.tmux_socket_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.tmux_sessions_cache.lock() {
            *g = None;
        }
    }

    fn load_config_cached(&self) -> GatoConfigSnapshot {
        if let Ok(guard) = self.config_cache.lock() {
            if let Some((ts, ref cfg)) = *guard {
                if ts.elapsed() < CONFIG_CACHE_TTL {
                    return cfg.clone();
                }
            }
        }
        let fresh = config_reader::load_config_snapshot(&self.app_dir);
        if let Ok(mut guard) = self.config_cache.lock() {
            *guard = Some((Instant::now(), fresh.clone()));
        }
        fresh
    }

    /// Fetch every `gato __muxd` pane's `(name, dead, exit_code)` in ONE Unix-socket
    /// round-trip (~0.14 ms), cached for 500ms so rapid session clicks & cold-boot
    /// `bootstrap()` -> `pty_attach()` share the exact same probe with zero extra RPCs.
    ///
    /// Returns `Some(panes)` when `gato __muxd` is running, or `None` when absent.
    pub fn list_native_panes_cached(
        &self,
        bypass_cache: bool,
    ) -> Option<Vec<mux_native::PaneStatusMeta>> {
        let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);
        if !bypass_cache {
            if let Ok(guard) = self.mux_meta_cache.lock() {
                if let Some((ts, ref cached_sock, ref cached)) = *guard {
                    if *cached_sock == native_sock && ts.elapsed() < MUX_META_CACHE_TTL {
                        return cached.clone();
                    }
                }
            }
        }
        let fresh = mux_native::list_pane_metadata(&native_sock).ok().flatten();
        if let Ok(mut guard) = self.mux_meta_cache.lock() {
            *guard = Some((Instant::now(), native_sock, fresh.clone()));
        }
        fresh
    }

    pub fn is_warm_alive(&self, key: &str) -> bool {
        let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
        pool.get(key)
            .is_some_and(|p| p.alive.load(Ordering::Acquire))
    }

    pub fn prefers_direct_mode(&self) -> bool {
        let cfg = self.load_config_cached();
        resolve_mux_preference(&cfg) == MuxPreference::Direct
    }

    /// Return `true` when `gato __muxd` or `tmux` already hosts a live,
    /// non-dead pane for `(session_id, pane_kind)`.
    ///
    /// Uses single-round-trip `Metadata(all)` for `muxd` (1 socket call instead of
    /// `List` + `Metadata`).
    pub fn has_live_pane(&self, session_id: &str, pane_kind: PtyPaneKind) -> bool {
        if pane_kind == PtyPaneKind::Lazygit {
            return false;
        }
        let cfg = self.load_config_cached();
        let pref = resolve_mux_preference(&cfg);
        if pref == MuxPreference::Direct {
            return false;
        }

        let check_native = || -> bool {
            #[cfg(not(unix))]
            {
                false
            }
            #[cfg(unix)]
            {
                let Some(panes) = self.list_native_panes_cached(false) else {
                    return false;
                };
                if panes.iter().any(|p| {
                    !p.dead
                        && match_live_tmux_session([p.name.as_str()], session_id, pane_kind)
                            .is_some()
                }) {
                    return true;
                }
                let Some(fresh) = self.list_native_panes_cached(true) else {
                    return false;
                };
                fresh.iter().any(|p| {
                    !p.dead
                        && match_live_tmux_session([p.name.as_str()], session_id, pane_kind)
                            .is_some()
                })
            }
        };

        let check_tmux = || -> bool {
            if !tmux_available() {
                return false;
            }
            let socket = self.resolve_tmux_socket_cached(Some(&cfg));
            let live = self.list_live_tmux_sessions_cached(&socket, false);
            if let Some(matched) =
                match_live_tmux_session(live.iter().map(String::as_str), session_id, pane_kind)
            {
                if tmux_session_has_live_pane(&socket, &matched) {
                    return true;
                }
            }
            let has_explicit_override = std::env::var(TMUX_SOCKET_ENV)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
                || cfg.tmux_socket_name.is_some();
            if let Some(alt_socket) = alternate_standard_socket(&socket, has_explicit_override) {
                let alt_live = list_live_tmux_sessions_uncached(&alt_socket);
                if let Some(matched) = match_live_tmux_session(
                    alt_live.iter().map(String::as_str),
                    session_id,
                    pane_kind,
                ) {
                    if tmux_session_has_live_pane(&alt_socket, &matched) {
                        if let Ok(mut guard) = self.tmux_socket_cache.lock() {
                            *guard = Some((Instant::now(), alt_socket.clone()));
                        }
                        if let Ok(mut guard) = self.tmux_sessions_cache.lock() {
                            *guard = Some((Instant::now(), alt_socket, alt_live));
                        }
                        return true;
                    }
                }
            }
            false
        };

        match pref {
            MuxPreference::Tmux => check_tmux() || check_native(),
            MuxPreference::Auto | MuxPreference::Native => check_native() || check_tmux(),
            MuxPreference::Direct => false,
        }
    }

    fn resolve_tmux_socket_cached(&self, cfg: Option<&GatoConfigSnapshot>) -> TmuxSocket {
        if let Ok(guard) = self.tmux_socket_cache.lock() {
            if let Some((ts, ref sock)) = *guard {
                if ts.elapsed() < TMUX_SOCKET_CACHE_TTL {
                    return sock.clone();
                }
            }
        }
        let resolved = match cfg {
            Some(c) => resolve_tmux_socket_from_config(c),
            None => resolve_tmux_socket(&self.app_dir),
        };
        if let Ok(mut guard) = self.tmux_socket_cache.lock() {
            *guard = Some((Instant::now(), resolved.clone()));
        }
        resolved
    }

    fn list_live_tmux_sessions_cached(
        &self,
        socket: &TmuxSocket,
        bypass_cache: bool,
    ) -> Vec<String> {
        if !tmux_available() {
            return Vec::new();
        }
        if !bypass_cache {
            if let Ok(guard) = self.tmux_sessions_cache.lock() {
                if let Some((ts, ref cached_sock, ref list)) = *guard {
                    if cached_sock == socket && ts.elapsed() < TMUX_LIST_CACHE_TTL {
                        return list.clone();
                    }
                }
            }
        }
        let fresh = list_live_tmux_sessions_uncached(socket);
        if let Ok(mut guard) = self.tmux_sessions_cache.lock() {
            *guard = Some((Instant::now(), socket.clone(), fresh.clone()));
        }
        fresh
    }

    pub fn active_socket_label(&self) -> String {
        if tmux_available() {
            self.resolve_tmux_socket_cached(None).display_label()
        } else {
            "direct-pty".to_string()
        }
    }

    /// Compute full multiplexer status snapshot using an already-loaded config
    /// (zero extra TOML parses in `bootstrap()`).
    pub fn mux_status_snapshot(&self, cfg: &GatoConfigSnapshot) -> MuxStatusSnapshot {
        self.mux_status_snapshot_with_known_running(cfg, None)
    }

    /// Fast-path variant for `bootstrap()` when `list_native_panes_cached()` has
    /// already probed `gato __muxd` in the same pass (zero duplicate socket connects
    /// and skips spawning `tmux list-sessions` when `gato __muxd` is active!).
    pub fn mux_status_snapshot_with_known_running(
        &self,
        cfg: &GatoConfigSnapshot,
        known_native_running: Option<bool>,
    ) -> MuxStatusSnapshot {
        let pref = resolve_mux_preference(cfg);
        let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);
        let (mux_daemon_running, mux_vt_engine) =
            if pref == MuxPreference::Direct || known_native_running == Some(false) {
                (false, cfg.mux_vt_engine.clone())
            } else if known_native_running == Some(true) {
                (true, cfg.mux_vt_engine.clone())
            } else {
                let pong = mux_native::probe_daemon(&native_sock);
                let running = pong.is_some();
                let vt = pong
                    .as_ref()
                    .map(|p| p.vt_backend.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| cfg.mux_vt_engine.clone());
                (running, vt)
            };

        let has_tmux = tmux_available();
        // Avoid spawning a synchronous `tmux list-sessions` subprocess during cold
        // bootstrap when `gato __muxd` is already running and preferred.
        let skip_tmux_socket_probe =
            mux_daemon_running && matches!(pref, MuxPreference::Auto | MuxPreference::Native);
        let tmux_socket = if has_tmux && !skip_tmux_socket_probe {
            Some(self.resolve_tmux_socket_cached(Some(cfg)).display_label())
        } else {
            None
        };

        let (mux_backend, mux_socket) = match pref {
            MuxPreference::Direct => (
                MuxBackendKind::Direct.as_str().to_string(),
                Some("direct-pty".to_string()),
            ),
            MuxPreference::Native => {
                if mux_daemon_running {
                    (
                        MuxBackendKind::Native.as_str().to_string(),
                        Some(native_sock.to_string_lossy().into_owned()),
                    )
                } else if has_tmux {
                    (
                        MuxBackendKind::Tmux.as_str().to_string(),
                        tmux_socket.clone(),
                    )
                } else {
                    (
                        MuxBackendKind::Direct.as_str().to_string(),
                        Some("direct-pty".to_string()),
                    )
                }
            }
            MuxPreference::Tmux => {
                if has_tmux {
                    (
                        MuxBackendKind::Tmux.as_str().to_string(),
                        tmux_socket.clone(),
                    )
                } else if mux_daemon_running {
                    (
                        MuxBackendKind::Native.as_str().to_string(),
                        Some(native_sock.to_string_lossy().into_owned()),
                    )
                } else {
                    (
                        MuxBackendKind::Direct.as_str().to_string(),
                        Some("direct-pty".to_string()),
                    )
                }
            }
            MuxPreference::Auto => {
                if mux_daemon_running {
                    (
                        MuxBackendKind::Native.as_str().to_string(),
                        Some(native_sock.to_string_lossy().into_owned()),
                    )
                } else if has_tmux {
                    (
                        MuxBackendKind::Tmux.as_str().to_string(),
                        tmux_socket.clone(),
                    )
                } else {
                    (
                        MuxBackendKind::Direct.as_str().to_string(),
                        Some("direct-pty".to_string()),
                    )
                }
            }
        };

        MuxStatusSnapshot {
            mux_backend,
            mux_socket,
            mux_vt_engine,
            mux_daemon_running,
            tmux_available: has_tmux,
            tmux_socket,
        }
    }

    /// Attach to `(session_id, pane_kind)`, reusing a warm entry if alive, or
    /// attaching/spawning through the highest-priority available backend:
    /// `NativeMux` (`gato __muxd`) -> `Tmux` -> `DirectPty`.
    pub fn attach(
        &self,
        req: AttachRequest,
        on_event: Channel<PtyEvent>,
        rt_handle: Option<TokioHandle>,
    ) -> Result<PtyAttachResult> {
        self.attach_with_mode(req, on_event, rt_handle, AttachMode::Full)
    }

    /// Attach with explicit [`AttachMode`]:
    /// - [`AttachMode::LiveOnly`]: single-pass fast path that attaches directly to
    ///   warm slots or already-live `muxd`/`tmux` panes (using single-round-trip
    ///   cached `Metadata(all)` — zero redundant `has_live_pane` / `List` / `Ping`
    ///   round-trips!), returning `"No live ..."` without touching dead panes so
    ///   `pty_attach` can trigger `ensure_session` only when genuinely needed.
    /// - [`AttachMode::Full`]: refreshes live caches, allows dead `remain-on-exit`
    ///   `muxd` fallback, and falls back to standalone `DirectPty` when appropriate.
    pub fn attach_with_mode(
        &self,
        req: AttachRequest,
        on_event: Channel<PtyEvent>,
        rt_handle: Option<TokioHandle>,
        mode: AttachMode,
    ) -> Result<PtyAttachResult> {
        let key = make_pty_key_indexed(&req.session_id, req.pane_kind, req.terminal_index);
        let cols = req.cols.max(20);
        let rows = req.rows.max(5);

        // 1. Fast path: reuse warm alive PTY (checks BOTH attach pool and owned DirectPty map)
        //    with ZERO config/socket/subprocess I/O!
        {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let is_warm_alive = pool
                .get(&key)
                .is_some_and(|p| p.alive.load(Ordering::Acquire));

            if is_warm_alive {
                let (backend, session_name, transport, sink, replay_ring) = {
                    let pty = pool.get_mut(&key).unwrap();
                    // Silence prior frontend listener before snapshotting so stale
                    // chunks never race ahead of the new channel's initial replay.
                    if let Ok(mut ch) = pty.active_channel.lock() {
                        *ch = None;
                    }
                    (
                        pty.backend,
                        pty.session_name.clone(),
                        Arc::clone(&pty.transport),
                        pty.sink.clone(),
                        Arc::clone(&pty.replay_ring),
                    )
                };
                if backend != MuxBackendKind::Direct {
                    pool.touch(&key);
                }
                drop(pool);

                // Fetch authoritative VT rehydration for NativeMux (avoiding torn 96 KiB
                // ring slices & missing alt-screen mode); fall back to replay_ring otherwise.
                let replay_bytes = transport
                    .capture_native_rehydration()
                    .unwrap_or_else(|| snapshot_replay_ring(&replay_ring));

                // Atomically swap channel and deliver replay strictly BEFORE resize/refresh
                // can trigger live redraw bytes (single-writer ordering via OutputSink).
                sink.attach_channel(on_event, replay_bytes);

                let _ = transport.resize(cols, rows);
                transport.trigger_warm_refresh();

                return Ok(PtyAttachResult {
                    key,
                    tmux_session: session_name,
                    reused_warm: true,
                    backend,
                });
            } else {
                // Clean up any dead tombstone before re-attaching.
                if let Some(dead) = pool.entries.remove(&key) {
                    pool.lru.retain(|k| k != &key);
                    thread::spawn(move || dead.detach_client());
                }
                if let Some(dead) = pool.direct_entries.remove(&key) {
                    thread::spawn(move || dead.terminate_owned());
                }
            }
        }

        // 2. Cold attach: resolve preference and probe live backends cleanly.
        let cfg = self.load_config_cached();
        let pref = resolve_mux_preference(&cfg);
        let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);

        if req.remote_attach_cmd.is_some()
            || pref == MuxPreference::Direct
            || req.pane_kind == PtyPaneKind::Lazygit
        {
            return self.spawn_direct_pty(&req, &key, cols, rows, on_event, rt_handle);
        }

        let live_only = mode == AttachMode::LiveOnly;
        let force_fresh_caches = mode == AttachMode::Full;
        let mut native_daemon_present = false;

        let try_native = |pool: &Self,
                          allow_dead: bool,
                          skipped_dead: Option<&mut bool>,
                          daemon_present: &mut bool|
         -> Result<Option<PtyAttachResult>> {
            #[cfg(not(unix))]
            {
                let _ = (pool, allow_dead, skipped_dead, daemon_present);
                return Ok(None);
            }
            #[cfg(unix)]
            {
                let find_match = |panes: &[mux_native::PaneStatusMeta]| {
                    panes
                        .iter()
                        .find(|p| {
                            match_live_tmux_session_indexed(
                                [p.name.as_str()],
                                &req.session_id,
                                req.pane_kind,
                                req.terminal_index,
                            )
                            .is_some()
                        })
                        .cloned()
                };

                let panes = match pool.list_native_panes_cached(force_fresh_caches) {
                    Some(p) => {
                        *daemon_present = true;
                        p
                    }
                    None => return Ok(None),
                };

                let mut matched = find_match(&panes);
                if matched.is_none() && !force_fresh_caches {
                    // Cache miss bypass: refresh once (~0.14 ms) in case pane just started.
                    if let Some(fresh) = pool.list_native_panes_cached(true) {
                        *daemon_present = true;
                        matched = find_match(&fresh);
                    }
                }

                if let Some(pane) = matched {
                    if !allow_dead && pane.dead {
                        if let Some(flag) = skipped_dead {
                            *flag = true;
                        }
                        return Ok(None);
                    }
                    return pool
                        .attach_native_mux(
                            &native_sock,
                            &pane.name,
                            &key,
                            cols,
                            rows,
                            on_event.clone(),
                            rt_handle.clone(),
                        )
                        .map(Some);
                }

                Ok(None)
            }
        };

        let try_tmux = |pool: &Self| -> Result<Option<PtyAttachResult>> {
            if !tmux_available() {
                return Ok(None);
            }
            let socket = pool.resolve_tmux_socket_cached(Some(&cfg));

            let live = pool.list_live_tmux_sessions_cached(&socket, force_fresh_caches);
            let matched = match_live_tmux_session_indexed(
                live.iter().map(String::as_str),
                &req.session_id,
                req.pane_kind,
                req.terminal_index,
            )
            .or_else(|| {
                if force_fresh_caches {
                    return None;
                }
                // Cache miss bypass: re-query live tmux once in case the session just started.
                let fresh = pool.list_live_tmux_sessions_cached(&socket, true);
                match_live_tmux_session_indexed(
                    fresh.iter().map(String::as_str),
                    &req.session_id,
                    req.pane_kind,
                    req.terminal_index,
                )
            });

            if let Some(tmux_session) = matched {
                if !live_only || tmux_session_has_live_pane(&socket, &tmux_session) {
                    return pool
                        .attach_tmux(
                            socket,
                            &tmux_session,
                            &key,
                            cols,
                            rows,
                            on_event.clone(),
                            rt_handle.clone(),
                        )
                        .map(Some);
                }
            }

            // If no explicit tmux socket override is configured, also probe the alternate
            // standard Gato socket (`default` <-> `-L aoe`) so a cached socket choice never
            // misses a live session hosted on the other standard server.
            let has_explicit_override = std::env::var(TMUX_SOCKET_ENV)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
                || cfg.tmux_socket_name.is_some();
            if let Some(alt_socket) = alternate_standard_socket(&socket, has_explicit_override) {
                let alt_live = list_live_tmux_sessions_uncached(&alt_socket);
                if let Some(tmux_session) = match_live_tmux_session_indexed(
                    alt_live.iter().map(String::as_str),
                    &req.session_id,
                    req.pane_kind,
                    req.terminal_index,
                ) {
                    if !live_only || tmux_session_has_live_pane(&alt_socket, &tmux_session) {
                        if let Ok(mut guard) = pool.tmux_socket_cache.lock() {
                            *guard = Some((Instant::now(), alt_socket.clone()));
                        }
                        if let Ok(mut guard) = pool.tmux_sessions_cache.lock() {
                            *guard = Some((Instant::now(), alt_socket.clone(), alt_live));
                        }
                        return pool
                            .attach_tmux(
                                alt_socket,
                                &tmux_session,
                                &key,
                                cols,
                                rows,
                                on_event.clone(),
                                rt_handle.clone(),
                            )
                            .map(Some);
                    }
                }
            }
            Ok(None)
        };

        let mut backend_errors: Vec<String> = Vec::new();
        match pref {
            MuxPreference::Tmux => {
                match try_tmux(self) {
                    Ok(Some(res)) => return Ok(res),
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(key = %key, error = %e, "tmux attach attempt failed; trying fallback");
                        backend_errors.push(format!("tmux: {e}"));
                    }
                }
                match try_native(self, !live_only, None, &mut native_daemon_present) {
                    Ok(Some(res)) => return Ok(res),
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(key = %key, error = %e, "native mux fallback failed");
                        backend_errors.push(format!("native mux: {e}"));
                    }
                }
                // Allow clean DirectPty fallback in Full mode for Terminal shells
                // (even when tmux is installed, e.g. when `gato serve` is offline/stale)
                // or whenever tmux is not installed at all.
                if !live_only
                    && (matches!(
                        req.pane_kind,
                        PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal
                    ) || !tmux_available())
                {
                    return self.spawn_direct_pty(&req, &key, cols, rows, on_event, rt_handle);
                }
            }
            MuxPreference::Auto | MuxPreference::Native => {
                // First prefer live (non-dead) native mux panes so a `remain-on-exit`
                // dead muxd pane never shadows a live tmux session for the same ID.
                let mut native_skipped_dead = false;
                match try_native(
                    self,
                    false,
                    Some(&mut native_skipped_dead),
                    &mut native_daemon_present,
                ) {
                    Ok(Some(res)) => return Ok(res),
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(key = %key, error = %e, "native mux attach attempt failed; trying tmux/direct fallback");
                        backend_errors.push(format!("native mux: {e}"));
                    }
                }
                match try_tmux(self) {
                    Ok(Some(res)) => return Ok(res),
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(key = %key, error = %e, "tmux attach attempt failed");
                        backend_errors.push(format!("tmux: {e}"));
                    }
                }
                // If neither muxd nor tmux had a live pane, still attach a dead
                // `remain-on-exit` muxd pane in Full mode for Agent panes so its
                // final output & exit code display. For Terminal shells, spawn a fresh
                // DirectPty login shell instead of sticking on a dead/missing daemon shell.
                if !live_only && native_skipped_dead && req.pane_kind == PtyPaneKind::Agent {
                    match try_native(self, true, None, &mut native_daemon_present) {
                        Ok(Some(res)) => return Ok(res),
                        Ok(None) => {}
                        Err(e) => {
                            tracing::warn!(key = %key, error = %e, "native mux dead-pane attach failed");
                            backend_errors.push(format!("native mux: {e}"));
                        }
                    }
                }
                if !live_only
                    && (matches!(
                        req.pane_kind,
                        PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal
                    ) || !tmux_available())
                {
                    return self.spawn_direct_pty(&req, &key, cols, rows, on_event, rt_handle);
                }
            }
            MuxPreference::Direct => unreachable!(),
        }

        // Neither muxd nor tmux had a live pane (or every attempted backend errored).
        let sock_desc = if native_daemon_present {
            format!("native mux: {}", native_sock.display())
        } else if tmux_available() {
            format!(
                "tmux socket: {}",
                self.resolve_tmux_socket_cached(Some(&cfg)).display_label()
            )
        } else {
            "direct-pty".to_string()
        };
        if !backend_errors.is_empty() {
            bail!(
                "Could not attach {} session '{}' ({}): {}",
                req.pane_kind.as_str(),
                req.session_id,
                sock_desc,
                backend_errors.join("; ")
            );
        }
        bail!(
            "No live {} session found for '{}' ({}). Start or ensure the session first.",
            req.pane_kind.as_str(),
            req.session_id,
            sock_desc
        )
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn attach_native_mux(
        &self,
        sock: &Path,
        session_name: &str,
        key: &str,
        cols: u16,
        rows: u16,
        on_event: Channel<PtyEvent>,
        rt_handle: Option<TokioHandle>,
    ) -> Result<PtyAttachResult> {
        let attached = mux_native::attach_stream(sock, session_name, cols, rows)?;
        self.attach_native_mux_stream(sock, session_name, key, attached, on_event, rt_handle)
    }

    #[cfg(unix)]
    fn attach_native_mux_stream(
        &self,
        sock: &Path,
        session_name: &str,
        key: &str,
        mut attached: mux_native::NativeAttachedStream,
        on_event: Channel<PtyEvent>,
        rt_handle: Option<TokioHandle>,
    ) -> Result<PtyAttachResult> {
        // Deliver initial VT snapshot immediately for crisp zero-flicker rehydration.
        let rehydration = mux_native::build_rehydration_bytes(
            &attached.snapshot.vt_bytes,
            attached.snapshot.alternate_screen,
        );

        // If the remote pane is already dead (`remain-on-exit`), deliver the
        // final screen + Exited event, close the Unix socket immediately (so
        // `gato __muxd` drops its subscriber), and never pollute/evict the 8-slot LRU.
        if attached.snapshot.dead {
            if !rehydration.is_empty() {
                if let Some((sid, kind)) = parse_pty_key(key) {
                    session_snapshots::save_snapshot_async(
                        self.app_dir.clone(),
                        sid.to_string(),
                        kind,
                        rehydration.clone(),
                    );
                }
                let _ = on_event.send(PtyEvent::Data {
                    data: BASE64.encode(&rehydration),
                });
            }
            let reason = match attached.snapshot.exit_code {
                Some(code) => format!("session exited (code {code})"),
                None => "session exited".to_string(),
            };
            let _ = on_event.send(PtyEvent::Exited { reason });
            let _ = attached.writer.shutdown(std::net::Shutdown::Both);
            return Ok(PtyAttachResult {
                key: key.to_string(),
                tmux_session: session_name.to_string(),
                reused_warm: false,
                backend: MuxBackendKind::Native,
            });
        }

        let active_channel = Arc::new(Mutex::new(Some(on_event.clone())));
        let replay_ring = Arc::new(Mutex::new(VecDeque::with_capacity(REPLAY_RING_CAP)));
        let alive = Arc::new(AtomicBool::new(true));
        let suppress_snapshot_save = Arc::new(AtomicBool::new(false));

        if !rehydration.is_empty() {
            push_replay_ring(&replay_ring, &rehydration);
            let _ = on_event.send(PtyEvent::Data {
                data: BASE64.encode(&rehydration),
            });
        }

        let sink = OutputSink::new(rt_handle, Arc::clone(&active_channel));
        let sink_for_thread = sink.clone();
        let ch_ref = Arc::clone(&active_channel);
        let ring_ref = Arc::clone(&replay_ring);
        let alive_ref = Arc::clone(&alive);
        let suppress_ref = Arc::clone(&suppress_snapshot_save);
        let app_dir_for_thread = self.app_dir.clone();
        let key_for_thread = key.to_string();

        let thread_tag: String = key.chars().take(12).collect();
        thread::Builder::new()
            .name(format!("gato-mux-{thread_tag}"))
            .spawn(move || {
                let mut exit_reason = "mux stream disconnected".to_string();
                loop {
                    match mux_native::read_frame_sync(&mut attached.reader) {
                        Ok(Some((mux_native::FRAME_RAW, bytes))) => {
                            push_replay_ring(&ring_ref, &bytes);
                            sink_for_thread.emit_chunk(&ch_ref, &bytes);
                        }
                        Ok(Some((mux_native::FRAME_CONTROL, payload))) => {
                            match mux_native::decode_daemon_resp(&payload) {
                                Ok(mux_native::DaemonResp::Ok)
                                | Ok(mux_native::DaemonResp::Unknown) => {}
                                Ok(mux_native::DaemonResp::Clipboard { .. }) => {}
                                Ok(mux_native::DaemonResp::Exited { exit_code, .. }) => {
                                    exit_reason = match exit_code {
                                        Some(code) => format!("session exited (code {code})"),
                                        None => "session exited".to_string(),
                                    };
                                    break;
                                }
                                Ok(mux_native::DaemonResp::Err { message }) => {
                                    tracing::warn!(
                                        key = %key_for_thread,
                                        error = %message,
                                        "mux daemon control error on attached stream"
                                    );
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    tracing::debug!(
                                        key = %key_for_thread,
                                        error = %e,
                                        "ignoring malformed mux control frame"
                                    );
                                }
                            }
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(e) => {
                            tracing::debug!(
                                key = %key_for_thread,
                                error = %e,
                                "mux reader ended"
                            );
                            break;
                        }
                    }
                }
                // Persist last visible output asynchronously so stopped/restarted sessions
                // recall where the dialogue paused without blocking reader cleanup.
                if !suppress_ref.load(Ordering::Acquire) {
                    if let Some((sid, kind)) = parse_pty_key(&key_for_thread) {
                        let snap_bytes = snapshot_replay_ring(&ring_ref);
                        if !snap_bytes.is_empty() {
                            session_snapshots::save_snapshot_async(
                                app_dir_for_thread,
                                sid.to_string(),
                                kind,
                                snap_bytes,
                            );
                        }
                    }
                }
                // Shut down the shared kernel socket immediately so `gato __muxd`
                // drops this connection's `SubGuard` subscriber right away even
                // while `WarmTransport::NativeMux.writer` awaits pool cleanup.
                let _ = attached.reader.shutdown(std::net::Shutdown::Both);
                alive_ref.store(false, Ordering::Release);
                sink_for_thread.emit_exited(exit_reason);
            })
            .context("failed to spawn native mux reader thread")?;

        let transport = Arc::new(WarmTransport::NativeMux {
            socket_path: sock.to_path_buf(),
            session_name: session_name.to_string(),
            writer: Mutex::new(attached.writer),
        });

        let warm = WarmPty {
            key: key.to_string(),
            backend: MuxBackendKind::Native,
            session_name: session_name.to_string(),
            transport,
            sink,
            active_channel,
            replay_ring,
            alive,
            suppress_snapshot_save,
        };

        self.insert_attach_client(key.to_string(), warm);

        Ok(PtyAttachResult {
            key: key.to_string(),
            tmux_session: session_name.to_string(),
            reused_warm: false,
            backend: MuxBackendKind::Native,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_tmux(
        &self,
        socket: TmuxSocket,
        tmux_session: &str,
        key: &str,
        cols: u16,
        rows: u16,
        on_event: Channel<PtyEvent>,
        rt_handle: Option<TokioHandle>,
    ) -> Result<PtyAttachResult> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("openpty failed")?;

        let tmux_bin = resolve_tmux_binary()
            .ok_or_else(|| anyhow!("tmux binary not found in PATH or standard directories"))?;
        let mut cmd = CommandBuilder::new(&tmux_bin);
        socket.apply_to_pty_command(&mut cmd);
        cmd.arg("attach-session");
        cmd.arg("-t");
        cmd.arg(format!("={tmux_session}"));
        cmd.env("PATH", env_path::enriched_path_os());
        ensure_utf8_locale(&mut cmd);
        cmd.env_remove("TMUX");
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn tmux attach-session for {tmux_session}"))?;
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("failed to acquire PTY writer")?;

        let active_channel = Arc::new(Mutex::new(Some(on_event)));
        let replay_ring = Arc::new(Mutex::new(VecDeque::with_capacity(REPLAY_RING_CAP)));
        let alive = Arc::new(AtomicBool::new(true));
        let suppress_snapshot_save = Arc::new(AtomicBool::new(false));
        let sink = OutputSink::new(rt_handle, Arc::clone(&active_channel));

        let transport = Arc::new(WarmTransport::Tmux {
            socket,
            session_name: tmux_session.to_string(),
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(Some(child)),
        });

        spawn_pty_reader_thread(
            key.to_string(),
            self.app_dir.clone(),
            reader,
            Arc::clone(&active_channel),
            Arc::clone(&replay_ring),
            Arc::clone(&alive),
            Arc::clone(&suppress_snapshot_save),
            sink.clone(),
            Arc::clone(&transport),
            "tmux client detached or session exited",
        )?;

        let warm = WarmPty {
            key: key.to_string(),
            backend: MuxBackendKind::Tmux,
            session_name: tmux_session.to_string(),
            transport,
            sink,
            active_channel,
            replay_ring,
            alive,
            suppress_snapshot_save,
        };

        self.insert_attach_client(key.to_string(), warm);

        Ok(PtyAttachResult {
            key: key.to_string(),
            tmux_session: tmux_session.to_string(),
            reused_warm: false,
            backend: MuxBackendKind::Tmux,
        })
    }

    fn spawn_direct_pty(
        &self,
        req: &AttachRequest,
        key: &str,
        cols: u16,
        rows: u16,
        on_event: Channel<PtyEvent>,
        rt_handle: Option<TokioHandle>,
    ) -> Result<PtyAttachResult> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("openpty failed")?;

        if let Some(ssh_host) = req
            .ssh_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok((dest, port)) = parse_ssh_destination(ssh_host) {
                let _ = crate::remote_machines::recover_stale_control_master_sync(&dest, port);
            }
        }

        let cmd = build_direct_command_with_app_dir(&self.app_dir, req)?;
        let label = if matches!(
            req.pane_kind,
            PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal
        ) && req.terminal_index > 0
        {
            format!(
                "direct:{}:{}:t{}",
                req.pane_kind.as_str(),
                req.session_id,
                req.terminal_index
            )
        } else {
            format!("direct:{}:{}", req.pane_kind.as_str(), req.session_id)
        };

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn direct native PTY for {label}"))?;
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone direct PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("failed to acquire direct PTY writer")?;

        let active_channel = Arc::new(Mutex::new(Some(on_event)));
        let replay_ring = Arc::new(Mutex::new(VecDeque::with_capacity(REPLAY_RING_CAP)));
        let alive = Arc::new(AtomicBool::new(true));
        let suppress_snapshot_save = Arc::new(AtomicBool::new(false));
        let sink = OutputSink::new(rt_handle, Arc::clone(&active_channel));

        let transport = Arc::new(WarmTransport::DirectPty {
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(Some(child)),
        });

        spawn_pty_reader_thread(
            key.to_string(),
            self.app_dir.clone(),
            reader,
            Arc::clone(&active_channel),
            Arc::clone(&replay_ring),
            Arc::clone(&alive),
            Arc::clone(&suppress_snapshot_save),
            sink.clone(),
            Arc::clone(&transport),
            "direct native PTY session exited",
        )?;

        let warm = WarmPty {
            key: key.to_string(),
            backend: MuxBackendKind::Direct,
            session_name: label.clone(),
            transport,
            sink,
            active_channel,
            replay_ring,
            alive,
            suppress_snapshot_save,
        };

        // Insert into `direct_entries` (immune to LRU eviction) and clean up any
        // replaced entry cleanly so zero children leak on concurrent attach!
        let replaced = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.direct_entries.insert(key.to_string(), warm)
        };
        if let Some(old) = replaced {
            let app_dir_owned = self.app_dir.clone();
            thread::spawn(move || {
                old.save_snapshot_async_if_enabled(&app_dir_owned, false);
                old.terminate_owned();
            });
        }

        Ok(PtyAttachResult {
            key: key.to_string(),
            tmux_session: label,
            reused_warm: false,
            backend: MuxBackendKind::Direct,
        })
    }

    fn insert_attach_client(&self, key: String, warm: WarmPty) {
        let replaced = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !pool.entries.contains_key(&key) {
                pool.evict_if_needed(&self.app_dir);
            }
            let prev = pool.entries.insert(key.clone(), warm);
            pool.touch(&key);
            prev
        };
        if let Some(old) = replaced {
            let app_dir_owned = self.app_dir.clone();
            thread::spawn(move || {
                old.save_snapshot_async_if_enabled(&app_dir_owned, false);
                old.detach_client();
            });
        }
    }

    /// Write raw UTF-8/escape keystroke bytes to an attached PTY without holding
    /// the global `PoolState` lock across blocking I/O.
    pub fn write(&self, key: &str, data: &[u8]) -> Result<()> {
        let transport = {
            let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.get(key)
                .map(|p| Arc::clone(&p.transport))
                .ok_or_else(|| anyhow!("PTY '{key}' is not attached"))?
        };
        transport
            .write_bytes(data)
            .with_context(|| format!("failed to write to PTY '{key}'"))
    }

    /// Deliver a single-line slash command as raw literal keystrokes (WITHOUT
    /// DECSET 2004 bracketed paste markers) followed by `enter_delay_ms` and
    /// `Enter` (`\r`) directly to the live agent PTY across all 3 backends
    /// (`WarmTransport` -> `gato __muxd` -> `tmux`).
    ///
    /// Returns `Ok(true)` when delivered directly, or `Ok(false)` when no local
    /// live agent pane exists so the caller can revive or fall back to daemon HTTP.
    pub fn send_literal_slash_command(
        &self,
        session_id: &str,
        payload: &str,
        enter_delay_ms: u64,
    ) -> Result<bool> {
        let key = make_pty_key(session_id, PtyPaneKind::Agent);
        let warm_transport = {
            let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.get(&key)
                .filter(|p| p.alive.load(Ordering::Acquire))
                .map(|p| Arc::clone(&p.transport))
        };

        if let Some(transport) = warm_transport {
            transport
                .write_bytes(payload.as_bytes())
                .with_context(|| format!("failed to write slash payload to PTY '{key}'"))?;
            if enter_delay_ms > 0 {
                thread::sleep(Duration::from_millis(enter_delay_ms));
            }
            transport.write_bytes(b"\r").with_context(|| {
                format!("failed to write Enter for slash payload to PTY '{key}'")
            })?;
            return Ok(true);
        }

        let cfg = self.load_config_cached();
        let pref = resolve_mux_preference(&cfg);
        if pref == MuxPreference::Direct {
            return Ok(false);
        }

        // Unattached live `gato __muxd` pane fast path.
        #[cfg(unix)]
        if pref != MuxPreference::Tmux {
            if let Some(panes) = self.list_native_panes_cached(true) {
                if let Some(pane) = panes.iter().find(|p| {
                    !p.dead
                        && match_live_tmux_session(
                            [p.name.as_str()],
                            session_id,
                            PtyPaneKind::Agent,
                        )
                        .is_some()
                }) {
                    let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);
                    mux_native::send_keys_literal(
                        &native_sock,
                        &pane.name,
                        payload,
                        enter_delay_ms,
                    )?;
                    return Ok(true);
                }
            }
        }

        // Unattached live `tmux` pane fallback.
        if pref != MuxPreference::Native {
            if let Some(tmux_bin) = resolve_tmux_binary() {
                let primary = self.resolve_tmux_socket_cached(Some(&cfg));
                let has_explicit_override = std::env::var(TMUX_SOCKET_ENV)
                    .ok()
                    .is_some_and(|v| !v.trim().is_empty())
                    || cfg.tmux_socket_name.is_some();
                let mut sockets = vec![primary.clone()];
                if let Some(alt) = alternate_standard_socket(&primary, has_explicit_override) {
                    sockets.push(alt);
                }

                for sock in sockets {
                    let live = list_live_tmux_sessions_uncached(&sock);
                    let Some(matched) = match_live_tmux_session(
                        live.iter().map(String::as_str),
                        session_id,
                        PtyPaneKind::Agent,
                    ) else {
                        continue;
                    };
                    if !tmux_session_has_live_pane(&sock, &matched) {
                        continue;
                    }
                    let target = format!("={matched}:^.0");

                    // Best-effort exit copy-mode before literal keystroke delivery.
                    let mut cancel = Command::new(&tmux_bin);
                    sock.apply_to_command(&mut cancel);
                    let _ = cancel
                        .env_remove("TMUX")
                        .args(["send-keys", "-t", &target, "-X", "cancel"])
                        .output();

                    let mut literal_cmd = Command::new(&tmux_bin);
                    sock.apply_to_command(&mut literal_cmd);
                    let lit_out = literal_cmd
                        .env_remove("TMUX")
                        .args(["send-keys", "-t", &target, "-l", "--", payload])
                        .output()
                        .context("failed to run tmux send-keys -l for slash command")?;
                    if !lit_out.status.success() {
                        let stderr = String::from_utf8_lossy(&lit_out.stderr);
                        bail!("tmux send-keys -l failed: {}", stderr.trim());
                    }

                    if enter_delay_ms > 0 {
                        thread::sleep(Duration::from_millis(enter_delay_ms));
                    }

                    let mut enter_cmd = Command::new(&tmux_bin);
                    sock.apply_to_command(&mut enter_cmd);
                    let enter_out = enter_cmd
                        .env_remove("TMUX")
                        .args(["send-keys", "-t", &target, "Enter"])
                        .output()
                        .context("failed to run tmux send-keys Enter for slash command")?;
                    if !enter_out.status.success() {
                        let stderr = String::from_utf8_lossy(&enter_out.stderr);
                        bail!("tmux send-keys Enter failed: {}", stderr.trim());
                    }
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    /// Resize an attached PTY without holding the global `PoolState` lock across
    /// blocking I/O.
    pub fn resize(&self, key: &str, cols: u16, rows: u16) -> Result<()> {
        let transport = {
            let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.get(key)
                .map(|p| Arc::clone(&p.transport))
                .ok_or_else(|| anyhow!("PTY '{key}' is not attached"))?
        };
        transport
            .resize(cols, rows)
            .with_context(|| format!("failed to resize PTY '{key}'"))
    }

    /// Detach a single warm client:
    /// - For `NativeMux` / `Tmux`: saves terminal snapshot asynchronously, then closes attach
    ///   client ONLY (backing session stays live).
    /// - For `DirectPty`: snapshots ring buffer asynchronously, disconnects UI channel ONLY while
    ///   alive (owned process keeps running!), or removes & cleans up already-exited `DirectPty`
    ///   entries so dead FDs/rings never leak.
    pub fn detach(&self, key: &str) {
        let mut live_direct_snap: Option<(String, String, Vec<u8>)> = None;
        let (removed_attach, removed_dead_direct) = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(direct) = pool.direct_entries.get(key) {
                if let Ok(mut ch) = direct.active_channel.lock() {
                    *ch = None;
                }
                if !direct.suppress_snapshot_save.load(Ordering::Acquire) {
                    if let Some((sid, kind)) = parse_pty_key(key) {
                        let bytes = snapshot_replay_ring(&direct.replay_ring);
                        if !bytes.is_empty() {
                            live_direct_snap = Some((sid.to_string(), kind.to_string(), bytes));
                        }
                    }
                }
                let dead = if !direct.alive.load(Ordering::Acquire) {
                    pool.direct_entries.remove(key)
                } else {
                    None
                };
                (None, dead)
            } else {
                pool.lru.retain(|k| k != key);
                (pool.entries.remove(key), None)
            }
        };
        if let Some((sid, kind, bytes)) = live_direct_snap {
            session_snapshots::save_snapshot_async(self.app_dir.clone(), sid, &kind, bytes);
        }
        if let Some(pty) = removed_attach {
            let app_dir_owned = self.app_dir.clone();
            thread::spawn(move || {
                pty.save_snapshot_async_if_enabled(&app_dir_owned, true);
                pty.detach_client();
            });
        }
        if let Some(dead) = removed_dead_direct {
            let app_dir_owned = self.app_dir.clone();
            thread::spawn(move || {
                dead.save_snapshot_async_if_enabled(&app_dir_owned, false);
                dead.terminate_owned();
            });
        }
    }

    /// Capture and synchronously persist the current terminal screen/scrollback
    /// for `(session_id, pane_kind)` BEFORE stopping a session — works BOTH when
    /// the pane is warm in `PtyPool` AND when it is running unattached in `gato __muxd`.
    pub fn capture_and_save_live_snapshot(&self, session_id: &str, pane_kind: PtyPaneKind) {
        let key = make_pty_key(session_id, pane_kind);
        let warm_snapshot_handle = {
            let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.get(&key).map(|p| {
                (
                    Arc::clone(&p.transport),
                    Arc::clone(&p.replay_ring),
                    p.suppress_snapshot_save.load(Ordering::Acquire),
                )
            })
        };

        if let Some((transport, ring, suppressed)) = warm_snapshot_handle {
            if suppressed {
                return;
            }
            let bytes = transport
                .capture_native_rehydration()
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| snapshot_replay_ring(&ring));
            if !bytes.is_empty() {
                let _ = session_snapshots::save_snapshot_sync(
                    &self.app_dir,
                    session_id,
                    pane_kind.as_str(),
                    &bytes,
                );
                return;
            }
        }

        // Fallback for an unattached live `gato __muxd` pane (e.g. stopped directly
        // from the sidebar before the user opened it in this app launch).
        #[cfg(unix)]
        if let Some(panes) = self.list_native_panes_cached(false) {
            if let Some(pane) = panes.iter().find(|p| {
                match_live_tmux_session([p.name.as_str()], session_id, pane_kind).is_some()
            }) {
                let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);
                if let Ok(snap) = mux_native::capture_vt_snapshot(&native_sock, &pane.name) {
                    let rehyd =
                        mux_native::build_rehydration_bytes(&snap.vt_bytes, snap.alternate_screen);
                    if !rehyd.is_empty() {
                        let _ = session_snapshots::save_snapshot_sync(
                            &self.app_dir,
                            session_id,
                            pane_kind.as_str(),
                            &rehyd,
                        );
                    }
                }
            }
        }
    }

    /// Explicitly detach an attach client OR kill an owned `DirectPty` for an
    /// exact PTY key (e.g. closing an individual terminal tab `sid:terminal:t2`).
    pub fn terminate_pty_key(&self, key: &str, save_snapshot: bool) {
        let (attach_target, direct_target) = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.lru.retain(|k| k != key);
            let attach = pool.entries.remove(key).map(|pty| {
                if !save_snapshot {
                    pty.suppress_snapshot_save.store(true, Ordering::Release);
                }
                pty
            });
            let direct = pool.direct_entries.remove(key).map(|pty| {
                if !save_snapshot {
                    pty.suppress_snapshot_save.store(true, Ordering::Release);
                }
                pty
            });
            (attach, direct)
        };

        if attach_target.is_some() || direct_target.is_some() {
            let app_dir_owned = self.app_dir.clone();
            thread::spawn(move || {
                if let Some(pty) = attach_target {
                    if save_snapshot {
                        pty.save_snapshot_async_if_enabled(&app_dir_owned, true);
                    }
                    pty.detach_client();
                }
                if let Some(direct) = direct_target {
                    if save_snapshot {
                        direct.save_snapshot_async_if_enabled(&app_dir_owned, false);
                    }
                    direct.terminate_owned();
                }
            });
        }
    }

    fn terminate_for_session_inner(
        &self,
        session_id: &str,
        pane_kinds: &[PtyPaneKind],
        save_snapshots: bool,
    ) {
        let mut to_detach = Vec::new();
        let mut to_terminate = Vec::new();
        {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for &kind in pane_kinds {
                let exact_key = make_pty_key(session_id, kind);
                let indexed_prefix =
                    matches!(kind, PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal)
                        .then(|| format!("{exact_key}:t"));

                let matches_kind = |k: &str| {
                    k == exact_key
                        || indexed_prefix
                            .as_deref()
                            .is_some_and(|pref| k.starts_with(pref))
                };

                let attach_keys: Vec<String> = pool
                    .entries
                    .keys()
                    .filter(|k| matches_kind(k))
                    .cloned()
                    .collect();
                for k in attach_keys {
                    pool.lru.retain(|x| x != &k);
                    if let Some(pty) = pool.entries.remove(&k) {
                        if !save_snapshots {
                            pty.suppress_snapshot_save.store(true, Ordering::Release);
                        }
                        to_detach.push(pty);
                    }
                }

                let direct_keys: Vec<String> = pool
                    .direct_entries
                    .keys()
                    .filter(|k| matches_kind(k))
                    .cloned()
                    .collect();
                for k in direct_keys {
                    if let Some(direct) = pool.direct_entries.remove(&k) {
                        if !save_snapshots {
                            direct.suppress_snapshot_save.store(true, Ordering::Release);
                        }
                        to_terminate.push(direct);
                    }
                }
            }
        }
        if !to_detach.is_empty() || !to_terminate.is_empty() {
            let app_dir_owned = self.app_dir.clone();
            thread::spawn(move || {
                for pty in to_detach {
                    if save_snapshots {
                        pty.save_snapshot_async_if_enabled(&app_dir_owned, true);
                    }
                    pty.detach_client();
                }
                for direct in to_terminate {
                    if save_snapshots {
                        direct.save_snapshot_async_if_enabled(&app_dir_owned, false);
                    }
                    direct.terminate_owned();
                }
            });
        }
    }

    /// Explicitly detach attach clients AND terminate any Desktop-owned `DirectPty`
    /// processes for `session_id` across `pane_kinds`, flushing snapshots first
    /// (invoked by `stop_session` and `archive_session(kill_pane=true)`).
    pub fn terminate_direct_for_session(&self, session_id: &str, pane_kinds: &[PtyPaneKind]) {
        self.terminate_for_session_inner(session_id, pane_kinds, true);
    }

    /// Explicitly detach/terminate panes for a deleted or trashed session WITHOUT
    /// writing snapshots, and asynchronously delete any persisted snapshot files.
    pub fn terminate_direct_for_session_discard_snapshots(
        &self,
        session_id: &str,
        pane_kinds: &[PtyPaneKind],
    ) {
        self.terminate_for_session_inner(session_id, pane_kinds, false);
        session_snapshots::delete_snapshots_for_session_async(
            self.app_dir.clone(),
            session_id.to_string(),
        );
    }

    /// Synchronously flush terminal snapshots for EVERY warm entry (both attach
    /// clients and owned `DirectPty` panes) to `<app_dir>/desktop-state/snapshots/`
    /// before app exit, and wait briefly for any in-flight async saves to settle.
    pub fn flush_all_snapshots_on_exit(&self) {
        let targets: Vec<_> = {
            let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.entries
                .values()
                .chain(pool.direct_entries.values())
                .map(|p| {
                    (
                        p.key.clone(),
                        Arc::clone(&p.transport),
                        Arc::clone(&p.replay_ring),
                        p.suppress_snapshot_save.load(Ordering::Acquire),
                    )
                })
                .collect()
        };

        for (key, transport, ring, suppressed) in targets {
            if suppressed {
                continue;
            }
            let Some((sid, kind)) = parse_pty_key(&key) else {
                continue;
            };
            let bytes = transport
                .capture_native_rehydration()
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| snapshot_replay_ring(&ring));
            if !bytes.is_empty() {
                let _ = session_snapshots::save_snapshot_sync(&self.app_dir, sid, kind, &bytes);
            }
        }

        let _ = session_snapshots::flush_pending_async_saves(Duration::from_millis(400));
    }

    /// Load a previously persisted terminal snapshot for `(session_id, pane_kind)`.
    pub fn load_snapshot(
        &self,
        session_id: &str,
        pane_kind: PtyPaneKind,
    ) -> Option<session_snapshots::TerminalSnapshot> {
        session_snapshots::load_snapshot(&self.app_dir, session_id, pane_kind.as_str())
    }

    /// Explicitly detach/terminate all warm entries whose session ID begins
    /// with `session_prefix` (used when disconnecting a remote machine so its
    /// SSH PTY attach clients exit cleanly without affecting remote sessions).
    pub fn terminate_direct_for_prefix(&self, session_prefix: &str) {
        if session_prefix.is_empty() {
            return;
        }
        let mut attach_targets = Vec::new();
        let mut direct_targets = Vec::new();
        {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let attach_keys: Vec<String> = pool
                .entries
                .keys()
                .filter(|k| k.starts_with(session_prefix))
                .cloned()
                .collect();
            for k in attach_keys {
                pool.lru.retain(|x| x != &k);
                if let Some(p) = pool.entries.remove(&k) {
                    attach_targets.push(p);
                }
            }
            let direct_keys: Vec<String> = pool
                .direct_entries
                .keys()
                .filter(|k| k.starts_with(session_prefix))
                .cloned()
                .collect();
            for k in direct_keys {
                if let Some(p) = pool.direct_entries.remove(&k) {
                    direct_targets.push(p);
                }
            }
        }
        for p in attach_targets {
            thread::spawn(move || p.detach_client());
        }
        for p in direct_targets {
            thread::spawn(move || p.terminate_owned());
        }
    }

    /// Detach ALL attach clients (never touching `muxd` / `tmux` sessions) and
    /// cleanly terminate Desktop-owned `DirectPty` children synchronously on exit.
    pub fn detach_all(&self) {
        let (attach_all, direct_all): (Vec<WarmPty>, Vec<WarmPty>) = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.lru.clear();
            let a = pool.entries.drain().map(|(_, v)| v).collect();
            let d = pool.direct_entries.drain().map(|(_, v)| v).collect();
            (a, d)
        };
        for pty in attach_all {
            pty.detach_client();
        }
        for direct in direct_all {
            direct.terminate_owned();
        }
    }
}

pub type SharedPtyPool = Arc<PtyPool>;

#[allow(clippy::too_many_arguments)]
fn spawn_pty_reader_thread(
    key: String,
    app_dir: PathBuf,
    mut reader: Box<dyn Read + Send>,
    active_channel: Arc<Mutex<Option<Channel<PtyEvent>>>>,
    replay_ring: Arc<Mutex<VecDeque<u8>>>,
    alive: Arc<AtomicBool>,
    suppress_snapshot_save: Arc<AtomicBool>,
    sink: OutputSink,
    transport: Arc<WarmTransport>,
    exit_reason: &'static str,
) -> Result<()> {
    let thread_tag: String = key.chars().take(12).collect();

    thread::Builder::new()
        .name(format!("gato-pty-{thread_tag}"))
        .spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        push_replay_ring(&replay_ring, chunk);
                        sink.emit_chunk(&active_channel, chunk);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        tracing::debug!(key = %key, error = %e, "PTY reader ended");
                        break;
                    }
                }
            }
            if !suppress_snapshot_save.load(Ordering::Acquire) {
                if let Some((sid, kind)) = parse_pty_key(&key) {
                    let snap_bytes = snapshot_replay_ring(&replay_ring);
                    if !snap_bytes.is_empty() {
                        session_snapshots::save_snapshot_async(
                            app_dir,
                            sid.to_string(),
                            kind,
                            snap_bytes,
                        );
                    }
                }
            }
            alive.store(false, Ordering::Release);
            sink.emit_exited(exit_reason.to_string());
            transport.reap_exited_child();
        })
        .context("failed to spawn PTY reader thread")?;
    Ok(())
}

fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string())
}

pub fn expand_local_tilde(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" || trimmed == "~/" {
        return dirs::home_dir();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return dirs::home_dir().map(|h| h.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

fn resolve_local_working_dir(raw: &str) -> String {
    if let Some(expanded) = expand_local_tilde(raw) {
        if expanded.is_dir() {
            return expanded.to_string_lossy().into_owned();
        }
    }
    if let Some(home) = dirs::home_dir() {
        if home.is_dir() {
            return home.to_string_lossy().into_owned();
        }
    }
    ".".to_string()
}

fn shell_quote(val: &str) -> String {
    format!("'{}'", val.replace('\'', "'\\''"))
}

fn parse_ssh_destination(raw: &str) -> Result<(String, Option<u16>)> {
    crate::remote_machines::parse_ssh_destination(raw)
}

fn ensure_utf8_locale(cmd: &mut CommandBuilder) {
    let has_locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()));
    if !has_locale {
        cmd.env("LANG", "en_US.UTF-8");
    }
}

fn resolve_cmd_program(name: &str) -> String {
    env_path::resolve_binary(name)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string())
}

fn build_ssh_pty_command(host: &str, remote_cmd: Option<&str>) -> Result<CommandBuilder> {
    let (dest, port) = parse_ssh_destination(host)?;
    let mut b = CommandBuilder::new("ssh");
    b.arg("-t");
    b.arg("-o");
    b.arg("ServerAliveInterval=10");
    b.arg("-o");
    b.arg("ServerAliveCountMax=3");
    b.arg("-o");
    b.arg("TCPKeepAlive=no");
    b.arg("-o");
    b.arg("ConnectTimeout=10");
    b.arg("-o");
    b.arg("IPQoS=none");
    b.arg("-o");
    b.arg("Compression=no");
    b.arg("-o");
    b.arg("SendEnv=COLORTERM");
    if let Some(cp) = crate::remote_machines::ssh_control_path() {
        b.arg("-o");
        b.arg("ControlMaster=auto");
        b.arg("-o");
        b.arg(format!("ControlPath={cp}"));
        b.arg("-o");
        b.arg("ControlPersist=600");
    } else {
        b.arg("-o");
        b.arg("ControlMaster=no");
        b.arg("-o");
        b.arg("ControlPath=none");
    }
    if let Some(p) = port {
        b.arg("-p");
        b.arg(p.to_string());
    }
    b.arg("--");
    b.arg(dest);
    if let Some(cmd) = remote_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        b.arg(cmd);
    }
    b.env("PATH", env_path::enriched_path_os());
    ensure_utf8_locale(&mut b);
    b.env_remove("TMUX");
    b.env_remove("TMUX_PANE");
    b.env("TERM", "xterm-256color");
    b.env("COLORTERM", "truecolor");
    Ok(b)
}

fn build_local_lazygit_command(app_dir: &Path, working_dir: &str) -> CommandBuilder {
    // If an explicit working_dir was given and doesn't exist locally, emit the
    // crisp non-git sentinel instead of silently falling back to `$HOME`.
    let trimmed = working_dir.trim();
    if !trimmed.is_empty() && expand_local_tilde(trimmed).is_none_or(|p| !p.is_dir()) {
        let mut b = CommandBuilder::new("/bin/sh");
        b.arg("-c");
        b.arg("printf 'GATO_LG_NOT_GIT_REPO\\r\\n'; exit 2");
        return b;
    }

    let ucf = crate::workspace_ops::prepare_local_lazygit_ucf(app_dir);
    let resolved_lg = env_path::resolve_binary("lazygit");
    let lg_exec = match &resolved_lg {
        Some(p) => shell_quote(&p.to_string_lossy()),
        None => "lazygit".to_string(),
    };
    let check_lg = if resolved_lg.is_some() {
        String::new()
    } else {
        "if ! command -v lazygit >/dev/null 2>&1; then printf 'GATO_LG_NOT_INSTALLED\\r\\n'; exit 127; fi; ".to_string()
    };
    let exec_stmt = match ucf {
        Some(ref ucf_arg) => format!("exec {lg_exec} -ucf {}", shell_quote(ucf_arg)),
        None => format!("exec {lg_exec}"),
    };
    let script = format!(
        "{check_lg}\
lg_top=$(git rev-parse --show-toplevel 2>/dev/null) || lg_top=\"\"; \
if [ -z \"$lg_top\" ] || [ \"$(git rev-parse --is-inside-work-tree 2>/dev/null)\" != \"true\" ]; then \
printf 'GATO_LG_NOT_GIT_REPO\\r\\n'; exit 2; \
fi; \
cd \"$lg_top\" 2>/dev/null || true; \
{exec_stmt}"
    );
    let mut b = CommandBuilder::new("/bin/sh");
    b.arg("-c");
    b.arg(script);
    b
}

#[cfg(test)]
fn build_direct_command(req: &AttachRequest) -> Result<CommandBuilder> {
    let fallback_app_dir = std::env::temp_dir().join("gato-desktop-test-app");
    build_direct_command_with_app_dir(&fallback_app_dir, req)
}

fn build_direct_command_with_app_dir(
    app_dir: &Path,
    req: &AttachRequest,
) -> Result<CommandBuilder> {
    let ssh_host = req
        .ssh_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 1. Synced remote-machine sessions always attach over SSH PTY directly
    //    (Agent -> `gato session attach`, Terminal -> remote shell, Lazygit -> remote lazygit).
    if let (Some(host), Some(remote_cmd)) = (
        ssh_host,
        req.remote_attach_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        return build_ssh_pty_command(host, Some(remote_cmd));
    }

    // 2. Unmanaged SSH sessions (`ssh_host` without `remote_attach_cmd`): honor
    //    `req.ssh_host` across Agent, Terminal, ContainerTerminal, AND Lazygit so
    //    shells & Lazygit spawn on the remote host instead of locally in `$HOME`!
    if let Some(host) = ssh_host {
        let remote_cmd = match req.pane_kind {
            PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal => {
                crate::remote_machines::build_remote_shell_command(&req.working_dir)
            }
            PtyPaneKind::Lazygit => {
                let theme_pair = crate::workspace_ops::load_lazygit_theme_for_remote(app_dir);
                crate::remote_machines::build_remote_lazygit_command(
                    &req.working_dir,
                    theme_pair.as_ref().map(|(yaml, _)| yaml.as_str()),
                    theme_pair.as_ref().is_some_and(|(_, is_light)| *is_light),
                )
            }
            PtyPaneKind::Agent => {
                let tool = req.tool.as_deref().unwrap_or("shell").trim();
                let mut inner_parts: Vec<String> = vec![
                    crate::remote_machines::REMOTE_PATH_EXPORT.to_string(),
                    crate::remote_machines::REMOTE_TERM_PREAMBLE.to_string(),
                ];
                if let Some(cd) = crate::remote_machines::build_remote_cd_fallback(&req.working_dir)
                {
                    inner_parts.push(cd);
                }
                if !tool.is_empty() && !tool.eq_ignore_ascii_case("shell") {
                    inner_parts.push(format!("exec {}", direct_tool_cmdline(tool, req.yolo_mode)));
                } else {
                    inner_parts.push("exec \"${SHELL:-/bin/sh}\" -l".to_string());
                }
                crate::remote_machines::wrap_posix_sh(&inner_parts.join("; "))
            }
        };
        return build_ssh_pty_command(host, Some(&remote_cmd));
    }

    // 3. Local session (`DirectPty`)
    let local_cwd = resolve_local_working_dir(&req.working_dir);
    let mut cmd = match req.pane_kind {
        PtyPaneKind::Lazygit => build_local_lazygit_command(app_dir, &req.working_dir),
        PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal => {
            let shell = user_shell();
            let mut b = CommandBuilder::new(shell);
            b.arg("-l");
            b
        }
        PtyPaneKind::Agent => {
            let tool = req.tool.as_deref().unwrap_or("shell").trim();
            build_local_tool_command(tool, req.yolo_mode)
        }
    };

    cmd.cwd(local_cwd);
    cmd.env("PATH", env_path::enriched_path_os());
    ensure_utf8_locale(&mut cmd);
    cmd.env_remove("TMUX");
    cmd.env_remove("TMUX_PANE");
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if !req.session_id.is_empty() {
        cmd.env("AOE_INSTANCE_ID", &req.session_id);
    }
    if let Some(prof) = req
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.env("AOE_PROFILE", prof);
    }
    Ok(cmd)
}

fn direct_tool_cmdline(tool: &str, yolo: bool) -> String {
    match tool.to_ascii_lowercase().as_str() {
        "claude" if yolo => "claude --dangerously-skip-permissions".to_string(),
        "claude" => "claude".to_string(),
        "codex" if yolo => "codex --yolo".to_string(),
        "codex" => "codex".to_string(),
        "gemini" if yolo => "gemini --yolo".to_string(),
        "gemini" => "gemini".to_string(),
        "antigravity" => "agy".to_string(),
        "cursor" => "cursor-agent".to_string(),
        _ => shell_quote(tool),
    }
}

fn build_local_tool_command(tool: &str, yolo: bool) -> CommandBuilder {
    match tool.to_ascii_lowercase().as_str() {
        "" | "shell" => {
            let mut b = CommandBuilder::new(user_shell());
            b.arg("-l");
            b
        }
        "claude" => {
            let mut b = CommandBuilder::new(resolve_cmd_program("claude"));
            if yolo {
                b.arg("--dangerously-skip-permissions");
            }
            b
        }
        "codex" => {
            let mut b = CommandBuilder::new(resolve_cmd_program("codex"));
            if yolo {
                b.arg("--yolo");
            }
            b
        }
        "gemini" => {
            let mut b = CommandBuilder::new(resolve_cmd_program("gemini"));
            if yolo {
                b.arg("--yolo");
            }
            b
        }
        "antigravity" => CommandBuilder::new(resolve_cmd_program("agy")),
        "cursor" => CommandBuilder::new(resolve_cmd_program("cursor-agent")),
        other => CommandBuilder::new(resolve_cmd_program(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn resolves_tmux_socket_following_gato_release_precedence() {
        assert_eq!(
            resolve_socket_choice(Some("/tmp/custom.sock"), Some("other"), true),
            TmuxSocket::Path(PathBuf::from("/tmp/custom.sock"))
        );
        assert_eq!(
            resolve_socket_choice(None, Some("default"), false),
            TmuxSocket::Default
        );
        assert_eq!(
            resolve_socket_choice(None, Some("my-gato"), false),
            TmuxSocket::Name("my-gato".to_string())
        );
        assert_eq!(resolve_socket_choice(None, None, true), TmuxSocket::Default);
        assert_eq!(
            resolve_socket_choice(None, None, false),
            TmuxSocket::Name("aoe".to_string())
        );
    }

    #[test]
    fn resolves_mux_preference_with_desktop_env_over_gato_mux_over_config() {
        assert_eq!(
            resolve_mux_preference_with(Some("direct"), Some("tmux"), Some("native")),
            MuxPreference::Direct
        );
        assert_eq!(
            resolve_mux_preference_with(None, Some("ghostty"), Some("tmux")),
            MuxPreference::Native
        );
        assert_eq!(
            resolve_mux_preference_with(None, Some("tmux"), Some("native")),
            MuxPreference::Tmux
        );
        assert_eq!(
            resolve_mux_preference_with(None, None, Some("native")),
            MuxPreference::Native
        );
        assert_eq!(
            resolve_mux_preference_with(None, None, Some("tmux")),
            MuxPreference::Tmux
        );
        assert_eq!(
            resolve_mux_preference_with(None, None, None),
            MuxPreference::Auto
        );
    }

    #[test]
    fn matches_live_tmux_sessions_by_id8_across_renames_and_pane_kinds() {
        let live = [
            "unrelated_work",
            "aoe_old_title_abc12345",
            "aoe_term_old_title_abc12345",
            "aoe_cterm_old_title_abc12345",
            "aoe_tool_lazygit_old_title_abc12345",
            "aoe_other_99998888",
        ];

        assert_eq!(
            match_live_tmux_session(live, "abc12345deadbeef", PtyPaneKind::Agent).as_deref(),
            Some("aoe_old_title_abc12345")
        );
        assert_eq!(
            match_live_tmux_session(live, "abc12345deadbeef", PtyPaneKind::Terminal).as_deref(),
            Some("aoe_term_old_title_abc12345")
        );
        assert_eq!(
            match_live_tmux_session(live, "abc12345deadbeef", PtyPaneKind::ContainerTerminal)
                .as_deref(),
            Some("aoe_cterm_old_title_abc12345")
        );
        assert_eq!(
            match_live_tmux_session(live, "abc12345deadbeef", PtyPaneKind::Lazygit).as_deref(),
            Some("aoe_tool_lazygit_old_title_abc12345")
        );
        assert_eq!(
            match_live_tmux_session(live, "missing0000", PtyPaneKind::Agent),
            None
        );
    }

    #[test]
    fn replay_ring_drain_preserves_trailing_capacity_bytes() {
        let ring = Mutex::new(VecDeque::new());
        let first = vec![b'A'; REPLAY_RING_CAP - 10];
        push_replay_ring(&ring, &first);
        push_replay_ring(&ring, b"0123456789HELLO");
        let snap = snapshot_replay_ring(&ring);
        assert_eq!(snap.len(), REPLAY_RING_CAP);
        assert!(snap.ends_with(b"0123456789HELLO"));
    }

    #[cfg(unix)]
    #[test]
    fn direct_pty_spawns_live_shell_survives_detach_and_terminates_explicitly() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pool = PtyPool::new(tmp.path().to_path_buf());
        let received_chunks = Arc::new(AtomicUsize::new(0));
        let rx_counter = Arc::clone(&received_chunks);
        let channel = Channel::new(move |_body| {
            rx_counter.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });

        let req = AttachRequest {
            session_id: "directtest01".into(),
            title: "direct-shell".into(),
            working_dir: tmp.path().to_string_lossy().into_owned(),
            pane_kind: PtyPaneKind::Terminal,
            terminal_index: 0,
            cols: 80,
            rows: 24,
            tool: Some("shell".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let key = make_pty_key(&req.session_id, req.pane_kind);

        // Spawn directly in native portable-pty (zero tmux, zero muxd).
        let res = pool
            .spawn_direct_pty(&req, &key, 80, 24, channel, None)
            .expect("spawn direct pty");
        assert_eq!(res.backend, MuxBackendKind::Direct);
        assert!(!res.reused_warm);
        assert!(pool.is_warm_alive(&key));

        // Write command + resize and wait briefly for shell echo into replay_ring.
        pool.resize(&key, 100, 30).expect("resize direct pty");
        pool.write(&key, b"echo GATO_DIRECT_OK\n")
            .expect("write direct pty");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_marker = false;
        while Instant::now() < deadline {
            let snap = {
                let guard = pool.state.lock().unwrap();
                guard
                    .direct_entries
                    .get(&key)
                    .map(|p| snapshot_replay_ring(&p.replay_ring))
                    .unwrap_or_default()
            };
            if String::from_utf8_lossy(&snap).contains("GATO_DIRECT_OK") {
                saw_marker = true;
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        assert!(
            saw_marker,
            "expected direct PTY shell to echo GATO_DIRECT_OK"
        );

        // Passive detach MUST NOT kill the Desktop-owned direct shell!
        pool.detach(&key);
        assert!(
            pool.is_warm_alive(&key),
            "DirectPty must remain alive after passive tab detach"
        );

        // Re-attach must reuse the warm DirectPty entry immediately.
        let ch2 = Channel::new(|_| Ok(()));
        let reattached = pool.attach(req.clone(), ch2, None).expect("warm re-attach");
        assert!(reattached.reused_warm);
        assert_eq!(reattached.backend, MuxBackendKind::Direct);

        // Filling the 8-slot attach-client LRU with 10 entries MUST NEVER evict DirectPty!
        {
            let mut guard = pool.state.lock().unwrap();
            for i in 0..10 {
                let (c, _s) = std::os::unix::net::UnixStream::pair().unwrap();
                let ch = Arc::new(Mutex::new(None));
                let dkey = format!("dummy-{i}:agent");
                let dummy = WarmPty {
                    key: dkey.clone(),
                    backend: MuxBackendKind::Native,
                    session_name: format!("aoe_dummy_{i:08}"),
                    transport: Arc::new(WarmTransport::NativeMux {
                        socket_path: tmp.path().join("mux.sock"),
                        session_name: format!("aoe_dummy_{i:08}"),
                        writer: Mutex::new(c),
                    }),
                    sink: OutputSink::Direct(Arc::clone(&ch)),
                    active_channel: ch,
                    replay_ring: Arc::new(Mutex::new(VecDeque::new())),
                    alive: Arc::new(AtomicBool::new(true)),
                    suppress_snapshot_save: Arc::new(AtomicBool::new(false)),
                };
                guard.evict_if_needed(tmp.path());
                guard.entries.insert(dkey.clone(), dummy);
                guard.touch(&dkey);
            }
            assert_eq!(guard.entries.len(), MAX_WARM_PTYS);
            assert!(guard.direct_entries.contains_key(&key));
        }
        assert!(
            pool.is_warm_alive(&key),
            "DirectPty must remain alive despite attach-client LRU evictions"
        );

        // Explicit terminate removes and kills the DirectPty child.
        pool.terminate_direct_for_session(&req.session_id, &[PtyPaneKind::Terminal]);
        assert!(!pool.is_warm_alive(&key));
        pool.detach_all();
    }

    #[test]
    fn ssh_direct_command_rejects_option_injection_parses_ports_and_quotes_tools() {
        // Option injection & control chars MUST be rejected.
        assert!(parse_ssh_destination("-oProxyCommand=sh -c id").is_err());
        assert!(parse_ssh_destination("-p22").is_err());
        assert!(parse_ssh_destination("host with space").is_err());
        assert!(parse_ssh_destination("host\n-oFoo=bar").is_err());
        assert!(parse_ssh_destination("-user@host").is_err());
        assert!(parse_ssh_destination("user@-host").is_err());
        assert!(parse_ssh_destination("ubuntu@gpu-box:0").is_err());

        // Valid destinations & explicit ports.
        assert_eq!(
            parse_ssh_destination("gpu-box").unwrap(),
            ("gpu-box".to_string(), None)
        );
        assert_eq!(
            parse_ssh_destination("ubuntu@gpu-box:2222").unwrap(),
            ("ubuntu@gpu-box".to_string(), Some(2222))
        );
        assert_eq!(
            parse_ssh_destination("[::1]:2222").unwrap(),
            ("::1".to_string(), Some(2222))
        );
        assert_eq!(
            parse_ssh_destination("2001:db8::1").unwrap(),
            ("2001:db8::1".to_string(), None)
        );

        // Tool command-line mapping & shell quoting for unknown tools.
        assert_eq!(direct_tool_cmdline("antigravity", false), "agy");
        assert_eq!(direct_tool_cmdline("cursor", false), "cursor-agent");
        assert_eq!(
            direct_tool_cmdline("claude", true),
            "claude --dangerously-skip-permissions"
        );
        assert_eq!(
            direct_tool_cmdline("evil; rm -rf /", false),
            "'evil; rm -rf /'"
        );
        assert_eq!(direct_tool_cmdline("foo'bar", false), "'foo'\\''bar'");

        // End-to-end CommandBuilder argv check with `user@host:port` and injected tool.
        let req = AttachRequest {
            session_id: "ssh01".into(),
            title: "gpu".into(),
            working_dir: "~/work".into(),
            pane_kind: PtyPaneKind::Agent,
            terminal_index: 0,
            cols: 80,
            rows: 24,
            tool: Some("custom;id".into()),
            yolo_mode: false,
            ssh_host: Some("ubuntu@gpu-box:2222".into()),
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let cmd = build_direct_command(&req).expect("valid ssh request");
        let argv: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[0], "ssh");
        assert!(argv.contains(&"-t".to_string()));
        assert!(argv.contains(&"-p".to_string()));
        assert!(argv.contains(&"2222".to_string()));
        assert_eq!(argv[argv.len() - 3], "--");
        assert_eq!(argv[argv.len() - 2], "ubuntu@gpu-box");
        let agent_script = &argv[argv.len() - 1];
        assert!(agent_script.contains("custom;id"));
        assert!(!agent_script.contains("'~/work'"));
        assert!(agent_script.contains("${HOME}"));

        // Unmanaged SSH Terminal & Lazygit MUST also spawn on the remote host (never locally!).
        let ssh_term = AttachRequest {
            pane_kind: PtyPaneKind::Terminal,
            ..req.clone()
        };
        let term_cmd = build_direct_command(&ssh_term).expect("unmanaged ssh terminal cmd");
        let term_argv: Vec<String> = term_cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(term_argv[0], "ssh");
        assert_eq!(term_argv[term_argv.len() - 3], "--");
        assert_eq!(term_argv[term_argv.len() - 2], "ubuntu@gpu-box");
        assert!(term_argv[term_argv.len() - 1].contains("${SHELL:-/bin/sh}"));
        assert!(!term_argv[term_argv.len() - 1].contains("'~/work'"));

        let ssh_lg = AttachRequest {
            pane_kind: PtyPaneKind::Lazygit,
            ..req.clone()
        };
        let lg_cmd = build_direct_command(&ssh_lg).expect("unmanaged ssh lazygit cmd");
        let lg_argv: Vec<String> = lg_cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(lg_argv[0], "ssh");
        assert_eq!(lg_argv[lg_argv.len() - 2], "ubuntu@gpu-box");
        assert!(lg_argv[lg_argv.len() - 1].contains("GATO_LG_NOT_INSTALLED"));
        assert!(lg_argv[lg_argv.len() - 1].contains("GATO_LG_NOT_GIT_REPO"));
        assert!(lg_argv[lg_argv.len() - 1].contains("exec lazygit"));
        assert!(!lg_argv[lg_argv.len() - 1].contains("'~/work'"));

        // Option injection fails `build_direct_command`.
        let bad = AttachRequest {
            ssh_host: Some("-oProxyCommand=id".into()),
            ..req.clone()
        };
        assert!(build_direct_command(&bad).is_err());

        // Synced remote-machine attach uses `remote_attach_cmd` across Agent/Terminal/Lazygit.
        let remote_lg = AttachRequest {
            pane_kind: PtyPaneKind::Lazygit,
            remote_attach_cmd: Some("exec lazygit".into()),
            ..req
        };
        let remote_cmd = build_direct_command(&remote_lg).expect("remote lazygit ssh cmd");
        let remote_argv: Vec<String> = remote_cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(remote_argv[0], "ssh");
        assert!(remote_argv.contains(&"-t".to_string()));
        assert!(remote_argv.contains(&"ServerAliveInterval=10".to_string()));
        assert!(remote_argv.contains(&"ServerAliveCountMax=3".to_string()));
        assert!(remote_argv.contains(&"TCPKeepAlive=no".to_string()));
        #[cfg(unix)]
        {
            assert!(remote_argv.contains(&"ControlMaster=auto".to_string()));
            assert!(remote_argv.contains(&"ControlPersist=600".to_string()));
            assert!(remote_argv
                .iter()
                .any(|a| a.starts_with("ControlPath=/tmp/gato-cm-") && a.ends_with("/%C")));
        }
        assert!(remote_argv.contains(&"2222".to_string()));
        assert_eq!(remote_argv[remote_argv.len() - 3], "--");
        assert_eq!(remote_argv[remote_argv.len() - 2], "ubuntu@gpu-box");
        assert_eq!(remote_argv[remote_argv.len() - 1], "exec lazygit");

        let bad_remote = AttachRequest {
            ssh_host: Some("-oProxyCommand=id".into()),
            ..remote_lg
        };
        assert!(build_direct_command(&bad_remote).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn detach_cleans_up_dead_direct_pty_entries_and_reaps_child() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pool = PtyPool::new(tmp.path().to_path_buf());
        let ch = Channel::new(|_| Ok(()));
        let req = AttachRequest {
            session_id: "exiting01".into(),
            title: "short".into(),
            working_dir: tmp.path().to_string_lossy().into_owned(),
            pane_kind: PtyPaneKind::Agent,
            terminal_index: 0,
            cols: 80,
            rows: 24,
            tool: Some("true".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let key = make_pty_key(&req.session_id, req.pane_kind);
        pool.spawn_direct_pty(&req, &key, 80, 24, ch, None)
            .expect("spawn short-lived direct pty");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && pool.is_warm_alive(&key) {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!pool.is_warm_alive(&key), "short-lived child should exit");

        // Detaching an already-exited DirectPty entry must remove it from `direct_entries`.
        pool.detach(&key);
        let guard = pool.state.lock().unwrap();
        assert!(
            !guard.direct_entries.contains_key(&key),
            "dead DirectPty entry must be purged on detach"
        );
    }

    #[test]
    fn coalesced_output_sink_delivers_swap_replay_strictly_before_subsequent_chunks() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let active = Arc::new(Mutex::new(None));
        let sink = OutputSink::new(Some(rt.handle().clone()), Arc::clone(&active));

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let rx_log = Arc::clone(&received);
        let ch = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(s) = body {
                if let Ok(PtyEvent::Data { data }) = serde_json::from_str::<PtyEvent>(&s) {
                    if let Ok(bytes) = BASE64.decode(data) {
                        rx_log
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&bytes).into_owned());
                    }
                }
            }
            Ok(())
        });

        sink.attach_channel(ch, b"REPLAY_FIRST".to_vec());
        sink.emit_chunk(&active, b"LIVE_AFTER");
        sink.emit_exited("done".to_string());

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let log = received.lock().unwrap();
            if log.iter().any(|s| s.contains("LIVE_AFTER")) {
                break;
            }
            drop(log);
            thread::sleep(Duration::from_millis(10));
        }

        let log = received.lock().unwrap();
        assert!(
            log.len() >= 2,
            "expected replay then live chunk, got {log:?}"
        );
        assert_eq!(log[0], "REPLAY_FIRST");
        assert!(log[1..].iter().any(|s| s.contains("LIVE_AFTER")));
    }

    #[test]
    fn alternate_standard_socket_switches_default_and_aoe_unless_overridden() {
        assert_eq!(
            alternate_standard_socket(&TmuxSocket::Default, false),
            Some(TmuxSocket::Name("aoe".to_string()))
        );
        assert_eq!(
            alternate_standard_socket(&TmuxSocket::Name("aoe".to_string()), false),
            Some(TmuxSocket::Default)
        );
        assert_eq!(
            alternate_standard_socket(&TmuxSocket::Name("custom".to_string()), false),
            None
        );
        assert_eq!(
            alternate_standard_socket(&TmuxSocket::Path(PathBuf::from("/tmp/x.sock")), false),
            None
        );
        assert_eq!(alternate_standard_socket(&TmuxSocket::Default, true), None);
        assert_eq!(
            alternate_standard_socket(&TmuxSocket::Name("aoe".to_string()), true),
            None
        );
    }

    #[test]
    fn direct_command_injects_enriched_path_for_gui_launches() {
        let req = AttachRequest {
            session_id: "path01".into(),
            title: "demo".into(),
            working_dir: ".".into(),
            pane_kind: PtyPaneKind::Terminal,
            terminal_index: 0,
            cols: 80,
            rows: 24,
            tool: Some("shell".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let cmd = build_direct_command(&req).expect("direct command");
        let path_val = cmd
            .get_env("PATH")
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(!path_val.is_empty(), "PATH must be set on direct commands");
    }

    #[test]
    fn tmux_available_matches_resolved_executable_binary() {
        let resolved = resolve_tmux_binary();
        assert_eq!(tmux_available(), resolved.is_some());
        if let Some(bin) = resolved {
            assert!(
                env_path::is_executable_file(&bin),
                "resolved tmux path {} must be executable",
                bin.display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn native_mux_stream_attach_delivers_snapshot_raw_io_warm_reattach_and_dead_pane_exit() {
        use std::os::unix::net::UnixStream;

        let tmp = tempfile::TempDir::new().unwrap();
        let sock_path = tmp.path().join("mux.sock");
        let pool = PtyPool::new(tmp.path().to_path_buf());

        // 1. Live NativeMux stream over kernel UnixStream::pair() (works in strict sandboxes).
        let (client_live, mut server_live) = UnixStream::pair().expect("unix pair live");
        let srv_live = thread::spawn(move || {
            let req: mux_native::ClientReq =
                mux_native::read_control_sync(&mut server_live).unwrap();
            assert!(matches!(
                req,
                mux_native::ClientReq::Attach {
                    ref name,
                    role: mux_native::ClientRole::Fullscreen,
                    cols: 100,
                    rows: 30,
                    want_snapshot: true,
                } if name == "aoe_live_11112222"
            ));
            mux_native::write_control_sync(
                &mut server_live,
                &mux_native::DaemonResp::Snapshot {
                    vt_bytes: b"SNAP_LIVE_OK".to_vec(),
                    modes: mux_native::VtModes {
                        alternate_screen: false,
                        cursor_visible: true,
                        ..mux_native::VtModes::default()
                    },
                    dead: false,
                    exit_code: None,
                },
            )
            .unwrap();
            mux_native::write_raw_sync(&mut server_live, b"RAW_CHUNK").unwrap();

            // Expect client write -> echo back, then Resize, then Detach.
            let (tag, bytes) = mux_native::read_frame_sync(&mut server_live)
                .unwrap()
                .unwrap();
            assert_eq!(tag, mux_native::FRAME_RAW);
            assert_eq!(bytes, b"echo ok\r");
            mux_native::write_raw_sync(&mut server_live, b"ECHO_OK").unwrap();

            let resize_req: mux_native::ClientReq =
                mux_native::read_control_sync(&mut server_live).unwrap();
            assert!(matches!(
                resize_req,
                mux_native::ClientReq::Resize {
                    cols: 120,
                    rows: 40,
                    role: mux_native::ClientRole::Fullscreen,
                    ..
                }
            ));
            mux_native::write_control_sync(&mut server_live, &mux_native::DaemonResp::Ok).unwrap();

            // Drain any extra resize on warm re-attach until Detach arrives.
            while let Ok(Some((ftag, payload))) = mux_native::read_frame_sync(&mut server_live) {
                if ftag == mux_native::FRAME_CONTROL {
                    match mux_native::decode_control::<mux_native::ClientReq>(&payload) {
                        Ok(mux_native::ClientReq::Detach) => {
                            let _ = mux_native::write_control_sync(
                                &mut server_live,
                                &mux_native::DaemonResp::Ok,
                            );
                            break;
                        }
                        Ok(mux_native::ClientReq::Resize { .. }) => {
                            let _ = mux_native::write_control_sync(
                                &mut server_live,
                                &mux_native::DaemonResp::Ok,
                            );
                        }
                        _ => {}
                    }
                }
            }
        });

        let attached_stream =
            mux_native::attach_on_stream(client_live, "aoe_live_11112222", 100, 30)
                .expect("handshake on stream");
        let received = Arc::new(Mutex::new(String::new()));
        let rx_log = Arc::clone(&received);
        let ch = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(s) = body {
                if let Ok(PtyEvent::Data { data }) = serde_json::from_str::<PtyEvent>(&s) {
                    if let Ok(bytes) = BASE64.decode(data) {
                        rx_log
                            .lock()
                            .unwrap()
                            .push_str(&String::from_utf8_lossy(&bytes));
                    }
                }
            }
            Ok(())
        });

        let key = make_pty_key("11112222deadbeef", PtyPaneKind::Agent);
        let res = pool
            .attach_native_mux_stream(
                &sock_path,
                "aoe_live_11112222",
                &key,
                attached_stream,
                ch,
                None,
            )
            .expect("attach native mux stream");
        assert_eq!(res.backend, MuxBackendKind::Native);
        assert_eq!(res.tmux_session, "aoe_live_11112222");
        assert!(!res.reused_warm);
        assert!(pool.is_warm_alive(&key));

        pool.write(&key, b"echo ok\r").expect("write native mux");
        pool.resize(&key, 120, 40).expect("resize native mux");

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if received.lock().unwrap().contains("ECHO_OK") {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let log = received.lock().unwrap().clone();
        assert!(log.contains("SNAP_LIVE_OK"), "missing snapshot in {log:?}");
        assert!(log.contains("RAW_CHUNK"), "missing raw chunk in {log:?}");
        assert!(log.contains("ECHO_OK"), "missing echoed bytes in {log:?}");

        // Warm re-attach reuses the live NativeMux pool slot and replays ring fallback when
        // no live socket file exists for Capture(Vt).
        let warm_rx = Arc::new(Mutex::new(String::new()));
        let warm_log = Arc::clone(&warm_rx);
        let ch2 = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(s) = body {
                if let Ok(PtyEvent::Data { data }) = serde_json::from_str::<PtyEvent>(&s) {
                    if let Ok(bytes) = BASE64.decode(data) {
                        warm_log
                            .lock()
                            .unwrap()
                            .push_str(&String::from_utf8_lossy(&bytes));
                    }
                }
            }
            Ok(())
        });
        let warm_req = AttachRequest {
            session_id: "11112222deadbeef".into(),
            title: "live".into(),
            working_dir: tmp.path().to_string_lossy().into_owned(),
            pane_kind: PtyPaneKind::Agent,
            terminal_index: 0,
            cols: 120,
            rows: 40,
            tool: Some("antigravity".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let reattached = pool.attach(warm_req, ch2, None).expect("warm re-attach");
        assert!(reattached.reused_warm);
        assert_eq!(reattached.backend, MuxBackendKind::Native);
        assert!(warm_rx.lock().unwrap().contains("SNAP_LIVE_OK"));

        pool.detach_all();
        srv_live.join().expect("mock live muxd finished");

        // 2. Dead (`remain-on-exit`) pane delivers final snapshot + Exited and does NOT enter LRU.
        let (client_dead, mut server_dead) = UnixStream::pair().expect("unix pair dead");
        let srv_dead = thread::spawn(move || {
            let _req: mux_native::ClientReq =
                mux_native::read_control_sync(&mut server_dead).unwrap();
            mux_native::write_control_sync(
                &mut server_dead,
                &mux_native::DaemonResp::Snapshot {
                    vt_bytes: b"FINAL_CRASH_LOG".to_vec(),
                    modes: mux_native::VtModes::default(),
                    dead: true,
                    exit_code: Some(42),
                },
            )
            .unwrap();
        });
        let dead_stream =
            mux_native::attach_on_stream(client_dead, "aoe_dead_33334444", 80, 24).unwrap();
        let dead_events = Arc::new(Mutex::new(Vec::<String>::new()));
        let dead_log = Arc::clone(&dead_events);
        let ch_dead = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(s) = body {
                match serde_json::from_str::<PtyEvent>(&s) {
                    Ok(PtyEvent::Data { data }) => {
                        if let Ok(bytes) = BASE64.decode(data) {
                            dead_log
                                .lock()
                                .unwrap()
                                .push(format!("data:{}", String::from_utf8_lossy(&bytes)));
                        }
                    }
                    Ok(PtyEvent::Exited { reason }) => {
                        dead_log.lock().unwrap().push(format!("exited:{reason}"));
                    }
                    Err(_) => {}
                }
            }
            Ok(())
        });
        let dead_key = make_pty_key("33334444deadbeef", PtyPaneKind::Agent);
        let dead_res = pool
            .attach_native_mux_stream(
                &sock_path,
                "aoe_dead_33334444",
                &dead_key,
                dead_stream,
                ch_dead,
                None,
            )
            .expect("attach dead pane");
        assert_eq!(dead_res.backend, MuxBackendKind::Native);
        assert!(
            !pool.is_warm_alive(&dead_key),
            "dead remain-on-exit pane must not occupy warm LRU pool"
        );
        srv_dead.join().unwrap();
        let evs = dead_events.lock().unwrap();
        assert!(evs.iter().any(|e| e.contains("FINAL_CRASH_LOG")));
        assert!(evs.iter().any(|e| e == "exited:session exited (code 42)"));
    }

    #[cfg(unix)]
    #[test]
    fn attach_direct_mode_and_missing_session_error_behave_cleanly_without_muxd_or_tmux() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 1. Explicit `direct` config routes `pool.attach` straight to `DirectPty`.
        std::fs::write(
            tmp.path().join("config.toml"),
            "[mux]\nbackend = \"direct\"\n",
        )
        .unwrap();
        let direct_pool = PtyPool::new(tmp.path().to_path_buf());
        assert!(direct_pool.prefers_direct_mode());
        assert!(!direct_pool.has_live_pane("direct99deadbeef", PtyPaneKind::Agent));

        let direct_req = AttachRequest {
            session_id: "direct99deadbeef".into(),
            title: "direct".into(),
            working_dir: tmp.path().to_string_lossy().into_owned(),
            pane_kind: PtyPaneKind::Terminal,
            terminal_index: 0,
            cols: 80,
            rows: 24,
            tool: Some("shell".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let attached = direct_pool
            .attach(direct_req, Channel::new(|_| Ok(())), None)
            .expect("attach in direct mode");
        assert_eq!(attached.backend, MuxBackendKind::Direct);
        direct_pool.detach_all();

        // 2. Missing session under `auto` with no muxd socket reports a descriptive error.
        let empty_dir = tempfile::TempDir::new().unwrap();
        let auto_pool = PtyPool::new(empty_dir.path().to_path_buf());
        assert!(!auto_pool.has_live_pane("0000ffffdeadbeef", PtyPaneKind::Agent));
        if tmux_available() {
            let missing_req = AttachRequest {
                session_id: "0000ffffdeadbeef".into(),
                title: "missing".into(),
                working_dir: empty_dir.path().to_string_lossy().into_owned(),
                pane_kind: PtyPaneKind::Agent,
                terminal_index: 0,
                cols: 80,
                rows: 24,
                tool: Some("shell".into()),
                yolo_mode: false,
                ssh_host: None,
                ssh_remote_tmux: false,
                profile: None,
                remote_attach_cmd: None,
            };
            let err = auto_pool
                .attach(missing_req, Channel::new(|_| Ok(())), None)
                .expect_err("missing agent pane should return clear error when tmux is installed");
            assert!(
                err.to_string().contains("No live agent session found"),
                "unexpected error: {err}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn flush_all_snapshots_on_exit_and_discard_on_delete_work_end_to_end() {
        use std::os::unix::net::UnixStream;

        let tmp = tempfile::TempDir::new().unwrap();
        let pool = PtyPool::new(tmp.path().to_path_buf());
        let sock_path = tmp.path().join("mux.sock");

        // Attach a live synthetic NativeMux stream that emits dialogue output.
        let (mut server, client) = UnixStream::pair().unwrap();
        let server_thread = thread::spawn(move || {
            let _: mux_native::ClientReq = mux_native::read_control_sync(&mut server).unwrap();
            mux_native::write_control_sync(
                &mut server,
                &mux_native::DaemonResp::Snapshot {
                    vt_bytes: b"\x1b[32mclaude>\x1b[0m Last dialogue turn before quit\r\n".to_vec(),
                    modes: mux_native::VtModes::default(),
                    dead: false,
                    exit_code: None,
                },
            )
            .unwrap();
            // Keep socket open until client detaches.
            let _ = mux_native::read_frame_sync(&mut server);
        });

        let stream = mux_native::attach_on_stream(client, "aoe_snap_aaaabbbb", 80, 24).unwrap();
        let key = make_pty_key("aaaabbbb11112222", PtyPaneKind::Agent);
        pool.attach_native_mux_stream(
            &sock_path,
            "aoe_snap_aaaabbbb",
            &key,
            stream,
            Channel::new(|_| Ok(())),
            None,
        )
        .expect("attach native stream");

        // Flushing on app exit synchronously persists the ring buffer snapshot.
        pool.flush_all_snapshots_on_exit();
        let loaded = pool
            .load_snapshot("aaaabbbb11112222", PtyPaneKind::Agent)
            .expect("snapshot persisted on exit flush");
        let decoded = BASE64.decode(&loaded.data).expect("valid base64");
        assert!(
            String::from_utf8_lossy(&decoded).contains("Last dialogue turn before quit"),
            "unexpected decoded snapshot: {:?}",
            String::from_utf8_lossy(&decoded)
        );

        // Deleting/discarding a session removes its snapshot and suppresses EOF re-save.
        pool.terminate_direct_for_session_discard_snapshots(
            "aaaabbbb11112222",
            &[PtyPaneKind::Agent],
        );
        let _ = server_thread.join();
        assert!(session_snapshots::flush_pending_async_saves(
            Duration::from_secs(3)
        ));
        assert!(
            pool.load_snapshot("aaaabbbb11112222", PtyPaneKind::Agent)
                .is_none(),
            "discarded session snapshot must be removed and not re-saved on EOF"
        );
    }

    #[test]
    fn pty_keys_and_live_tmux_matching_isolate_terminal_indices() {
        assert_eq!(
            make_pty_key_indexed("abc12345", PtyPaneKind::Terminal, 0),
            "abc12345:terminal"
        );
        assert_eq!(
            make_pty_key_indexed("abc12345", PtyPaneKind::Terminal, 1),
            "abc12345:terminal:t1"
        );
        assert_eq!(
            make_pty_key_indexed("remote::gpu::abc12345", PtyPaneKind::Terminal, 2),
            "remote::gpu::abc12345:terminal:t2"
        );
        assert_eq!(
            make_pty_key_indexed("abc12345", PtyPaneKind::Agent, 3),
            "abc12345:agent"
        );

        assert_eq!(parse_pty_key("abc12345:agent"), Some(("abc12345", "agent")));
        assert_eq!(
            parse_pty_key("abc12345:terminal:t2"),
            Some(("abc12345", "terminal:t2"))
        );
        assert_eq!(
            parse_pty_key("remote::gpu::abc12345:terminal:t3"),
            Some(("remote::gpu::abc12345", "terminal:t3"))
        );

        let live = [
            "aoe_term_demo_abc12345",
            "aoe_term_demo_abc12345_t1",
            "aoe_term_demo_abc12345_t10",
            "aoe_cterm_demo_abc12345_t2",
        ];
        assert_eq!(
            match_live_tmux_session_indexed(live, "abc12345dead", PtyPaneKind::Terminal, 0)
                .as_deref(),
            Some("aoe_term_demo_abc12345")
        );
        assert_eq!(
            match_live_tmux_session_indexed(live, "abc12345dead", PtyPaneKind::Terminal, 1)
                .as_deref(),
            Some("aoe_term_demo_abc12345_t1")
        );
        assert_eq!(
            match_live_tmux_session_indexed(live, "abc12345dead", PtyPaneKind::Terminal, 10)
                .as_deref(),
            Some("aoe_term_demo_abc12345_t10")
        );
        assert_eq!(
            match_live_tmux_session_indexed(live, "abc12345dead", PtyPaneKind::Terminal, 2),
            None
        );
        assert_eq!(
            match_live_tmux_session_indexed(
                live,
                "abc12345dead",
                PtyPaneKind::ContainerTerminal,
                2
            )
            .as_deref(),
            Some("aoe_cterm_demo_abc12345_t2")
        );
    }

    #[cfg(unix)]
    #[test]
    fn terminal_full_attach_falls_back_to_direct_pty_even_when_tmux_installed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pool = PtyPool::new(tmp.path().to_path_buf());
        let req0 = AttachRequest {
            session_id: "fallback99dead".into(),
            title: "fallback".into(),
            working_dir: tmp.path().to_string_lossy().into_owned(),
            pane_kind: PtyPaneKind::Terminal,
            terminal_index: 0,
            cols: 90,
            rows: 28,
            tool: None,
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let req1 = AttachRequest {
            terminal_index: 1,
            ..req0.clone()
        };

        let r0 = pool
            .attach_with_mode(req0, Channel::new(|_| Ok(())), None, AttachMode::Full)
            .expect("terminal index 0 should fall back to DirectPty");
        let r1 = pool
            .attach_with_mode(req1, Channel::new(|_| Ok(())), None, AttachMode::Full)
            .expect("terminal index 1 should spawn independent DirectPty");
        assert_eq!(r0.backend, MuxBackendKind::Direct);
        assert_eq!(r1.backend, MuxBackendKind::Direct);
        assert_ne!(r0.key, r1.key);
        assert!(pool.is_warm_alive(&r0.key));
        assert!(pool.is_warm_alive(&r1.key));

        // Closing index 1 leaves index 0 alive.
        pool.terminate_pty_key(&r1.key, false);
        assert!(!pool.is_warm_alive(&r1.key));
        assert!(pool.is_warm_alive(&r0.key));

        // Terminating the session cleans up all terminal indices cleanly.
        pool.terminate_direct_for_session("fallback99dead", &[PtyPaneKind::Terminal]);
        assert!(!pool.is_warm_alive(&r0.key));
        pool.detach_all();
    }

    #[cfg(unix)]
    #[test]
    fn local_lazygit_in_non_git_dir_emits_sentinel_via_direct_pty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let non_git = tmp.path().join("plain-folder");
        std::fs::create_dir_all(&non_git).unwrap();
        let pool = PtyPool::new(tmp.path().to_path_buf());

        let captured = Arc::new(Mutex::new(String::new()));
        let cap_ref = Arc::clone(&captured);
        let ch = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(s) = body {
                if let Ok(PtyEvent::Data { data }) = serde_json::from_str::<PtyEvent>(&s) {
                    if let Ok(bytes) = BASE64.decode(data) {
                        cap_ref
                            .lock()
                            .unwrap()
                            .push_str(&String::from_utf8_lossy(&bytes));
                    }
                }
            }
            Ok(())
        });

        let req = AttachRequest {
            session_id: "lgtest01".into(),
            title: "non-git".into(),
            working_dir: non_git.to_string_lossy().into_owned(),
            pane_kind: PtyPaneKind::Lazygit,
            terminal_index: 0,
            cols: 80,
            rows: 24,
            tool: None,
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
            remote_attach_cmd: None,
        };
        let attached = pool
            .attach_with_mode(req, ch, None, AttachMode::LiveOnly)
            .expect("lazygit attaches via DirectPty");
        assert_eq!(attached.backend, MuxBackendKind::Direct);

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_sentinel = false;
        while Instant::now() < deadline {
            let text = captured.lock().unwrap().clone();
            if text.contains("GATO_LG_NOT_GIT_REPO") || text.contains("GATO_LG_NOT_INSTALLED") {
                saw_sentinel = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_sentinel,
            "expected GATO_LG_NOT_GIT_REPO or GATO_LG_NOT_INSTALLED sentinel, got: {:?}",
            captured.lock().unwrap()
        );
        pool.detach_all();
    }
}
