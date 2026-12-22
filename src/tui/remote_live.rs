//! Non-blocking remote live-preview and live-send streaming client.
//!
//! Connects over a tunneled remote machine's loopback `gato serve` daemon to
//! `/sessions/{remote_id}/live-ws?observe=1` (or `/terminal/live-ws?index=0&observe=1`)
//! using `tokio-tungstenite` (under `--features serve`), inflating connection-lifetime
//! raw-deflate frames (`flate2`) into a single-slot `(content, PaneCursor)` mailbox
//! and waking the TUI render loop on arrival.
//!
//! In passive preview mode, the connection stays strictly in non-resizing observer
//! mode (`?observe=1`) so previewing a remote machine's chats never shrinks or steals
//! `@aoe_size_owner` from a local TUI on that machine. Entering live-send transitions
//! cleanly (`observe:false` -> `resize` -> `claim` -> `cadence:true`) and delivers raw
//! keystroke bytes as WebSocket binary frames; exiting live-send restores observer mode
//! (`observe:true` -> `cadence:false`), immediately releasing `@aoe_size_owner` remotely.
//!
//! Under `--no-default-features` (without `tokio-tungstenite`), falls back cleanly
//! to background `reqwest` polling of `GET /api/sessions/{id}/output?format=ansi`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(any(feature = "serve", test))]
use anyhow::{bail, Result};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::tmux::PaneCursor;
use crate::tui::remote_machines::RemoteDaemonEndpoint;

const DEFAULT_WINDOW_LINES: u32 = 80;
const MAX_WINDOW_LINES: u32 = 4000;
#[cfg(any(feature = "serve", test))]
const MAX_INFLATED_RECORD_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "serve")]
const CLOSE_CODE_PTY_DEAD: u16 = 4001;

/// Target specification for [`RemoteLiveClient::set_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLiveTarget {
    pub endpoint: RemoteDaemonEndpoint,
    pub remote_id: String,
    pub is_terminal_pane: bool,
}

/// Latest ANSI snapshot frame + authoritative cursor/mode flags received from
/// the remote daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLiveFrame {
    pub content: String,
    pub cursor: Option<PaneCursor>,
}

/// Connection state of [`RemoteLiveClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteLiveStatus {
    Idle,
    Connecting,
    Connected,
    Reconnecting,
}

enum LiveCmd {
    SetTarget(Option<RemoteLiveTarget>),
    SetWindowLines(u32),
    EnterLiveSend { cols: u16, rows: u16 },
    ExitLiveSend,
    ResizeLiveSend { cols: u16, rows: u16 },
    SendBytes(Vec<u8>),
}

struct SharedLiveState {
    latest_frame: Mutex<Option<RemoteLiveFrame>>,
    current_cursor: Mutex<Option<PaneCursor>>,
    clipboard: Mutex<Option<String>>,
    status: Mutex<RemoteLiveStatus>,
    lock_lost: AtomicBool,
    is_owner: AtomicBool,
    observing: AtomicBool,
    window_lines: AtomicU32,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl SharedLiveState {
    fn clear_for_retarget(&self) {
        if let Ok(mut g) = self.latest_frame.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.current_cursor.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.clipboard.lock() {
            *g = None;
        }
        self.lock_lost.store(false, Ordering::Relaxed);
        self.is_owner.store(false, Ordering::Relaxed);
        self.observing.store(true, Ordering::Relaxed);
    }

    fn set_status(&self, st: RemoteLiveStatus) {
        if let Ok(mut g) = self.status.lock() {
            *g = st;
        }
    }

    fn publish_frame(&self, content: String, cursor: Option<PaneCursor>) {
        if let Ok(mut g) = self.current_cursor.lock() {
            *g = cursor;
        }
        if let Ok(mut g) = self.latest_frame.lock() {
            *g = Some(RemoteLiveFrame { content, cursor });
        }
        (self.wake)();
    }

    #[cfg(feature = "serve")]
    fn publish_clipboard(&self, text: String) {
        if let Ok(mut g) = self.clipboard.lock() {
            *g = Some(text);
        }
        (self.wake)();
    }
}

/// Connection-lifetime raw-deflate frame decoder matching `FrameDeflater` in
/// `src/server/live_ws.rs` (`u32-LE length || UTF-8 JSON` records inside a
/// continuous sync-flushed raw-deflate stream).
#[cfg(any(feature = "serve", test))]
pub(crate) struct FrameInflater {
    stream: flate2::Decompress,
    plain: Vec<u8>,
}

#[cfg(any(feature = "serve", test))]
impl FrameInflater {
    pub(crate) fn new() -> Self {
        Self {
            stream: flate2::Decompress::new(false),
            plain: Vec::new(),
        }
    }

