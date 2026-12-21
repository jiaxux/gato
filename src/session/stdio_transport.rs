//! Multiplexed binary framed TCP-over-stdio transport (`GATO_STDIO_V1`).
//!
//! Enables `gato connect` and `gato forward --via <cmd>` to bridge HTTP,
//! WebSocket, and arbitrary loopback TCP streams cleanly over any raw stdio
//! byte pipe (`ssh -T`, `docker exec -i`, `kubectl exec -i`, `ProxyJump`,
//! `wsl.exe`, etc.) without requiring `sshd` TCP forwarding or exposed remote
//! ports.
//!
//! ## Wire Protocol (`GATO_STDIO_V1`)
//! 1. Handshake: the remote bridge emits `GATO_STDIO_V1\n` on stdout. The
//!    client scans past any leading MOTD/shell profile output (capped at 64 KiB)
//!    until it matches `GATO_STDIO_V1\n`.
//! 2. Framed multiplexing: every subsequent message is a 10-byte big-endian
//!    header followed by `len` payload bytes (`len <= 65_536`):
//!    `[kind: u8][flags: u8][stream_id: u32 BE][len: u32 BE][payload: len bytes]`
//!    - `stream_id == 0`: control frames (`Ready`, `Ping`, `Pong`, `Err`).
//!    - `stream_id >= 1`: independent bidirectional TCP streams (`Open`,
//!      `OpenOk`, `Data`, `Close`, `Err`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_util::sync::CancellationToken;

use super::environment::shell_escape;
use super::ssh::{
    classify_ssh_auth_failure, parse_ssh_destination, recover_stale_control_master,
    verified_ssh_control_path, SshAuthFailureKind, REMOTE_PATH_EXPORT, SSH_CONTROL_PERSIST_SECS,
    SSH_SERVER_ALIVE_COUNT_MAX, SSH_SERVER_ALIVE_INTERVAL,
};

/// Magic sentinel emitted by the remote bridge before binary framing begins.
pub const STDIO_MAGIC: &[u8] = b"GATO_STDIO_V1\n";
/// Maximum bytes scanned while skipping leading MOTD/banner output.
pub const MAX_HANDSHAKE_PREAMBLE: usize = 64 * 1024;
/// Maximum payload bytes in a single wire frame (64 KiB).
pub const MAX_FRAME_PAYLOAD: usize = 64 * 1024;
/// Chunk size read from each TCP stream before framing.
const STREAM_READ_CHUNK: usize = 32 * 1024;
/// Header size in bytes (`kind:1 + flags:1 + stream_id:4 + len:4`).
const FRAME_HEADER_LEN: usize = 10;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Open = 1,
    OpenOk = 2,
    Data = 3,
    Close = 4,
    Err = 5,
    Ping = 6,
    Pong = 7,
    Ready = 8,
}

impl FrameKind {
    pub fn from_u8(b: u8) -> Result<Self> {
        match b {
            1 => Ok(Self::Open),
            2 => Ok(Self::OpenOk),
            3 => Ok(Self::Data),
            4 => Ok(Self::Close),
            5 => Ok(Self::Err),
            6 => Ok(Self::Ping),
            7 => Ok(Self::Pong),
            8 => Ok(Self::Ready),
            other => bail!("unknown stdio frame kind: {other}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn open(stream_id: u32, req: &OpenRequest) -> Result<Self> {
        Ok(Self {
            kind: FrameKind::Open,
            flags: 0,
            stream_id,
            payload: serde_json::to_vec(req)?,
        })
    }

    pub fn open_ok(stream_id: u32) -> Self {
        Self {
            kind: FrameKind::OpenOk,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        }
    }

    pub fn data(stream_id: u32, bytes: Vec<u8>) -> Self {
        Self {
            kind: FrameKind::Data,
            flags: 0,
            stream_id,
            payload: bytes,
        }
    }

    pub fn close(stream_id: u32) -> Self {
        Self {
            kind: FrameKind::Close,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        }
    }

    pub fn err(stream_id: u32, msg: impl Into<String>) -> Self {
        Self {
            kind: FrameKind::Err,
            flags: 0,
            stream_id,
            payload: msg.into().into_bytes(),
        }
    }

    pub fn ping(payload: Vec<u8>) -> Self {
        Self {
            kind: FrameKind::Ping,
            flags: 0,
            stream_id: 0,
            payload,
        }
    }

    pub fn pong(payload: Vec<u8>) -> Self {
        Self {
            kind: FrameKind::Pong,
            flags: 0,
            stream_id: 0,
            payload,
        }
    }

    pub fn ready(info: &BridgeReadyInfo) -> Result<Self> {
        Ok(Self {
            kind: FrameKind::Ready,
            flags: 0,
            stream_id: 0,
            payload: serde_json::to_vec(info)?,
        })
    }
}

/// Payload carried by `FrameKind::Open`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenRequest {
    pub host: String,
    pub port: u16,
}

/// Payload carried by the server's initial `FrameKind::Ready` frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BridgeReadyInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

/// Validate that an `OpenRequest` targets strictly a loopback address (prevents
/// remote bridge SSRF against non-loopback internal hosts).
pub fn validate_loopback_target(host: &str, port: u16) -> Result<String> {
    if port == 0 {
        bail!("target port must be between 1 and 65535");
    }
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok("127.0.0.1".to_string());
    }
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let ip: IpAddr = stripped
        .parse()
        .map_err(|_| anyhow!("only loopback target hosts are permitted (got '{trimmed}')"))?;
    if !ip.is_loopback() {
        bail!("only loopback target hosts are permitted (got '{trimmed}')");
    }
    Ok(ip.to_string())
}

