//! Native Ghostty/PTY multiplexer (`gato __muxd`) Unix domain socket client.
//!
//! Speaks the exact wire protocol implemented on Gato's `feat/ghostty-mux` branch:
//! - Framing: `[len: u32 BE][tag: u8][payload: len - 1]` (max 16 MiB)
//! - `FRAME_CONTROL` (`0x01`): UTF-8 JSON `ClientReq` / `DaemonResp`
//!   (`#[serde(tag = "type", content = "data", rename_all = "snake_case")]`)
//! - `FRAME_RAW` (`0x02`): zero-overhead raw PTY bytes bidirectionally
//! - Socket precedence:
//!   1. `GATO_MUX_SOCKET` environment override
//!   2. `<app_dir>/mux.sock` when within macOS's `sun_path` budget (`<= 96` bytes)
//!   3. `/tmp/gato-mux-<euid>.sock` fallback
//!
//! Attaching over this Unix socket requires ZERO `tmux` binary and ZERO local
//! `portable-pty` double-PTY overhead: raw PTY bytes stream straight from
//! `gato __muxd` into Tauri's `Channel<PtyEvent>`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// Environment variable selecting the Gato CLI multiplexer backend (`native` or `tmux`).
pub const GATO_MUX_ENV: &str = "GATO_MUX";

/// Environment variable overriding the native mux daemon Unix socket path.
pub const GATO_MUX_SOCKET_ENV: &str = "GATO_MUX_SOCKET";

/// Control frame tag: UTF-8 JSON-encoded [`ClientReq`] or [`DaemonResp`].
pub const FRAME_CONTROL: u8 = 0x01;

/// Raw PTY byte-stream frame tag.
pub const FRAME_RAW: u8 = 0x02;

/// Maximum permitted wire frame payload length (including the 1-byte tag): 16 MiB.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Conservative upper bound on Unix domain socket path bytes so `bind`/`connect`
/// never trips macOS's 104-byte `sockaddr_un.sun_path` limit.
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 96;

const PROBE_TIMEOUT: Duration = Duration::from_millis(450);
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const ATTACH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Role of an attached or resizing client (`Fullscreen > Web > Preview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    Preview,
    Web,
    Fullscreen,
}

/// Output format for [`ClientReq::Capture`], matching `src/mux/protocol.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormat {
    Plain,
    Ansi,
    Vt,
}

/// Subset of terminal/DEC private modes returned in `DaemonResp::Snapshot`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtModes {
    #[serde(default)]
    pub alternate_screen: bool,
    #[serde(default)]
    pub application_cursor: bool,
    #[serde(default)]
    pub bracketed_paste: bool,
    #[serde(default)]
    pub mouse_any: bool,
    #[serde(default)]
    pub mouse_sgr: bool,
    #[serde(default)]
    pub synchronized_update: bool,
    #[serde(default)]
    pub cursor_visible: bool,
}

/// Parameters for spawning a new managed PTY session in `gato __muxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub name: String,
    pub working_dir: String,
    pub command: Option<String>,
    pub env: HashMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_lines: Option<usize>,
}

/// Minimal subset of `gato __muxd` `PaneMeta` needed to tell whether a pane is
/// live vs exited (`remain-on-exit`), matching `src/mux/protocol.rs::PaneMeta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneStatusMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub dead: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
}

/// Control request sent to `gato __muxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientReq {
    Ping,
    Spawn(SpawnRequest),
    Kill {
        name: String,
    },
    List,
    Metadata {
        names: Option<Vec<String>>,
    },
    Capture {
        name: String,
        lines: Option<usize>,
        format: CaptureFormat,
        include_scrollback: bool,
    },
    SendKeys {
        name: String,
        tokens: Vec<String>,
        literal: bool,
        enter_delay_ms: Option<u64>,
    },
    Resize {
        name: String,
        cols: u16,
        rows: u16,
        role: ClientRole,
        owner: Option<String>,
    },
    Attach {
        name: String,
        role: ClientRole,
        cols: u16,
        rows: u16,
        want_snapshot: bool,
    },
    Detach,
}

/// Control response or async notification received from `gato __muxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DaemonResp {
    Pong {
        pid: u32,
        #[serde(default)]
        vt_backend: String,
        #[serde(default)]
        ghostty_lib: Option<String>,
        #[serde(default)]
        pane_count: usize,
    },
    Ok,
    Err {
        #[serde(default)]
        message: String,
    },
    Sessions(Vec<String>),
    MetadataBatch(Vec<PaneStatusMeta>),
    Captured {
        #[serde(default)]
        text: String,
        #[serde(default)]
        modes: VtModes,
        #[serde(default)]
        dead: bool,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    Snapshot {
        #[serde(default)]
        vt_bytes: Vec<u8>,
        #[serde(default)]
        modes: VtModes,
        #[serde(default)]
        dead: bool,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    Resized {
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
    },
    Clipboard {
        #[serde(default)]
        name: String,
        #[serde(default)]
        text: String,
    },
    Exited {
        #[serde(default)]
        name: String,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    /// Forward-compatible catch-all for any future daemon control event.
    #[serde(other)]
    Unknown,
}

/// Metadata returned by [`probe_daemon`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PongInfo {
    pub pid: u32,
    pub vt_backend: String,
    pub ghostty_lib: Option<String>,
    pub pane_count: usize,
}

/// Initial screen snapshot received when attaching to a `gato __muxd` pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachSnapshot {
    pub vt_bytes: Vec<u8>,
    pub alternate_screen: bool,
    pub dead: bool,
    pub exit_code: Option<i32>,
}

