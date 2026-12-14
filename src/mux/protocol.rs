//! Wire protocol between the native PTY multiplexer daemon (`gato __muxd`)
//! and its clients (sync RPCs, live preview/OSC 52 subscribers, fullscreen attach).
//!
//! All messages travel over a single Unix domain socket using 4-byte big-endian
//! length-prefixed framing (`[len: u32 BE][tag: u8][payload: len - 1]`).
//!
//! - [`FRAME_CONTROL`] (`0x01`): UTF-8 JSON [`ClientReq`] or [`DaemonResp`].
//! - [`FRAME_RAW`] (`0x02`): Zero-overhead raw PTY bytes (post-`Attach` stdin
//!   from client to daemon, or PTY stdout from daemon to attached clients).

use std::collections::HashMap;
use std::io::{IoSlice, Read, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio_util::codec::LengthDelimitedCodec;

use super::vt_backend::{ProgramStatus, ShellPromptPhase, TerminalProgress, VtCursor, VtModes};

/// Current schema version for serialized [`HandoverState`] snapshots.
pub const HANDOVER_SCHEMA_VERSION: u32 = 1;

/// Maximum raw PTY output bytes buffered per pane during a daemon handover
/// freeze (4 MiB, matching bounded write/replay budgets).
pub const HANDOVER_BUFFER_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Control frame tag: UTF-8 JSON-encoded [`ClientReq`] or [`DaemonResp`].
pub const FRAME_CONTROL: u8 = 0x01;

/// Raw PTY byte-stream frame tag: binary payload carried directly between
/// attached clients and the managed pane's PTY master fd.
pub const FRAME_RAW: u8 = 0x02;

/// Maximum permitted wire frame payload length (including the 1-byte tag): 16 MiB.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Role of an attached or resizing client, ordered from lowest to highest
/// resize priority (`Fullscreen > Web > Preview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    /// Passive TUI preview pane or OSC 52 observer.
    Preview,
    /// Web UI live terminal viewer.
    Web,
    /// Fullscreen interactive terminal attach (`gato attach` / TUI Enter).
    Fullscreen,
}

impl ClientRole {
    /// Numeric priority used for resize arbitration (`Fullscreen > Web > Preview`).
    pub fn priority(self) -> u8 {
        match self {
            Self::Preview => 1,
            Self::Web => 2,
            Self::Fullscreen => 3,
        }
    }
}

/// Output format for [`ClientReq::Capture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormat {
    /// Plain text with ANSI escape sequences stripped.
    Plain,
    /// Per-row ANSI SGR-formatted text matching `capture-pane -e`.
    Ansi,
    /// Full VT rehydration stream suitable for feeding a terminal emulator.
    Vt,
}

/// Metadata snapshot for a single managed pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneMeta {
    pub name: String,
    pub dead: bool,
    pub exit_code: Option<i32>,
    pub current_command: String,
    pub pid: Option<u32>,
    pub slave_tty: Option<String>,
    pub title: String,
    pub created_at_ms: i64,
    pub last_activity_secs: i64,
    pub cols: u16,
    pub rows: u16,
    pub attached_clients: usize,
    pub modes: VtModes,
    pub cursor: VtCursor,
    pub history_size: usize,
    /// `true` when the pane was launched through a protected `EphemeralEnvFile`
    /// wrapper script (so a live `/bin/sh` wrapper is not mistaken for an exited
    /// agent returned to a shell prompt).
    #[serde(default)]
    pub start_command_protected: bool,
    /// Live working directory tracked via OSC 7 (or initial spawn working directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Latest structured program status reported via OSC 7501 (Program Status Protocol).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status: Option<ProgramStatus>,
    /// Current shell prompt/command phase tracked via OSC 133 (`A`/`B`/`C`/`D`).
    #[serde(default)]
    pub shell_phase: ShellPromptPhase,
    /// Last command exit code accepted by `OSC 133;D` foreground-process arbitration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_command_exit_code: Option<i32>,
    /// Active progress indicator reported via OSC 9;4 (cleared on `ProgressState::Hidden`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TerminalProgress>,
}