/// Write a single binary frame to `writer`.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> Result<()> {
    if frame.payload.len() > MAX_FRAME_PAYLOAD {
        bail!(
            "stdio frame payload too large ({} > {MAX_FRAME_PAYLOAD})",
            frame.payload.len()
        );
    }
    let mut header = [0u8; FRAME_HEADER_LEN];
    header[0] = frame.kind as u8;
    header[1] = frame.flags;
    header[2..6].copy_from_slice(&frame.stream_id.to_be_bytes());
    header[6..10].copy_from_slice(&(frame.payload.len() as u32).to_be_bytes());
    writer.write_all(&header).await?;
    if !frame.payload.is_empty() {
        writer.write_all(&frame.payload).await?;
    }
    Ok(())
}

/// Read a single binary frame from `reader`. Returns `Ok(None)` on clean EOF at
/// a frame boundary.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Frame>> {
    let mut header = [0u8; FRAME_HEADER_LEN];
    let mut read = 0usize;
    while read < FRAME_HEADER_LEN {
        let n = reader.read(&mut header[read..]).await?;
        if n == 0 {
            if read == 0 {
                return Ok(None);
            }
            bail!("unexpected EOF mid-frame header ({read}/{FRAME_HEADER_LEN} bytes)");
        }
        read += n;
    }
    let kind = FrameKind::from_u8(header[0])?;
    let flags = header[1];
    let stream_id = u32::from_be_bytes(header[2..6].try_into().unwrap());
    let len = u32::from_be_bytes(header[6..10].try_into().unwrap()) as usize;
    if len > MAX_FRAME_PAYLOAD {
        bail!("stdio frame payload exceeds maximum ({len} > {MAX_FRAME_PAYLOAD})");
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok(Some(Frame {
        kind,
        flags,
        stream_id,
        payload,
    }))
}

/// Scan `reader` past any MOTD/shell profile output until `STDIO_MAGIC` is
/// observed, without reading past the magic terminator.
pub async fn scan_handshake_magic<R: AsyncRead + Unpin>(reader: &mut R) -> Result<()> {
    let mut window = Vec::with_capacity(STDIO_MAGIC.len());
    let mut total_scanned = 0usize;
    let mut byte = [0u8; 1];

    loop {
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            bail!("remote stdio bridge closed before emitting GATO_STDIO_V1 handshake");
        }
        total_scanned += 1;
        if total_scanned > MAX_HANDSHAKE_PREAMBLE {
            bail!("remote stdio bridge exceeded {MAX_HANDSHAKE_PREAMBLE}-byte preamble without GATO_STDIO_V1 handshake");
        }
        window.push(byte[0]);
        if window.len() > STDIO_MAGIC.len() {
            window.remove(0);
        }
        if window.as_slice() == STDIO_MAGIC {
            return Ok(());
        }
    }
}

/// Specification for launching the remote `gato connect --bridge` process.
#[derive(Debug, Clone)]
pub enum StdioTransportSpec {
    /// Launch over `ssh -T` reusing the shared private `ControlMaster`.
    Ssh {
        host: String,
        port: Option<u16>,
        remote_bin: Option<String>,
    },
    /// Launch via a custom transport command parsed with `shell_words::split`
    /// (e.g. `docker exec -i dev`, `kubectl exec -i pod/dev --`, `wsl.exe -d Ubuntu --`).
    Via {
        command: String,
        remote_bin: Option<String>,
    },
}