    /// Feed one compressed binary WS payload and extract any complete JSON
    /// frame records produced.
    pub(crate) fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<String>> {
        let mut consumed = 0usize;
        loop {
            self.plain.reserve(4096);
            let before_in = self.stream.total_in();
            let before_out = self.stream.total_out();
            let status = self.stream.decompress_vec(
                &chunk[consumed..],
                &mut self.plain,
                flate2::FlushDecompress::Sync,
            )?;
            let delta_in = (self.stream.total_in() - before_in) as usize;
            let delta_out = (self.stream.total_out() - before_out) as usize;
            consumed += delta_in;

            if self.plain.len() > MAX_INFLATED_RECORD_BYTES * 2 {
                bail!("inflated live-ws buffer exceeded safety limit");
            }
            if consumed == chunk.len() && self.plain.len() < self.plain.capacity() {
                break;
            }
            if delta_in == 0 && delta_out == 0 {
                if matches!(status, flate2::Status::BufError)
                    && self.plain.len() == self.plain.capacity()
                {
                    self.plain.reserve(8192);
                } else {
                    break;
                }
            }
        }

        let mut records = Vec::new();
        let mut pos = 0usize;
        while self.plain.len().saturating_sub(pos) >= 4 {
            let len = u32::from_le_bytes(self.plain[pos..pos + 4].try_into().unwrap()) as usize;
            if len > MAX_INFLATED_RECORD_BYTES {
                bail!("live-ws deflated frame length {len} exceeds maximum");
            }
            if self.plain.len() - pos - 4 < len {
                break;
            }
            let json = String::from_utf8(self.plain[pos + 4..pos + 4 + len].to_vec())?;
            records.push(json);
            pos += 4 + len;
        }
        if pos > 0 {
            self.plain.drain(..pos);
        }
        Ok(records)
    }
}

#[cfg(any(feature = "serve", test))]
#[derive(Debug, Deserialize)]
struct WireCursor {
    x: u16,
    y: u16,
}

#[cfg(any(feature = "serve", test))]
#[derive(Debug, Deserialize)]
struct WirePane0 {
    cols: u16,
    rows: u16,
}

#[cfg(any(feature = "serve", test))]
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ServerLiveMsg {
    #[serde(rename = "frame")]
    Frame {
        content: String,
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
        #[serde(default)]
        history: u32,
        #[serde(default)]
        cursor: Option<WireCursor>,
        #[serde(default, rename = "altScreen")]
        alt_screen: bool,
        #[serde(default)]
        mouse: bool,
        #[serde(default, rename = "mouseSgr")]
        mouse_sgr: bool,
        #[serde(default)]
        pane0: Option<WirePane0>,
    },
    #[serde(rename = "size_owner")]
    SizeOwner {
        is_owner: bool,
        #[serde(default)]
        observing: bool,
    },
    #[serde(rename = "clipboard")]
    Clipboard { text: String },
}

#[cfg(any(feature = "serve", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParsedServerEvent {
    Frame { content: String, cursor: PaneCursor },
    SizeOwner { is_owner: bool, observing: bool },
    Clipboard(String),
    Unknown,
}

/// Parse one server JSON message from `/sessions/{id}/live-ws`.
#[cfg(any(feature = "serve", test))]
pub(crate) fn parse_live_ws_json(raw: &str) -> ParsedServerEvent {
    let Ok(msg) = serde_json::from_str::<ServerLiveMsg>(raw) else {
        return ParsedServerEvent::Unknown;
    };
    match msg {
        ServerLiveMsg::Frame {
            content,
            cols,
            rows,
            history,
            cursor,
            alt_screen,
            mouse,
            mouse_sgr,
            pane0,
        } => {
            let (x, y, visible) = match cursor {
                Some(c) => (c.x, c.y, true),
                None => (0, 0, false),
            };
            let pane_cursor = PaneCursor {
                x,
                y,
                visible,
                pane_height: rows,
                history_size: history,
                pane_width: cols,
                alternate_on: alt_screen,
                mouse_tracking: mouse,
                mouse_sgr,
                mouse_all: false,
                position_reliable: cols > 0 && rows > 0,
                composite_pane0: pane0.map(|p| (p.cols, p.rows)),
            };
            ParsedServerEvent::Frame {
                content,
                cursor: pane_cursor,
            }
        }
        ServerLiveMsg::SizeOwner {
            is_owner,
            observing,
        } => ParsedServerEvent::SizeOwner {
            is_owner,
            observing,
        },
        ServerLiveMsg::Clipboard { text } => ParsedServerEvent::Clipboard(text),
    }
}

/// Long-lived, retargetable remote live-preview & live-send streaming handle.
pub struct RemoteLiveClient {
    shared: Arc<SharedLiveState>,
    cmd_tx: mpsc::UnboundedSender<LiveCmd>,
    current_target: Mutex<Option<RemoteLiveTarget>>,
    shutdown: CancellationToken,
    _drop_guard: DropGuard,
}