/// Serializable snapshot of a single managed pane captured during daemon handover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverPaneState {
    /// Full runtime pane metadata (geometry, modes, cursor, OSC 7501/133/7/9;4 state).
    pub meta: PaneMeta,
    /// Original launch working directory (or latest OSC 7 CWD).
    pub working_dir: String,
    /// Initial explicit command string, if spawned with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Launch environment variables preserved for daemon reload / respawn.
    #[serde(default)]
    pub spawn_env: HashMap<String, String>,
    /// Explicit environment variable removals from the original spawn request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_env: Vec<String>,
    /// Whether host desktop env vars were stripped on launch.
    #[serde(default)]
    pub exclude_desktop_env: bool,
    /// Hidden per-session environment entries (`SetEnv` / `GetEnv`).
    #[serde(default)]
    pub hidden_env: HashMap<String, String>,
    /// User-defined pane options (`SetOption` / `GetOption`).
    #[serde(default)]
    pub options: HashMap<String, String>,
    /// Configured scrollback depth in lines.
    pub scrollback_lines: usize,
    /// Self-contained VT rehydration escape stream reproducing screen, SGR, and modes.
    #[serde(default)]
    pub vt_rehydrate_bytes: Vec<u8>,
    /// Raw PTY output buffered while frozen for handover (bounded by [`HANDOVER_BUFFER_MAX_BYTES`]).
    #[serde(default)]
    pub buffered_output: Vec<u8>,
}

/// Complete daemon state snapshot produced by `PrepareHandover` to buffer and
/// preserve PTY metadata, VT rehydration state, and buffered bytes across daemon reloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverState {
    pub schema_version: u32,
    pub daemon_pid: u32,
    pub created_at_ms: i64,
    pub vt_backend: String,
    pub panes: Vec<HandoverPaneState>,
}

impl HandoverState {
    /// Serialize this handover snapshot to UTF-8 JSON bytes.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).context("serialize mux handover state")
    }

    /// Deserialize and validate a handover snapshot from JSON bytes.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self> {
        let state: Self =
            serde_json::from_slice(bytes).context("deserialize mux handover state")?;
        if state.schema_version == 0 || state.schema_version > HANDOVER_SCHEMA_VERSION {
            bail!(
                "unsupported mux handover schema version {} (expected 1..={})",
                state.schema_version,
                HANDOVER_SCHEMA_VERSION
            );
        }
        Ok(state)
    }

    /// Atomically persist this handover snapshot to `path` with owner-only
    /// (`0600`) permissions on Unix so preserved environment variables never
    /// leak to other local users.
    pub fn write_to_path(&self, path: &Path) -> Result<()> {
        let bytes = self.to_json_bytes()?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("create handover parent directory {}", parent.display())
                })?;
            }
        }
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("handover"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        {
            #[cfg(unix)]
            let mut file = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp_path)
                    .with_context(|| {
                        format!("open temporary handover file {}", tmp_path.display())
                    })?
            };
            #[cfg(not(unix))]
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)
                .with_context(|| format!("open temporary handover file {}", tmp_path.display()))?;
            file.write_all(&bytes)
                .with_context(|| format!("write handover file {}", tmp_path.display()))?;
            file.sync_all()
                .with_context(|| format!("fsync handover file {}", tmp_path.display()))?;
        }
        std::fs::rename(&tmp_path, path).with_context(|| {
            format!(
                "atomically rename handover file {} -> {}",
                tmp_path.display(),
                path.display()
            )
        })?;
        Ok(())
    }

    /// Read and validate a persisted handover snapshot from `path`.
    pub fn read_from_path(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read handover state from {}", path.display()))?;
        Self::from_json_bytes(&bytes)
    }
}

/// Parameters for spawning a new managed PTY session in the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub name: String,
    pub working_dir: String,
    pub command: Option<String>,
    pub env: HashMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_lines: Option<usize>,
    /// Explicit environment variable names to remove from the spawned child's
    /// inherited daemon environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_env: Vec<String>,
    /// When `true` (e.g. container terminals), strip host desktop/session vars
    /// (`DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `DBUS_SESSION_BUS_ADDRESS`,
    /// `SSH_AUTH_SOCK`, `XDG_*`) inherited from the daemon unless explicitly
    /// listed in `env`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_desktop_env: bool,
}