/// Pure socket-path resolution matching `gato/src/mux/mod.rs::socket_path`.
pub fn resolve_native_mux_socket_with(
    env_override: Option<&str>,
    app_dir: &Path,
    euid: u32,
) -> PathBuf {
    if let Some(explicit) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(explicit);
    }
    let candidate = app_dir.join("mux.sock");
    if candidate.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
        return candidate;
    }
    PathBuf::from(format!("/tmp/gato-mux-{euid}.sock"))
}

/// Resolve the active Unix socket path for `gato __muxd` on this host.
pub fn resolve_native_mux_socket(app_dir: &Path) -> PathBuf {
    let env_val = std::env::var(GATO_MUX_SOCKET_ENV).ok();
    #[cfg(unix)]
    let euid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let euid = 0u32;
    resolve_native_mux_socket_with(env_val.as_deref(), app_dir, euid)
}

/// Build the full VT rehydration byte sequence matching `gato/src/mux/attach.rs::write_rehydration`.
pub fn build_rehydration_bytes(vt_bytes: &[u8], alternate_screen: bool) -> Vec<u8> {
    let prefix: &[u8] = if alternate_screen {
        b"\x1b[?1049h\x1b[0m\x1b[2J\x1b[H"
    } else {
        b"\x1b[0m\x1b[2J\x1b[H"
    };
    let mut out = Vec::with_capacity(prefix.len() + vt_bytes.len());
    out.extend_from_slice(prefix);
    out.extend_from_slice(vt_bytes);
    out
}

// ============================================================================
// Wire Framing Helpers
// ============================================================================

pub fn encode_frame(tag: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let body_len = payload
        .len()
        .checked_add(1)
        .context("mux frame length overflow")?;
    if body_len > MAX_FRAME_LEN {
        bail!("mux frame too large: {body_len} bytes (max {MAX_FRAME_LEN})");
    }
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.push(tag);
    out.extend_from_slice(payload);
    Ok(out)
}

pub fn decode_frame(body: &[u8]) -> Result<(u8, &[u8])> {
    if body.is_empty() {
        bail!("empty mux wire frame");
    }
    if body.len() > MAX_FRAME_LEN {
        bail!(
            "mux frame too large: {} bytes (max {MAX_FRAME_LEN})",
            body.len()
        );
    }
    let tag = body[0];
    if tag != FRAME_CONTROL && tag != FRAME_RAW {
        bail!("unknown mux frame tag: 0x{tag:02x}");
    }
    Ok((tag, &body[1..]))
}

pub fn write_frame_sync<W: Write>(writer: &mut W, tag: u8, payload: &[u8]) -> Result<()> {
    let frame = encode_frame(tag, payload)?;
    writer.write_all(&frame).context("write mux frame")?;
    writer.flush().context("flush mux frame")?;
    Ok(())
}

pub fn write_control_sync<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<()> {
    let json = serde_json::to_vec(msg).context("serialize mux control message")?;
    write_frame_sync(writer, FRAME_CONTROL, &json)
}

pub fn write_raw_sync<W: Write>(writer: &mut W, data: &[u8]) -> Result<()> {
    write_frame_sync(writer, FRAME_RAW, data)
}

pub fn read_frame_sync<R: Read>(reader: &mut R) -> Result<Option<(u8, Vec<u8>)>> {
    let mut len_buf = [0u8; 4];
    let mut read = 0usize;
    while read < 4 {
        match reader.read(&mut len_buf[read..]) {
            Ok(0) => {
                if read == 0 {
                    return Ok(None);
                }
                bail!("unexpected EOF reading mux frame header ({read}/4 bytes)");
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).context("read mux frame header"),
        }
    }

    let body_len = u32::from_be_bytes(len_buf) as usize;
    if body_len == 0 {
        bail!("zero-length mux wire frame");
    }
    if body_len > MAX_FRAME_LEN {
        bail!("mux frame length {body_len} exceeds maximum {MAX_FRAME_LEN}");
    }

    let mut body = vec![0u8; body_len];
    reader
        .read_exact(&mut body)
        .context("read mux frame payload")?;
    let (tag, payload) = decode_frame(&body)?;
    Ok(Some((tag, payload.to_vec())))
}

pub fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> Result<T> {
    serde_json::from_slice(payload).context("deserialize mux control message")
}

pub fn read_control_sync<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T> {
    let Some((tag, payload)) = read_frame_sync(reader)? else {
        bail!("unexpected EOF waiting for mux control frame");
    };
    if tag != FRAME_CONTROL {
        bail!("expected mux control frame (0x{FRAME_CONTROL:02x}), got 0x{tag:02x}");
    }
    decode_control(&payload)
}