impl RemoteLiveClient {
    /// Spawn a background Tokio live-streaming worker. `wake` is invoked every
    /// time a new frame, clipboard write, or size-owner takeover arrives so the
    /// TUI event loop repaints immediately without busy-polling.
    pub fn spawn(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(SharedLiveState {
            latest_frame: Mutex::new(None),
            current_cursor: Mutex::new(None),
            clipboard: Mutex::new(None),
            status: Mutex::new(RemoteLiveStatus::Idle),
            lock_lost: AtomicBool::new(false),
            is_owner: AtomicBool::new(false),
            observing: AtomicBool::new(true),
            window_lines: AtomicU32::new(DEFAULT_WINDOW_LINES),
            wake,
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        let _drop_guard = shutdown.clone().drop_guard();

        let worker_shared = Arc::clone(&shared);
        let worker_shutdown = shutdown.clone();
        tokio::spawn(live_worker_loop(cmd_rx, worker_shared, worker_shutdown));

        Self {
            shared,
            cmd_tx,
            current_target: Mutex::new(None),
            shutdown,
            _drop_guard,
        }
    }

    /// Retarget the live stream to `target` (or `None` to idle and close the
    /// remote WebSocket). Idempotent when `target` is unchanged.
    pub fn set_target(&self, target: Option<RemoteLiveTarget>) {
        let changed = match self.current_target.lock() {
            Ok(mut guard) => {
                if *guard != target {
                    *guard = target.clone();
                    true
                } else {
                    false
                }
            }
            Err(_) => false,
        };
        if changed {
            self.shared.clear_for_retarget();
            self.shared.set_status(if target.is_some() {
                RemoteLiveStatus::Connecting
            } else {
                RemoteLiveStatus::Idle
            });
            let _ = self.cmd_tx.send(LiveCmd::SetTarget(target));
        }
    }

    /// Update the requested capture/scrollback line window (deduped via atomic
    /// compare so calling on every render frame is free).
    pub fn set_window_lines(&self, lines: u32) {
        let clamped = lines.clamp(DEFAULT_WINDOW_LINES, MAX_WINDOW_LINES);
        let prev = self.shared.window_lines.swap(clamped, Ordering::Relaxed);
        if prev != clamped {
            let _ = self.cmd_tx.send(LiveCmd::SetWindowLines(clamped));
        }
    }

    /// Enter active live-send mode: exits non-resizing observer mode, resizes
    /// the remote pane to `(cols, rows)`, claims `@aoe_size_owner`, and
    /// switches to fast capture cadence.
    pub fn enter_live_send(&self, cols: u16, rows: u16) {
        self.shared.lock_lost.store(false, Ordering::Relaxed);
        let _ = self.cmd_tx.send(LiveCmd::EnterLiveSend { cols, rows });
    }

    /// Exit active live-send mode: returns to non-resizing observer mode
    /// (`observe:true`, `cadence:false`), immediately releasing `@aoe_size_owner`
    /// on the remote machine while keeping passive preview frames flowing.
    pub fn exit_live_send(&self) {
        self.shared.lock_lost.store(false, Ordering::Relaxed);
        let _ = self.cmd_tx.send(LiveCmd::ExitLiveSend);
    }

    /// Resize the remote pane while active live-send owns the session.
    pub fn resize_live_send(&self, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 {
            let _ = self.cmd_tx.send(LiveCmd::ResizeLiveSend { cols, rows });
        }
    }

    /// Send raw terminal bytes (keystrokes / escapes / bracketed paste) over
    /// the active live-send WebSocket.
    pub fn send_bytes(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.cmd_tx.send(LiveCmd::SendBytes(bytes));
        }
    }

    /// Consume the newest frame published by the worker, if any.
    pub fn take_latest_frame(&self) -> Option<RemoteLiveFrame> {
        self.shared
            .latest_frame
            .lock()
            .ok()
            .and_then(|mut g| g.take())
    }

    /// Return the most recent [`PaneCursor`] for the current target (persists
    /// across frames until retarget).
    pub fn current_cursor(&self) -> Option<PaneCursor> {
        self.shared.current_cursor.lock().ok().and_then(|g| *g)
    }

    /// Consume the newest OSC 52 clipboard write emitted by the remote pane.
    pub fn take_clipboard(&self) -> Option<String> {
        self.shared.clipboard.lock().ok().and_then(|mut g| g.take())
    }

    /// True once another surface stole `@aoe_size_owner` while live-send was
    /// active. Sticky until `exit_live_send` / `enter_live_send` / `set_target`.
    pub fn lock_lost(&self) -> bool {
        self.shared.lock_lost.load(Ordering::Relaxed)
    }

    /// True when this client currently holds `@aoe_size_owner` remotely.
    pub fn is_owner(&self) -> bool {
        self.shared.is_owner.load(Ordering::Relaxed)
    }

    /// True when this client is in non-resizing observer mode.
    pub fn is_observing(&self) -> bool {
        self.shared.observing.load(Ordering::Relaxed)
    }

    /// Current connection state.
    pub fn status(&self) -> RemoteLiveStatus {
        self.shared
            .status
            .lock()
            .map(|g| *g)
            .unwrap_or(RemoteLiveStatus::Idle)
    }

    /// Stop the worker cleanly.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }
}

struct LiveSessionControl {
    live_send_active: bool,
    #[cfg_attr(not(feature = "serve"), allow(dead_code))]
    live_dims: Option<(u16, u16)>,
    window_lines: u32,
    #[cfg_attr(not(feature = "serve"), allow(dead_code))]
    was_confirmed_owner: bool,
}

impl Default for LiveSessionControl {
    fn default() -> Self {
        Self {
            live_send_active: false,
            live_dims: None,
            window_lines: DEFAULT_WINDOW_LINES,
            was_confirmed_owner: false,
        }
    }
}

#[cfg(feature = "serve")]
async fn live_worker_loop(
    mut cmd_rx: mpsc::UnboundedReceiver<LiveCmd>,
    shared: Arc<SharedLiveState>,
    shutdown: CancellationToken,
) {
    let mut target: Option<RemoteLiveTarget> = None;
    let mut ctrl = LiveSessionControl::default();

    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let Some(active_target) = target.clone() else {
            shared.set_status(RemoteLiveStatus::Idle);
            tokio::select! {
                _ = shutdown.cancelled() => break,
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    apply_idle_cmd(cmd, &mut target, &mut ctrl);
                }
            }
            continue;
        };