/// One local-to-remote port forwarding binding to serve over a stdio bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortForwardSpec {
    /// Local loopback port to bind (`0` = ephemeral).
    pub local_port: u16,
    /// Remote loopback port to dial (`None` = use remote bridge's discovered daemon port).
    pub remote_port: Option<u16>,
}

/// Ready announcement passed back to callers once local listeners are bound.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectedBridgeInfo {
    pub bindings: Vec<ActiveBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveBinding {
    pub local_port: u16,
    pub remote_port: u16,
}

fn build_remote_bridge_shell_cmd(remote_bin: Option<&str>, target_port: Option<u16>) -> String {
    let bin = remote_bin
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
        .unwrap_or("gato");
    let mut cmd = format!(
        "{REMOTE_PATH_EXPORT}; exec {} connect --bridge",
        shell_escape(bin)
    );
    if let Some(p) = target_port {
        cmd.push_str(&format!(" --target-port {p}"));
    }
    cmd
}

/// Build the local `(program, argv)` needed to spawn the remote `gato connect --bridge`.
pub fn build_bridge_spawn_argv(
    spec: &StdioTransportSpec,
    target_port: Option<u16>,
) -> Result<(String, Vec<String>)> {
    let inner = build_remote_bridge_shell_cmd(
        match spec {
            StdioTransportSpec::Ssh { remote_bin, .. }
            | StdioTransportSpec::Via { remote_bin, .. } => remote_bin.as_deref(),
        },
        target_port,
    );

    match spec {
        StdioTransportSpec::Ssh { host, port, .. } => {
            let (user, parsed_host, parsed_port) = parse_ssh_destination(host)?;
            let dest = match user {
                Some(u) => format!("{u}@{parsed_host}"),
                None => parsed_host,
            };
            let eff_port = (*port).or(parsed_port);
            let mut args: Vec<String> = vec![
                "-T".into(),
                "-o".into(),
                "BatchMode=yes".into(),
                "-o".into(),
                "ConnectTimeout=10".into(),
                "-o".into(),
                "StrictHostKeyChecking=accept-new".into(),
                "-o".into(),
                format!("ServerAliveInterval={SSH_SERVER_ALIVE_INTERVAL}"),
                "-o".into(),
                format!("ServerAliveCountMax={SSH_SERVER_ALIVE_COUNT_MAX}"),
                "-o".into(),
                "TCPKeepAlive=no".into(),
            ];
            if let Some(cp) = verified_ssh_control_path() {
                args.extend([
                    "-o".into(),
                    "ControlMaster=auto".into(),
                    "-o".into(),
                    format!("ControlPath={cp}"),
                    "-o".into(),
                    format!("ControlPersist={SSH_CONTROL_PERSIST_SECS}"),
                ]);
            } else {
                args.extend([
                    "-o".into(),
                    "ControlMaster=no".into(),
                    "-o".into(),
                    "ControlPath=none".into(),
                ]);
            }
            if let Some(p) = eff_port {
                args.push("-p".into());
                args.push(p.to_string());
            }
            args.push("--".into());
            args.push(dest);
            args.push(format!("/bin/sh -c {}", shell_escape(&inner)));
            Ok(("ssh".to_string(), args))
        }
        StdioTransportSpec::Via { command, .. } => {
            let mut tokens = shell_words::split(command)
                .map_err(|e| anyhow!("Invalid --via command '{command}': {e}"))?;
            if tokens.is_empty() {
                bail!("--via command cannot be empty");
            }
            let program = tokens.remove(0);
            tokens.push("/bin/sh".to_string());
            tokens.push("-c".to_string());
            tokens.push(inner);
            Ok((program, tokens))
        }
    }
}

/// Discover a running loopback `gato serve` daemon on the local host (used by
/// the remote `--bridge` side).
pub fn discover_local_serve_daemon() -> Option<(u16, Option<String>)> {
    let app_dir = super::remote_machines::resolve_shared_app_dir().ok()?;
    let pid_str = std::fs::read_to_string(app_dir.join("serve.pid")).ok()?;
    let pid: i32 = pid_str.trim().parse().ok()?;
    #[cfg(unix)]
    {
        if pid <= 0 || unsafe { libc::kill(pid, 0) } != 0 {
            return None;
        }
    }
    let url_raw = std::fs::read_to_string(app_dir.join("serve.url")).ok()?;
    let mut chosen_url: Option<&str> = None;
    for line in url_raw.lines() {
        let trimmed = line.trim();
        if let Some((label, url)) = trimmed.split_once('\t') {
            if label == "localhost" || label == "local" {
                chosen_url = Some(url.trim());
                break;
            }
        }
    }
    let url = chosen_url.or_else(|| url_raw.lines().next().map(str::trim))?;
    let port = extract_port_from_url(url)?;
    let token = std::fs::read_to_string(app_dir.join("serve.token"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| extract_token_from_url(url));
    Some((port, token))
}

fn extract_port_from_url(url: &str) -> Option<u16> {
    let after_scheme = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let port_str = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once("]:")?.1
    } else {
        authority.rsplit_once(':')?.1
    };
    port_str.parse::<u16>().ok().filter(|&p| p > 0)
}