/// Request sent from a client to `gato __muxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientReq {
    Ping,
    Shutdown,
    Spawn(SpawnRequest),
    Respawn {
        name: String,
        working_dir: String,
        command: Option<String>,
        env: HashMap<String, String>,
    },
    Kill {
        name: String,
    },
    KillAll {
        prefix: String,
    },
    Rename {
        old_name: String,
        new_name: String,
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
    SendBytes {
        name: String,
        data: Vec<u8>,
    },
    Paste {
        name: String,
        text: String,
        delay_enter_ms: Option<u64>,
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
    SetEnv {
        name: String,
        key: String,
        value: Option<String>,
    },
    GetEnv {
        name: String,
        key: String,
    },
    SetOption {
        name: String,
        key: String,
        value: Option<String>,
    },
    GetOption {
        name: String,
        key: String,
    },
    Attach {
        name: String,
        role: ClientRole,
        cols: u16,
        rows: u16,
        want_snapshot: bool,
    },
    Detach,
    /// Reset wedged TUI modes on a managed pane (`RESET_TERMINAL_SEQ`) without
    /// killing the underlying process.
    ResetTerminal {
        name: String,
    },
    /// Freeze/buffer active panes and serialize a [`HandoverState`] snapshot
    /// (optionally persisting it to `output_path`) ahead of a daemon reload.
    PrepareHandover {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_path: Option<String>,
    },
}

/// Response or asynchronous notification sent from `gato __muxd` to a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DaemonResp {
    Pong {
        pid: u32,
        vt_backend: String,
        ghostty_lib: Option<String>,
        pane_count: usize,
    },
    Ok,
    Err {
        message: String,
    },
    Sessions(Vec<String>),
    MetadataBatch(Vec<PaneMeta>),
    Captured {
        text: String,
        total_lines: usize,
        cursor: VtCursor,
        modes: VtModes,
        cols: u16,
        rows: u16,
        history_size: usize,
        dead: bool,
        exit_code: Option<i32>,
    },
    EnvValue(Option<String>),
    OptionValue(Option<String>),
    Snapshot {
        vt_bytes: Vec<u8>,
        #[serde(default)]
        ansi_rows: String,
        #[serde(default)]
        total_lines: usize,
        cursor: VtCursor,
        modes: VtModes,
        cols: u16,
        rows: u16,
        history_size: usize,
        dead: bool,
        exit_code: Option<i32>,
    },
    /// Authoritative pane geometry update broadcast to preview subscribers when
    /// a resize is accepted or arbitrated by the daemon.
    Resized {
        cols: u16,
        rows: u16,
    },
    Clipboard {
        name: String,
        text: String,
    },
    Exited {
        name: String,
        exit_code: Option<i32>,
    },
    /// Serialized daemon handover state returned in response to [`ClientReq::PrepareHandover`].
    HandoverPrepared(HandoverState),
}

/// Build the async [`LengthDelimitedCodec`] matching the sync wire framing.
pub fn length_codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .big_endian()
        .length_field_length(4)
        .max_frame_length(MAX_FRAME_LEN)
        .new_codec()
}