        let mut backoff_ms: u64 = 300;
        let mut target_changed = false;

        while !shutdown.is_cancelled() && !target_changed {
            shared.set_status(if backoff_ms == 300 {
                RemoteLiveStatus::Connecting
            } else {
                RemoteLiveStatus::Reconnecting
            });

            let outcome = run_ws_connection(
                &active_target,
                &mut cmd_rx,
                &mut target,
                &mut ctrl,
                &shared,
                &shutdown,
            )
            .await;

            match outcome {
                WsLoopExit::Shutdown => return,
                WsLoopExit::Retargeted => {
                    target_changed = true;
                }
                WsLoopExit::Disconnected {
                    pty_dead,
                    was_connected,
                } => {
                    if was_connected {
                        backoff_ms = 300;
                    }
                    shared.set_status(RemoteLiveStatus::Reconnecting);
                    let wait = if pty_dead {
                        Duration::from_secs(2)
                    } else {
                        let d = Duration::from_millis(backoff_ms);
                        backoff_ms = (backoff_ms * 2).min(5000);
                        d
                    };
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        cmd = cmd_rx.recv() => {
                            let Some(cmd) = cmd else { return };
                            if apply_idle_cmd(cmd, &mut target, &mut ctrl) {
                                target_changed = true;
                            }
                        }
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }
}

#[cfg(feature = "serve")]
enum WsLoopExit {
    Shutdown,
    Retargeted,
    Disconnected { pty_dead: bool, was_connected: bool },
}

fn apply_idle_cmd(
    cmd: LiveCmd,
    target: &mut Option<RemoteLiveTarget>,
    ctrl: &mut LiveSessionControl,
) -> bool {
    match cmd {
        LiveCmd::SetTarget(next) => {
            let changed = *target != next;
            *target = next;
            if changed {
                ctrl.live_send_active = false;
                ctrl.live_dims = None;
                ctrl.was_confirmed_owner = false;
            }
            changed
        }
        LiveCmd::SetWindowLines(lines) => {
            ctrl.window_lines = lines;
            false
        }
        LiveCmd::EnterLiveSend { cols, rows } => {
            ctrl.live_send_active = true;
            if cols > 0 && rows > 0 {
                ctrl.live_dims = Some((cols, rows));
            }
            ctrl.was_confirmed_owner = false;
            false
        }
        LiveCmd::ExitLiveSend => {
            ctrl.live_send_active = false;
            ctrl.was_confirmed_owner = false;
            false
        }
        LiveCmd::ResizeLiveSend { cols, rows } => {
            if cols > 0 && rows > 0 {
                ctrl.live_dims = Some((cols, rows));
            }
            false
        }
        LiveCmd::SendBytes(_) => false,
    }
}

#[cfg(feature = "serve")]
async fn run_ws_connection(
    active_target: &RemoteLiveTarget,
    cmd_rx: &mut mpsc::UnboundedReceiver<LiveCmd>,
    target_slot: &mut Option<RemoteLiveTarget>,
    ctrl: &mut LiveSessionControl,
    shared: &Arc<SharedLiveState>,
    shutdown: &CancellationToken,
) -> WsLoopExit {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message;

    let path = if active_target.is_terminal_pane {
        format!("/sessions/{}/terminal/live-ws", active_target.remote_id)
    } else {
        format!("/sessions/{}/live-ws", active_target.remote_id)
    };
    let query: Vec<(&str, &str)> = if active_target.is_terminal_pane {
        vec![("index", "0"), ("observe", "1")]
    } else {
        vec![("observe", "1")]
    };
    let url = active_target.endpoint.ws_url(&path, &query);
    let mut request = match url.into_client_request() {
        Ok(req) => req,
        Err(_) => {
            return WsLoopExit::Disconnected {
                pty_dead: false,
                was_connected: false,
            }
        }
    };
    if let Some(tok) = active_target
        .endpoint
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(val) = format!("Bearer {tok}").parse() {
            request.headers_mut().insert("authorization", val);
        }
    }

    let connect_fut = tokio::time::timeout(
        Duration::from_secs(6),
        tokio_tungstenite::connect_async(request),
    );
    tokio::pin!(connect_fut);
    let connect_res = loop {
        tokio::select! {
            _ = shutdown.cancelled() => return WsLoopExit::Shutdown,
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { return WsLoopExit::Shutdown };
                if apply_idle_cmd(cmd, target_slot, ctrl) {
                    return WsLoopExit::Retargeted;
                }
            }
            res = &mut connect_fut => break res,
        }
    };

    let Ok(Ok((mut ws, _))) = connect_res else {
        return WsLoopExit::Disconnected {
            pty_dead: false,
            was_connected: false,
        };
    };

    shared.set_status(RemoteLiveStatus::Connected);
    ctrl.was_confirmed_owner = false;

