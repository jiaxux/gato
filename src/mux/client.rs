//! Synchronous RPC client, detached daemon auto-starter, and live preview
//! streaming subscriber for the native PTY multiplexer (`gato __muxd`).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use super::protocol::{
    decode_control, read_control_sync, read_frame_sync, write_control_sync, write_raw_sync,
    CaptureFormat, ClientReq, ClientRole, DaemonResp, HandoverState, PaneMeta, SpawnRequest,
    FRAME_CONTROL, FRAME_RAW,
};
use super::vt_backend::{create_vt_backend, VtBackend, VtCursor, VtEngineMode, VtModes};

/// Default per-RPC I/O timeout for [`MuxClient`].
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Timeout for the lightweight `Ping` readiness probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Maximum time [`ensure_daemon_running`] waits for a freshly spawned daemon
/// to bind its Unix socket and respond to `Ping`.
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(3);

/// Default scrollback depth for the local preview VT grid when not specified.
pub const DEFAULT_PREVIEW_SCROLLBACK: usize = 2000;

/// Monotonic clock origin for chunk-arrival timestamps (used by
/// [`MuxPreviewStream::chunk_timing`]).
static CHUNK_CLOCK: LazyLock<Instant> = LazyLock::new(Instant::now);

fn chunk_now_ms() -> u64 {
    CHUNK_CLOCK.elapsed().as_millis() as u64
}

/// Condvar wakeup pair poked by [`MuxPreviewStream`] whenever new output,
/// clipboard text, exit status, or disconnect arrives.
pub type PreviewWakeup = Arc<(Mutex<()>, Condvar)>;

/// Response payload from [`MuxClient::ping`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PongInfo {
    pub pid: u32,
    pub vt_backend: String,
    pub ghostty_lib: Option<String>,
    pub pane_count: usize,
}

/// Response payload from [`MuxClient::capture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedPaneData {
    pub text: String,
    pub total_lines: usize,
    pub cursor: VtCursor,
    pub modes: VtModes,
    pub cols: u16,
    pub rows: u16,
    pub history_size: usize,
    pub dead: bool,
    pub exit_code: Option<i32>,
}

/// Initial state snapshot received when attaching a [`MuxPreviewStream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewSnapshot {
    pub vt_bytes: Vec<u8>,
    pub ansi_rows: String,
    pub total_lines: usize,
    pub cursor: VtCursor,
    pub modes: VtModes,
    pub cols: u16,
    pub rows: u16,
    pub history_size: usize,
    pub dead: bool,
    pub exit_code: Option<i32>,
}

/// Asynchronous events emitted by [`MuxPreviewStream`] to an optional sink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEvent {
    /// Raw PTY output chunk received from the daemon.
    Raw(Vec<u8>),
    /// Decoded OSC 52 clipboard write from the pane.
    Clipboard(String),
    /// The pane's child process exited.
    Exited(Option<i32>),
    /// The daemon closed the preview stream connection.
    Disconnected,
}

/// RAII guard for the exclusive `<sock>.lock.start` file lock so concurrent
/// clients never stampede daemon startup.
struct StartLockGuard {
    file: File,
}

impl StartLockGuard {
    fn acquire(sock: &Path) -> Result<Self> {
        if let Some(parent) = sock.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create mux socket directory {}", parent.display()))?;
            }
        }
        let lock_path = start_lock_path(sock);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("open mux start lock {}", lock_path.display()))?;
        fs2::FileExt::lock_exclusive(&file)
            .with_context(|| format!("lock mux start lock {}", lock_path.display()))?;
        Ok(Self { file })
    }
}

impl Drop for StartLockGuard {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

fn start_lock_path(sock: &Path) -> PathBuf {
    let mut os = sock.as_os_str().to_os_string();
    os.push(".lock.start");
    PathBuf::from(os)
}

fn daemon_log_path(sock: &Path) -> PathBuf {
    #[cfg(not(test))]
    {
        if let Ok(app_dir) = crate::session::get_app_dir() {
            let _ = std::fs::create_dir_all(&app_dir);
            return app_dir.join("muxd.log");
        }
    }
    sock.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("muxd.log"))
        .unwrap_or_else(|| std::env::temp_dir().join("gato-muxd.log"))
}

fn open_daemon_log_stdio(log_path: &Path) -> Stdio {
    if let Some(parent) = log_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    match OpenOptions::new().create(true).append(true).open(log_path) {
        Ok(file) => Stdio::from(file),
        Err(err) => {
            tracing::debug!(
                path = %log_path.display(),
                error = %err,
                "failed to open muxd.log; falling back to /dev/null"
            );
            Stdio::null()
        }
    }
}

/// Fast-path probe: connect to `sock`, send [`ClientReq::Ping`], and confirm
/// a [`DaemonResp::Pong`] reply.
pub fn probe_daemon(sock: &Path) -> Result<PongInfo> {
    let mut stream = UnixStream::connect(sock)
        .with_context(|| format!("connect to mux socket {}", sock.display()))?;
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    write_control_sync(&mut stream, &ClientReq::Ping)?;
    match read_control_sync::<_, DaemonResp>(&mut stream)? {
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
        DaemonResp::Err { message } => bail!("mux daemon ping error: {message}"),
        other => bail!("unexpected response to mux Ping: {other:?}"),
    }
}

/// Ensure the detached `gato __muxd` daemon is running and responsive on `sock`.
///
/// - **Fast path**: attempts a direct `UnixStream::connect` + `Ping`, returning
///   in under 1 ms when the daemon is already up.
/// - **Cold start**: acquires an exclusive `fs2` lock on `<sock>.lock.start`,
///   re-checks connectivity (preventing concurrent startup stampedes), spawns
///   `current_exe() __muxd --socket <sock>` detached in its own session via
///   `setsid()`, and polls `Ping` with 10 ms -> 50 ms backoff for up to 3 s.
pub fn ensure_daemon_running(sock: &Path) -> Result<()> {
    ensure_daemon_running_with(sock, DAEMON_START_TIMEOUT, spawn_detached_daemon)
}

/// Spawn `current_exe() __muxd --socket <sock>` as a fully detached daemon
/// that outlives the calling TUI or CLI process.
///
/// Never calls `fork()` directly inside multithreaded Tokio: uses
/// `std::process::Command` with an async-signal-safe `pre_exec` hook that
/// invokes `libc::setsid()` and resets signal dispositions to `SIG_DFL`.
fn spawn_detached_daemon(sock: &Path) -> Result<Option<Child>> {
    let exe = std::env::var_os("GATO_MUXD_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| {
            std::env::current_exe().context("resolve current executable for mux daemon")
        })?;
    let log_path = daemon_log_path(sock);

    let mut cmd = Command::new(&exe);
    cmd.args(["__muxd", "--socket"])
        .arg(sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(open_daemon_log_stdio(&log_path));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `pre_exec` runs between `fork` and `exec` in the child
        // process. Only async-signal-safe syscalls (`setsid`, `sigaction`) and
        // non-allocating `io::Error::from_raw_os_error` are used.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                reset_signals_default_for_daemon()?;
                Ok(())
            });
        }
    }

    tracing::debug!(
        exe = %exe.display(),
        socket = %sock.display(),
        log = %log_path.display(),
        "spawning detached mux daemon"
    );

    let child = cmd.spawn().with_context(|| {
        format!(
            "spawn detached mux daemon ({} __muxd --socket {})",
            exe.display(),
            sock.display()
        )
    })?;
    Ok(Some(child))
}

#[cfg(unix)]
fn reset_signals_default_for_daemon() -> std::io::Result<()> {
    // Async-signal-safe reset of signal dispositions that the parent TUI may
    // have set to SIG_IGN (which otherwise survives exec).
    let signals = [
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGTSTP,
        libc::SIGTTIN,
        libc::SIGTTOU,
        libc::SIGPIPE,
    ];
    let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
    act.sa_sigaction = libc::SIG_DFL;
    act.sa_flags = 0;
    unsafe {
        libc::sigemptyset(&mut act.sa_mask);
    }
    for sig in signals {
        // SAFETY: `sigaction` with `SIG_DFL` is POSIX async-signal-safe.
        if unsafe { libc::sigaction(sig, &act, std::ptr::null_mut()) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

fn is_permission_denied(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|ioe| ioe.kind() == ErrorKind::PermissionDenied)
    })
}

fn is_daemon_absent_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|ioe| {
            matches!(
                ioe.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            )
        })
    })
}

fn cleanup_failed_child(child: &mut Option<Child>) {
    if let Some(ref mut proc_child) = child {
        let _ = proc_child.kill();
        let _ = proc_child.wait();
    }
}