/// Tolerantly decode a daemon control payload, returning `DaemonResp::Unknown`
/// for unrecognized future message variants so live streams never break.
pub fn decode_daemon_resp(payload: &[u8]) -> Result<DaemonResp> {
    match serde_json::from_slice::<DaemonResp>(payload) {
        Ok(resp) => Ok(resp),
        Err(first_err) => {
            // Check whether it is valid JSON with an unknown `type` tag.
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(payload) {
                if val.get("type").and_then(|v| v.as_str()).is_some() {
                    return Ok(DaemonResp::Unknown);
                }
            }
            Err(first_err).context("deserialize mux daemon response")
        }
    }
}

// ============================================================================
// Unix Domain Socket RPC & Streaming Attach Client
// ============================================================================

/// Read and tolerantly decode the next daemon control response synchronously.
/// Recognizes all known `DaemonResp` variants while treating unknown future
/// variants (even with a `"data"` payload) as `DaemonResp::Unknown`.
pub fn read_daemon_resp_sync<R: Read>(reader: &mut R) -> Result<DaemonResp> {
    let Some((tag, payload)) = read_frame_sync(reader)? else {
        bail!("unexpected EOF waiting for mux control frame");
    };
    if tag != FRAME_CONTROL {
        bail!("expected mux control frame (0x{FRAME_CONTROL:02x}), got 0x{tag:02x}");
    }
    decode_daemon_resp(&payload)
}

#[cfg(unix)]
pub struct NativeAttachedStream {
    pub snapshot: AttachSnapshot,
    pub reader: std::os::unix::net::UnixStream,
    pub writer: std::os::unix::net::UnixStream,
}

#[cfg(unix)]
fn probe_daemon_stream(stream: &mut std::os::unix::net::UnixStream) -> Result<PongInfo> {
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    write_control_sync(stream, &ClientReq::Ping)?;
    match read_daemon_resp_sync(stream)? {
        DaemonResp::Pong {
            pid,
            vt_backend,
            ghostty_lib,
            pane_count,
        } => Ok(PongInfo {
            pid,
            vt_backend,
            ghostty_lib,
            pane_count,
        }),
        DaemonResp::Err { message } => bail!("mux ping error: {message}"),
        other => bail!("unexpected ping response: {other:?}"),
    }
}

/// Fast-path probe returning a detailed `Result` (used internally and in tests).
#[cfg(unix)]
pub fn probe_daemon_res(sock: &Path) -> Result<PongInfo> {
    if !sock.exists() {
        bail!("mux socket does not exist: {}", sock.display());
    }
    let mut stream = std::os::unix::net::UnixStream::connect(sock)
        .with_context(|| format!("connect mux socket {}", sock.display()))?;
    probe_daemon_stream(&mut stream)
}

/// Fast-path probe: returns `Some(PongInfo)` if `gato __muxd` is listening and
/// responds to `Ping` on `sock`. When `sock` does not exist, returns `None`
/// immediately via `exists()` (~10µs, zero subprocesses).
#[cfg(unix)]
pub fn probe_daemon(sock: &Path) -> Option<PongInfo> {
    probe_daemon_res(sock).ok()
}

#[cfg(not(unix))]
pub fn probe_daemon(_sock: &Path) -> Option<PongInfo> {
    None
}

#[cfg(unix)]
fn list_sessions_stream(stream: &mut std::os::unix::net::UnixStream) -> Result<Vec<String>> {
    let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
    write_control_sync(stream, &ClientReq::List)?;
    match read_daemon_resp_sync(stream)? {
        DaemonResp::Sessions(list) => Ok(list),
        DaemonResp::Err { message } => bail!("mux list error: {message}"),
        other => bail!("unexpected response to mux List: {other:?}"),
    }
}

/// List all live pane names hosted by `gato __muxd` on `sock`.
/// Returns `Ok(Vec::new())` when no daemon socket is present.
#[cfg(unix)]
pub fn list_sessions(sock: &Path) -> Result<Vec<String>> {
    if !sock.exists() {
        return Ok(Vec::new());
    }
    let mut stream = match std::os::unix::net::UnixStream::connect(sock) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e).with_context(|| format!("connect mux socket {}", sock.display())),
    };
    list_sessions_stream(&mut stream)
}

#[cfg(not(unix))]
pub fn list_sessions(_sock: &Path) -> Result<Vec<String>> {
    Ok(Vec::new())
}

#[cfg(unix)]
fn is_pane_alive_stream(stream: &mut std::os::unix::net::UnixStream, name: &str) -> Result<bool> {
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    write_control_sync(
        stream,
        &ClientReq::Metadata {
            names: Some(vec![name.to_string()]),
        },
    )?;
    match read_daemon_resp_sync(stream)? {
        DaemonResp::MetadataBatch(metas) => Ok(metas
            .into_iter()
            .find(|m| m.name == name)
            .is_some_and(|m| !m.dead)),
        DaemonResp::Err { message } => bail!("mux metadata error: {message}"),
        other => bail!("unexpected response to mux Metadata: {other:?}"),
    }
}