    // Advertise connection-lifetime raw-deflate compression and initial window.
    if ws
        .send(Message::Text(r#"{"type":"caps","deflate":true}"#.into()))
        .await
        .is_err()
    {
        return WsLoopExit::Disconnected {
            pty_dead: false,
            was_connected: true,
        };
    }
    let win_msg = serde_json::json!({
        "type": "window",
        "lines": ctrl.window_lines,
    })
    .to_string();
    if ws.send(Message::Text(win_msg.into())).await.is_err() {
        return WsLoopExit::Disconnected {
            pty_dead: false,
            was_connected: true,
        };
    }

    if ctrl.live_send_active {
        if send_enter_live_send_controls(&mut ws, ctrl.live_dims)
            .await
            .is_err()
        {
            return WsLoopExit::Disconnected {
                pty_dead: false,
                was_connected: true,
            };
        }
    } else if ws
        .send(Message::Text(r#"{"type":"cadence","fast":false}"#.into()))
        .await
        .is_err()
    {
        return WsLoopExit::Disconnected {
            pty_dead: false,
            was_connected: true,
        };
    }

    let mut inflater = FrameInflater::new();

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                let _ = ws.send(Message::Close(None)).await;
                return WsLoopExit::Shutdown;
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    let _ = ws.send(Message::Close(None)).await;
                    return WsLoopExit::Shutdown;
                };
                match cmd {
                    LiveCmd::SetTarget(next) => {
                        if *target_slot != next {
                            if ctrl.live_send_active {
                                let _ = ws.send(Message::Text(r#"{"type":"observe","observe":true}"#.into())).await;
                            }
                            let _ = ws.send(Message::Close(None)).await;
                            *target_slot = next;
                            ctrl.live_send_active = false;
                            ctrl.live_dims = None;
                            ctrl.was_confirmed_owner = false;
                            return WsLoopExit::Retargeted;
                        }
                    }
                    LiveCmd::SetWindowLines(lines) => {
                        ctrl.window_lines = lines;
                        let msg = serde_json::json!({"type": "window", "lines": lines}).to_string();
                        if ws.send(Message::Text(msg.into())).await.is_err() {
                            return WsLoopExit::Disconnected {
                                pty_dead: false,
                                was_connected: true,
                            };
                        }
                    }
                    LiveCmd::EnterLiveSend { cols, rows } => {
                        ctrl.live_send_active = true;
                        ctrl.was_confirmed_owner = false;
                        if cols > 0 && rows > 0 {
                            ctrl.live_dims = Some((cols, rows));
                        }
                        if send_enter_live_send_controls(&mut ws, ctrl.live_dims).await.is_err() {
                            return WsLoopExit::Disconnected {
                                pty_dead: false,
                                was_connected: true,
                            };
                        }
                    }
                    LiveCmd::ExitLiveSend => {
                        ctrl.live_send_active = false;
                        ctrl.was_confirmed_owner = false;
                        if ws.send(Message::Text(r#"{"type":"observe","observe":true}"#.into())).await.is_err()
                            || ws.send(Message::Text(r#"{"type":"cadence","fast":false}"#.into())).await.is_err()
                        {
                            return WsLoopExit::Disconnected {
                                pty_dead: false,
                                was_connected: true,
                            };
                        }
                    }
                    LiveCmd::ResizeLiveSend { cols, rows } => {
                        if cols > 0 && rows > 0 {
                            ctrl.live_dims = Some((cols, rows));
                            if ctrl.live_send_active {
                                let msg = serde_json::json!({
                                    "type": "resize",
                                    "cols": cols,
                                    "rows": rows,
                                })
                                .to_string();
                                if ws.send(Message::Text(msg.into())).await.is_err() {
                                    return WsLoopExit::Disconnected {
                                        pty_dead: false,
                                        was_connected: true,
                                    };
                                }
                            }
                        }
                    }
                    LiveCmd::SendBytes(bytes) => {
                        if ws.send(Message::Binary(bytes.into())).await.is_err() {
                            return WsLoopExit::Disconnected {
                                pty_dead: false,
                                was_connected: true,
                            };
                        }
                    }
                }
            }
            next = ws.next() => {
                match next {
                    Some(Ok(Message::Text(text))) => {
                        apply_server_json(&text, ctrl, shared);
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        match inflater.push_chunk(&bytes) {
                            Ok(records) => {
                                for rec in records {
                                    apply_server_json(&rec, ctrl, shared);
                                }
                            }
                            Err(_) => {
                                return WsLoopExit::Disconnected {
                                    pty_dead: false,
                                    was_connected: true,
                                };
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        let pty_dead = frame
                            .as_ref()
                            .is_some_and(|f| u16::from(f.code) == CLOSE_CODE_PTY_DEAD);
                        return WsLoopExit::Disconnected {
                            pty_dead,
                            was_connected: true,
                        };
                    }
                    Some(Err(_)) | None => {
                        return WsLoopExit::Disconnected {
                            pty_dead: false,
                            was_connected: true,
                        };
                    }
                }
            }
        }
    }
}

#[cfg(feature = "serve")]
async fn send_enter_live_send_controls<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    dims: Option<(u16, u16)>,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    ws.send(Message::Text(
        r#"{"type":"observe","observe":false}"#.into(),
    ))
    .await?;
    if let Some((cols, rows)) = dims {
        if cols > 0 && rows > 0 {
            let resize_msg = serde_json::json!({
                "type": "resize",
                "cols": cols,
                "rows": rows,
            })
            .to_string();
            ws.send(Message::Text(resize_msg.into())).await?;
        }
    }
    ws.send(Message::Text(r#"{"type":"claim"}"#.into())).await?;
    ws.send(Message::Text(r#"{"type":"cadence","fast":true}"#.into()))
        .await?;
    Ok(())
}

#[cfg(feature = "serve")]
fn apply_server_json(raw: &str, ctrl: &mut LiveSessionControl, shared: &Arc<SharedLiveState>) {
    match parse_live_ws_json(raw) {
        ParsedServerEvent::Frame { content, cursor } => {
            shared.publish_frame(content, Some(cursor));
        }
        ParsedServerEvent::SizeOwner {
            is_owner,
            observing,
        } => {
            shared.is_owner.store(is_owner, Ordering::Relaxed);
            shared.observing.store(observing, Ordering::Relaxed);
            if ctrl.live_send_active {
                if is_owner {
                    ctrl.was_confirmed_owner = true;
                } else if ctrl.was_confirmed_owner && !observing {
                    shared.lock_lost.store(true, Ordering::Relaxed);
                    (shared.wake)();
                }
            }
        }
        ParsedServerEvent::Clipboard(text) => {
            shared.publish_clipboard(text);
        }
        ParsedServerEvent::Unknown => {}
    }
}

/// Fallback HTTP polling worker for lean `--no-default-features` builds that do
/// not compile `tokio-tungstenite`.
#[cfg(not(feature = "serve"))]
async fn live_worker_loop(
    mut cmd_rx: mpsc::UnboundedReceiver<LiveCmd>,
    shared: Arc<SharedLiveState>,
    shutdown: CancellationToken,
) {
    #[derive(Deserialize)]
    struct OutputResp {
        #[serde(default)]
        content: String,
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut target: Option<RemoteLiveTarget> = None;
    let mut ctrl = LiveSessionControl::default();
    let mut last_content: Option<String> = None;

    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let Some(active) = target.clone() else {
            shared.set_status(RemoteLiveStatus::Idle);
            tokio::select! {
                _ = shutdown.cancelled() => break,
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    if apply_idle_cmd(cmd, &mut target, &mut ctrl) {
                        last_content = None;
                    }
                }
            }
            continue;
        };

        let url = format!(
            "{}?format=ansi&lines={}",
            active
                .endpoint
                .api_url(&format!("/api/sessions/{}/output", active.remote_id)),
            ctrl.window_lines.min(2000)
        );
        let mut req = client.get(&url).timeout(Duration::from_secs(3));
        if let Some(tok) = active
            .endpoint
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req = req.bearer_auth(tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                shared.set_status(RemoteLiveStatus::Connected);
                if let Ok(parsed) = resp.json::<OutputResp>().await {
                    if last_content.as_deref() != Some(parsed.content.as_str()) {
                        last_content = Some(parsed.content.clone());
                        shared.publish_frame(parsed.content, None);
                    }
                }
            }
            _ => {
                shared.set_status(RemoteLiveStatus::Reconnecting);
            }
        }

        let cadence = if ctrl.live_send_active {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(250)
        };
        tokio::select! {
            _ = shutdown.cancelled() => break,
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    LiveCmd::SendBytes(bytes) => {
                        if let Ok(text) = String::from_utf8(bytes) {
                            let send_url = active
                                .endpoint
                                .api_url(&format!("/api/sessions/{}/send", active.remote_id));
                            let mut sreq = client
                                .post(send_url)
                                .timeout(Duration::from_secs(5))
                                .json(&serde_json::json!({ "message": text }));
                            if let Some(tok) = active.endpoint.token.as_deref() {
                                sreq = sreq.bearer_auth(tok);
                            }
                            let _ = sreq.send().await;
                        }
                    }
                    other => {
                        if apply_idle_cmd(other, &mut target, &mut ctrl) {
                            last_content = None;
                        }
                    }
                }
            }
            _ = tokio::time::sleep(cadence) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deflate_record(stream: &mut flate2::Compress, json: &str) -> Vec<u8> {
        let mut input = Vec::with_capacity(4 + json.len());
        input.extend_from_slice(&(json.len() as u32).to_le_bytes());
        input.extend_from_slice(json.as_bytes());
        let mut out = Vec::with_capacity(input.len() / 2 + 64);
        let mut consumed = 0usize;
        loop {
            out.reserve(1024);
            let before = stream.total_in();
            stream
                .compress_vec(&input[consumed..], &mut out, flate2::FlushCompress::Sync)
                .unwrap();
            consumed += (stream.total_in() - before) as usize;
            if consumed == input.len() && out.len() < out.capacity() {
                return out;
            }
        }
    }

    #[test]
    fn frame_inflater_round_trips_multi_frame_raw_deflate_stream() {
        let mut deflater = flate2::Compress::new(flate2::Compression::fast(), false);
        let mut inflater = FrameInflater::new();

        let msg1 = r#"{"type":"frame","content":"hello p16 line 1\nline 2","cols":80,"rows":24,"history":100,"cursor":{"x":4,"y":1},"altScreen":false,"mouse":false,"mouseSgr":false}"#;
        let msg2 = r#"{"type":"frame","content":"hello p16 line 1\nline 2\nline 3","cols":80,"rows":24,"history":101,"cursor":null,"altScreen":true,"mouse":true,"mouseSgr":true}"#;

        let c1 = deflate_record(&mut deflater, msg1);
        let c2 = deflate_record(&mut deflater, msg2);

        // Feed chunk 1 split across two byte slices to verify partial buffering.
        let mid = c1.len() / 2;
        let mut out = inflater.push_chunk(&c1[..mid]).unwrap();
        out.extend(inflater.push_chunk(&c1[mid..]).unwrap());
        assert_eq!(out, vec![msg1.to_string()]);

        // Feed chunk 2 sharing the connection-lifetime deflate dictionary.
        let out2 = inflater.push_chunk(&c2).unwrap();
        assert_eq!(out2, vec![msg2.to_string()]);
    }

    #[test]
    fn frame_inflater_drains_large_highly_compressible_frame_in_one_chunk() {
        let mut deflater = flate2::Compress::new(flate2::Compression::fast(), false);
        let mut inflater = FrameInflater::new();

        // 100 KiB of highly repetitive scrollback compresses to < 1 KiB; the
        // inflater must keep draining zlib even after consuming all input bytes
        // when its output buffer fills to capacity.
        let big_body = "scrollback line with repeated padding 0123456789\n".repeat(2200);
        let msg = serde_json::json!({
            "type": "frame",
            "content": big_body,
            "cols": 120,
            "rows": 40,
            "history": 2200,
            "cursor": { "x": 0, "y": 39 },
            "altScreen": false,
            "mouse": false,
            "mouseSgr": false,
        })
        .to_string();

        let compressed = deflate_record(&mut deflater, &msg);
        assert!(compressed.len() < 4096, "expected high compression ratio");
        let records = inflater.push_chunk(&compressed).unwrap();
        assert_eq!(records, vec![msg]);
    }

    #[test]
    fn parse_live_ws_json_decodes_frame_size_owner_and_clipboard() {
        let frame_ev = parse_live_ws_json(
            r#"{"type":"frame","content":"\u001b[32mok\u001b[0m","cols":100,"rows":40,"history":500,"cursor":{"x":7,"y":12},"altScreen":true,"mouse":true,"mouseSgr":true,"pane0":{"cols":50,"rows":40}}"#,
        );
        match frame_ev {
            ParsedServerEvent::Frame { content, cursor } => {
                assert_eq!(content, "\x1b[32mok\x1b[0m");
                assert!(cursor.visible);
                assert_eq!(cursor.x, 7);
                assert_eq!(cursor.y, 12);
                assert_eq!(cursor.pane_width, 100);
                assert_eq!(cursor.pane_height, 40);
                assert_eq!(cursor.history_size, 500);
                assert!(cursor.alternate_on);
                assert!(cursor.mouse_tracking);
                assert!(cursor.mouse_sgr);
                assert!(cursor.position_reliable);
                assert_eq!(cursor.composite_pane0, Some((50, 40)));
            }
            other => panic!("expected Frame, got {other:?}"),
        }

        assert_eq!(
            parse_live_ws_json(r#"{"type":"size_owner","is_owner":false,"observing":true}"#),
            ParsedServerEvent::SizeOwner {
                is_owner: false,
                observing: true
            }
        );
        assert_eq!(
            parse_live_ws_json(r#"{"type":"clipboard","text":"copied text"}"#),
            ParsedServerEvent::Clipboard("copied text".to_string())
        );
        assert_eq!(
            parse_live_ws_json(r#"{"type":"future_unknown"}"#),
            ParsedServerEvent::Unknown
        );
    }

    #[cfg(feature = "serve")]
    #[tokio::test]
    async fn mock_live_ws_streams_deflated_frames_live_send_and_takeover() {
        use axum::extract::ws::{Message as AxumMsg, WebSocket, WebSocketUpgrade};
        use axum::extract::Query;
        use axum::routing::get;
        use axum::Router;
        use futures_util::StreamExt;
        use std::sync::atomic::AtomicUsize;

        #[derive(Deserialize)]
        struct Q {
            observe: Option<String>,
            token: Option<String>,
        }

        let received_controls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let received_bytes: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let ctrl_log = Arc::clone(&received_controls);
        let bytes_log = Arc::clone(&received_bytes);

        let app = Router::new().route(
            "/sessions/{id}/live-ws",
            get(move |ws: WebSocketUpgrade, Query(q): Query<Q>| {
                let ctrl_log = Arc::clone(&ctrl_log);
                let bytes_log = Arc::clone(&bytes_log);
                async move {
                    assert_eq!(q.observe.as_deref(), Some("1"));
                    assert_eq!(q.token.as_deref(), Some("tok123"));
                    ws.on_upgrade(move |mut socket: WebSocket| async move {
                        let mut deflater =
                            flate2::Compress::new(flate2::Compression::fast(), false);
                        let _ = socket
                            .send(AxumMsg::Text(
                                r#"{"type":"size_owner","is_owner":false,"observing":true}"#.into(),
                            ))
                            .await;

                        while let Some(Ok(msg)) = socket.next().await {
                            match msg {
                                AxumMsg::Text(t) => {
                                    let s = t.to_string();
                                    ctrl_log.lock().unwrap().push(s.clone());
                                    if s.contains(r#""deflate":true"#) {
                                        let frame = r#"{"type":"frame","content":"remote p16 ready","cols":90,"rows":30,"history":12,"cursor":{"x":2,"y":3},"altScreen":false,"mouse":false,"mouseSgr":false}"#;
                                        let compressed = deflate_record(&mut deflater, frame);
                                        let _ = socket.send(AxumMsg::Binary(compressed.into())).await;
                                        let _ = socket
                                            .send(AxumMsg::Text(
                                                r#"{"type":"clipboard","text":"clip-from-p16"}"#
                                                    .into(),
                                            ))
                                            .await;
                                    } else if s.contains(r#""type":"claim""#) {
                                        let _ = socket
                                            .send(AxumMsg::Text(
                                                r#"{"type":"size_owner","is_owner":true,"observing":false}"#
                                                    .into(),
                                            ))
                                            .await;
                                    } else if s.contains(r#""observe":true"#) {
                                        let _ = socket
                                            .send(AxumMsg::Text(
                                                r#"{"type":"size_owner","is_owner":false,"observing":true}"#
                                                    .into(),
                                            ))
                                            .await;
                                    }
                                }
                                AxumMsg::Binary(b) => {
                                    bytes_log.lock().unwrap().push(b.to_vec());
                                    // Simulate another surface taking over after input lands.
                                    let _ = socket
                                        .send(AxumMsg::Text(
                                            r#"{"type":"size_owner","is_owner":false,"observing":false}"#
                                                .into(),
                                        ))
                                        .await;
                                }
                                AxumMsg::Close(_) => break,
                                _ => {}
                            }
                        }
                    })
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let wake_hits = Arc::new(AtomicUsize::new(0));
        let wake_hits_cb = Arc::clone(&wake_hits);
        let client = RemoteLiveClient::spawn(Arc::new(move || {
            wake_hits_cb.fetch_add(1, Ordering::Relaxed);
        }));

        client.set_target(Some(RemoteLiveTarget {
            endpoint: RemoteDaemonEndpoint {
                base_url: format!("http://{addr}"),
                token: Some("tok123".to_string()),
                remote_bin: None,
                via: None,
            },
            remote_id: "fb44b305731d43a2".to_string(),
            is_terminal_pane: false,
        }));

        // Wait for compressed frame + clipboard arrival.
        let mut got_frame = None;
        for _ in 0..50 {
            if let Some(f) = client.take_latest_frame() {
                got_frame = Some(f);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let frame = got_frame.expect("must receive deflated frame");
        assert_eq!(frame.content, "remote p16 ready");
        let cur = client.current_cursor().expect("cursor populated");
        assert_eq!(
            (cur.x, cur.y, cur.pane_width, cur.pane_height),
            (2, 3, 90, 30)
        );
        assert_eq!(client.take_clipboard().as_deref(), Some("clip-from-p16"));
        assert!(wake_hits.load(Ordering::Relaxed) >= 1);
        assert!(!client.lock_lost());

        // Enter live-send, wait for owner confirmation, send keystroke bytes, observe takeover.
        client.enter_live_send(100, 35);
        for _ in 0..50 {
            if client.is_owner() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(client.is_owner());
        client.send_bytes(b"ls\r".to_vec());

        for _ in 0..50 {
            if client.lock_lost() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(client.lock_lost(), "takeover must flip lock_lost");
        assert_eq!(
            received_bytes.lock().unwrap().as_slice(),
            &[b"ls\r".to_vec()]
        );

        client.exit_live_send();
        for _ in 0..50 {
            if client.is_observing() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(client.is_observing());
        assert!(!client.lock_lost());

        let ctrls = received_controls.lock().unwrap().clone();
        assert!(ctrls.iter().any(|c| c.contains(r#""deflate":true"#)));
        assert!(ctrls.iter().any(|c| c.contains(r#""observe":false"#)));
        assert!(ctrls.iter().any(|c| c.contains(r#""cols":100"#)));
        assert!(ctrls.iter().any(|c| c.contains(r#""type":"claim""#)));
        assert!(ctrls.iter().any(|c| c.contains(r#""observe":true"#)));

        client.set_target(None);
        client.shutdown();
        server.abort();
    }

    #[cfg(not(feature = "serve"))]
    #[tokio::test]
    async fn http_output_fallback_polls_and_sends_bytes() {
        use axum::routing::{get, post};
        use axum::{Json, Router};
        use std::sync::atomic::AtomicUsize;

        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_ref = Arc::clone(&sent);

        let app = Router::new()
            .route(
                "/api/sessions/{id}/output",
                get(|| async {
                    Json(serde_json::json!({
                        "content": "\u{1b}[32mhttp fallback ok\u{1b}[0m"
                    }))
                }),
            )
            .route(
                "/api/sessions/{id}/send",
                post(move |Json(body): Json<serde_json::Value>| {
                    let sent_ref = Arc::clone(&sent_ref);
                    async move {
                        if let Some(m) = body.get("message").and_then(|v| v.as_str()) {
                            sent_ref.lock().unwrap().push(m.to_string());
                        }
                        axum::http::StatusCode::OK
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let client = RemoteLiveClient::spawn(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        }));
        client.set_target(Some(RemoteLiveTarget {
            endpoint: RemoteDaemonEndpoint {
                base_url: format!("http://{addr}"),
                token: Some("tok".to_string()),
                remote_bin: None,
                via: None,
            },
            remote_id: "sess1".to_string(),
            is_terminal_pane: false,
        }));

        let mut got = None;
        for _ in 0..50 {
            if let Some(frame) = client.take_latest_frame() {
                got = Some(frame);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let frame = got.expect("HTTP fallback must deliver output frame");
        assert_eq!(frame.content, "\x1b[32mhttp fallback ok\x1b[0m");
        assert!(wakes.load(Ordering::Relaxed) >= 1);

        client.send_bytes(b"ping".to_vec());
        for _ in 0..50 {
            if !sent.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(sent.lock().unwrap().as_slice(), &["ping".to_string()]);

        client.shutdown();
        server.abort();
    }
}