/// Encode a frame body (`[tag: u8][payload]`, without the 4-byte length prefix)
/// for sending through [`length_codec`].
pub fn encode_body(tag: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let body_len = payload
        .len()
        .checked_add(1)
        .context("mux frame length overflow")?;
    if body_len > MAX_FRAME_LEN {
        bail!(
            "mux frame too large: {} bytes (max {})",
            body_len,
            MAX_FRAME_LEN
        );
    }
    let mut out = Vec::with_capacity(body_len);
    out.push(tag);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Encode a complete length-prefixed wire frame (`[len: u32 BE][tag: u8][payload]`).
pub fn encode_frame(tag: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let body_len = payload
        .len()
        .checked_add(1)
        .context("mux frame length overflow")?;
    if body_len > MAX_FRAME_LEN {
        bail!(
            "mux frame too large: {} bytes (max {})",
            body_len,
            MAX_FRAME_LEN
        );
    }
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.push(tag);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode a frame body (already stripped of its 4-byte length prefix) into `(tag, payload)`.
pub fn decode_frame(body: &[u8]) -> Result<(u8, &[u8])> {
    if body.is_empty() {
        bail!("empty mux wire frame");
    }
    if body.len() > MAX_FRAME_LEN {
        bail!(
            "mux frame too large: {} bytes (max {})",
            body.len(),
            MAX_FRAME_LEN
        );
    }
    let tag = body[0];
    if tag != FRAME_CONTROL && tag != FRAME_RAW {
        bail!("unknown mux frame tag: 0x{:02x}", tag);
    }
    Ok((tag, &body[1..]))
}

/// Serialize a JSON control message into an unprefixed frame body (`[FRAME_CONTROL][json]`)
/// ready for `Framed::send`.
pub fn encode_control_body<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(msg).context("serialize mux control message")?;
    encode_body(FRAME_CONTROL, &json)
}

/// Deserialize a JSON control payload (without the leading tag byte).
pub fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> Result<T> {
    serde_json::from_slice(payload).context("deserialize mux control message")
}

/// Write a single length-prefixed frame synchronously and flush without
/// allocating an intermediate frame buffer.
pub fn write_frame_sync<W: Write>(writer: &mut W, tag: u8, payload: &[u8]) -> Result<()> {
    let body_len = payload
        .len()
        .checked_add(1)
        .context("mux frame length overflow")?;
    if body_len > MAX_FRAME_LEN {
        bail!(
            "mux frame too large: {} bytes (max {})",
            body_len,
            MAX_FRAME_LEN
        );
    }
    let len_bytes = (body_len as u32).to_be_bytes();
    let header = [len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3], tag];
    write_all_vectored(writer, &header, payload).context("write mux frame")?;
    writer.flush().context("flush mux frame")?;
    Ok(())
}

fn write_all_vectored<W: Write>(
    writer: &mut W,
    mut head: &[u8],
    mut body: &[u8],
) -> std::io::Result<()> {
    while !head.is_empty() || !body.is_empty() {
        let written = if head.is_empty() {
            writer.write(body)
        } else if body.is_empty() {
            writer.write(head)
        } else {
            let bufs = [IoSlice::new(head), IoSlice::new(body)];
            writer.write_vectored(&bufs)
        };
        match written {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole mux frame",
                ));
            }
            Ok(n) => {
                if n >= head.len() {
                    let rem = n - head.len();
                    head = &[];
                    body = &body[rem..];
                } else {
                    head = &head[n..];
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write a JSON control message synchronously.
pub fn write_control_sync<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<()> {
    let json = serde_json::to_vec(msg).context("serialize mux control message")?;
    write_frame_sync(writer, FRAME_CONTROL, &json)
}

/// Write raw PTY stream bytes synchronously.
pub fn write_raw_sync<W: Write>(writer: &mut W, data: &[u8]) -> Result<()> {
    write_frame_sync(writer, FRAME_RAW, data)
}

/// Read a single length-prefixed frame synchronously.
///
/// Returns `Ok(None)` only on a clean EOF before any header bytes are read.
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
        bail!(
            "mux frame length {} exceeds maximum {}",
            body_len,
            MAX_FRAME_LEN
        );
    }

    let mut tag_buf = [0u8; 1];
    reader
        .read_exact(&mut tag_buf)
        .context("read mux frame tag")?;
    let tag = tag_buf[0];
    if tag != FRAME_CONTROL && tag != FRAME_RAW {
        bail!("unknown mux frame tag: 0x{:02x}", tag);
    }

    let mut payload = vec![0u8; body_len - 1];
    if !payload.is_empty() {
        reader
            .read_exact(&mut payload)
            .context("read mux frame payload")?;
    }
    Ok(Some((tag, payload)))
}