/// Check whether `name` exists and is currently alive (`dead == false`) in
/// `gato __muxd` on `sock`. Returns `Ok(false)` if missing, dead (`remain-on-exit`),
/// or if the daemon socket is unavailable.
#[cfg(unix)]
pub fn is_pane_alive(sock: &Path, name: &str) -> Result<bool> {
    if !sock.exists() {
        return Ok(false);
    }
    let mut stream = match std::os::unix::net::UnixStream::connect(sock) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false);
        }
        Err(e) => return Err(e).with_context(|| format!("connect mux socket {}", sock.display())),
    };
    is_pane_alive_stream(&mut stream, name)
}

#[cfg(not(unix))]
pub fn is_pane_alive(_sock: &Path, _name: &str) -> Result<bool> {
    Ok(false)
}

#[cfg(unix)]
fn list_pane_metadata_stream(
    stream: &mut std::os::unix::net::UnixStream,
) -> Result<Vec<PaneStatusMeta>> {
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    write_control_sync(stream, &ClientReq::Metadata { names: None })?;
    match read_daemon_resp_sync(stream)? {
        DaemonResp::MetadataBatch(metas) => Ok(metas),
        DaemonResp::Err { message } => bail!("mux metadata error: {message}"),
        other => bail!("unexpected response to mux Metadata(all): {other:?}"),
    }
}

/// Fetch metadata (`name`, `dead`, `exit_code`) for EVERY pane hosted by
/// `gato __muxd` in a single Unix-socket round-trip (~0.14 ms).
///
/// Returns `Ok(None)` when the daemon socket is absent or refused (so callers
/// simultaneously learn whether `gato __muxd` is running without an extra `Ping`
/// or `List` round-trip!).
#[cfg(unix)]
pub fn list_pane_metadata(sock: &Path) -> Result<Option<Vec<PaneStatusMeta>>> {
    if !sock.exists() {
        return Ok(None);
    }
    let mut stream = match std::os::unix::net::UnixStream::connect(sock) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("connect mux socket {}", sock.display())),
    };
    list_pane_metadata_stream(&mut stream).map(Some)
}

#[cfg(not(unix))]
pub fn list_pane_metadata(_sock: &Path) -> Result<Option<Vec<PaneStatusMeta>>> {
    Ok(None)
}

#[cfg(unix)]
fn spawn_session_stream(
    stream: &mut std::os::unix::net::UnixStream,
    req: SpawnRequest,
) -> Result<()> {
    let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
    write_control_sync(stream, &ClientReq::Spawn(req))?;
    match read_daemon_resp_sync(stream)? {
        DaemonResp::Ok => Ok(()),
        DaemonResp::Err { message } => bail!("mux spawn error: {message}"),
        other => bail!("unexpected response to mux Spawn: {other:?}"),
    }
}

/// Spawn a new managed pane in `gato __muxd` on `sock`.
#[cfg(unix)]
pub fn spawn_session(sock: &Path, req: SpawnRequest) -> Result<()> {
    let mut stream = std::os::unix::net::UnixStream::connect(sock)
        .with_context(|| format!("connect mux socket {}", sock.display()))?;
    spawn_session_stream(&mut stream, req)
}

#[cfg(not(unix))]
pub fn spawn_session(_sock: &Path, _req: SpawnRequest) -> Result<()> {
    bail!("native mux daemon is only supported on Unix")
}

