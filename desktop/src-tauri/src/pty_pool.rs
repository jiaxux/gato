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
use std::sync::{Arc, Mutex, OnceLock};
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
use crate::models::{GatoConfigSnapshot, MuxBackendKind, PtyAttachResult, PtyEvent, PtyPaneKind};
use crate::mux_native;

pub const MAX_WARM_PTYS: usize = 8;
const REPLAY_RING_CAP: usize = 96 * 1024;
const COALESCE_WINDOW: Duration = Duration::from_millis(6);
const COALESCE_MAX_BYTES: usize = 64 * 1024;
const INTERACTIVE_IDLE_THRESHOLD: Duration = Duration::from_millis(16);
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

/// Cached once-per-process check for whether `tmux` exists on this machine.
pub fn tmux_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        for fixed in [
            "/opt/homebrew/bin/tmux",
            "/usr/local/bin/tmux",
            "/usr/bin/tmux",
        ] {
            if Path::new(fixed).is_file() {
                return true;
            }
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                if dir.join("tmux").is_file() {
                    return true;
                }
            }
        }
        false
    })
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
    pub cols: u16,
    pub rows: u16,
    pub tool: Option<String>,
    pub yolo_mode: bool,
    pub ssh_host: Option<String>,
    pub ssh_remote_tmux: bool,
    pub profile: Option<String>,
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

/// Probe tmux's default socket (with `TMUX` unset) for any live `aoe_*` session.
fn default_socket_has_aoe_sessions() -> bool {
    if !tmux_available() {
        return false;
    }
    let Ok(output) = Command::new("tmux")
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

/// Match a live mux/tmux session name against a Gato session ID and pane kind.
/// Works identically for both `gato __muxd` and `tmux`, even after renames
/// because `_<id8>` is immutable.
pub fn match_live_tmux_session<'a>(
    live_names: impl IntoIterator<Item = &'a str>,
    session_id: &str,
    pane_kind: PtyPaneKind,
) -> Option<String> {
    let suffix = id_suffix(session_id);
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
    if !tmux_available() {
        return Vec::new();
    }
    let mut cmd = Command::new("tmux");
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

fn ensure_lazygit_tmux_session(
    socket: &TmuxSocket,
    session_id: &str,
    title: &str,
    working_dir: &str,
) -> Result<String> {
    let live = list_live_tmux_sessions_uncached(socket);
    if let Some(existing) = match_live_tmux_session(
        live.iter().map(String::as_str),
        session_id,
        PtyPaneKind::Lazygit,
    ) {
        return Ok(existing);
    }

    let safe_title = sanitize_session_name(title);
    let short_id: String = session_id.chars().take(8).collect();
    let name = format!("{TOOL_PREFIX}lazygit_{safe_title}_{short_id}");

    let mut cmd = Command::new("tmux");
    socket.apply_to_command(&mut cmd);
    cmd.env_remove("TMUX").args([
        "new-session",
        "-d",
        "-s",
        &name,
        "-c",
        if working_dir.trim().is_empty() {
            "."
        } else {
            working_dir
        },
        "lazygit",
    ]);
    let out = cmd
        .output()
        .context("failed to spawn lazygit tmux session")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("Failed to start lazygit session: {}", stderr.trim());
    }
    let mut opt = Command::new("tmux");
    socket.apply_to_command(&mut opt);
    let _ = opt
        .env_remove("TMUX")
        .args(["set-option", "-t", &format!("={name}"), "status", "off"])
        .output();

    Ok(name)
}

fn send_tmux_refresh_client_async(socket: TmuxSocket, tmux_session: String) {
    thread::spawn(move || {
        let mut cmd = Command::new("tmux");
        socket.apply_to_command(&mut cmd);
        let _ = cmd
            .env_remove("TMUX")
            .args(["refresh-client", "-t", &format!("={tmux_session}")])
            .output();
    });
}

pub fn make_pty_key(session_id: &str, pane_kind: PtyPaneKind) -> String {
    format!("{session_id}:{}", pane_kind.as_str())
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
    backend: MuxBackendKind,
    session_name: String,
    transport: Arc<WarmTransport>,
    sink: OutputSink,
    active_channel: Arc<Mutex<Option<Channel<PtyEvent>>>>,
    replay_ring: Arc<Mutex<VecDeque<u8>>>,
    alive: Arc<AtomicBool>,
}

impl WarmPty {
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