fn ensure_daemon_running_with<F>(sock: &Path, timeout: Duration, spawn: F) -> Result<()>
where
    F: FnOnce(&Path) -> Result<Option<Child>>,
{
    // Fast path: daemon already running (or fail fast on OS/sandbox permission block).
    match probe_daemon(sock) {
        Ok(_) => return Ok(()),
        Err(err) if is_permission_denied(&err) => return Err(err),
        Err(_) => {}
    }

    // Cold start: serialize startup with `<sock>.lock.start`.
    let _lock = StartLockGuard::acquire(sock)?;

    // Re-check after acquiring lock to avoid stampeding if a peer just won.
    match probe_daemon(sock) {
        Ok(_) => return Ok(()),
        Err(err) if is_permission_denied(&err) => return Err(err),
        Err(_) => {}
    }

    let mut child = spawn(sock)?;

    let deadline = Instant::now() + timeout;
    let mut backoff = Duration::from_millis(10);
    let max_backoff = Duration::from_millis(50);

    loop {
        let last_err = match probe_daemon(sock) {
            Ok(_) => {
                // Intentionally drop `child` without waiting so the detached
                // daemon keeps running after we exit.
                drop(child);
                return Ok(());
            }
            Err(err) if is_permission_denied(&err) => {
                cleanup_failed_child(&mut child);
                return Err(err);
            }
            Err(err) => err,
        };

        if let Some(ref mut proc_child) = child {
            if let Ok(Some(status)) = proc_child.try_wait() {
                let log_path = daemon_log_path(sock);
                bail!(
                    "mux daemon exited prematurely with {status} before becoming ready on {} (see {})",
                    sock.display(),
                    log_path.display()
                );
            }
        }

        let now = Instant::now();
        if now >= deadline {
            cleanup_failed_child(&mut child);
            let log_path = daemon_log_path(sock);
            bail!(
                "timed out waiting {}ms for mux daemon on {} (see {}): {last_err:#}",
                timeout.as_millis(),
                sock.display(),
                log_path.display()
            );
        }

        std::thread::sleep(backoff.min(deadline.saturating_duration_since(now)));
        backoff = (backoff + Duration::from_millis(10)).min(max_backoff);
    }
}

/// Process-wide idle connection pool for [`MuxClient`] RPCs.
///
/// Callers check out an idle keepalive client for the active socket path, run
/// their RPC without holding the pool lock, and return it on success. Bounded
/// to 4 idle connections so concurrent callers never contend and FDs stay bounded.
const RPC_POOL_MAX_IDLE: usize = 4;
static RPC_CLIENT_POOL: LazyLock<Mutex<Vec<MuxClient>>> =
    LazyLock::new(|| Mutex::new(Vec::with_capacity(RPC_POOL_MAX_IDLE)));

fn checkout_pooled_client(sock: &Path, auto_start: bool) -> Option<MuxClient> {
    let mut pool = RPC_CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    // Discard stale entries pointing at a different socket path (e.g. test overrides).
    pool.retain(|c| c.socket_path == sock && c.stream.is_some());
    let mut client = pool.pop()?;
    client.auto_start = auto_start;
    Some(client)
}

fn return_pooled_client(client: MuxClient) {
    if client.stream.is_none() {
        return;
    }
    let mut pool = RPC_CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    if pool.len() < RPC_POOL_MAX_IDLE {
        pool.push(client);
    }
}

/// Run an RPC closure against a pooled keepalive [`MuxClient`] targeting the
/// active mux socket WITHOUT auto-starting the daemon.
///
/// Returns `Ok(None)` when no daemon is running (`NotFound` / `ConnectionRefused`),
/// preserving real I/O or permission errors as `Err`.
pub fn with_pooled_existing<T>(f: impl FnOnce(&mut MuxClient) -> Result<T>) -> Result<Option<T>> {
    let sock = super::socket_path();
    let (mut client, from_pool) = match checkout_pooled_client(&sock, false) {
        Some(c) => (c, true),
        None => match MuxClient::connect_existing(&sock) {
            Ok(c) => (c, false),
            Err(err) if is_daemon_absent_error(&err) => return Ok(None),
            Err(err) => return Err(err),
        },
    };
    match f(&mut client) {
        Ok(val) => {
            return_pooled_client(client);
            Ok(Some(val))
        }
        Err(err) if from_pool && is_daemon_absent_error(&err) => Ok(None),
        Err(err) => {
            return_pooled_client(client);
            Err(err)
        }
    }
}

/// Run an RPC closure against a pooled keepalive [`MuxClient`] targeting the
/// active mux socket, auto-starting `gato __muxd` if needed.
pub fn with_pooled_client<T>(f: impl FnOnce(&mut MuxClient) -> Result<T>) -> Result<T> {
    let sock = super::socket_path();
    let mut client = match checkout_pooled_client(&sock, true) {
        Some(c) => c,
        None => MuxClient::connect(&sock)?,
    };
    let res = f(&mut client);
    return_pooled_client(client);
    res
}

/// Synchronous RPC client talking to `gato __muxd` over a Unix domain socket.
pub struct MuxClient {
    socket_path: PathBuf,
    stream: Option<UnixStream>,
    io_timeout: Duration,
    auto_start: bool,
}

impl MuxClient {
    /// Connect to the default mux socket (`crate::mux::socket_path()`),
    /// auto-starting the detached daemon if needed.
    pub fn connect_default() -> Result<Self> {
        Self::connect(super::socket_path())
    }

    /// Connect to `sock`, auto-starting the detached daemon if needed.
    ///
    /// Fast path: attempts `UnixStream::connect` directly first, avoiding a
    /// redundant `Ping` socket when the daemon is already up.
    pub fn connect(sock: impl Into<PathBuf>) -> Result<Self> {
        let socket_path = sock.into();
        let stream = match open_rpc_stream(&socket_path, DEFAULT_RPC_TIMEOUT) {
            Ok(s) => s,
            Err(err) if is_daemon_absent_error(&err) => {
                ensure_daemon_running(&socket_path)?;
                open_rpc_stream(&socket_path, DEFAULT_RPC_TIMEOUT)?
            }
            Err(err) => return Err(err),
        };
        Ok(Self {
            socket_path,
            stream: Some(stream),
            io_timeout: DEFAULT_RPC_TIMEOUT,
            auto_start: true,
        })
    }

    /// Connect to an already-running daemon on `sock` without auto-starting it.
    pub fn connect_existing(sock: impl Into<PathBuf>) -> Result<Self> {
        let socket_path = sock.into();
        let stream = open_rpc_stream(&socket_path, DEFAULT_RPC_TIMEOUT)?;
        Ok(Self {
            socket_path,
            stream: Some(stream),
            io_timeout: DEFAULT_RPC_TIMEOUT,
            auto_start: false,
        })
    }