/// Read and deserialize the next control frame synchronously.
pub fn read_control_sync<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T> {
    let Some((tag, payload)) = read_frame_sync(reader)? else {
        bail!("unexpected EOF waiting for mux control frame");
    };
    if tag != FRAME_CONTROL {
        bail!(
            "expected mux control frame (0x{:02x}), got 0x{:02x}",
            FRAME_CONTROL,
            tag
        );
    }
    decode_control(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn client_role_priority_orders_fullscreen_above_web_above_preview() {
        assert!(ClientRole::Fullscreen > ClientRole::Web);
        assert!(ClientRole::Web > ClientRole::Preview);
        assert!(ClientRole::Fullscreen.priority() > ClientRole::Web.priority());
        assert!(ClientRole::Web.priority() > ClientRole::Preview.priority());
    }

    #[test]
    fn frame_encode_decode_roundtrip_control_and_raw() {
        let raw_wire = encode_frame(FRAME_RAW, b"hello\x1b[0m").unwrap();
        let mut cursor = Cursor::new(raw_wire);
        let (tag, payload) = read_frame_sync(&mut cursor).unwrap().unwrap();
        assert_eq!(tag, FRAME_RAW);
        assert_eq!(payload, b"hello\x1b[0m");
        assert!(read_frame_sync(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn control_roundtrip_all_key_requests_and_responses() {
        let mut env = HashMap::new();
        env.insert("FOO".to_string(), "bar".to_string());
        let reqs = vec![
            ClientReq::Ping,
            ClientReq::Shutdown,
            ClientReq::Spawn(SpawnRequest {
                name: "aoe_demo_12345678".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("echo hi".to_string()),
                env: env.clone(),
                cols: 120,
                rows: 40,
                scrollback_lines: Some(2000),
                unset_env: vec!["DISPLAY".to_string()],
                exclude_desktop_env: true,
            }),
            ClientReq::Respawn {
                name: "aoe_demo_12345678".to_string(),
                working_dir: "/tmp".to_string(),
                command: None,
                env,
            },
            ClientReq::Kill {
                name: "aoe_demo_12345678".to_string(),
            },
            ClientReq::KillAll {
                prefix: "aoe_".to_string(),
            },
            ClientReq::Rename {
                old_name: "a".to_string(),
                new_name: "b".to_string(),
            },
            ClientReq::List,
            ClientReq::Metadata { names: None },
            ClientReq::Capture {
                name: "a".to_string(),
                lines: Some(100),
                format: CaptureFormat::Ansi,
                include_scrollback: true,
            },
            ClientReq::SendBytes {
                name: "a".to_string(),
                data: vec![0x1b, b'[', b'A'],
            },
            ClientReq::Paste {
                name: "a".to_string(),
                text: "line1\nline2".to_string(),
                delay_enter_ms: Some(50),
            },
            ClientReq::SendKeys {
                name: "a".to_string(),
                tokens: vec!["Up".to_string(), "Enter".to_string()],
                literal: false,
                enter_delay_ms: None,
            },
            ClientReq::Resize {
                name: "a".to_string(),
                cols: 100,
                rows: 30,
                role: ClientRole::Fullscreen,
                owner: Some("tui-1".to_string()),
            },
            ClientReq::SetEnv {
                name: "a".to_string(),
                key: "AOE_INSTANCE_ID".to_string(),
                value: Some("id-1".to_string()),
            },
            ClientReq::GetEnv {
                name: "a".to_string(),
                key: "AOE_INSTANCE_ID".to_string(),
            },
            ClientReq::SetOption {
                name: "a".to_string(),
                key: "@aoe_title".to_string(),
                value: Some("demo".to_string()),
            },
            ClientReq::GetOption {
                name: "a".to_string(),
                key: "@aoe_title".to_string(),
            },
            ClientReq::Attach {
                name: "a".to_string(),
                role: ClientRole::Preview,
                cols: 80,
                rows: 24,
                want_snapshot: true,
            },
            ClientReq::Detach,
        ];

        let mut buf = Vec::new();
        for req in &reqs {
            write_control_sync(&mut buf, req).unwrap();
        }
        let mut cursor = Cursor::new(buf);
        for expected in &reqs {
            let decoded: ClientReq = read_control_sync(&mut cursor).unwrap();
            assert_eq!(&decoded, expected);
        }

        let resps = vec![
            DaemonResp::Pong {
                pid: 1234,
                vt_backend: "vt100".to_string(),
                ghostty_lib: None,
                pane_count: 2,
            },
            DaemonResp::Ok,
            DaemonResp::Err {
                message: "boom".to_string(),
            },
            DaemonResp::Sessions(vec!["a".to_string(), "b".to_string()]),
            DaemonResp::MetadataBatch(vec![PaneMeta {
                name: "a".to_string(),
                dead: false,
                exit_code: None,
                current_command: "zsh".to_string(),
                pid: Some(42),
                slave_tty: Some("/dev/ttys001".to_string()),
                title: "demo".to_string(),
                created_at_ms: 1_700_000_000_000,
                last_activity_secs: 1_700_000_001,
                cols: 80,
                rows: 24,
                attached_clients: 1,
                modes: VtModes::default(),
                cursor: VtCursor::default(),
                history_size: 12,
                start_command_protected: false,
                cwd: Some("/tmp".to_string()),
                program_status: None,
                shell_phase: ShellPromptPhase::Prompt,
                last_command_exit_code: Some(0),
                progress: None,
            }]),
            DaemonResp::Captured {
                text: "hello\n".to_string(),
                total_lines: 1,
                cursor: VtCursor::default(),
                modes: VtModes::default(),
                cols: 80,
                rows: 24,
                history_size: 0,
                dead: false,
                exit_code: None,
            },
            DaemonResp::EnvValue(Some("val".to_string())),
            DaemonResp::EnvValue(None),
            DaemonResp::OptionValue(Some("opt".to_string())),
            DaemonResp::OptionValue(None),
            DaemonResp::Snapshot {
                vt_bytes: b"\x1b[2Jhi".to_vec(),
                ansi_rows: "hi\n".to_string(),
                total_lines: 1,
                cursor: VtCursor {
                    row: 0,
                    col: 2,
                    visible: true,
                },
                modes: VtModes {
                    bracketed_paste: true,
                    cursor_visible: true,
                    ..VtModes::default()
                },
                cols: 80,
                rows: 24,
                history_size: 0,
                dead: false,
                exit_code: None,
            },
            DaemonResp::Resized {
                cols: 100,
                rows: 30,
            },
            DaemonResp::Clipboard {
                name: "a".to_string(),
                text: "copied".to_string(),
            },
            DaemonResp::Exited {
                name: "a".to_string(),
                exit_code: Some(0),
            },
        ];
        let mut rbuf = Vec::new();
        for resp in &resps {
            write_control_sync(&mut rbuf, resp).unwrap();
        }
        let mut rcursor = Cursor::new(rbuf);
        for expected in &resps {
            let decoded_resp: DaemonResp = read_control_sync(&mut rcursor).unwrap();
            assert_eq!(&decoded_resp, expected);
        }
    }

    #[test]
    fn decode_rejects_empty_and_unknown_tag() {
        assert!(decode_frame(&[]).is_err());
        assert!(decode_frame(&[0x99, 1, 2]).is_err());
    }

    #[test]
    fn read_frame_rejects_oversized_and_truncated() {
        let oversized = ((MAX_FRAME_LEN as u32) + 1).to_be_bytes();
        let mut cursor = Cursor::new(oversized.as_slice());
        assert!(read_frame_sync(&mut cursor).is_err());

        let truncated = [0u8, 0u8];
        let mut cursor = Cursor::new(truncated.as_slice());
        assert!(read_frame_sync(&mut cursor).is_err());
    }

    #[test]
    fn handover_state_roundtrips_json_and_atomic_file_and_rejects_bad_schema() {
        use super::super::vt_backend::{
            ProgramBlockedKind, ProgramStatusState, ProgressState, TerminalProgress,
        };

        let meta = PaneMeta {
            name: "aoe_agent_1".into(),
            dead: false,
            exit_code: None,
            current_command: "claude".into(),
            pid: Some(4321),
            slave_tty: Some("/dev/ttys009".into()),
            title: "Claude Code".into(),
            created_at_ms: 1_700_000_000_000,
            last_activity_secs: 1_700_000_123,
            cols: 120,
            rows: 40,
            attached_clients: 1,
            modes: VtModes::default(),
            cursor: VtCursor {
                row: 4,
                col: 12,
                visible: true,
            },
            history_size: 42,
            start_command_protected: false,
            cwd: Some("/Users/dev/project".into()),
            program_status: Some(ProgramStatus {
                state: ProgramStatusState::Blocked,
                blocked_kind: Some(ProgramBlockedKind::Permission),
                app: Some("claude".into()),
                id: Some("turn-1".into()),
                progress: None,
                title: Some("Approve bash".into()),
                msg: Some("Run cargo test?".into()),
            }),
            shell_phase: ShellPromptPhase::Executing,
            last_command_exit_code: Some(0),
            progress: Some(TerminalProgress {
                state: ProgressState::Normal,
                percent: Some(75),
            }),
        };

        let state = HandoverState {
            schema_version: HANDOVER_SCHEMA_VERSION,
            daemon_pid: 9001,
            created_at_ms: 1_700_000_999_000,
            vt_backend: "vt100".into(),
            panes: vec![HandoverPaneState {
                meta,
                working_dir: "/Users/dev/project".into(),
                command: Some("claude".into()),
                spawn_env: HashMap::from([("TERM".into(), "xterm-256color".into())]),
                unset_env: vec!["DISPLAY".into()],
                exclude_desktop_env: false,
                hidden_env: HashMap::from([("AOE_INSTANCE_ID".into(), "inst-1".into())]),
                options: HashMap::from([("@aoe_title".into(), "demo".into())]),
                scrollback_lines: 2000,
                vt_rehydrate_bytes: b"\x1b[2J\x1b[Hhello".to_vec(),
                buffered_output: b" world".to_vec(),
            }],
        };

        let bytes = state.to_json_bytes().expect("serialize handover");
        let decoded = HandoverState::from_json_bytes(&bytes).expect("deserialize handover");
        assert_eq!(decoded, state);

        // Wire roundtrip for ResetTerminal / PrepareHandover / HandoverPrepared
        let mut wire = Vec::new();
        write_control_sync(
            &mut wire,
            &ClientReq::ResetTerminal {
                name: "aoe_agent_1".into(),
            },
        )
        .unwrap();
        write_control_sync(
            &mut wire,
            &ClientReq::PrepareHandover {
                output_path: Some("/tmp/h.json".into()),
            },
        )
        .unwrap();
        let mut c = Cursor::new(wire);
        assert_eq!(
            read_control_sync::<_, ClientReq>(&mut c).unwrap(),
            ClientReq::ResetTerminal {
                name: "aoe_agent_1".into(),
            }
        );
        assert_eq!(
            read_control_sync::<_, ClientReq>(&mut c).unwrap(),
            ClientReq::PrepareHandover {
                output_path: Some("/tmp/h.json".into()),
            }
        );

        let mut rwire = Vec::new();
        write_control_sync(&mut rwire, &DaemonResp::HandoverPrepared(state.clone())).unwrap();
        let mut rc = Cursor::new(rwire);
        assert_eq!(
            read_control_sync::<_, DaemonResp>(&mut rc).unwrap(),
            DaemonResp::HandoverPrepared(state.clone())
        );

        // Atomic write/read file roundtrip
        let tmp = tempfile::tempdir().expect("tempdir");
        let file_path = tmp.path().join("handover.json");
        state.write_to_path(&file_path).expect("write handover");
        let loaded = HandoverState::read_from_path(&file_path).expect("read handover");
        assert_eq!(loaded, state);

        // Future schema version rejected cleanly
        let mut bad = state;
        bad.schema_version = HANDOVER_SCHEMA_VERSION + 1;
        let bad_bytes = bad.to_json_bytes().unwrap();
        assert!(HandoverState::from_json_bytes(&bad_bytes).is_err());

        // Legacy PaneMeta JSON without new optional OSC fields still deserializes cleanly
        let legacy_json = r#"{
            "name":"old",
            "dead":false,
            "exit_code":null,
            "current_command":"zsh",
            "pid":10,
            "slave_tty":null,
            "title":"",
            "created_at_ms":0,
            "last_activity_secs":0,
            "cols":80,
            "rows":24,
            "attached_clients":0,
            "modes":{"alternate_screen":false,"application_cursor":false,"bracketed_paste":false,"mouse_any":false,"mouse_sgr":false,"synchronized_update":false,"cursor_visible":true},
            "cursor":{"row":0,"col":0,"visible":true},
            "history_size":0
        }"#;
        let legacy: PaneMeta = serde_json::from_str(legacy_json).expect("legacy PaneMeta");
        assert_eq!(legacy.cwd, None);
        assert_eq!(legacy.program_status, None);
        assert_eq!(legacy.shell_phase, ShellPromptPhase::Unknown);
        assert_eq!(legacy.last_command_exit_code, None);
        assert_eq!(legacy.progress, None);
    }
}