    fn evict_if_needed(&mut self) {
        while self.entries.len() >= MAX_WARM_PTYS {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if let Some(pty) = self.entries.remove(&oldest) {
                tracing::debug!(key = %oldest, "Evicting oldest warm attach client from LRU pool");
                thread::spawn(move || pty.detach_client());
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

pub struct PtyPool {
    app_dir: PathBuf,
    state: Mutex<PoolState>,
    tmux_socket_cache: Mutex<Option<(Instant, TmuxSocket)>>,
    tmux_sessions_cache: Mutex<Option<(Instant, Vec<String>)>>,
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
            tmux_socket_cache: Mutex::new(None),
            tmux_sessions_cache: Mutex::new(None),
        }
    }

    /// Clear cached socket & session-list probes (called when `config.toml` changes).
    pub fn invalidate_caches(&self) {
        if let Ok(mut g) = self.tmux_socket_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.tmux_sessions_cache.lock() {
            *g = None;
        }
    }

    pub fn is_warm_alive(&self, key: &str) -> bool {
        let pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
        pool.get(key)
            .is_some_and(|p| p.alive.load(Ordering::Acquire))
    }

    pub fn prefers_direct_mode(&self) -> bool {
        let cfg = config_reader::load_config_snapshot(&self.app_dir);
        resolve_mux_preference(&cfg) == MuxPreference::Direct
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
                if let Some((ts, ref list)) = *guard {
                    if ts.elapsed() < TMUX_LIST_CACHE_TTL {
                        return list.clone();
                    }
                }
            }
        }
        let fresh = list_live_tmux_sessions_uncached(socket);
        if let Ok(mut guard) = self.tmux_sessions_cache.lock() {
            *guard = Some((Instant::now(), fresh.clone()));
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
        let pref = resolve_mux_preference(cfg);
        let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);
        let pong = if pref != MuxPreference::Direct {
            mux_native::probe_daemon(&native_sock)
        } else {
            None
        };
        let mux_daemon_running = pong.is_some();
        let mux_vt_engine = pong
            .as_ref()
            .map(|p| p.vt_backend.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| cfg.mux_vt_engine.clone());

        let has_tmux = tmux_available();
        let tmux_socket = if has_tmux {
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
        let key = make_pty_key(&req.session_id, req.pane_kind);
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
        let cfg = config_reader::load_config_snapshot(&self.app_dir);
        let pref = resolve_mux_preference(&cfg);
        let native_sock = mux_native::resolve_native_mux_socket(&self.app_dir);

        if pref == MuxPreference::Direct {
            return self.spawn_direct_pty(&req, &key, cols, rows, on_event, rt_handle);
        }

        let try_native = |pool: &Self| -> Result<Option<PtyAttachResult>> {
            #[cfg(not(unix))]
            {
                let _ = pool;
                return Ok(None);
            }
            #[cfg(unix)]
            {
                let Ok(live) = mux_native::list_sessions(&native_sock) else {
                    return Ok(None);
                };
                if let Some(existing) = match_live_tmux_session(
                    live.iter().map(String::as_str),
                    &req.session_id,
                    req.pane_kind,
                ) {
                    return pool
                        .attach_native_mux(
                            &native_sock,
                            &existing,
                            &key,
                            cols,
                            rows,
                            on_event.clone(),
                            rt_handle.clone(),
                        )
                        .map(Some);
                }
                // For Lazygit when `gato __muxd` is running, host it in muxd so TUI & Desktop share it.
                if req.pane_kind == PtyPaneKind::Lazygit
                    && mux_native::probe_daemon(&native_sock).is_some()
                {
                    let safe_title = sanitize_session_name(&req.title);
                    let short_id: String = req.session_id.chars().take(8).collect();
                    let name = format!("{TOOL_PREFIX}lazygit_{safe_title}_{short_id}");
                    let wd = resolve_local_working_dir(&req.working_dir);
                    let spawn_res = mux_native::spawn_session(
                        &native_sock,
                        mux_native::SpawnRequest {
                            name: name.clone(),
                            working_dir: wd,
                            command: Some("lazygit".to_string()),
                            env: HashMap::new(),
                            cols,
                            rows,
                            scrollback_lines: cfg.mux_scrollback_lines,
                        },
                    );
                    if spawn_res.is_ok()
                        || spawn_res
                            .as_ref()
                            .is_err_and(|e| e.to_string().contains("duplicate"))
                    {
                        return pool
                            .attach_native_mux(
                                &native_sock,
                                &name,
                                &key,
                                cols,
                                rows,
                                on_event.clone(),
                                rt_handle.clone(),
                            )
                            .map(Some);
                    }
                }
                Ok(None)
            }
        };

        let try_tmux =
            |pool: &Self, allow_create_lazygit: bool| -> Result<Option<PtyAttachResult>> {
                if !tmux_available() {
                    return Ok(None);
                }
                let socket = pool.resolve_tmux_socket_cached(Some(&cfg));
                if req.pane_kind == PtyPaneKind::Lazygit && allow_create_lazygit {
                    let name = ensure_lazygit_tmux_session(
                        &socket,
                        &req.session_id,
                        &req.title,
                        &req.working_dir,
                    )?;
                    return pool
                        .attach_tmux(
                            socket,
                            &name,
                            &key,
                            cols,
                            rows,
                            on_event.clone(),
                            rt_handle.clone(),
                        )
                        .map(Some);
                }

                let live = pool.list_live_tmux_sessions_cached(&socket, false);
                let matched = match_live_tmux_session(
                    live.iter().map(String::as_str),
                    &req.session_id,
                    req.pane_kind,
                )
                .or_else(|| {
                    // Cache miss bypass: re-query live tmux once in case the session just started.
                    let fresh = pool.list_live_tmux_sessions_cached(&socket, true);
                    match_live_tmux_session(
                        fresh.iter().map(String::as_str),
                        &req.session_id,
                        req.pane_kind,
                    )
                });

                if let Some(tmux_session) = matched {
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
                Ok(None)
            };

        match pref {
            MuxPreference::Tmux => {
                if let Some(res) = try_tmux(self, true)? {
                    return Ok(res);
                }
                if let Some(res) = try_native(self)? {
                    return Ok(res);
                }
                // Fallback to DirectPty when tmux isn't installed at all.
                if !tmux_available() {
                    return self.spawn_direct_pty(&req, &key, cols, rows, on_event, rt_handle);
                }
            }
            MuxPreference::Auto | MuxPreference::Native => {
                if let Some(res) = try_native(self)? {
                    return Ok(res);
                }
                // For Lazygit under Auto/Native: attach to existing tmux lazygit if already live,
                // otherwise spawn directly in `DirectPty` (ZERO tmux required!).
                if let Some(res) = try_tmux(self, false)? {
                    return Ok(res);
                }
                if req.pane_kind == PtyPaneKind::Lazygit || !tmux_available() {
                    return self.spawn_direct_pty(&req, &key, cols, rows, on_event, rt_handle);
                }
            }
            MuxPreference::Direct => unreachable!(),
        }

        // Neither muxd nor tmux had a live pane. If `tmux` IS installed and a daemon
        // is expected to own this pane, return a descriptive "No live ..." error so
        // `TerminalPane.tsx` can trigger `ensureSession`/`openTerminal` retry; if the
        // retry still finds no mux/tmux pane, callers can use DirectPty when tmux is absent.
        let sock_desc = if mux_native::probe_daemon(&native_sock).is_some() {
            format!("native mux: {}", native_sock.display())
        } else if tmux_available() {
            format!(
                "tmux socket: {}",
                self.resolve_tmux_socket_cached(Some(&cfg)).display_label()
            )
        } else {
            "direct-pty".to_string()
        };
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
        let mut attached = mux_native::attach_stream(sock, session_name, cols, rows)?;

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
            backend: MuxBackendKind::Native,
            session_name: session_name.to_string(),
            transport,
            sink,
            active_channel,
            replay_ring,
            alive,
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

        let mut cmd = CommandBuilder::new("tmux");
        socket.apply_to_pty_command(&mut cmd);
        cmd.arg("attach-session");
        cmd.arg("-t");
        cmd.arg(format!("={tmux_session}"));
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
            reader,
            Arc::clone(&active_channel),
            Arc::clone(&replay_ring),
            Arc::clone(&alive),
            sink.clone(),
            Arc::clone(&transport),
            "tmux client detached or session exited",
        )?;

        let warm = WarmPty {
            backend: MuxBackendKind::Tmux,
            session_name: tmux_session.to_string(),
            transport,
            sink,
            active_channel,
            replay_ring,
            alive,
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

        let cmd = build_direct_command(req)?;
        let label = format!("direct:{}:{}", req.pane_kind.as_str(), req.session_id);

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
        let sink = OutputSink::new(rt_handle, Arc::clone(&active_channel));

        let transport = Arc::new(WarmTransport::DirectPty {
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(Some(child)),
        });

        spawn_pty_reader_thread(
            key.to_string(),
            reader,
            Arc::clone(&active_channel),
            Arc::clone(&replay_ring),
            Arc::clone(&alive),
            sink.clone(),
            Arc::clone(&transport),
            "direct native PTY session exited",
        )?;

        let warm = WarmPty {
            backend: MuxBackendKind::Direct,
            session_name: label.clone(),
            transport,
            sink,
            active_channel,
            replay_ring,
            alive,
        };

        // Insert into `direct_entries` (immune to LRU eviction) and clean up any
        // replaced entry cleanly so zero children leak on concurrent attach!
        let replaced = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            pool.direct_entries.insert(key.to_string(), warm)
        };
        if let Some(old) = replaced {
            thread::spawn(move || old.terminate_owned());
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
                pool.evict_if_needed();
            }
            let prev = pool.entries.insert(key.clone(), warm);
            pool.touch(&key);
            prev
        };
        if let Some(old) = replaced {
            thread::spawn(move || old.detach_client());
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
    /// - For `NativeMux` / `Tmux`: closes attach client ONLY (backing session stays live).
    /// - For `DirectPty`: disconnects UI channel ONLY while alive (owned process keeps running!),
    ///   or removes & cleans up already-exited `DirectPty` entries so dead FDs/rings never leak.
    pub fn detach(&self, key: &str) {
        let (removed_attach, removed_dead_direct) = {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(direct) = pool.direct_entries.get(key) {
                if let Ok(mut ch) = direct.active_channel.lock() {
                    *ch = None;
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
        if let Some(pty) = removed_attach {
            thread::spawn(move || pty.detach_client());
        }
        if let Some(dead) = removed_dead_direct {
            thread::spawn(move || dead.terminate_owned());
        }
    }

    /// Explicitly detach attach clients AND terminate any Desktop-owned `DirectPty`
    /// processes for `session_id` across `pane_kinds` (invoked by `stop_session`,
    /// `delete_session`, `trash_session`, and `archive_session(kill_pane=true)`).
    pub fn terminate_direct_for_session(&self, session_id: &str, pane_kinds: &[PtyPaneKind]) {
        let mut to_detach = Vec::new();
        let mut to_terminate = Vec::new();
        {
            let mut pool = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for &kind in pane_kinds {
                let key = make_pty_key(session_id, kind);
                pool.lru.retain(|k| k != &key);
                if let Some(pty) = pool.entries.remove(&key) {
                    to_detach.push(pty);
                }
                if let Some(direct) = pool.direct_entries.remove(&key) {
                    to_terminate.push(direct);
                }
            }
        }
        if !to_detach.is_empty() || !to_terminate.is_empty() {
            thread::spawn(move || {
                for pty in to_detach {
                    pty.detach_client();
                }
                for direct in to_terminate {
                    direct.terminate_owned();
                }
            });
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
    mut reader: Box<dyn Read + Send>,
    active_channel: Arc<Mutex<Option<Channel<PtyEvent>>>>,
    replay_ring: Arc<Mutex<VecDeque<u8>>>,
    alive: Arc<AtomicBool>,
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

fn resolve_local_working_dir(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
        return trimmed.to_string();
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

/// Validate and parse an SSH destination string (`host`, `user@host`,
/// `user@host:2222`, `[::1]:2222`) into `(destination, optional_port)`.
/// Rejects leading `-`, whitespace, and control characters to block OpenSSH
/// option injection (`-oProxyCommand=...`).
fn parse_ssh_destination(raw: &str) -> Result<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("SSH host cannot be empty");
    }
    if trimmed.starts_with('-') {
        bail!("Invalid SSH host '{trimmed}': cannot start with '-'");
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("Invalid SSH host '{trimmed}': contains whitespace or control characters");
    }

    let (user_prefix, host_and_port) = match trimmed.rsplit_once('@') {
        Some((user, rest)) => {
            if user.is_empty() || user.starts_with('-') {
                bail!("Invalid SSH username in '{trimmed}'");
            }
            (Some(user), rest)
        }
        None => (None, trimmed),
    };

    let (host, port) = if let Some(after_open) = host_and_port.strip_prefix('[') {
        let Some((addr, tail)) = after_open.split_once(']') else {
            bail!("Invalid bracketed SSH host '{trimmed}'");
        };
        if addr.is_empty() || addr.starts_with('-') {
            bail!("Invalid SSH host '{trimmed}'");
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(port_str) = tail.strip_prefix(':') {
            let p = port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| anyhow!("Invalid SSH port '{port_str}' in '{trimmed}'"))?;
            Some(p)
        } else {
            bail!("Invalid SSH host suffix '{tail}' in '{trimmed}'");
        };
        (addr, port)
    } else if host_and_port.matches(':').count() == 1 {
        let (h, port_str) = host_and_port.split_once(':').unwrap();
        if h.is_empty() || h.starts_with('-') {
            bail!("Invalid SSH host '{trimmed}'");
        }
        let p = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| anyhow!("Invalid SSH port '{port_str}' in '{trimmed}'"))?;
        (h, Some(p))
    } else {
        if host_and_port.is_empty() || host_and_port.starts_with('-') {
            bail!("Invalid SSH host '{trimmed}'");
        }
        (host_and_port, None)
    };

    let dest = match user_prefix {
        Some(u) => format!("{u}@{host}"),
        None => host.to_string(),
    };
    Ok((dest, port))
}

fn build_direct_command(req: &AttachRequest) -> Result<CommandBuilder> {
    let local_cwd = resolve_local_working_dir(&req.working_dir);
    let mut cmd = match req.pane_kind {
        PtyPaneKind::Lazygit => CommandBuilder::new("lazygit"),
        PtyPaneKind::Terminal | PtyPaneKind::ContainerTerminal => {
            let shell = user_shell();
            let mut b = CommandBuilder::new(shell);
            b.arg("-l");
            b
        }
        PtyPaneKind::Agent => {
            if let Some(host) = req
                .ssh_host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let (dest, port) = parse_ssh_destination(host)?;
                let mut b = CommandBuilder::new("ssh");
                b.arg("-t");
                if let Some(p) = port {
                    b.arg("-p");
                    b.arg(p.to_string());
                }
                b.arg("--");
                b.arg(dest);
                let tool = req.tool.as_deref().unwrap_or("shell").trim();
                let remote_dir = req.working_dir.trim();
                let mut remote_parts = Vec::new();
                if !remote_dir.is_empty() && remote_dir != "~" {
                    remote_parts.push(format!("cd {}", shell_quote(remote_dir)));
                }
                if !tool.is_empty() && !tool.eq_ignore_ascii_case("shell") {
                    remote_parts.push(format!("exec {}", direct_tool_cmdline(tool, req.yolo_mode)));
                } else if !remote_parts.is_empty() {
                    remote_parts.push("exec \"${SHELL:-/bin/sh}\" -l".to_string());
                }
                if !remote_parts.is_empty() {
                    b.arg(remote_parts.join(" && "));
                }
                b
            } else {
                let tool = req.tool.as_deref().unwrap_or("shell").trim();
                build_local_tool_command(tool, req.yolo_mode)
            }
        }
    };

    cmd.cwd(local_cwd);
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
            let mut b = CommandBuilder::new("claude");
            if yolo {
                b.arg("--dangerously-skip-permissions");
            }
            b
        }
        "codex" => {
            let mut b = CommandBuilder::new("codex");
            if yolo {
                b.arg("--yolo");
            }
            b
        }
        "gemini" => {
            let mut b = CommandBuilder::new("gemini");
            if yolo {
                b.arg("--yolo");
            }
            b
        }
        "antigravity" => CommandBuilder::new("agy"),
        "cursor" => CommandBuilder::new("cursor-agent"),
        other => CommandBuilder::new(other),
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
            cols: 80,
            rows: 24,
            tool: Some("shell".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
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
                let dummy = WarmPty {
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
                };
                let dkey = format!("dummy-{i}:agent");
                guard.evict_if_needed();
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
            cols: 80,
            rows: 24,
            tool: Some("custom;id".into()),
            yolo_mode: false,
            ssh_host: Some("ubuntu@gpu-box:2222".into()),
            ssh_remote_tmux: false,
            profile: None,
        };
        let cmd = build_direct_command(&req).expect("valid ssh request");
        let argv: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[0], "ssh");
        assert_eq!(argv[1], "-t");
        assert_eq!(argv[2], "-p");
        assert_eq!(argv[3], "2222");
        assert_eq!(argv[4], "--");
        assert_eq!(argv[5], "ubuntu@gpu-box");
        assert!(argv[6].contains("exec 'custom;id'"));

        // Option injection fails `build_direct_command`.
        let bad = AttachRequest {
            ssh_host: Some("-oProxyCommand=id".into()),
            ..req
        };
        assert!(build_direct_command(&bad).is_err());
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
            cols: 80,
            rows: 24,
            tool: Some("true".into()),
            yolo_mode: false,
            ssh_host: None,
            ssh_remote_tmux: false,
            profile: None,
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
}