    /// Override the per-RPC read/write timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.io_timeout = timeout;
        if let Some(ref stream) = self.stream {
            let _ = stream.set_read_timeout(Some(timeout));
            let _ = stream.set_write_timeout(Some(timeout));
        }
        self
    }

    /// Socket path this client targets.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    fn reconnect(&mut self, allow_auto_start: bool) -> Result<()> {
        self.stream = None;
        match open_rpc_stream(&self.socket_path, self.io_timeout) {
            Ok(stream) => {
                self.stream = Some(stream);
                Ok(())
            }
            Err(first_err) if allow_auto_start && self.auto_start => {
                ensure_daemon_running(&self.socket_path)?;
                let stream = open_rpc_stream(&self.socket_path, self.io_timeout)
                    .with_context(|| {
                        format!(
                            "reconnect to mux daemon {} after restart (initial error: {first_err:#})",
                            self.socket_path.display()
                        )
                    })?;
                self.stream = Some(stream);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn request(&mut self, op: &'static str, req: &ClientReq) -> Result<DaemonResp> {
        let extra_delay_ms = match req {
            ClientReq::Paste {
                delay_enter_ms: Some(ms),
                ..
            }
            | ClientReq::SendKeys {
                enter_delay_ms: Some(ms),
                ..
            } => *ms,
            _ => 0,
        };
        let is_shutdown = matches!(req, ClientReq::Shutdown);

        if self.stream.is_none() {
            self.reconnect(!is_shutdown).with_context(|| {
                format!("mux RPC {op}: connect to {}", self.socket_path.display())
            })?;
        }

        let attempt_res = self.send_and_recv(req, extra_delay_ms);
        match attempt_res {
            Ok(resp) => {
                if is_shutdown {
                    self.stream = None;
                }
                Ok(resp)
            }
            Err(err) if !is_shutdown && is_reconnectable_error(&err) => {
                tracing::debug!(
                    op,
                    socket = %self.socket_path.display(),
                    error = %err,
                    "mux RPC connection broken; reconnecting and retrying once"
                );
                self.reconnect(true).with_context(|| {
                    format!(
                        "mux RPC {op}: reconnect to {} after disconnect ({err:#})",
                        self.socket_path.display()
                    )
                })?;
                match self.send_and_recv(req, extra_delay_ms) {
                    Ok(resp) => Ok(resp),
                    Err(retry_err) => {
                        self.stream = None;
                        Err(retry_err).with_context(|| {
                            format!(
                                "mux RPC {op} failed after reconnect on {}",
                                self.socket_path.display()
                            )
                        })
                    }
                }
            }
            Err(err) => {
                // Drop potentially desynchronized stream so future calls reconnect cleanly.
                self.stream = None;
                Err(err).with_context(|| {
                    format!("mux RPC {op} failed on {}", self.socket_path.display())
                })
            }
        }
    }

    fn send_and_recv(&mut self, req: &ClientReq, extra_delay_ms: u64) -> Result<DaemonResp> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| anyhow!("mux client is not connected"))?;
        let read_timeout = self.io_timeout + Duration::from_millis(extra_delay_ms);
        let _ = stream.set_read_timeout(Some(read_timeout));
        let _ = stream.set_write_timeout(Some(self.io_timeout));

        write_control_sync(stream, req)?;
        read_control_sync(stream)
    }

    fn expect_ok(op: &'static str, resp: DaemonResp) -> Result<()> {
        match resp {
            DaemonResp::Ok => Ok(()),
            DaemonResp::Err { message } => bail!("mux {op}: {message}"),
            other => bail!("mux {op}: unexpected response {other:?}"),
        }
    }

    /// Ping the daemon and return process / VT engine info.
    pub fn ping(&mut self) -> Result<PongInfo> {
        match self.request("ping", &ClientReq::Ping)? {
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
            DaemonResp::Err { message } => bail!("mux ping: {message}"),
            other => bail!("mux ping: unexpected response {other:?}"),
        }
    }

    /// Ask the daemon to shut down cleanly.
    pub fn shutdown(&mut self) -> Result<()> {
        let resp = self.request("shutdown", &ClientReq::Shutdown)?;
        Self::expect_ok("shutdown", resp)
    }

    /// Spawn a new managed PTY session in the daemon.
    pub fn spawn(&mut self, req: SpawnRequest) -> Result<()> {
        let resp = self.request("spawn", &ClientReq::Spawn(req))?;
        Self::expect_ok("spawn", resp)
    }

    /// Respawn a dead (or existing) pane in-place with a fresh PTY process.
    pub fn respawn(
        &mut self,
        name: &str,
        working_dir: &str,
        command: Option<String>,
        env: HashMap<String, String>,
    ) -> Result<()> {
        let req = ClientReq::Respawn {
            name: name.to_string(),
            working_dir: working_dir.to_string(),
            command,
            env,
        };
        let resp = self.request("respawn", &req)?;
        Self::expect_ok("respawn", resp)
    }

    /// Kill and remove a single managed session by name.
    pub fn kill(&mut self, name: &str) -> Result<()> {
        let resp = self.request(
            "kill",
            &ClientReq::Kill {
                name: name.to_string(),
            },
        )?;
        Self::expect_ok("kill", resp)
    }

    /// Kill all managed sessions whose name starts with `prefix`.
    pub fn kill_all(&mut self, prefix: &str) -> Result<()> {
        let resp = self.request(
            "kill_all",
            &ClientReq::KillAll {
                prefix: prefix.to_string(),
            },
        )?;
        Self::expect_ok("kill_all", resp)
    }

    /// Rename a managed session.
    pub fn rename(&mut self, old: &str, new: &str) -> Result<()> {
        let resp = self.request(
            "rename",
            &ClientReq::Rename {
                old_name: old.to_string(),
                new_name: new.to_string(),
            },
        )?;
        Self::expect_ok("rename", resp)
    }

    /// List all managed session names.
    pub fn list_sessions(&mut self) -> Result<Vec<String>> {
        match self.request("list_sessions", &ClientReq::List)? {
            DaemonResp::Sessions(sessions) => Ok(sessions),
            DaemonResp::Err { message } => bail!("mux list_sessions: {message}"),
            other => bail!("mux list_sessions: unexpected response {other:?}"),
        }
    }

    /// Check whether a session exists in the daemon.
    pub fn exists(&mut self, name: &str) -> Result<bool> {
        let sessions = self.list_sessions()?;
        Ok(sessions.iter().any(|s| s == name))
    }

    /// Query batched metadata for all sessions (`None`) or a specific subset.
    pub fn metadata(&mut self, names: Option<Vec<String>>) -> Result<Vec<PaneMeta>> {
        match self.request("metadata", &ClientReq::Metadata { names })? {
            DaemonResp::MetadataBatch(meta) => Ok(meta),
            DaemonResp::Err { message } => bail!("mux metadata: {message}"),
            other => bail!("mux metadata: unexpected response {other:?}"),
        }
    }

    /// Capture pane content (plain text, ANSI SGR rows, or VT rehydration stream)
    /// along with authoritative cursor/mode/exit metadata.
    pub fn capture(
        &mut self,
        name: &str,
        lines: Option<usize>,
        format: CaptureFormat,
        include_scrollback: bool,
    ) -> Result<CapturedPaneData> {
        let req = ClientReq::Capture {
            name: name.to_string(),
            lines,
            format,
            include_scrollback,
        };
        match self.request("capture", &req)? {
            DaemonResp::Captured {
                text,
                total_lines,
                cursor,
                modes,
                cols,
                rows,
                history_size,
                dead,
                exit_code,
            } => Ok(CapturedPaneData {
                text,
                total_lines,
                cursor,
                modes,
                cols,
                rows,
                history_size,
                dead,
                exit_code,
            }),
            DaemonResp::Err { message } => bail!("mux capture: {message}"),
            other => bail!("mux capture: unexpected response {other:?}"),
        }
    }

    /// Write raw bytes directly to a pane's PTY master fd.
    pub fn send_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        let req = ClientReq::SendBytes {
            name: name.to_string(),
            data: bytes.to_vec(),
        };
        let resp = self.request("send_bytes", &req)?;
        Self::expect_ok("send_bytes", resp)
    }

    /// Paste `text` into a pane (honoring DECSET 2004 bracketed paste inside the
    /// daemon) with an optional trailing Enter delay in milliseconds.
    pub fn paste(&mut self, name: &str, text: &str, delay_enter_ms: Option<u64>) -> Result<()> {
        let req = ClientReq::Paste {
            name: name.to_string(),
            text: text.to_string(),
            delay_enter_ms,
        };
        let resp = self.request("paste", &req)?;
        Self::expect_ok("paste", resp)
    }

    /// Send tmux-style key tokens (or literal strings) to a pane.
    pub fn send_keys(
        &mut self,
        name: &str,
        tokens: Vec<String>,
        literal: bool,
        enter_delay_ms: Option<u64>,
    ) -> Result<()> {
        let req = ClientReq::SendKeys {
            name: name.to_string(),
            tokens,
            literal,
            enter_delay_ms,
        };
        let resp = self.request("send_keys", &req)?;
        Self::expect_ok("send_keys", resp)
    }

    /// Request a pane resize under the given [`ClientRole`] arbitration priority.
    pub fn resize(
        &mut self,
        name: &str,
        cols: u16,
        rows: u16,
        role: ClientRole,
        owner: Option<String>,
    ) -> Result<()> {
        let req = ClientReq::Resize {
            name: name.to_string(),
            cols,
            rows,
            role,
            owner,
        };
        let resp = self.request("resize", &req)?;
        Self::expect_ok("resize", resp)
    }

    /// Set or remove (`None`) a hidden per-session environment key in the daemon.
    pub fn set_env(&mut self, name: &str, key: &str, val: Option<String>) -> Result<()> {
        let req = ClientReq::SetEnv {
            name: name.to_string(),
            key: key.to_string(),
            value: val,
        };
        let resp = self.request("set_env", &req)?;
        Self::expect_ok("set_env", resp)
    }

    /// Read a hidden per-session environment key from the daemon.
    pub fn get_env(&mut self, name: &str, key: &str) -> Result<Option<String>> {
        let req = ClientReq::GetEnv {
            name: name.to_string(),
            key: key.to_string(),
        };
        match self.request("get_env", &req)? {
            DaemonResp::EnvValue(val) => Ok(val),
            DaemonResp::Err { message } => bail!("mux get_env: {message}"),
            other => bail!("mux get_env: unexpected response {other:?}"),
        }
    }

    /// Set or remove (`None`) a user option (e.g. `@aoe_title`, `@aoe_size_owner`).
    pub fn set_option(&mut self, name: &str, key: &str, val: Option<String>) -> Result<()> {
        let req = ClientReq::SetOption {
            name: name.to_string(),
            key: key.to_string(),
            value: val,
        };
        let resp = self.request("set_option", &req)?;
        Self::expect_ok("set_option", resp)
    }

    /// Read a user option from a managed session.
    pub fn get_option(&mut self, name: &str, key: &str) -> Result<Option<String>> {
        let req = ClientReq::GetOption {
            name: name.to_string(),
            key: key.to_string(),
        };
        match self.request("get_option", &req)? {
            DaemonResp::OptionValue(val) => Ok(val),
            DaemonResp::Err { message } => bail!("mux get_option: {message}"),
            other => bail!("mux get_option: unexpected response {other:?}"),
        }
    }

    /// Reset wedged TUI modes on a managed pane (`RESET_TERMINAL_SEQ`) without
    /// terminating its child process.
    pub fn reset_terminal(&mut self, name: &str) -> Result<()> {
        let req = ClientReq::ResetTerminal {
            name: name.to_string(),
        };
        let resp = self.request("reset_terminal", &req)?;
        Self::expect_ok("reset_terminal", resp)
    }

    /// Freeze/buffer active panes in the daemon and capture a serializable
    /// [`HandoverState`] snapshot (optionally writing it atomically to `output_path`).
    pub fn prepare_handover(&mut self, output_path: Option<String>) -> Result<HandoverState> {
        let req = ClientReq::PrepareHandover { output_path };
        match self.request("prepare_handover", &req)? {
            DaemonResp::HandoverPrepared(state) => Ok(state),
            DaemonResp::Err { message } => bail!("mux prepare_handover: {message}"),
            other => bail!("mux prepare_handover: unexpected response {other:?}"),
        }
    }
}