fn extract_token_from_url(url: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("token=") {
            let clean = val.split('#').next().unwrap_or(val).trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

async fn ensure_local_serve_daemon_for_bridge() -> Option<(u16, Option<String>)> {
    if let Some(found) = discover_local_serve_daemon() {
        return Some(found);
    }
    let exe = std::env::current_exe().ok()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    let free_port = listener.local_addr().ok()?.port();
    drop(listener);

    let _ = tokio::process::Command::new(exe)
        .args([
            "serve",
            "--daemon",
            "--host",
            "127.0.0.1",
            "--port",
            &free_port.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Some(found) = discover_local_serve_daemon() {
            return Some(found);
        }
    }
    None
}

fn local_short_hostname() -> Option<String> {
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Core server-side multiplexed bridge over any `AsyncRead` + `AsyncWrite` pair
/// (unit-testable via `tokio::io::duplex` and used with `tokio::io::stdin`/`stdout`
/// by `gato connect --bridge`).
pub async fn serve_bridge_over_io<R, W>(
    mut reader: R,
    mut writer: W,
    ready: BridgeReadyInfo,
    shutdown: CancellationToken,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    writer.write_all(STDIO_MAGIC).await?;
    write_frame(&mut writer, &Frame::ready(&ready)?).await?;
    writer.flush().await?;

    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(256);
    let writer_shutdown = shutdown.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = writer_shutdown.cancelled() => break,
                maybe = out_rx.recv() => {
                    let Some(frame) = maybe else { break };
                    if write_frame(&mut writer, &frame).await.is_err() {
                        break;
                    }
                    // Drain any immediately queued frames before flushing to
                    // coalesce bursts without adding latency.
                    while let Ok(extra) = out_rx.try_recv() {
                        if write_frame(&mut writer, &extra).await.is_err() {
                            return;
                        }
                    }
                    if writer.flush().await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let streams: Arc<Mutex<HashMap<u32, mpsc::Sender<Vec<u8>>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    loop {
        let frame = tokio::select! {
            _ = shutdown.cancelled() => break,
            res = read_frame(&mut reader) => match res {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(_) => break,
            }
        };

        match frame.kind {
            FrameKind::Ping => {
                let _ = out_tx.send(Frame::pong(frame.payload)).await;
            }
            FrameKind::Pong | FrameKind::Ready | FrameKind::OpenOk => {}
            FrameKind::Open => {
                let sid = frame.stream_id;
                let parsed: Result<OpenRequest> = serde_json::from_slice(&frame.payload)
                    .map_err(|e| anyhow!("invalid OpenRequest: {e}"));
                let out_tx_clone = out_tx.clone();
                let streams_clone = Arc::clone(&streams);
                let stream_shutdown = shutdown.clone();
                tokio::spawn(async move {
                    let req = match parsed {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = out_tx_clone.send(Frame::err(sid, e.to_string())).await;
                            return;
                        }
                    };
                    let host = match validate_loopback_target(&req.host, req.port) {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = out_tx_clone.send(Frame::err(sid, e.to_string())).await;
                            return;
                        }
                    };
                    let addr = format!("{host}:{}", req.port);
                    let tcp =
                        match tokio::time::timeout(OPEN_TIMEOUT, TcpStream::connect(&addr)).await {
                            Ok(Ok(s)) => s,
                            Ok(Err(e)) => {
                                let _ = out_tx_clone
                                    .send(Frame::err(sid, format!("connect {addr}: {e}")))
                                    .await;
                                return;
                            }
                            Err(_) => {
                                let _ = out_tx_clone
                                    .send(Frame::err(sid, format!("connect {addr}: timed out")))
                                    .await;
                                return;
                            }
                        };
                    let _ = tcp.set_nodelay(true);
                    let (mut tcp_read, mut tcp_write) = tcp.into_split();
                    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
                    {
                        let mut guard = streams_clone.lock().await;
                        guard.insert(sid, in_tx);
                    }
                    if out_tx_clone.send(Frame::open_ok(sid)).await.is_err() {
                        streams_clone.lock().await.remove(&sid);
                        return;
                    }

                    let write_shutdown = stream_shutdown.clone();
                    let tcp_writer = tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = write_shutdown.cancelled() => break,
                                chunk = in_rx.recv() => match chunk {
                                    Some(bytes) => {
                                        if tcp_write.write_all(&bytes).await.is_err() {
                                            break;
                                        }
                                    }
                                    None => break,
                                }
                            }
                        }
                        let _ = tcp_write.shutdown().await;
                    });

                    let mut buf = vec![0u8; STREAM_READ_CHUNK];
                    loop {
                        tokio::select! {
                            _ = stream_shutdown.cancelled() => break,
                            n = tcp_read.read(&mut buf) => match n {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if out_tx_clone
                                        .send(Frame::data(sid, buf[..n].to_vec()))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    streams_clone.lock().await.remove(&sid);
                    tcp_writer.abort();
                    let _ = out_tx_clone.send(Frame::close(sid)).await;
                });
            }
            FrameKind::Data => {
                let tx_opt = { streams.lock().await.get(&frame.stream_id).cloned() };
                if let Some(tx) = tx_opt {
                    if tx.send(frame.payload).await.is_err() {
                        streams.lock().await.remove(&frame.stream_id);
                    }
                }
            }
            FrameKind::Close | FrameKind::Err => {
                streams.lock().await.remove(&frame.stream_id);
            }
        }
    }

    streams.lock().await.clear();
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

/// Run the remote-side `gato connect --bridge` over process stdin/stdout.
pub async fn run_stdio_bridge_server(target_port: Option<u16>) -> Result<()> {
    let (daemon_port, token) = match target_port {
        Some(p) => (Some(p), None),
        None => match ensure_local_serve_daemon_for_bridge().await {
            Some((p, tok)) => (Some(p), tok),
            None => (None, None),
        },
    };
    let ready = BridgeReadyInfo {
        daemon_port,
        token,
        hostname: local_short_hostname(),
    };
    let shutdown = CancellationToken::new();
    let sig_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        sig_shutdown.cancel();
    });
    serve_bridge_over_io(tokio::io::stdin(), tokio::io::stdout(), ready, shutdown).await
}

struct ClientStreamEntry {
    in_tx: mpsc::Sender<Vec<u8>>,
    open_ack: Option<oneshot::Sender<Result<()>>>,
}

/// Core client-side multiplexed bridge over any `AsyncRead` + `AsyncWrite` pair
/// (unit-testable via `tokio::io::duplex` and used with child process pipes by
/// [`run_stdio_bridge_client`]).
pub async fn run_client_over_io<R, W, F>(
    mut reader: R,
    mut writer: W,
    forwards: Vec<PortForwardSpec>,
    shutdown: CancellationToken,
    on_ready: F,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
    F: FnOnce(ConnectedBridgeInfo) + Send + 'static,
{
    if forwards.is_empty() {
        bail!("at least one port binding is required");
    }

    scan_handshake_magic(&mut reader).await?;
    let ready_frame = read_frame(&mut reader)
        .await?
        .ok_or_else(|| anyhow!("stdio bridge closed before Ready frame"))?;
    if ready_frame.kind != FrameKind::Ready {
        bail!("expected Ready frame, got {:?}", ready_frame.kind);
    }
    let ready: BridgeReadyInfo = serde_json::from_slice(&ready_frame.payload)
        .context("parsing Ready frame from remote bridge")?;

    // Resolve each forward spec's remote port and bind its local loopback TcpListener.
    let mut listeners: Vec<(TcpListener, u16, u16)> = Vec::with_capacity(forwards.len());
    let mut active_bindings = Vec::with_capacity(forwards.len());
    for spec in forwards {
        let remote_port = match spec.remote_port.or(ready.daemon_port) {
            Some(p) if p > 0 => p,
            _ => bail!("remote bridge did not report a running gato serve daemon port and no --remote-port was specified"),
        };
        let bind_addr = SocketAddr::from(([127, 0, 0, 1], spec.local_port));
        let listener = TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("failed to bind local loopback port {}", spec.local_port))?;
        let bound_port = listener.local_addr()?.port();
        active_bindings.push(ActiveBinding {
            local_port: bound_port,
            remote_port,
        });
        listeners.push((listener, bound_port, remote_port));
    }

    let primary_url = active_bindings
        .first()
        .map(|b| match ready.token.as_deref() {
            Some(tok) if !tok.is_empty() => {
                format!("http://127.0.0.1:{}/?token={tok}", b.local_port)
            }
            _ => format!("http://127.0.0.1:{}", b.local_port),
        });

    on_ready(ConnectedBridgeInfo {
        bindings: active_bindings,
        token: ready.token.clone(),
        hostname: ready.hostname.clone(),
        url: primary_url,
    });

    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(256);
    let streams: Arc<Mutex<HashMap<u32, ClientStreamEntry>>> = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU32::new(1));

    let writer_shutdown = shutdown.clone();
    let writer_task = tokio::spawn(async move {
        let mut ping_interval = tokio::time::interval(HEARTBEAT_INTERVAL);
        ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping_interval.tick().await;
        loop {
            tokio::select! {
                _ = writer_shutdown.cancelled() => break,
                _ = ping_interval.tick() => {
                    if write_frame(&mut writer, &Frame::ping(Vec::new())).await.is_err()
                        || writer.flush().await.is_err()
                    {
                        break;
                    }
                }
                maybe = out_rx.recv() => {
                    let Some(frame) = maybe else { break };
                    if write_frame(&mut writer, &frame).await.is_err() {
                        break;
                    }
                    while let Ok(extra) = out_rx.try_recv() {
                        if write_frame(&mut writer, &extra).await.is_err() {
                            return;
                        }
                    }
                    if writer.flush().await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Spawn one accept loop per local TcpListener.
    let mut accept_handles = Vec::with_capacity(listeners.len());
    for (listener, _local_port, remote_port) in listeners {
        let out_tx_acc = out_tx.clone();
        let streams_acc = Arc::clone(&streams);
        let next_id_acc = Arc::clone(&next_id);
        let acc_shutdown = shutdown.clone();
        accept_handles.push(tokio::spawn(async move {
            loop {
                let tcp = tokio::select! {
                    _ = acc_shutdown.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((s, _)) => s,
                        Err(_) => continue,
                    }
                };
                let _ = tcp.set_nodelay(true);
                let sid = next_id_acc.fetch_add(1, Ordering::Relaxed);
                let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
                let (ack_tx, ack_rx) = oneshot::channel::<Result<()>>();
                {
                    streams_acc.lock().await.insert(
                        sid,
                        ClientStreamEntry {
                            in_tx,
                            open_ack: Some(ack_tx),
                        },
                    );
                }
                let out_tx_conn = out_tx_acc.clone();
                let streams_conn = Arc::clone(&streams_acc);
                let conn_shutdown = acc_shutdown.clone();
                tokio::spawn(async move {
                    let open_req = OpenRequest {
                        host: "127.0.0.1".to_string(),
                        port: remote_port,
                    };
                    let Ok(open_frame) = Frame::open(sid, &open_req) else {
                        streams_conn.lock().await.remove(&sid);
                        return;
                    };
                    if out_tx_conn.send(open_frame).await.is_err() {
                        streams_conn.lock().await.remove(&sid);
                        return;
                    }
                    match tokio::time::timeout(OPEN_TIMEOUT, ack_rx).await {
                        Ok(Ok(Ok(()))) => {}
                        _ => {
                            streams_conn.lock().await.remove(&sid);
                            return;
                        }
                    }

                    let (mut tcp_read, mut tcp_write) = tcp.into_split();
                    let write_shutdown = conn_shutdown.clone();
                    let tcp_writer = tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = write_shutdown.cancelled() => break,
                                chunk = in_rx.recv() => match chunk {
                                    Some(bytes) => {
                                        if tcp_write.write_all(&bytes).await.is_err() {
                                            break;
                                        }
                                    }
                                    None => break,
                                }
                            }
                        }
                        let _ = tcp_write.shutdown().await;
                    });

                    let mut buf = vec![0u8; STREAM_READ_CHUNK];
                    loop {
                        tokio::select! {
                            _ = conn_shutdown.cancelled() => break,
                            n = tcp_read.read(&mut buf) => match n {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if out_tx_conn
                                        .send(Frame::data(sid, buf[..n].to_vec()))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    streams_conn.lock().await.remove(&sid);
                    tcp_writer.abort();
                    let _ = out_tx_conn.send(Frame::close(sid)).await;
                });
            }
        }));
    }

    // Inbound frame dispatch loop from remote bridge -> local TCP streams.
    loop {
        let frame = tokio::select! {
            _ = shutdown.cancelled() => break,
            res = read_frame(&mut reader) => match res {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(_) => break,
            }
        };

        match frame.kind {
            FrameKind::Ping => {
                let _ = out_tx.send(Frame::pong(frame.payload)).await;
            }
            FrameKind::Pong | FrameKind::Ready | FrameKind::Open => {}
            FrameKind::OpenOk => {
                let mut guard = streams.lock().await;
                if let Some(entry) = guard.get_mut(&frame.stream_id) {
                    if let Some(ack) = entry.open_ack.take() {
                        let _ = ack.send(Ok(()));
                    }
                }
            }
            FrameKind::Data => {
                let tx_opt = {
                    streams
                        .lock()
                        .await
                        .get(&frame.stream_id)
                        .map(|e| e.in_tx.clone())
                };
                if let Some(tx) = tx_opt {
                    if tx.send(frame.payload).await.is_err() {
                        streams.lock().await.remove(&frame.stream_id);
                    }
                }
            }
            FrameKind::Err => {
                let msg = String::from_utf8_lossy(&frame.payload).to_string();
                let mut guard = streams.lock().await;
                if let Some(mut entry) = guard.remove(&frame.stream_id) {
                    if let Some(ack) = entry.open_ack.take() {
                        let _ = ack.send(Err(anyhow!("{msg}")));
                    }
                }
            }
            FrameKind::Close => {
                streams.lock().await.remove(&frame.stream_id);
            }
        }
    }

    shutdown.cancel();
    for h in accept_handles {
        h.abort();
    }
    streams.lock().await.clear();
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

/// Spawn the remote transport (`ssh -T` or `--via <cmd>`), negotiate `GATO_STDIO_V1`,
/// and run the local multiplexed TCP forwarder until `shutdown` or transport EOF.
pub async fn run_stdio_bridge_client<F>(
    spec: StdioTransportSpec,
    forwards: Vec<PortForwardSpec>,
    shutdown: CancellationToken,
    on_ready: F,
) -> Result<()>
where
    F: FnOnce(ConnectedBridgeInfo) + Send + 'static,
{
    if let StdioTransportSpec::Ssh { ref host, port, .. } = spec {
        if let Ok((user, parsed_host, parsed_port)) = parse_ssh_destination(host) {
            let dest = match user {
                Some(u) => format!("{u}@{parsed_host}"),
                None => parsed_host,
            };
            let _ = recover_stale_control_master(&dest, port.or(parsed_port)).await;
        }
    }

    // If all forwards specify an explicit remote port and there's only one,
    // pass `--target-port` so the remote bridge skips daemon discovery/boot.
    let single_explicit_port = if forwards.len() == 1 {
        forwards[0].remote_port
    } else {
        None
    };

    let (program, args) = build_bridge_spawn_argv(&spec, single_explicit_port)?;
    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn stdio transport '{program}'"))?;

    let child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("stdio transport missing stdin pipe"))?;
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("stdio transport missing stdout pipe"))?;
    let child_stderr = child.stderr.take();

    // Drain stderr concurrently (bounded to 32 KiB) so the remote side never blocks
    // and we can surface MFA/auth failures cleanly if handshake fails.
    let stderr_handle = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(err) = child_stderr {
            let mut limited = err.take(32 * 1024);
            let _ = limited.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let res = run_client_over_io(child_stdout, child_stdin, forwards, shutdown, on_ready).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    let stderr_text = stderr_handle.await.unwrap_or_default();

    if let Err(err) = res {
        if let StdioTransportSpec::Ssh { ref host, .. } = spec {
            if classify_ssh_auth_failure(&stderr_text) == SshAuthFailureKind::NeedsLogin {
                bail!("Interactive SSH login/MFA required — run: gato ssh login {host}");
            }
        }
        if !stderr_text.is_empty() {
            bail!("{err}: {stderr_text}");
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_loopback_target_allows_loopback_and_blocks_remote_ips() {
        assert_eq!(
            validate_loopback_target("127.0.0.1", 8080).unwrap(),
            "127.0.0.1"
        );
        assert_eq!(
            validate_loopback_target("localhost", 3000).unwrap(),
            "127.0.0.1"
        );
        assert_eq!(validate_loopback_target("::1", 8080).unwrap(), "::1");
        assert_eq!(validate_loopback_target("[::1]", 8080).unwrap(), "::1");
        assert!(validate_loopback_target("127.0.0.1", 0).is_err());
        assert!(validate_loopback_target("169.254.169.254", 80).is_err());
        assert!(validate_loopback_target("10.0.0.1", 22).is_err());
        assert!(validate_loopback_target("example.com", 443).is_err());
    }

    #[test]
    fn build_bridge_spawn_argv_supports_ssh_and_custom_via() {
        let ssh_spec = StdioTransportSpec::Ssh {
            host: "ubuntu@gpu:2222".to_string(),
            port: None,
            remote_bin: Some("/home/u/.local/bin/gato".to_string()),
        };
        let (prog, args) = build_bridge_spawn_argv(&ssh_spec, Some(18080)).unwrap();
        assert_eq!(prog, "ssh");
        assert!(args.contains(&"-T".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"ServerAliveInterval=10".to_string()));
        assert!(args.contains(&"2222".to_string()));
        let remote_cmd = args.last().unwrap();
        assert!(remote_cmd.contains("connect --bridge --target-port 18080"));
        assert!(remote_cmd.contains("/home/linuxbrew/.linuxbrew/bin"));

        let via_spec = StdioTransportSpec::Via {
            command: "docker exec -i devbox".to_string(),
            remote_bin: None,
        };
        let (prog, args) = build_bridge_spawn_argv(&via_spec, None).unwrap();
        assert_eq!(prog, "docker");
        assert_eq!(&args[0..3], &["exec", "-i", "devbox"]);
        assert_eq!(args[3], "/bin/sh");
        assert_eq!(args[4], "-c");
        assert!(args[5].contains("connect --bridge"));
    }

    #[tokio::test]
    async fn framed_stdio_bridge_multiplexes_concurrent_tcp_streams_past_motd() {
        // 1. Start a local TCP echo server pretending to be a remote daemon.
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo_listener.local_addr().unwrap().port();
        let echo_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = echo_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if sock.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });

        // 2. Wire two in-memory duplex pipes simulating child stdin/stdout,
        //    including leading MOTD noise before GATO_STDIO_V1\n!
        let (c2s_write, c2s_read) = tokio::io::duplex(64 * 1024);
        let (mut s2c_write, s2c_read) = tokio::io::duplex(64 * 1024);
        s2c_write
            .write_all(b"Welcome to Ubuntu 24.04 LTS!\nLast login: Mon Dec 21\n")
            .await
            .unwrap();

        let server_shutdown = CancellationToken::new();
        let server_shutdown_c = server_shutdown.clone();
        let ready = BridgeReadyInfo {
            daemon_port: Some(echo_port),
            token: Some("tok-xyz".to_string()),
            hostname: Some("remote-box".to_string()),
        };
        let server_task = tokio::spawn(async move {
            serve_bridge_over_io(c2s_read, s2c_write, ready, server_shutdown_c)
                .await
                .unwrap();
        });

        let client_shutdown = CancellationToken::new();
        let client_shutdown_c = client_shutdown.clone();
        let (ready_tx, ready_rx) = oneshot::channel();
        let client_task = tokio::spawn(async move {
            run_client_over_io(
                s2c_read,
                c2s_write,
                vec![PortForwardSpec {
                    local_port: 0,
                    remote_port: None,
                }],
                client_shutdown_c,
                move |info| {
                    let _ = ready_tx.send(info);
                },
            )
            .await
            .unwrap();
        });

        let info = tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.bindings.len(), 1);
        assert_eq!(info.bindings[0].remote_port, echo_port);
        assert_eq!(info.token.as_deref(), Some("tok-xyz"));
        assert!(info.url.as_deref().unwrap().contains(&format!(
            "127.0.0.1:{}/?token=tok-xyz",
            info.bindings[0].local_port
        )));

        // 3. Open 4 concurrent TCP connections through the single multiplexed stdio pipe.
        let local_port = info.bindings[0].local_port;
        let mut conns = Vec::new();
        for i in 0..4usize {
            conns.push(tokio::spawn(async move {
                let mut stream = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
                let payload = format!("stream-{i}: {}", "hello-gato-".repeat(120));
                stream.write_all(payload.as_bytes()).await.unwrap();
                let mut resp = vec![0u8; payload.len()];
                stream.read_exact(&mut resp).await.unwrap();
                assert_eq!(resp, payload.as_bytes());
            }));
        }
        for c in conns {
            c.await.unwrap();
        }

        client_shutdown.cancel();
        server_shutdown.cancel();
        let _ = client_task.await;
        let _ = server_task.await;
        echo_task.abort();
    }

    #[test]
    fn extract_port_and_token_from_url_handles_ipv4_and_ipv6() {
        assert_eq!(
            extract_port_from_url("http://127.0.0.1:18080/?token=abc"),
            Some(18080)
        );
        assert_eq!(extract_port_from_url("http://[::1]:8080/"), Some(8080));
        assert_eq!(
            extract_token_from_url("http://127.0.0.1:18080/?token=secret123#top").as_deref(),
            Some("secret123")
        );
    }
}