#[cfg(unix)]
pub(crate) fn attach_on_stream(
    mut stream: std::os::unix::net::UnixStream,
    name: &str,
    cols: u16,
    rows: u16,
) -> Result<NativeAttachedStream> {
    let _ = stream.set_read_timeout(Some(ATTACH_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(ATTACH_HANDSHAKE_TIMEOUT));

    let req = ClientReq::Attach {
        name: name.to_string(),
        role: ClientRole::Fullscreen,
        cols,
        rows,
        want_snapshot: true,
    };
    write_control_sync(&mut stream, &req)
        .with_context(|| format!("send Attach for mux session '{name}'"))?;

    let snapshot = {
        let mut awaited = None;
        for _ in 0..8 {
            match read_daemon_resp_sync(&mut stream)
                .with_context(|| format!("read initial Snapshot for mux session '{name}'"))?
            {
                DaemonResp::Snapshot {
                    vt_bytes,
                    modes,
                    dead,
                    exit_code,
                } => {
                    awaited = Some(AttachSnapshot {
                        vt_bytes,
                        alternate_screen: modes.alternate_screen,
                        dead,
                        exit_code,
                    });
                    break;
                }
                DaemonResp::Err { message } => bail!("mux attach '{name}' failed: {message}"),
                DaemonResp::Resized { .. }
                | DaemonResp::Clipboard { .. }
                | DaemonResp::Ok
                | DaemonResp::Unknown => continue,
                other => bail!("unexpected response attaching to mux session '{name}': {other:?}"),
            }
        }
        awaited
            .with_context(|| format!("did not receive initial Snapshot for mux session '{name}'"))?
    };

    // Blocking reads on dedicated reader thread; bounded writes on writer clone.
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let writer = stream
        .try_clone()
        .context("clone UnixStream for mux writer")?;

    Ok(NativeAttachedStream {
        snapshot,
        reader: stream,
        writer,
    })
}

/// Attach full-duplex to pane `name` on `sock` with `ClientRole::Fullscreen`
/// and `want_snapshot: true`.
#[cfg(unix)]
pub fn attach_stream(
    sock: &Path,
    name: &str,
    cols: u16,
    rows: u16,
) -> Result<NativeAttachedStream> {
    let stream = std::os::unix::net::UnixStream::connect(sock)
        .with_context(|| format!("connect mux socket {}", sock.display()))?;
    attach_on_stream(stream, name, cols, rows)
}

#[cfg(unix)]
fn capture_vt_snapshot_stream(
    stream: &mut std::os::unix::net::UnixStream,
    name: &str,
) -> Result<AttachSnapshot> {
    let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
    write_control_sync(
        stream,
        &ClientReq::Capture {
            name: name.to_string(),
            lines: None,
            format: CaptureFormat::Vt,
            include_scrollback: false,
        },
    )
    .with_context(|| format!("send Capture(Vt) for mux session '{name}'"))?;
    match read_daemon_resp_sync(stream)
        .with_context(|| format!("read Captured(Vt) for mux session '{name}'"))?
    {
        DaemonResp::Captured {
            text,
            modes,
            dead,
            exit_code,
        } => Ok(AttachSnapshot {
            vt_bytes: text.into_bytes(),
            alternate_screen: modes.alternate_screen,
            dead,
            exit_code,
        }),
        DaemonResp::Err { message } => bail!("mux capture '{name}' failed: {message}"),
        other => bail!("unexpected response to mux Capture for '{name}': {other:?}"),
    }
}

/// Fetch an authoritative VT rehydration snapshot for live pane `name` via a
/// lightweight one-shot `ClientReq::Capture { format: CaptureFormat::Vt }` RPC.
/// Used on warm re-attach so fullscreen TUIs rehydrate cleanly without replay
/// ring truncation or missing alternate-screen state.
#[cfg(unix)]
pub fn capture_vt_snapshot(sock: &Path, name: &str) -> Result<AttachSnapshot> {
    let mut stream = std::os::unix::net::UnixStream::connect(sock)
        .with_context(|| format!("connect mux socket {}", sock.display()))?;
    capture_vt_snapshot_stream(&mut stream, name)
}

#[cfg(not(unix))]
pub fn capture_vt_snapshot(_sock: &Path, _name: &str) -> Result<AttachSnapshot> {
    bail!("native mux daemon is only supported on Unix")
}

/// Deliver literal UTF-8 keystrokes (WITHOUT DECSET 2004 bracketed paste) to a
/// live `gato __muxd` pane followed by `enter_delay_ms` and Enter (`\r`).
#[cfg(unix)]
pub fn send_keys_literal(sock: &Path, name: &str, text: &str, enter_delay_ms: u64) -> Result<()> {
    let mut stream = std::os::unix::net::UnixStream::connect(sock)
        .with_context(|| format!("connect mux socket {}", sock.display()))?;
    let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
    write_control_sync(
        &mut stream,
        &ClientReq::SendKeys {
            name: name.to_string(),
            tokens: vec![text.to_string()],
            literal: true,
            enter_delay_ms: Some(enter_delay_ms),
        },
    )
    .with_context(|| format!("send SendKeys(literal) for mux session '{name}'"))?;
    match read_daemon_resp_sync(&mut stream)
        .with_context(|| format!("read SendKeys response for mux session '{name}'"))?
    {
        DaemonResp::Ok => Ok(()),
        DaemonResp::Err { message } => bail!("mux send_keys '{name}' failed: {message}"),
        other => bail!("unexpected response to mux SendKeys for '{name}': {other:?}"),
    }
}

#[cfg(not(unix))]
pub fn send_keys_literal(
    _sock: &Path,
    _name: &str,
    _text: &str,
    _enter_delay_ms: u64,
) -> Result<()> {
    bail!("native mux daemon is only supported on Unix")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn resolves_native_socket_path_with_macos_sun_path_budget() {
        // 1. Explicit env override always wins.
        assert_eq!(
            resolve_native_mux_socket_with(Some("/tmp/custom-mux.sock"), Path::new("/a"), 501),
            PathBuf::from("/tmp/custom-mux.sock")
        );

        // 2. Short `<app_dir>/mux.sock` stays inside app_dir.
        assert_eq!(
            resolve_native_mux_socket_with(None, Path::new("/Users/dev/.gato"), 501),
            PathBuf::from("/Users/dev/.gato/mux.sock")
        );

        // 3. Over-long app_dir falls back to `/tmp/gato-mux-<euid>.sock`.
        let long_dir = PathBuf::from(format!("/{}", "a".repeat(100)));
        assert_eq!(
            resolve_native_mux_socket_with(None, &long_dir, 501),
            PathBuf::from("/tmp/gato-mux-501.sock")
        );
    }

    #[test]
    fn frame_codec_roundtrips_and_rejects_malformed_frames() {
        let raw = encode_frame(FRAME_RAW, b"\x1b[32mok\x1b[0m").unwrap();
        let mut cursor = Cursor::new(raw);
        let (tag, payload) = read_frame_sync(&mut cursor).unwrap().unwrap();
        assert_eq!(tag, FRAME_RAW);
        assert_eq!(payload, b"\x1b[32mok\x1b[0m");
        assert!(read_frame_sync(&mut cursor).unwrap().is_none());

        assert!(decode_frame(&[]).is_err());
        assert!(decode_frame(&[0x7f, 1, 2]).is_err());

        let oversized = ((MAX_FRAME_LEN as u32) + 1).to_be_bytes();
        let mut bad = Cursor::new(oversized.as_slice());
        assert!(read_frame_sync(&mut bad).is_err());
    }

    #[test]
    fn decodes_unknown_future_daemon_control_variant_without_error() {
        let future = br#"{"type":"future_metric","data":{"fps":120}}"#;
        assert_eq!(decode_daemon_resp(future).unwrap(), DaemonResp::Unknown);
    }

    #[cfg(unix)]
    #[test]
    fn mock_unix_daemon_ping_list_spawn_attach_stream_resize_detach() {
        use std::os::unix::net::UnixStream;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let observed = Arc::new(Mutex::new(Vec::<String>::new()));

        let serve_one = |mut stream: UnixStream, obs_srv: Arc<Mutex<Vec<String>>>| {
            thread::spawn(move || {
                let req: ClientReq = read_control_sync(&mut stream).expect("read req");
                match req {
                    ClientReq::Ping => {
                        obs_srv.lock().unwrap().push("ping".into());
                        write_control_sync(
                            &mut stream,
                            &DaemonResp::Pong {
                                pid: 4242,
                                vt_backend: "libghostty-vt".into(),
                                ghostty_lib: Some("/opt/homebrew/lib/libghostty-vt.dylib".into()),
                                pane_count: 1,
                            },
                        )
                        .unwrap();
                    }
                    ClientReq::List => {
                        obs_srv.lock().unwrap().push("list".into());
                        write_control_sync(
                            &mut stream,
                            &DaemonResp::Sessions(vec!["aoe_demo_12345678".into()]),
                        )
                        .unwrap();
                    }
                    ClientReq::Spawn(sp) => {
                        obs_srv.lock().unwrap().push(format!("spawn:{}", sp.name));
                        write_control_sync(&mut stream, &DaemonResp::Ok).unwrap();
                    }
                    ClientReq::Capture {
                        name,
                        format: CaptureFormat::Vt,
                        ..
                    } => {
                        obs_srv.lock().unwrap().push(format!("capture:{name}"));
                        write_control_sync(
                            &mut stream,
                            &DaemonResp::Captured {
                                text: "captured-vt-screen".into(),
                                modes: VtModes {
                                    alternate_screen: true,
                                    cursor_visible: true,
                                    ..VtModes::default()
                                },
                                dead: false,
                                exit_code: None,
                            },
                        )
                        .unwrap();
                    }
                    ClientReq::Attach {
                        name,
                        role,
                        cols,
                        rows,
                        want_snapshot,
                    } => {
                        assert_eq!(name, "aoe_demo_12345678");
                        assert_eq!(role, ClientRole::Fullscreen);
                        assert_eq!((cols, rows), (120, 36));
                        assert!(want_snapshot);
                        obs_srv.lock().unwrap().push("attach".into());

                        write_control_sync(
                            &mut stream,
                            &DaemonResp::Snapshot {
                                vt_bytes: b"snapshot-body".to_vec(),
                                modes: VtModes {
                                    alternate_screen: false,
                                    cursor_visible: true,
                                    ..VtModes::default()
                                },
                                dead: false,
                                exit_code: None,
                            },
                        )
                        .unwrap();

                        // Read raw stdin bytes from client and echo them back as FRAME_RAW.
                        let (tag, payload) = read_frame_sync(&mut stream).unwrap().unwrap();
                        assert_eq!(tag, FRAME_RAW);
                        assert_eq!(payload, b"ls\r");
                        write_raw_sync(&mut stream, b"README.md\r\n").unwrap();

                        // Read Resize control frame and acknowledge with Ok.
                        let resize_req: ClientReq = read_control_sync(&mut stream).unwrap();
                        assert!(matches!(
                            resize_req,
                            ClientReq::Resize {
                                cols: 140,
                                rows: 42,
                                role: ClientRole::Fullscreen,
                                ..
                            }
                        ));
                        write_control_sync(&mut stream, &DaemonResp::Ok).unwrap();

                        // Emit async Clipboard notification + read Detach control frame.
                        write_control_sync(
                            &mut stream,
                            &DaemonResp::Clipboard {
                                name: "aoe_demo_12345678".into(),
                                text: "copied".into(),
                            },
                        )
                        .unwrap();

                        let detach_req: ClientReq = read_control_sync(&mut stream).unwrap();
                        assert_eq!(detach_req, ClientReq::Detach);
                        write_control_sync(&mut stream, &DaemonResp::Ok).unwrap();
                    }
                    other => panic!("unexpected req: {other:?}"),
                }
            })
        };

        // 1. Ping over real kernel UnixStream pair (works inside strict sandboxes too).
        let (mut c1, s1) = UnixStream::pair().expect("unix pair 1");
        let t1 = serve_one(s1, Arc::clone(&observed));
        let pong = probe_daemon_stream(&mut c1).expect("pong");
        t1.join().unwrap();
        assert_eq!(pong.pid, 4242);
        assert_eq!(pong.vt_backend, "libghostty-vt");
        assert_eq!(pong.pane_count, 1);

        // 2. List
        let (mut c2, s2) = UnixStream::pair().expect("unix pair 2");
        let t2 = serve_one(s2, Arc::clone(&observed));
        let sessions = list_sessions_stream(&mut c2).expect("list");
        t2.join().unwrap();
        assert_eq!(sessions, vec!["aoe_demo_12345678"]);

        // 3. Spawn
        let (mut c3, s3) = UnixStream::pair().expect("unix pair 3");
        let t3 = serve_one(s3, Arc::clone(&observed));
        spawn_session_stream(
            &mut c3,
            SpawnRequest {
                name: "aoe_tool_lazygit_demo_12345678".into(),
                working_dir: "/tmp".into(),
                command: Some("lazygit".into()),
                env: HashMap::new(),
                cols: 100,
                rows: 30,
                scrollback_lines: None,
            },
        )
        .expect("spawn");
        t3.join().unwrap();

        // 4. Attach -> Snapshot -> Raw I/O -> Resize -> Clipboard -> Detach
        let (c4, s4) = UnixStream::pair().expect("unix pair 4");
        let t4 = serve_one(s4, Arc::clone(&observed));
        let mut attached = attach_on_stream(c4, "aoe_demo_12345678", 120, 36).expect("attach");
        assert_eq!(attached.snapshot.vt_bytes, b"snapshot-body");
        assert!(!attached.snapshot.dead);

        write_raw_sync(&mut attached.writer, b"ls\r").expect("write raw");
        let (tag, out) = read_frame_sync(&mut attached.reader)
            .expect("read raw")
            .expect("frame");
        assert_eq!(tag, FRAME_RAW);
        assert_eq!(out, b"README.md\r\n");

        write_control_sync(
            &mut attached.writer,
            &ClientReq::Resize {
                name: "aoe_demo_12345678".into(),
                cols: 140,
                rows: 42,
                role: ClientRole::Fullscreen,
                owner: None,
            },
        )
        .expect("resize");
        let (ack_tag, ack_body) = read_frame_sync(&mut attached.reader)
            .expect("read ack")
            .expect("frame");
        assert_eq!(ack_tag, FRAME_CONTROL);
        assert_eq!(decode_daemon_resp(&ack_body).unwrap(), DaemonResp::Ok);

        let (clip_tag, clip_body) = read_frame_sync(&mut attached.reader)
            .expect("read clipboard")
            .expect("frame");
        assert_eq!(clip_tag, FRAME_CONTROL);
        assert_eq!(
            decode_daemon_resp(&clip_body).unwrap(),
            DaemonResp::Clipboard {
                name: "aoe_demo_12345678".into(),
                text: "copied".into(),
            }
        );

        write_control_sync(&mut attached.writer, &ClientReq::Detach).expect("detach");
        let (det_tag, det_body) = read_frame_sync(&mut attached.reader)
            .expect("read detach ack")
            .expect("frame");
        assert_eq!(det_tag, FRAME_CONTROL);
        assert_eq!(decode_daemon_resp(&det_body).unwrap(), DaemonResp::Ok);

        t4.join().expect("server thread finished");

        // 5. Capture(Vt) authoritative warm re-attach snapshot
        let (mut c5, s5) = UnixStream::pair().expect("unix pair 5");
        let t5 = serve_one(s5, Arc::clone(&observed));
        let cap = capture_vt_snapshot_stream(&mut c5, "aoe_demo_12345678").expect("capture");
        t5.join().unwrap();
        assert_eq!(cap.vt_bytes, b"captured-vt-screen");
        assert!(cap.alternate_screen);
        assert!(!cap.dead);

        assert_eq!(
            *observed.lock().unwrap(),
            vec![
                "ping",
                "list",
                "spawn:aoe_tool_lazygit_demo_12345678",
                "attach",
                "capture:aoe_demo_12345678"
            ]
        );
    }

    #[test]
    fn decodes_live_gato_muxd_snapshot_captured_and_resized_wire_payloads() {
        let live_snapshot = br#"{
            "type": "snapshot",
            "data": {
                "vt_bytes": [27, 91, 50, 74, 104, 105],
                "ansi_rows": "",
                "total_lines": 2042,
                "cursor": {"row": 3, "col": 2, "visible": true},
                "modes": {
                    "alternate_screen": false,
                    "application_cursor": false,
                    "bracketed_paste": true,
                    "mouse_any": false,
                    "mouse_sgr": false,
                    "synchronized_update": false,
                    "cursor_visible": true
                },
                "cols": 149,
                "rows": 42,
                "history_size": 2000,
                "dead": false,
                "exit_code": null
            }
        }"#;
        let snap = decode_daemon_resp(live_snapshot).expect("decode live snapshot");
        assert!(matches!(
            snap,
            DaemonResp::Snapshot {
                ref vt_bytes,
                dead: false,
                exit_code: None,
                ..
            } if vt_bytes == b"\x1b[2Jhi"
        ));

        let live_captured = br#"{
            "type": "captured",
            "data": {
                "text": "ok",
                "total_lines": 42,
                "cursor": {"row": 0, "col": 2, "visible": true},
                "modes": {
                    "alternate_screen": true,
                    "application_cursor": false,
                    "bracketed_paste": false,
                    "mouse_any": false,
                    "mouse_sgr": false,
                    "synchronized_update": false,
                    "cursor_visible": true
                },
                "cols": 120,
                "rows": 42,
                "history_size": 0,
                "dead": false,
                "exit_code": null
            }
        }"#;
        let cap = decode_daemon_resp(live_captured).expect("decode live captured");
        assert!(matches!(
            cap,
            DaemonResp::Captured {
                ref text,
                modes: VtModes { alternate_screen: true, .. },
                dead: false,
                exit_code: None,
            } if text == "ok"
        ));

        let resized = br#"{"type":"resized","data":{"cols":120,"rows":40}}"#;
        assert_eq!(
            decode_daemon_resp(resized).expect("decode resized"),
            DaemonResp::Resized {
                cols: 120,
                rows: 40
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn attach_handshake_tolerates_leading_async_control_frames() {
        use std::os::unix::net::UnixStream;
        use std::thread;

        let (c1, mut s1) = UnixStream::pair().unwrap();
        let t1 = thread::spawn(move || {
            let _req: ClientReq = read_control_sync(&mut s1).unwrap();
            write_control_sync(
                &mut s1,
                &DaemonResp::Resized {
                    cols: 120,
                    rows: 36,
                },
            )
            .unwrap();
            write_frame_sync(
                &mut s1,
                FRAME_CONTROL,
                br#"{"type":"future_event","data":{"seq":1}}"#,
            )
            .unwrap();
            write_control_sync(
                &mut s1,
                &DaemonResp::Snapshot {
                    vt_bytes: b"ready".to_vec(),
                    modes: VtModes::default(),
                    dead: false,
                    exit_code: None,
                },
            )
            .unwrap();
        });
        let attached = attach_on_stream(c1, "aoe_demo_12345678", 120, 36).expect("attach");
        t1.join().unwrap();
        assert_eq!(attached.snapshot.vt_bytes, b"ready");
    }

    #[cfg(unix)]
    #[test]
    fn metadata_batch_distinguishes_live_and_dead_muxd_panes() {
        use std::os::unix::net::UnixStream;
        use std::thread;

        let live_wire = br#"{
            "type": "metadata_batch",
            "data": [{
                "name": "aoe_app_814ea3c4",
                "dead": false,
                "exit_code": null,
                "current_command": "agy",
                "pid": 12345,
                "slave_tty": "/dev/ttys004",
                "title": "aoe-app",
                "created_at_ms": 1700000000000,
                "last_activity_secs": 1700000005,
                "cols": 130,
                "rows": 38,
                "attached_clients": 0,
                "modes": {"alternate_screen": false, "cursor_visible": true},
                "cursor": {"row": 5, "col": 0, "visible": true},
                "history_size": 100,
                "start_command_protected": false
            }]
        }"#;
        let dead_wire = br#"{
            "type": "metadata_batch",
            "data": [{
                "name": "aoe_dead_deadbeef",
                "dead": true,
                "exit_code": 0,
                "current_command": "zsh",
                "pid": null,
                "slave_tty": null,
                "title": "dead",
                "created_at_ms": 1700000000000,
                "last_activity_secs": 1700000005,
                "cols": 80,
                "rows": 24,
                "attached_clients": 0,
                "modes": {},
                "cursor": {"row": 0, "col": 0, "visible": true},
                "history_size": 0,
                "start_command_protected": false
            }]
        }"#;

        let (mut c1, mut s1) = UnixStream::pair().unwrap();
        let t1 = thread::spawn(move || {
            let req: ClientReq = read_control_sync(&mut s1).unwrap();
            assert_eq!(
                req,
                ClientReq::Metadata {
                    names: Some(vec!["aoe_app_814ea3c4".into()])
                }
            );
            write_frame_sync(&mut s1, FRAME_CONTROL, live_wire).unwrap();
        });
        assert!(is_pane_alive_stream(&mut c1, "aoe_app_814ea3c4").unwrap());
        t1.join().unwrap();

        let (mut c2, mut s2) = UnixStream::pair().unwrap();
        let t2 = thread::spawn(move || {
            let _req: ClientReq = read_control_sync(&mut s2).unwrap();
            write_frame_sync(&mut s2, FRAME_CONTROL, dead_wire).unwrap();
        });
        assert!(!is_pane_alive_stream(&mut c2, "aoe_dead_deadbeef").unwrap());
        t2.join().unwrap();

        // Single-round-trip `list_pane_metadata_stream` sends `Metadata { names: None }`.
        let (mut c3, mut s3) = UnixStream::pair().unwrap();
        let t3 = thread::spawn(move || {
            let req: ClientReq = read_control_sync(&mut s3).unwrap();
            assert_eq!(req, ClientReq::Metadata { names: None });
            write_frame_sync(&mut s3, FRAME_CONTROL, live_wire).unwrap();
        });
        let metas = list_pane_metadata_stream(&mut c3).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "aoe_app_814ea3c4");
        assert!(!metas[0].dead);
        t3.join().unwrap();

        // Missing socket returns Ok(None) immediately with zero error.
        let missing = PathBuf::from("/tmp/gato-nonexistent-mux-meta-test.sock");
        assert_eq!(list_pane_metadata(&missing).unwrap(), None);
    }
}