fn open_rpc_stream(sock: &Path, timeout: Duration) -> Result<UnixStream> {
    let stream = UnixStream::connect(sock)
        .with_context(|| format!("connect to mux socket {}", sock.display()))?;
    stream
        .set_read_timeout(Some(timeout))
        .context("set mux socket read timeout")?;
    stream
        .set_write_timeout(Some(timeout))
        .context("set mux socket write timeout")?;
    Ok(stream)
}

fn is_reconnectable_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if matches!(
                io_err.kind(),
                ErrorKind::BrokenPipe
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::NotConnected
            ) {
                return true;
            }
        }
    }
    let msg = format!("{err:#}");
    msg.contains("unexpected EOF")
}

/// Shared inner state updated by [`MuxPreviewStream`]'s background reader thread.
struct PreviewShared {
    /// Optional local VT backend (`None` for grid-free clipboard-only observers).
    vt: Mutex<Option<Box<dyn VtBackend>>>,
    writer: Mutex<UnixStream>,
    cols: AtomicU16,
    rows: AtomicU16,
    alive: AtomicBool,
    stop: AtomicBool,
    dead: AtomicBool,
    exit_code: Mutex<Option<i32>>,
    app_cursor: AtomicBool,
    sync_update_active: AtomicBool,
    grid_gen: AtomicU64,
    chunk_seq: AtomicU64,
    last_chunk_ms: AtomicU64,
    prev_gap_ms: AtomicU64,
    clipboard: Mutex<Option<String>>,
    clipboard_seq: AtomicU64,
    wakeup: Mutex<Option<PreviewWakeup>>,
    event_sink: Mutex<Option<SyncSender<PreviewEvent>>>,
}

impl PreviewShared {
    fn notify_wakeup(&self) {
        let pair = self.wakeup.lock().ok().and_then(|g| g.clone());
        if let Some(pair) = pair {
            if let Ok(_guard) = pair.0.lock() {
                pair.1.notify_one();
            }
        }
    }

    fn emit_event(&self, event: PreviewEvent) {
        if let Ok(guard) = self.event_sink.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.try_send(event);
            }
        }
    }

    fn publish_clipboard(&self, text: String) {
        if text.is_empty() {
            return;
        }
        if let Ok(mut slot) = self.clipboard.lock() {
            *slot = Some(text.clone());
        }
        self.clipboard_seq.fetch_add(1, Ordering::Release);
        self.emit_event(PreviewEvent::Clipboard(text));
        self.notify_wakeup();
    }
}

/// Live preview & OSC 52 subscriber connected to `gato __muxd` via
/// `ClientReq::Attach { role: ClientRole::Preview }`.
///
/// Maintains a locally rehydrated [`VtBackend`] fed incrementally by incoming
/// `FRAME_RAW` bytes, captures `DaemonResp::Clipboard` and `DaemonResp::Exited`
/// notifications, and writes raw keystrokes directly down the open Unix socket
/// with zero forks and zero round-trips.
pub struct MuxPreviewStream {
    name: String,
    initial_snapshot: PreviewSnapshot,
    shared: Arc<PreviewShared>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl MuxPreviewStream {
    /// Connect to `name` on the default mux socket (auto-starting the daemon if
    /// needed) using [`DEFAULT_PREVIEW_SCROLLBACK`] and the configured VT engine.
    pub fn connect_default(name: &str, cols: u16, rows: u16) -> Result<Self> {
        Self::connect(&super::socket_path(), name, cols, rows)
    }

    /// Connect to `name` on `sock` (auto-starting the daemon if needed).
    pub fn connect(sock: &Path, name: &str, cols: u16, rows: u16) -> Result<Self> {
        Self::connect_with_options(
            sock,
            name,
            cols,
            rows,
            DEFAULT_PREVIEW_SCROLLBACK,
            super::active_vt_engine(),
            true,
        )
    }

    /// Connect to `name` on an already-running daemon at `sock` without
    /// auto-starting it.
    pub fn connect_existing(sock: &Path, name: &str, cols: u16, rows: u16) -> Result<Self> {
        Self::connect_with_options(
            sock,
            name,
            cols,
            rows,
            DEFAULT_PREVIEW_SCROLLBACK,
            super::active_vt_engine(),
            false,
        )
    }

    /// Connect a lightweight, grid-free clipboard/event observer (`want_snapshot: false`)
    /// to an already-running daemon on `sock`. Receives authoritative `DaemonResp::Clipboard`
    /// and `DaemonResp::Exited` frames without constructing or feeding a local VT grid.
    pub fn connect_clipboard_only(sock: &Path, name: &str) -> Result<Self> {
        let mut stream = UnixStream::connect(sock)
            .with_context(|| format!("connect clipboard stream to {}", sock.display()))?;
        stream
            .set_read_timeout(Some(DEFAULT_RPC_TIMEOUT))
            .context("set clipboard handshake read timeout")?;
        stream
            .set_write_timeout(Some(DEFAULT_RPC_TIMEOUT))
            .context("set clipboard handshake write timeout")?;

        let req = ClientReq::Attach {
            name: name.to_string(),
            role: ClientRole::Preview,
            cols: 0,
            rows: 0,
            want_snapshot: false,
        };
        write_control_sync(&mut stream, &req)
            .with_context(|| format!("send Attach(Preview, no-snapshot) for '{name}'"))?;

        match read_control_sync::<_, DaemonResp>(&mut stream)
            .with_context(|| format!("read Attach ack for '{name}'"))?
        {
            DaemonResp::Ok => {}
            DaemonResp::Err { message } => {
                bail!("mux attach clipboard '{name}' failed: {message}");
            }
            other => {
                bail!("mux attach clipboard '{name}': expected Ok, got {other:?}");
            }
        }

        stream
            .set_read_timeout(None)
            .context("clear clipboard stream read timeout")?;

        let writer = stream
            .try_clone()
            .context("clone clipboard UnixStream for writer")?;

        let shared = Arc::new(PreviewShared {
            vt: Mutex::new(None),
            writer: Mutex::new(writer),
            cols: AtomicU16::new(0),
            rows: AtomicU16::new(0),
            alive: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            exit_code: Mutex::new(None),
            app_cursor: AtomicBool::new(false),
            sync_update_active: AtomicBool::new(false),
            grid_gen: AtomicU64::new(0),
            chunk_seq: AtomicU64::new(0),
            last_chunk_ms: AtomicU64::new(0),
            prev_gap_ms: AtomicU64::new(0),
            clipboard: Mutex::new(None),
            clipboard_seq: AtomicU64::new(0),
            wakeup: Mutex::new(None),
            event_sink: Mutex::new(None),
        });

        let reader_shared = Arc::clone(&shared);
        let reader_name = name.to_string();
        let reader_handle = std::thread::Builder::new()
            .name(format!("mux-clip-{name}"))
            .spawn(move || {
                run_preview_reader(stream, reader_shared, 0, VtEngineMode::Vt100, &reader_name);
            })
            .context("spawn mux clipboard reader thread")?;

        let empty_snap = PreviewSnapshot {
            vt_bytes: Vec::new(),
            ansi_rows: String::new(),
            total_lines: 0,
            cursor: VtCursor::default(),
            modes: VtModes::default(),
            cols: 0,
            rows: 0,
            history_size: 0,
            dead: false,
            exit_code: None,
        };

        Ok(Self {
            name: name.to_string(),
            initial_snapshot: empty_snap,
            shared,
            reader: Mutex::new(Some(reader_handle)),
        })
    }

    /// Connect with explicit scrollback depth, VT engine mode, and auto-start control.
    ///
    /// Pass `cols = 0, rows = 0` to inherit the daemon pane's current geometry
    /// without issuing a preview resize.
    pub fn connect_with_options(
        sock: &Path,
        name: &str,
        cols: u16,
        rows: u16,
        scrollback_lines: usize,
        vt_mode: VtEngineMode,
        auto_start: bool,
    ) -> Result<Self> {
        if auto_start {
            ensure_daemon_running(sock)?;
        }

        let mut stream = UnixStream::connect(sock)
            .with_context(|| format!("connect preview stream to {}", sock.display()))?;
        stream
            .set_read_timeout(Some(DEFAULT_RPC_TIMEOUT))
            .context("set preview handshake read timeout")?;
        stream
            .set_write_timeout(Some(DEFAULT_RPC_TIMEOUT))
            .context("set preview handshake write timeout")?;

        let req = ClientReq::Attach {
            name: name.to_string(),
            role: ClientRole::Preview,
            cols,
            rows,
            want_snapshot: true,
        };
        write_control_sync(&mut stream, &req)
            .with_context(|| format!("send Attach(Preview) for '{name}'"))?;

        let mut snapshot = match read_control_sync::<_, DaemonResp>(&mut stream)
            .with_context(|| format!("read initial Snapshot for '{name}'"))?
        {
            DaemonResp::Snapshot {
                vt_bytes,
                ansi_rows,
                total_lines,
                cursor,
                modes,
                cols,
                rows,
                history_size,
                dead,
                exit_code,
            } => PreviewSnapshot {
                vt_bytes,
                ansi_rows,
                total_lines,
                cursor,
                modes,
                cols,
                rows,
                history_size,
                dead,
                exit_code,
            },
            DaemonResp::Err { message } => {
                bail!("mux attach preview '{name}' failed: {message}");
            }
            other => {
                bail!("mux attach preview '{name}': expected Snapshot, got {other:?}");
            }
        };

        // Clear read timeout for long-lived streaming reads.
        stream
            .set_read_timeout(None)
            .context("clear preview stream read timeout")?;

        let init_cols = snapshot.cols.max(1);
        let init_rows = snapshot.rows.max(1);
        let mut vt = create_vt_backend(init_cols, init_rows, scrollback_lines, vt_mode);
        if !snapshot.vt_bytes.is_empty() {
            let _ = vt.process(&snapshot.vt_bytes);
        }
        // Release potentially large snapshot byte/ANSI buffers now that `vt` is rehydrated.
        snapshot.vt_bytes = Vec::new();
        snapshot.ansi_rows = String::new();

        let vt_modes = vt.modes();
        let app_cursor = snapshot.modes.application_cursor || vt_modes.application_cursor;
        let sync_update = snapshot.modes.synchronized_update || vt_modes.synchronized_update;

        let writer = stream
            .try_clone()
            .context("clone preview UnixStream for writer")?;

        let shared = Arc::new(PreviewShared {
            vt: Mutex::new(Some(vt)),
            writer: Mutex::new(writer),
            cols: AtomicU16::new(init_cols),
            rows: AtomicU16::new(init_rows),
            alive: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            dead: AtomicBool::new(snapshot.dead),
            exit_code: Mutex::new(snapshot.exit_code),
            app_cursor: AtomicBool::new(app_cursor),
            sync_update_active: AtomicBool::new(sync_update),
            grid_gen: AtomicU64::new(1),
            chunk_seq: AtomicU64::new(0),
            last_chunk_ms: AtomicU64::new(0),
            prev_gap_ms: AtomicU64::new(0),
            clipboard: Mutex::new(None),
            clipboard_seq: AtomicU64::new(0),
            wakeup: Mutex::new(None),
            event_sink: Mutex::new(None),
        });

        let reader_shared = Arc::clone(&shared);
        let reader_name = name.to_string();
        let reader_handle = std::thread::Builder::new()
            .name(format!("mux-preview-{name}"))
            .spawn(move || {
                run_preview_reader(
                    stream,
                    reader_shared,
                    scrollback_lines,
                    vt_mode,
                    &reader_name,
                );
            })
            .context("spawn mux preview reader thread")?;

        Ok(Self {
            name: name.to_string(),
            initial_snapshot: snapshot,
            shared,
            reader: Mutex::new(Some(reader_handle)),
        })
    }

    /// Session name this preview stream is attached to.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Initial [`PreviewSnapshot`] received upon attach.
    pub fn initial_snapshot(&self) -> &PreviewSnapshot {
        &self.initial_snapshot
    }

    /// Whether the underlying Unix stream is still connected and receiving frames.
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    /// Whether the remote pane process has exited (`remain-on-exit`).
    pub fn is_dead(&self) -> bool {
        self.shared.dead.load(Ordering::Acquire)
    }

    /// Exit code of the remote pane process once dead, if reported.
    pub fn exit_code(&self) -> Option<i32> {
        self.shared.exit_code.lock().ok().and_then(|g| *g)
    }

    /// Current local VT grid dimensions `(cols, rows)`.
    pub fn size(&self) -> (u16, u16) {
        (
            self.shared.cols.load(Ordering::Relaxed),
            self.shared.rows.load(Ordering::Relaxed),
        )
    }

    /// Current cursor position and visibility from the local VT grid.
    pub fn cursor(&self) -> VtCursor {
        self.shared
            .vt
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|vt| vt.cursor()))
            .unwrap_or_default()
    }

    /// Current DEC terminal modes from the local VT grid.
    pub fn modes(&self) -> VtModes {
        self.shared
            .vt
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|vt| vt.modes()))
            .unwrap_or_default()
    }

    /// Fast atomic snapshot of DECCKM (application cursor keys mode).
    pub fn application_cursor(&self) -> bool {
        self.shared.app_cursor.load(Ordering::Relaxed)
    }

    /// Fast atomic snapshot of DEC synchronized update mode (`CSI ? 2026 h/l`).
    pub fn synchronized_update_active(&self) -> bool {
        self.shared.sync_update_active.load(Ordering::Acquire)
    }

    /// Monotonic generation counter bumped on every applied raw chunk or snapshot.
    pub fn grid_gen(&self) -> u64 {
        self.shared.grid_gen.load(Ordering::Acquire)
    }

    /// Current scrollback depth in lines from the local VT grid.
    pub fn history_size(&self) -> usize {
        self.shared
            .vt
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().map(|vt| vt.history_size()))
            .unwrap_or(0)
    }

    /// Chunk-arrival timing `(since_last_chunk_ms, prev_gap_ms)` for debounce
    /// logic, matching `VtChannel::chunk_timing`. Returns `None` before any
    /// incremental raw chunk has arrived.
    pub fn chunk_timing(&self) -> Option<(u64, u64)> {
        if self.shared.chunk_seq.load(Ordering::Acquire) == 0 {
            return None;
        }
        let since_last =
            chunk_now_ms().saturating_sub(self.shared.last_chunk_ms.load(Ordering::Relaxed));
        Some((since_last, self.shared.prev_gap_ms.load(Ordering::Relaxed)))
    }

    /// Render the local VT grid as per-row ANSI SGR text plus total line count.
    pub fn render_ansi_rows(&self, max_lines: Option<usize>) -> (String, usize) {
        self.shared
            .vt
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().map(|vt| vt.render_ansi_rows(max_lines)))
            .unwrap_or_default()
    }

    /// Render the local VT grid as plain text.
    pub fn render_plain(&self, max_lines: Option<usize>) -> String {
        self.shared
            .vt
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().map(|vt| vt.render_plain(max_lines)))
            .unwrap_or_default()
    }

    /// Run a closure atomically under the local [`VtBackend`] lock (returns `None`
    /// for grid-free clipboard-only streams).
    pub fn with_vt<R>(&self, f: impl FnOnce(&mut (dyn VtBackend + 'static)) -> R) -> Option<R> {
        let mut guard = self
            .shared
            .vt
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.as_deref_mut().map(f)
    }

    /// Consume and return the newest OSC 52 clipboard write, if any.
    pub fn take_clipboard(&self) -> Option<String> {
        self.shared
            .clipboard
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    /// Monotonic counter bumped whenever a clipboard write is received.
    pub fn clipboard_sequence(&self) -> u64 {
        self.shared.clipboard_seq.load(Ordering::Acquire)
    }

    /// Non-destructively read the latest clipboard text if its sequence number
    /// exceeds `*seen`, advancing `*seen`. Designed for multi-consumer observers
    /// like `Osc52Channel`.
    pub fn clipboard_after(&self, seen: &mut u64) -> Option<String> {
        let current = self.clipboard_sequence();
        if current <= *seen {
            return None;
        }
        *seen = current;
        self.shared.clipboard.lock().ok().and_then(|g| g.clone())
    }

    /// Register a `(Mutex, Condvar)` wakeup pair poked on every output chunk,
    /// clipboard write, exit event, or disconnect.
    pub fn set_change_wakeup(&self, wakeup: PreviewWakeup) {
        if let Ok(mut slot) = self.shared.wakeup.lock() {
            *slot = Some(wakeup);
        }
    }

    /// Register an optional bounded channel to receive raw stream, clipboard,
    /// exit, and disconnect [`PreviewEvent`]s without unbounded buffering.
    pub fn set_event_sink(&self, sink: SyncSender<PreviewEvent>) {
        if let Ok(mut slot) = self.shared.event_sink.lock() {
            *slot = Some(sink);
        }
    }

    /// Write raw keystroke bytes directly down the already-open preview socket
    /// as a `FRAME_RAW` frame (zero forks, zero RPC round-trip).
    pub fn send_input(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.is_alive() {
            bail!(
                "mux preview stream for '{}' is no longer connected",
                self.name
            );
        }
        let mut writer = self
            .shared
            .writer
            .lock()
            .map_err(|_| anyhow!("mux preview writer lock poisoned"))?;
        write_raw_sync(&mut *writer, bytes)
            .with_context(|| format!("send raw input to mux preview '{}'", self.name))
    }

    /// Request a preview-priority resize (`ClientRole::Preview`) over the open
    /// socket. The local VT grid is updated only when the daemon accepts the
    /// resize and pushes back an authoritative `Snapshot` or `Resized` frame,
    /// preventing geometry drift when a higher-priority `Fullscreen`/`Web`
    /// client holds the pane.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if !self.is_alive() {
            bail!(
                "mux preview stream for '{}' is no longer connected",
                self.name
            );
        }
        let req = ClientReq::Resize {
            name: self.name.clone(),
            cols,
            rows,
            role: ClientRole::Preview,
            owner: None,
        };
        let mut writer = self
            .shared
            .writer
            .lock()
            .map_err(|_| anyhow!("mux preview writer lock poisoned"))?;
        write_control_sync(&mut *writer, &req)
            .with_context(|| format!("send preview resize for '{}'", self.name))
    }

    /// Cleanly detach from the daemon and stop the background reader thread.
    pub fn detach(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.alive.store(false, Ordering::Release);
        if let Ok(mut writer) = self.shared.writer.lock() {
            let _ = writer.set_write_timeout(Some(Duration::from_millis(50)));
            let _ = write_control_sync(&mut *writer, &ClientReq::Detach);
            let _ = writer.flush();
            let _ = writer.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for MuxPreviewStream {
    fn drop(&mut self) {
        self.detach();
        if let Ok(mut guard) = self.reader.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

fn run_preview_reader(
    mut stream: UnixStream,
    shared: Arc<PreviewShared>,
    scrollback_lines: usize,
    vt_mode: VtEngineMode,
    session_name: &str,
) {
    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        match read_frame_sync(&mut stream) {
            Ok(Some((FRAME_RAW, data))) => {
                let now = chunk_now_ms();
                let prev_seq = shared.chunk_seq.load(Ordering::Relaxed);
                let prev_ms = shared.last_chunk_ms.swap(now, Ordering::Relaxed);
                if prev_seq > 0 {
                    shared
                        .prev_gap_ms
                        .store(now.saturating_sub(prev_ms), Ordering::Relaxed);
                }
                // Release-store `chunk_seq` AFTER publishing `last_chunk_ms` and
                // `prev_gap_ms` so readers observing `chunk_seq > 0` with Acquire
                // never see an uninitialized `last_chunk_ms == 0`.
                shared.chunk_seq.store(prev_seq + 1, Ordering::Release);

                // Feed local VT grid when present; skip VT parsing entirely for
                // grid-free clipboard-only streams. Do NOT re-publish OSC 52
                // clipboard from `vt.process`: the daemon emits authoritative
                // `DaemonResp::Clipboard` frames, so publishing here too would
                // duplicate every copy event.
                let had_vt = if let Ok(mut guard) = shared.vt.lock() {
                    if let Some(vt) = guard.as_mut() {
                        let _ = vt.process(&data);
                        let modes = vt.modes();
                        shared
                            .app_cursor
                            .store(modes.application_cursor, Ordering::Relaxed);
                        shared
                            .sync_update_active
                            .store(modes.synchronized_update, Ordering::Release);
                        let (cols, rows) = vt.size();
                        shared.cols.store(cols, Ordering::Relaxed);
                        shared.rows.store(rows, Ordering::Relaxed);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if had_vt {
                    shared.grid_gen.fetch_add(1, Ordering::Release);
                }
                shared.emit_event(PreviewEvent::Raw(data));
                if had_vt {
                    shared.notify_wakeup();
                }
            }
            Ok(Some((FRAME_CONTROL, payload))) => match decode_control::<DaemonResp>(&payload) {
                Ok(DaemonResp::Clipboard { text, .. }) => {
                    shared.publish_clipboard(text);
                }
                Ok(DaemonResp::Exited { exit_code, .. }) => {
                    shared.dead.store(true, Ordering::Release);
                    if let Ok(mut code) = shared.exit_code.lock() {
                        *code = exit_code;
                    }
                    shared.emit_event(PreviewEvent::Exited(exit_code));
                    shared.notify_wakeup();
                }
                Ok(DaemonResp::Resized { cols, rows }) => {
                    let cols = cols.max(1);
                    let rows = rows.max(1);
                    if let Ok(mut guard) = shared.vt.lock() {
                        if let Some(vt) = guard.as_mut() {
                            vt.resize(cols, rows);
                        }
                    }
                    shared.cols.store(cols, Ordering::Relaxed);
                    shared.rows.store(rows, Ordering::Relaxed);
                    shared.grid_gen.fetch_add(1, Ordering::Release);
                    shared.notify_wakeup();
                }
                Ok(DaemonResp::Snapshot {
                    vt_bytes,
                    modes,
                    cols,
                    rows,
                    dead,
                    exit_code,
                    ..
                }) => {
                    let cols = cols.max(1);
                    let rows = rows.max(1);
                    let has_grid = shared.vt.lock().ok().is_some_and(|g| g.is_some());
                    if has_grid {
                        let mut fresh = create_vt_backend(cols, rows, scrollback_lines, vt_mode);
                        if !vt_bytes.is_empty() {
                            let _ = fresh.process(&vt_bytes);
                        }
                        let fresh_modes = fresh.modes();
                        if let Ok(mut vt) = shared.vt.lock() {
                            *vt = Some(fresh);
                        }
                        shared.app_cursor.store(
                            modes.application_cursor || fresh_modes.application_cursor,
                            Ordering::Relaxed,
                        );
                        shared.sync_update_active.store(
                            modes.synchronized_update || fresh_modes.synchronized_update,
                            Ordering::Release,
                        );
                    }
                    shared.cols.store(cols, Ordering::Relaxed);
                    shared.rows.store(rows, Ordering::Relaxed);
                    shared.dead.store(dead, Ordering::Release);
                    if let Ok(mut code) = shared.exit_code.lock() {
                        *code = exit_code;
                    }
                    shared.grid_gen.fetch_add(1, Ordering::Release);
                    shared.notify_wakeup();
                }
                Ok(DaemonResp::Ok) => {
                    // Acknowledgement for in-band Resize or Detach.
                }
                Ok(DaemonResp::Err { message }) => {
                    tracing::debug!(
                        session = session_name,
                        error = %message,
                        "mux preview stream received error control frame"
                    );
                    break;
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(
                        session = session_name,
                        error = %err,
                        "mux preview stream failed to decode control frame"
                    );
                    break;
                }
            },
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(err) => {
                if !shared.stop.load(Ordering::Acquire) {
                    tracing::debug!(
                        session = session_name,
                        error = %err,
                        "mux preview stream read terminated"
                    );
                }
                break;
            }
        }
    }

    shared.alive.store(false, Ordering::Release);
    shared.emit_event(PreviewEvent::Disconnected);
    shared.notify_wakeup();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicUsize;

    fn test_tempdir() -> tempfile::TempDir {
        tempfile::tempdir_in("/tmp")
            .or_else(|_| tempfile::tempdir())
            .expect("tempdir")
    }

    /// Spawn a tiny in-process mock mux daemon on a temporary Unix socket.
    fn start_mock_server<F>(handler: F) -> (tempfile::TempDir, PathBuf, std::thread::JoinHandle<()>)
    where
        F: Fn(UnixStream) + Send + Sync + 'static,
    {
        let dir = test_tempdir();
        let sock = dir.path().join("mux.sock");
        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        let handler = Arc::new(handler);
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                match conn {
                    Ok(stream) => {
                        let h = Arc::clone(&handler);
                        std::thread::spawn(move || h(stream));
                    }
                    Err(_) => break,
                }
            }
        });
        (dir, sock, handle)
    }

    #[test]
    fn ensure_daemon_running_fast_path_skips_spawn_when_up() {
        let (_dir, sock, _srv) = start_mock_server(|mut stream| {
            if let Ok(ClientReq::Ping) = read_control_sync(&mut stream) {
                let _ = write_control_sync(
                    &mut stream,
                    &DaemonResp::Pong {
                        pid: 4242,
                        vt_backend: "vt100".to_string(),
                        ghostty_lib: None,
                        pane_count: 1,
                    },
                );
            }
        });

        let spawned = Arc::new(AtomicUsize::new(0));
        let spawned_clone = Arc::clone(&spawned);
        ensure_daemon_running_with(&sock, Duration::from_millis(500), move |_| {
            spawned_clone.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        })
        .expect("fast path should succeed");

        assert_eq!(spawned.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn ensure_daemon_running_cold_start_and_lock_prevent_stampede() {
        let dir = test_tempdir();
        let sock = dir.path().join("mux.sock");
        let spawn_count = Arc::new(AtomicUsize::new(0));

        let mut threads = Vec::new();
        for _ in 0..4 {
            let sock = sock.clone();
            let spawn_count = Arc::clone(&spawn_count);
            threads.push(std::thread::spawn(move || {
                ensure_daemon_running_with(&sock, Duration::from_secs(2), move |s| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    let s = s.to_path_buf();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(35));
                        let listener = UnixListener::bind(&s).expect("bind delayed mock");
                        for stream in listener.incoming().flatten() {
                            std::thread::spawn(move || {
                                let mut stream = stream;
                                if let Ok(ClientReq::Ping) = read_control_sync(&mut stream) {
                                    let _ = write_control_sync(
                                        &mut stream,
                                        &DaemonResp::Pong {
                                            pid: 99,
                                            vt_backend: "vt100".to_string(),
                                            ghostty_lib: None,
                                            pane_count: 0,
                                        },
                                    );
                                }
                            });
                        }
                    });
                    Ok(None)
                })
            }));
        }

        for t in threads {
            t.join()
                .expect("thread join")
                .expect("ensure should succeed");
        }
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            1,
            "start lock must prevent duplicate daemon spawns"
        );
    }

    #[test]
    fn ensure_daemon_running_fails_fast_when_child_exits_early() {
        let dir = test_tempdir();
        let sock = dir.path().join("mux.sock");
        let start = Instant::now();
        let err = ensure_daemon_running_with(&sock, Duration::from_secs(3), |_| {
            let child = Command::new("/usr/bin/false")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(Some(child))
        })
        .expect_err("early exit must error");

        assert!(
            start.elapsed() < Duration::from_secs(1),
            "should detect early exit fast instead of waiting 3s"
        );
        assert!(
            format!("{err:#}").contains("exited prematurely"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn mux_client_rpc_methods_and_reconnect_after_drop() {
        let conn_counter = Arc::new(AtomicUsize::new(0));
        let conn_counter_srv = Arc::clone(&conn_counter);

        let (_dir, sock, _srv) = start_mock_server(move |mut stream| {
            let conn_id = conn_counter_srv.fetch_add(1, Ordering::SeqCst);
            let mut req_idx = 0usize;
            while let Ok(req) = read_control_sync::<_, ClientReq>(&mut stream) {
                req_idx += 1;
                // Simulate daemon closing a keepalive connection on the second
                // request of connection #0 to exercise transparent reconnect.
                if conn_id == 0 && req_idx == 2 {
                    break;
                }
                let resp = match req {
                    ClientReq::Ping => DaemonResp::Pong {
                        pid: 1234,
                        vt_backend: "vt100".to_string(),
                        ghostty_lib: None,
                        pane_count: 2,
                    },
                    ClientReq::List => DaemonResp::Sessions(vec!["s1".into(), "s2".into()]),
                    ClientReq::GetEnv { key, .. } => {
                        DaemonResp::EnvValue(Some(format!("val:{key}")))
                    }
                    ClientReq::GetOption { key, .. } => {
                        DaemonResp::OptionValue(Some(format!("opt:{key}")))
                    }
                    ClientReq::Capture { name, .. } => DaemonResp::Captured {
                        text: format!("captured:{name}"),
                        total_lines: 1,
                        cursor: VtCursor {
                            row: 0,
                            col: 5,
                            visible: true,
                        },
                        modes: VtModes::default(),
                        cols: 80,
                        rows: 24,
                        history_size: 3,
                        dead: false,
                        exit_code: None,
                    },
                    ClientReq::Metadata { .. } => DaemonResp::MetadataBatch(vec![PaneMeta {
                        name: "s1".into(),
                        dead: false,
                        exit_code: None,
                        current_command: "zsh".into(),
                        pid: Some(555),
                        slave_tty: Some("/dev/ttys001".into()),
                        title: "demo".into(),
                        created_at_ms: 1000,
                        last_activity_secs: 2,
                        cols: 80,
                        rows: 24,
                        attached_clients: 1,
                        modes: VtModes::default(),
                        cursor: VtCursor::default(),
                        history_size: 0,
                        start_command_protected: false,
                        cwd: None,
                        program_status: None,
                        shell_phase: Default::default(),
                        last_command_exit_code: None,
                        progress: None,
                    }]),
                    ClientReq::Spawn(_)
                    | ClientReq::Respawn { .. }
                    | ClientReq::Kill { .. }
                    | ClientReq::KillAll { .. }
                    | ClientReq::Rename { .. }
                    | ClientReq::SendBytes { .. }
                    | ClientReq::Paste { .. }
                    | ClientReq::SendKeys { .. }
                    | ClientReq::Resize { .. }
                    | ClientReq::SetEnv { .. }
                    | ClientReq::SetOption { .. }
                    | ClientReq::ResetTerminal { .. }
                    | ClientReq::Shutdown => DaemonResp::Ok,
                    ClientReq::PrepareHandover { .. } => {
                        DaemonResp::HandoverPrepared(HandoverState {
                            schema_version: crate::mux::protocol::HANDOVER_SCHEMA_VERSION,
                            daemon_pid: 9999,
                            created_at_ms: 1000,
                            vt_backend: "vt100".into(),
                            panes: Vec::new(),
                        })
                    }
                    ClientReq::Attach { .. } | ClientReq::Detach => DaemonResp::Ok,
                };
                if write_control_sync(&mut stream, &resp).is_err() {
                    break;
                }
            }
        });

        let mut client = MuxClient::connect_existing(&sock).expect("connect");
        let pong = client.ping().expect("ping");
        assert_eq!(pong.pid, 1234);
        assert_eq!(pong.pane_count, 2);

        // Triggers simulated EOF on conn #0, should transparently reconnect to conn #1!
        let sessions = client.list_sessions().expect("list after reconnect");
        assert_eq!(sessions, vec!["s1", "s2"]);
        assert!(conn_counter.load(Ordering::SeqCst) >= 2);

        assert!(client.exists("s1").expect("exists"));
        assert_eq!(
            client.get_env("s1", "FOO").expect("get_env").as_deref(),
            Some("val:FOO")
        );
        assert_eq!(
            client
                .get_option("s1", "@aoe_title")
                .expect("get_option")
                .as_deref(),
            Some("opt:@aoe_title")
        );
        let cap = client
            .capture("s1", Some(50), CaptureFormat::Plain, true)
            .expect("capture");
        assert_eq!(cap.text, "captured:s1");
        assert_eq!(cap.history_size, 3);
        let metas = client.metadata(None).expect("metadata");
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].current_command, "zsh");

        client.send_bytes("s1", b"hi").expect("send_bytes");
        client.paste("s1", "hello", Some(10)).expect("paste");
        client
            .send_keys("s1", vec!["Enter".into()], false, None)
            .expect("send_keys");
        client
            .resize("s1", 100, 30, ClientRole::Preview, None)
            .expect("resize");
        client
            .set_env("s1", "K", Some("V".into()))
            .expect("set_env");
        client
            .set_option("s1", "@aoe_title", Some("T".into()))
            .expect("set_option");
        client.rename("s1", "s1_new").expect("rename");
        client
            .respawn("s1_new", "/tmp", Some("sh".into()), HashMap::new())
            .expect("respawn");
        client.kill("s1_new").expect("kill");
        client.kill_all("aoe_").expect("kill_all");
        client.shutdown().expect("shutdown");
    }

    #[test]
    fn preview_stream_rehydrates_receives_events_and_sends_raw_input() {
        let received_input = Arc::new(Mutex::new(Vec::<u8>::new()));
        let received_resize = Arc::new(Mutex::new(Option::<(u16, u16)>::None));
        let received_input_srv = Arc::clone(&received_input);
        let received_resize_srv = Arc::clone(&received_resize);

        let (_dir, sock, _srv) = start_mock_server(move |mut stream| {
            let req: ClientReq = read_control_sync(&mut stream).expect("attach req");
            assert!(matches!(
                req,
                ClientReq::Attach {
                    role: ClientRole::Preview,
                    want_snapshot: true,
                    ..
                }
            ));

            write_control_sync(
                &mut stream,
                &DaemonResp::Snapshot {
                    vt_bytes: b"initial line\r\n".to_vec(),
                    ansi_rows: "initial line\n".to_string(),
                    total_lines: 1,
                    cursor: VtCursor {
                        row: 1,
                        col: 0,
                        visible: true,
                    },
                    modes: VtModes {
                        application_cursor: true,
                        cursor_visible: true,
                        ..VtModes::default()
                    },
                    cols: 80,
                    rows: 24,
                    history_size: 0,
                    dead: false,
                    exit_code: None,
                },
            )
            .expect("send snapshot");

            // Push incremental raw bytes, clipboard, and exited notifications.
            write_raw_sync(&mut stream, b"live output").expect("send raw");
            write_control_sync(
                &mut stream,
                &DaemonResp::Clipboard {
                    name: "demo".into(),
                    text: "copied text".into(),
                },
            )
            .expect("send clipboard");
            write_control_sync(
                &mut stream,
                &DaemonResp::Exited {
                    name: "demo".into(),
                    exit_code: Some(7),
                },
            )
            .expect("send exited");

            // Read incoming client frames (raw input, resize, detach).
            while let Ok(Some((tag, payload))) = read_frame_sync(&mut stream) {
                match tag {
                    FRAME_RAW => {
                        received_input_srv
                            .lock()
                            .unwrap()
                            .extend_from_slice(&payload);
                    }
                    FRAME_CONTROL => {
                        if let Ok(ctrl) = decode_control::<ClientReq>(&payload) {
                            match ctrl {
                                ClientReq::Resize { cols, rows, .. } => {
                                    *received_resize_srv.lock().unwrap() = Some((cols, rows));
                                    let _ = write_control_sync(
                                        &mut stream,
                                        &DaemonResp::Resized { cols, rows },
                                    );
                                    let _ = write_control_sync(&mut stream, &DaemonResp::Ok);
                                }
                                ClientReq::Detach => break,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        });

        let preview = MuxPreviewStream::connect_existing(&sock, "demo", 80, 24).expect("preview");
        assert!(preview.application_cursor());
        assert_eq!(preview.size(), (80, 24));

        // Wait briefly for the background reader thread to consume all 3 pushed frames.
        let deadline = Instant::now() + Duration::from_secs(2);
        while (!preview.is_dead() || preview.clipboard_sequence() == 0) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(preview.is_dead());
        assert_eq!(preview.exit_code(), Some(7));
        assert!(preview.chunk_timing().is_some());

        let plain = preview.render_plain(None);
        assert!(plain.contains("initial line"), "plain was: {plain:?}");
        assert!(plain.contains("live output"), "plain was: {plain:?}");

        let mut seen = 0u64;
        assert_eq!(
            preview.clipboard_after(&mut seen).as_deref(),
            Some("copied text")
        );
        assert_eq!(preview.clipboard_after(&mut seen), None);
        assert_eq!(preview.take_clipboard().as_deref(), Some("copied text"));
        assert_eq!(preview.take_clipboard(), None);

        preview.send_input(b"ls\r").expect("send_input");
        preview.resize(100, 30).expect("resize");

        // Give server a moment to read input + resize and push Resized back before dropping.
        let deadline = Instant::now() + Duration::from_secs(1);
        while (received_input.lock().unwrap().is_empty()
            || received_resize.lock().unwrap().is_none()
            || preview.size() != (100, 30))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(preview.size(), (100, 30));
        assert_eq!(&*received_input.lock().unwrap(), b"ls\r");
        assert_eq!(*received_resize.lock().unwrap(), Some((100, 30)));

        drop(preview);
    }

    #[test]
    fn error_classifiers_detect_wrapped_io_errors() {
        let perm = anyhow::Error::from(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "seatbelt blocked connect",
        ))
        .context("outer context");
        assert!(is_permission_denied(&perm));
        assert!(!is_daemon_absent_error(&perm));

        let missing = anyhow::Error::from(std::io::Error::new(
            ErrorKind::NotFound,
            "no such file or directory",
        ))
        .context("outer context");
        assert!(is_daemon_absent_error(&missing));
        assert!(!is_permission_denied(&missing));

        let refused = anyhow::Error::from(std::io::Error::new(
            ErrorKind::ConnectionRefused,
            "connection refused",
        ));
        assert!(is_daemon_absent_error(&refused));
    }

    #[test]
    fn cleanup_failed_child_kills_and_reaps_process() {
        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id() as libc::pid_t;
        let mut opt = Some(child);
        cleanup_failed_child(&mut opt);
        // After kill + wait, the PID must no longer exist (ESRCH).
        let rc = unsafe { libc::kill(pid, 0) };
        assert_ne!(rc, 0, "failed child pid {pid} should be killed and reaped");
    }

    #[test]
    fn chunk_timing_publishes_timestamp_before_sequence() {
        let (a, b) = UnixStream::pair().expect("socketpair");
        let shared = Arc::new(PreviewShared {
            vt: Mutex::new(None),
            writer: Mutex::new(a),
            alive: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            app_cursor: AtomicBool::new(false),
            sync_update_active: AtomicBool::new(false),
            grid_gen: AtomicU64::new(0),
            cols: AtomicU16::new(80),
            rows: AtomicU16::new(24),
            clipboard: Mutex::new(None),
            clipboard_seq: AtomicU64::new(0),
            chunk_seq: AtomicU64::new(0),
            last_chunk_ms: AtomicU64::new(0),
            prev_gap_ms: AtomicU64::new(u64::MAX),
            wakeup: Mutex::new(None),
            event_sink: Mutex::new(None),
            dead: AtomicBool::new(false),
            exit_code: Mutex::new(None),
        });

        let preview = MuxPreviewStream {
            name: "timing-test".to_string(),
            initial_snapshot: PreviewSnapshot {
                vt_bytes: Vec::new(),
                ansi_rows: String::new(),
                total_lines: 0,
                cursor: VtCursor::default(),
                modes: VtModes::default(),
                cols: 80,
                rows: 24,
                history_size: 0,
                dead: false,
                exit_code: None,
            },
            shared: Arc::clone(&shared),
            reader: Mutex::new(None),
        };
        assert!(preview.chunk_timing().is_none());

        // Publish one raw chunk through the real reader loop and confirm the
        // first chunk's timing has a valid recent timestamp (not `now - 0`).
        let reader_shared = Arc::clone(&shared);
        let reader_handle = std::thread::spawn(move || {
            run_preview_reader(b, reader_shared, 0, VtEngineMode::Vt100, "timing-test");
        });

        {
            let mut w = shared.writer.lock().unwrap();
            write_raw_sync(&mut *w, b"hello").expect("write raw");
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let timing = loop {
            if let Some(t) = preview.chunk_timing() {
                break t;
            }
            assert!(Instant::now() < deadline, "timed out waiting for chunk");
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(
            timing.0 < 5_000,
            "first-chunk since_last_ms should be tiny, got {}",
            timing.0
        );
        assert_eq!(timing.1, u64::MAX, "first chunk has no prior gap");

        shared.stop.store(true, Ordering::Release);
        let _ = shared.writer.lock().unwrap().shutdown(Shutdown::Both);
        let _ = reader_handle.join();
    }
}
