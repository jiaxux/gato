//! Raw-mode fullscreen interactive terminal attach client for `gato __muxd`.
//!
//! Connects to the native PTY multiplexer with [`ClientRole::Fullscreen`],
//! rehydrates the terminal immediately from the daemon's VT snapshot, runs a
//! full-duplex `poll(2)` I/O loop with `SIGWINCH` self-pipe resize propagation
//! and a configurable detach-key state machine, and guarantees clean terminal
//! restoration via an RAII drop guard.

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use serde::{Deserialize, Serialize};

use super::client::ensure_daemon_running;
use super::protocol::{
    decode_control, decode_frame, encode_frame, read_control_sync, write_control_sync, ClientReq,
    ClientRole, DaemonResp, FRAME_CONTROL, FRAME_RAW, MAX_FRAME_LEN,
};

/// Handshake timeout for `Attach` -> `Snapshot`.
const ATTACH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Global write end of the active `SIGWINCH` self-pipe (`-1` when none installed).
static SIGWINCH_PIPE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

/// Configurable detach chord for fullscreen attach sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DetachKey {
    /// tmux-compatible prefix `Ctrl+b` (`0x02`) followed by `d`.
    /// Pressing `Ctrl+b` twice forwards a literal `0x02`.
    #[default]
    CtrlB,
    /// GNU screen / alternate tmux prefix `Ctrl+a` (`0x01`) followed by `d`.
    /// Pressing `Ctrl+a` twice forwards a literal `0x01`.
    CtrlA,
    /// Single-chord `Ctrl+\` (`0x1c`) detach.
    CtrlBackslash,
}

impl DetachKey {
    /// Parse a user-facing config string (`"ctrl-b"`, `"ctrl-a"`,
    /// `"ctrl-backslash"`, `"ctrl-\\"`), defaulting to [`DetachKey::CtrlB`].
    pub fn parse(s: &str) -> Self {
        s.parse().unwrap_or(Self::CtrlB)
    }

    /// Human-readable label shown in TUI hints and status banners.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::CtrlB => "Ctrl+b d",
            Self::CtrlA => "Ctrl+a d",
            Self::CtrlBackslash => "Ctrl+\\",
        }
    }

    /// Short prefix label matching [`crate::tmux::tmux_prefix_display`] (e.g. `"Ctrl+b"`).
    pub fn prefix_label(self) -> &'static str {
        match self {
            Self::CtrlB => "Ctrl+b",
            Self::CtrlA => "Ctrl+a",
            Self::CtrlBackslash => "Ctrl+\\",
        }
    }

    /// Prefix control byte for two-key chords, or `None` for single-chord detach.
    fn prefix_byte(self) -> Option<u8> {
        match self {
            Self::CtrlB => Some(0x02),
            Self::CtrlA => Some(0x01),
            Self::CtrlBackslash => None,
        }
    }
}

impl std::fmt::Display for DetachKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_label())
    }
}

impl FromStr for DetachKey {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let normalized = s.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "ctrl-b" | "ctrl+b" | "c-b" | "ctrl+b d" | "ctrl-b d" => Ok(Self::CtrlB),
            "ctrl-a" | "ctrl+a" | "c-a" | "ctrl+a d" | "ctrl-a d" => Ok(Self::CtrlA),
            "ctrl-backslash" | "ctrl+\\" | "ctrl-\\" | "c-\\" | "backslash" => {
                Ok(Self::CtrlBackslash)
            }
            other => bail!(
                "unknown mux detach key '{other}' (expected ctrl-b, ctrl-a, or ctrl-backslash)"
            ),
        }
    }
}

/// Reason a fullscreen attach session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOutcome {
    /// User pressed the detach key chord; session remains running in daemon.
    Detached,
    /// The pane's process exited (already dead on attach or exited while
    /// attached) and the user dismissed the exit banner.
    Exited(Option<i32>),
    /// The daemon closed the connection (e.g. session killed externally or
    /// daemon shut down).
    Disconnected,
}

/// Output of feeding an input byte slice into [`DetachDetector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachFeedResult {
    /// Raw bytes to forward to the remote PTY (in order).
    pub forward: Vec<u8>,
    /// `true` if the detach sequence was triggered.
    pub detach: bool,
}

/// Stateful byte-level detach chord detector.
///
/// Handles:
/// - Prefix chords (`Ctrl+b d`, `Ctrl+a d`) across arbitrary read-chunk
///   boundaries: prefix byte arms the detector, `d` detaches, a second prefix
///   byte forwards a single literal prefix byte, and any other byte forwards
///   `[prefix, byte]`.
/// - Single-chord `Ctrl+\` (`0x1c`), either as the primary [`DetachKey`] or
///   enabled alongside a prefix chord via [`Self::with_ctrl_backslash`].
#[derive(Debug, Clone)]
pub struct DetachDetector {
    key: DetachKey,
    armed: bool,
    allow_ctrl_backslash: bool,
}

impl DetachDetector {
    /// Create a detector for `key`.
    pub fn new(key: DetachKey) -> Self {
        Self {
            key,
            armed: false,
            allow_ctrl_backslash: matches!(key, DetachKey::CtrlBackslash),
        }
    }

    /// Also recognize single-chord `Ctrl+\` (`0x1c`) as a detach trigger when
    /// using a prefix-based [`DetachKey`] (`CtrlB` or `CtrlA`).
    pub fn with_ctrl_backslash(mut self, enabled: bool) -> Self {
        self.allow_ctrl_backslash = enabled || matches!(self.key, DetachKey::CtrlBackslash);
        self
    }

    /// Whether a prefix byte (`Ctrl+b` / `Ctrl+a`) is currently pending.
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Flush and disarm any pending prefix byte, returning it if armed.
    pub fn flush_pending(&mut self) -> Option<u8> {
        if self.armed {
            self.armed = false;
            self.key.prefix_byte()
        } else {
            None
        }
    }

    /// Process an incoming slice of stdin bytes.
    pub fn feed(&mut self, input: &[u8]) -> DetachFeedResult {
        let mut forward = Vec::with_capacity(input.len() + usize::from(self.armed));
        let prefix = self.key.prefix_byte();

        for &b in input {
            if let Some(prefix_byte) = prefix {
                if self.armed {
                    self.armed = false;
                    if b == b'd' {
                        return DetachFeedResult {
                            forward,
                            detach: true,
                        };
                    } else if b == prefix_byte {
                        // Escaped prefix: forward a single literal prefix byte.
                        forward.push(prefix_byte);
                    } else if self.allow_ctrl_backslash && b == 0x1c {
                        return DetachFeedResult {
                            forward,
                            detach: true,
                        };
                    } else {
                        // Not a detach command: forward the buffered prefix + byte.
                        forward.push(prefix_byte);
                        forward.push(b);
                    }
                } else if b == prefix_byte {
                    self.armed = true;
                } else if self.allow_ctrl_backslash && b == 0x1c {
                    return DetachFeedResult {
                        forward,
                        detach: true,
                    };
                } else {
                    forward.push(b);
                }
            } else if b == 0x1c {
                return DetachFeedResult {
                    forward,
                    detach: true,
                };
            } else {
                forward.push(b);
            }
        }

        DetachFeedResult {
            forward,
            detach: false,
        }
    }
}

/// Lightweight byte scanner tracking whether the remote pane has entered or
/// left the alternate screen buffer (`CSI ? 1049/1047/47 h/l`), even when
/// escape sequences split across read chunks.
#[derive(Debug, Default)]
struct AltScreenTracker {
    active: bool,
    state: AltScanState,
    param: u16,
    alt_seen: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum AltScanState {
    #[default]
    Normal,
    Esc,
    Csi,
    DecPrivate,
}

impl AltScreenTracker {
    fn new(initial_active: bool) -> Self {
        Self {
            active: initial_active,
            state: AltScanState::Normal,
            param: 0,
            alt_seen: false,
        }
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.state {
                AltScanState::Normal => {
                    if b == 0x1b {
                        self.state = AltScanState::Esc;
                    }
                }
                AltScanState::Esc => {
                    if b == b'[' {
                        self.state = AltScanState::Csi;
                    } else if b == 0x1b {
                        self.state = AltScanState::Esc;
                    } else {
                        self.state = AltScanState::Normal;
                    }
                }
                AltScanState::Csi => {
                    if b == b'?' {
                        self.param = 0;
                        self.alt_seen = false;
                        self.state = AltScanState::DecPrivate;
                    } else if b == 0x1b {
                        self.state = AltScanState::Esc;
                    } else {
                        self.state = AltScanState::Normal;
                    }
                }
                AltScanState::DecPrivate => {
                    if b.is_ascii_digit() {
                        self.param = self
                            .param
                            .saturating_mul(10)
                            .saturating_add(u16::from(b - b'0'));
                    } else if b == b';' {
                        // Record alt-screen mode before resetting for next param
                        // in multi-param CSI sequences (e.g. `CSI ? 1049 ; 2004 h`).
                        if matches!(self.param, 47 | 1047 | 1049) {
                            self.alt_seen = true;
                        }
                        self.param = 0;
                    } else if b == b'h' {
                        if self.alt_seen || matches!(self.param, 47 | 1047 | 1049) {
                            self.active = true;
                        }
                        self.alt_seen = false;
                        self.state = AltScanState::Normal;
                    } else if b == b'l' {
                        if self.alt_seen || matches!(self.param, 47 | 1047 | 1049) {
                            self.active = false;
                        }
                        self.alt_seen = false;
                        self.state = AltScanState::Normal;
                    } else if b == 0x1b {
                        self.alt_seen = false;
                        self.state = AltScanState::Esc;
                    } else {
                        self.alt_seen = false;
                        self.state = AltScanState::Normal;
                    }
                }
            }
        }
    }
}

/// Escape sequence emitted when restoring the host terminal after fullscreen attach.
pub(crate) fn cleanup_escape_sequence(exit_alt_screen: bool) -> &'static [u8] {
    if exit_alt_screen {
        // Disable mouse tracking (1000/1002/1003/1006), focus reporting (1004),
        // bracketed paste (2004), application cursor keys (1), sync update (2026),
        // leave alternate screen (1049), show cursor (25), reset SGR (0m).
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b[?2026l\x1b[?1049l\x1b[?25h\x1b[0m"
    } else {
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b[?2026l\x1b[?25h\x1b[0m"
    }
}

/// Format the inline dead-pane exit banner shown when a pane has already exited
/// or exits while attached.
pub(crate) fn format_exit_banner(exit_code: Option<i32>) -> String {
    match exit_code {
        Some(code) => format!(
            "\r\n\x1b[0m\x1b[7m[Process exited with code {code} — press any key to detach]\x1b[0m\r\n"
        ),
        None => "\r\n\x1b[0m\x1b[7m[Process exited — press any key to detach]\x1b[0m\r\n".to_string(),
    }
}

/// RAII guard that enables raw mode on entry and ALWAYS disables raw mode and
/// emits terminal cleanup sequences on drop (detach, EOF, panic, or error).
struct TerminalGuard {
    alt_screen_active: bool,
}

impl TerminalGuard {
    fn enter(initial_alt_screen: bool) -> Result<Self> {
        crossterm::terminal::enable_raw_mode().context("enable raw mode for mux attach")?;
        Ok(Self {
            alt_screen_active: initial_alt_screen,
        })
    }

    fn set_alt_screen(&mut self, active: bool) {
        self.alt_screen_active = active;
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        let _ = stdout.write_all(cleanup_escape_sequence(self.alt_screen_active));
        let _ = stdout.flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Async-signal-safe `SIGWINCH` handler writing a single wakeup byte to the
/// non-blocking self-pipe.
extern "C" fn sigwinch_handler(_sig: libc::c_int) {
    let saved_errno = get_errno();
    let fd = SIGWINCH_PIPE_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte: u8 = 1;
        // SAFETY: `write(2)` on a non-blocking pipe fd is POSIX async-signal-safe.
        unsafe {
            let _ = libc::write(fd, (&byte as *const u8).cast::<libc::c_void>(), 1);
        }
    }
    set_errno(saved_errno);
}

#[cfg(target_os = "macos")]
fn get_errno() -> libc::c_int {
    // SAFETY: `__error()` returns thread-local errno pointer.
    unsafe { *libc::__error() }
}

#[cfg(target_os = "macos")]
fn set_errno(val: libc::c_int) {
    // SAFETY: `__error()` returns thread-local errno pointer.
    unsafe {
        *libc::__error() = val;
    }
}

#[cfg(target_os = "linux")]
fn get_errno() -> libc::c_int {
    // SAFETY: `__errno_location()` returns thread-local errno pointer.
    unsafe { *libc::__errno_location() }
}

#[cfg(target_os = "linux")]
fn set_errno(val: libc::c_int) {
    // SAFETY: `__errno_location()` returns thread-local errno pointer.
    unsafe {
        *libc::__errno_location() = val;
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn get_errno() -> libc::c_int {
    0
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn set_errno(_val: libc::c_int) {}

/// RAII guard installing a `SIGWINCH` self-pipe handler and restoring the
/// previous signal disposition on drop.
struct SigwinchGuard {
    read_fd: OwnedFd,
    _write_fd: OwnedFd,
    prev_action: Option<nix::sys::signal::SigAction>,
}

impl SigwinchGuard {
    fn install() -> Result<Self> {
        let (read_fd, write_fd) = create_nonblocking_pipe()?;
        SIGWINCH_PIPE_WRITE_FD.store(write_fd.as_raw_fd(), Ordering::SeqCst);

        use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};
        let action = SigAction::new(
            SigHandler::Handler(sigwinch_handler),
            SaFlags::SA_RESTART,
            SigSet::empty(),
        );
        // SAFETY: `sigwinch_handler` only performs async-signal-safe operations
        // (atomic load + non-blocking `write(2)` + errno save/restore).
        let prev_action = match unsafe { sigaction(Signal::SIGWINCH, &action) } {
            Ok(prev) => Some(prev),
            Err(err) => {
                SIGWINCH_PIPE_WRITE_FD.store(-1, Ordering::SeqCst);
                return Err(err).context("install SIGWINCH handler for mux attach");
            }
        };

        Ok(Self {
            read_fd,
            _write_fd: write_fd,
            prev_action,
        })
    }

    fn read_fd(&self) -> BorrowedFd<'_> {
        self.read_fd.as_fd()
    }

    fn drain(&self) {
        drain_nonblocking_fd(self.read_fd.as_raw_fd());
    }
}

impl Drop for SigwinchGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev_action.take() {
            // SAFETY: restoring the previously saved signal disposition.
            let _ =
                unsafe { nix::sys::signal::sigaction(nix::sys::signal::Signal::SIGWINCH, &prev) };
        }
        SIGWINCH_PIPE_WRITE_FD.store(-1, Ordering::SeqCst);
    }
}

fn create_nonblocking_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element array for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("create SIGWINCH self-pipe");
    }
    // SAFETY: `pipe(2)` succeeded and returned two newly owned file descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    set_fd_nonblock_cloexec(&read_fd)?;
    set_fd_nonblock_cloexec(&write_fd)?;
    Ok((read_fd, write_fd))
}

fn set_fd_nonblock_cloexec(fd: &OwnedFd) -> Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
    fcntl(fd.as_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
        .context("set FD_CLOEXEC on pipe fd")?;
    let cur = fcntl(fd.as_fd(), FcntlArg::F_GETFL).context("get flags on pipe fd")?;
    let flags = OFlag::from_bits_truncate(cur) | OFlag::O_NONBLOCK;
    fcntl(fd.as_fd(), FcntlArg::F_SETFL(flags)).context("set O_NONBLOCK on pipe fd")?;
    Ok(())
}

fn drain_nonblocking_fd(fd: RawFd) {
    let mut scratch = [0u8; 64];
    loop {
        // SAFETY: `scratch` is a valid stack buffer and `fd` is open & non-blocking.
        let n = unsafe {
            libc::read(
                fd,
                scratch.as_mut_ptr().cast::<libc::c_void>(),
                scratch.len(),
            )
        };
        if n <= 0 {
            break;
        }
    }
}

/// Maximum pending bytes buffered in [`WriteQueue`] before backpressure errors
/// out instead of growing unboundedly.
const MAX_WRITE_QUEUE_BYTES: usize = 4 * 1024 * 1024;
const QUEUE_COMPACT_THRESHOLD: usize = 32 * 1024;

/// Incremental non-blocking frame decoder for `UnixStream` using an O(1) read
/// cursor (avoiding quadratic `Vec::drain` shifts on batched reads).
#[derive(Debug, Default)]
struct FrameReader {
    buf: Vec<u8>,
    offset: usize,
}

impl FrameReader {
    fn unread_len(&self) -> usize {
        self.buf.len().saturating_sub(self.offset)
    }

    fn compact_if_needed(&mut self) {
        if self.offset >= self.buf.len() {
            self.buf.clear();
            self.offset = 0;
            if self.buf.capacity() > 64 * 1024 {
                self.buf.shrink_to(16 * 1024);
            }
        } else if self.offset >= QUEUE_COMPACT_THRESHOLD && self.offset * 2 >= self.buf.len() {
            self.buf.drain(..self.offset);
            self.offset = 0;
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.compact_if_needed();
        self.buf.extend_from_slice(bytes);
    }

    fn next_frame(&mut self) -> Result<Option<(u8, Vec<u8>)>> {
        if self.unread_len() < 4 {
            return Ok(None);
        }
        let head = &self.buf[self.offset..];
        let body_len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if body_len == 0 {
            bail!("zero-length mux wire frame");
        }
        if body_len > MAX_FRAME_LEN {
            bail!("mux frame length {body_len} exceeds maximum {MAX_FRAME_LEN}");
        }
        if self.unread_len() < 4 + body_len {
            return Ok(None);
        }
        let body_start = self.offset + 4;
        let (tag, payload) = decode_frame(&self.buf[body_start..body_start + body_len])?;
        let owned = payload.to_vec();
        self.offset = body_start + body_len;
        self.compact_if_needed();
        Ok(Some((tag, owned)))
    }
}

/// Bounded non-blocking outbound byte buffer for `UnixStream`.
#[derive(Debug, Default)]
struct WriteQueue {
    buf: Vec<u8>,
    offset: usize,
}

impl WriteQueue {
    fn is_empty(&self) -> bool {
        self.offset >= self.buf.len()
    }

    fn pending_len(&self) -> usize {
        self.buf.len().saturating_sub(self.offset)
    }

    fn compact_if_needed(&mut self) {
        if self.offset >= self.buf.len() {
            self.buf.clear();
            self.offset = 0;
            if self.buf.capacity() > 64 * 1024 {
                self.buf.shrink_to(16 * 1024);
            }
        } else if self.offset >= QUEUE_COMPACT_THRESHOLD && self.offset * 2 >= self.buf.len() {
            self.buf.drain(..self.offset);
            self.offset = 0;
        }
    }

    fn enqueue(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.compact_if_needed();
        let next_len = self.pending_len().saturating_add(bytes.len());
        if next_len > MAX_WRITE_QUEUE_BYTES {
            bail!(
                "mux attach outbound queue exceeded {} bytes",
                MAX_WRITE_QUEUE_BYTES
            );
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn enqueue_frame(&mut self, tag: u8, payload: &[u8]) -> Result<()> {
        let frame = encode_frame(tag, payload)?;
        self.enqueue(&frame)
    }

    fn enqueue_control(&mut self, req: &ClientReq) -> Result<()> {
        let json = serde_json::to_vec(req).context("serialize mux control request")?;
        self.enqueue_frame(FRAME_CONTROL, &json)
    }

    fn flush_nonblocking(&mut self, stream: &mut UnixStream) -> io::Result<()> {
        while self.offset < self.buf.len() {
            match stream.write(&self.buf[self.offset..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "mux socket closed while writing",
                    ));
                }
                Ok(n) => self.offset += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        self.compact_if_needed();
        Ok(())
    }

    /// Best-effort bounded flush of any remaining partial frame before writing
    /// `ClientReq::Detach` so framing stays aligned on teardown.
    fn flush_best_effort_blocking(&mut self, stream: &mut UnixStream, timeout: Duration) {
        if self.is_empty() {
            return;
        }
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_write_timeout(Some(timeout));
        let _ = stream.write_all(&self.buf[self.offset..]);
        let _ = stream.flush();
        self.buf.clear();
        self.offset = 0;
    }
}

/// Attach interactively in raw mode to managed session `name` on the default
/// mux socket (`crate::mux::socket_path()`), using the configured detach key
/// (`crate::mux::configured_detach_key()`).
pub fn attach_session_default(name: &str) -> Result<AttachOutcome> {
    let key = DetachKey::parse(&super::configured_detach_key());
    attach_session(name, key)
}

/// Attach interactively in raw mode to managed session `name` on the default
/// mux socket (`crate::mux::socket_path()`).
///
/// Assumes the caller has already left ratatui / raw mode (e.g. inside
/// `with_raw_mode_disabled` + `IgnoreSignalsGuard`, or direct CLI `gato attach`).
pub fn attach_session(name: &str, detach_key: DetachKey) -> Result<AttachOutcome> {
    attach_session_on(&super::socket_path(), name, detach_key)
}

/// Attach interactively in raw mode to managed session `name` on explicit
/// socket `sock`.
pub fn attach_session_on(sock: &Path, name: &str, detach_key: DetachKey) -> Result<AttachOutcome> {
    ensure_daemon_running(sock)?;

    // Install SIGWINCH self-pipe BEFORE querying initial terminal size so any
    // resize arriving during the handshake is queued on the pipe and applied on
    // the first poll iteration (eliminating the SIGWINCH race window).
    let sigwinch = SigwinchGuard::install()?;
    let (cols, rows) = query_terminal_size();
    let mut stream = UnixStream::connect(sock)
        .with_context(|| format!("connect to mux socket {}", sock.display()))?;
    stream
        .set_read_timeout(Some(ATTACH_HANDSHAKE_TIMEOUT))
        .context("set attach handshake read timeout")?;
    stream
        .set_write_timeout(Some(ATTACH_HANDSHAKE_TIMEOUT))
        .context("set attach handshake write timeout")?;

    let req = ClientReq::Attach {
        name: name.to_string(),
        role: ClientRole::Fullscreen,
        cols,
        rows,
        want_snapshot: true,
    };
    write_control_sync(&mut stream, &req)
        .with_context(|| format!("send Attach(Fullscreen) for '{name}'"))?;

    let (vt_bytes, modes, dead, exit_code) = match read_control_sync::<_, DaemonResp>(&mut stream)
        .with_context(|| {
        format!("read initial Snapshot for '{name}'")
    })? {
        DaemonResp::Snapshot {
            vt_bytes,
            modes,
            dead,
            exit_code,
            ..
        } => (vt_bytes, modes, dead, exit_code),
        DaemonResp::Err { message } => {
            bail!("failed to attach to mux session '{name}': {message}");
        }
        other => {
            bail!("unexpected response attaching to mux session '{name}': {other:?}");
        }
    };

    // Switch socket to non-blocking mode for the full-duplex poll loop.
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    stream
        .set_nonblocking(true)
        .context("set mux attach socket non-blocking")?;

    // Enter raw mode with RAII cleanup guard.
    let mut term_guard = TerminalGuard::enter(modes.alternate_screen)?;

    let mut alt_tracker = AltScreenTracker::new(modes.alternate_screen);
    let mut stdout = io::stdout();

    // Instant full-fidelity screen rehydration.
    write_rehydration(
        &mut stdout,
        &vt_bytes,
        modes.alternate_screen,
        &mut alt_tracker,
    )?;
    term_guard.set_alt_screen(alt_tracker.is_active());

    if dead {
        stdout
            .write_all(format_exit_banner(exit_code).as_bytes())
            .context("write dead-pane exit banner")?;
        stdout.flush().context("flush dead-pane exit banner")?;
    }

    let stdin_fd = io::stdin().as_raw_fd();
    let outcome = run_attach_loop(
        name,
        &mut stream,
        stdin_fd,
        &mut stdout,
        sigwinch.read_fd(),
        || {
            sigwinch.drain();
            query_terminal_size()
        },
        (cols, rows),
        DetachDetector::new(detach_key),
        &mut alt_tracker,
        dead.then_some(exit_code),
        |active| term_guard.set_alt_screen(active),
    );

    // Best-effort clean Detach before closing the socket.
    send_best_effort_detach(&mut stream);

    // Explicitly drop guards (also happens automatically on early error/panic).
    drop(sigwinch);
    drop(term_guard);

    outcome
}

fn query_terminal_size() -> (u16, u16) {
    match crossterm::terminal::size() {
        Ok((c, r)) if c > 0 && r > 0 => (c, r),
        _ => (80, 24),
    }
}

fn write_rehydration<W: Write>(
    stdout: &mut W,
    vt_bytes: &[u8],
    alternate_screen: bool,
    alt_tracker: &mut AltScreenTracker,
) -> Result<()> {
    // `VtBackend::rehydrate_vt()` already emits its own `\x1b[?1049h\x1b[2J\x1b[H`
    // (or `\x1b[?1049l\x1b[2J\x1b[H`) preamble; avoid issuing a redundant screen
    // clear ahead of it that causes a visible double-flash on attach.
    if vt_bytes.is_empty() {
        if alternate_screen {
            stdout.write_all(b"\x1b[?1049h\x1b[0m\x1b[2J\x1b[H")?;
        } else {
            stdout.write_all(b"\x1b[0m\x1b[2J\x1b[H")?;
        }
    } else {
        if alternate_screen {
            let has_alt_enter = vt_bytes.windows(8).any(|w| w == b"\x1b[?1049h");
            if !has_alt_enter {
                // Enter alt screen first so clearing does not wipe the caller's
                // primary scrollback when attached directly from a shell.
                stdout.write_all(b"\x1b[?1049h\x1b[0m\x1b[2J\x1b[H")?;
            }
        } else {
            let has_clear = vt_bytes.windows(4).any(|w| w == b"\x1b[2J");
            if !has_clear {
                stdout.write_all(b"\x1b[0m\x1b[2J\x1b[H")?;
            }
        }
        alt_tracker.feed(vt_bytes);
        stdout.write_all(vt_bytes)?;
    }
    stdout.flush()?;
    Ok(())
}

fn send_best_effort_detach(stream: &mut UnixStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
    let _ = write_control_sync(stream, &ClientReq::Detach);
    let _ = stream.flush();
}

/// Core full-duplex `poll(2)` I/O loop, parameterized over fds/writers so unit
/// tests can drive detach, resize, partial-frame buffering, and exit banners
/// deterministically without a real tty.
#[allow(clippy::too_many_arguments)]
fn run_attach_loop<W, FSize, FAlt>(
    name: &str,
    stream: &mut UnixStream,
    stdin_fd: RawFd,
    stdout: &mut W,
    winch_fd: BorrowedFd<'_>,
    mut on_winch: FSize,
    initial_size: (u16, u16),
    mut detector: DetachDetector,
    alt_tracker: &mut AltScreenTracker,
    mut pending_exit: Option<Option<i32>>,
    mut on_alt_change: FAlt,
) -> Result<AttachOutcome>
where
    W: Write,
    FSize: FnMut() -> (u16, u16),
    FAlt: FnMut(bool),
{
    let mut reader = FrameReader::default();
    let mut out_q = WriteQueue::default();
    let mut cur_size = initial_size;
    let mut sock_buf = [0u8; 16 * 1024];
    let mut stdin_buf = [0u8; 4096];

    loop {
        // Borrow fds fresh each iteration so `stream` can be mutably accessed
        // after `poll(2)` returns.
        let (stdin_revents, sock_revents, winch_revents) = {
            let sock_events = if out_q.is_empty() {
                PollFlags::POLLIN
            } else {
                PollFlags::POLLIN | PollFlags::POLLOUT
            };
            // SAFETY: `stdin_fd` stays open for the lifetime of this loop.
            let stdin_borrowed = unsafe { BorrowedFd::borrow_raw(stdin_fd) };
            let mut pfds = [
                PollFd::new(stdin_borrowed, PollFlags::POLLIN),
                PollFd::new(stream.as_fd(), sock_events),
                PollFd::new(winch_fd, PollFlags::POLLIN),
            ];
            match poll(&mut pfds, PollTimeout::NONE) {
                Ok(_) => (
                    pfds[0].revents().unwrap_or_else(PollFlags::empty),
                    pfds[1].revents().unwrap_or_else(PollFlags::empty),
                    pfds[2].revents().unwrap_or_else(PollFlags::empty),
                ),
                Err(Errno::EINTR) => continue,
                Err(err) => return Err(err).context("poll failed during mux attach"),
            }
        };

        // 1. Handle SIGWINCH self-pipe immediately.
        if winch_revents.contains(PollFlags::POLLIN) {
            let new_size = on_winch();
            if new_size != cur_size && new_size.0 > 0 && new_size.1 > 0 {
                cur_size = new_size;
                out_q.enqueue_control(&ClientReq::Resize {
                    name: name.to_string(),
                    cols: new_size.0,
                    rows: new_size.1,
                    role: ClientRole::Fullscreen,
                    owner: None,
                })?;
                let _ = out_q.flush_nonblocking(stream);
            }
        }

        // 2. Flush pending outbound socket bytes when writable.
        if sock_revents.contains(PollFlags::POLLOUT) && !out_q.is_empty() {
            if let Err(err) = out_q.flush_nonblocking(stream) {
                tracing::debug!(session = name, error = %err, "mux attach socket write failed");
                return Ok(match pending_exit {
                    Some(code) => AttachOutcome::Exited(code),
                    None => AttachOutcome::Disconnected,
                });
            }
        }

        // 3. Drain incoming daemon frames (raw PTY output + control events).
        // Cap bytes read per poll iteration so high-throughput output floods
        // (`yes`) never starve `stdout.flush()`, stdin detach chords, or grow
        // the frame buffer unboundedly.
        const MAX_SOCK_DRAIN_PER_POLL: usize = 256 * 1024;
        if sock_revents.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR) {
            let mut sock_eof = false;
            let mut drained = 0usize;
            loop {
                match stream.read(&mut sock_buf) {
                    Ok(0) => {
                        sock_eof = true;
                        break;
                    }
                    Ok(n) => {
                        reader.push(&sock_buf[..n]);
                        drained = drained.saturating_add(n);
                        if drained >= MAX_SOCK_DRAIN_PER_POLL {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) => {
                        tracing::debug!(session = name, error = %err, "mux attach socket read failed");
                        sock_eof = true;
                        break;
                    }
                }
            }

            let mut wrote_stdout = false;
            while let Some((tag, payload)) = reader.next_frame()? {
                match tag {
                    FRAME_RAW => {
                        if !payload.is_empty() {
                            alt_tracker.feed(&payload);
                            on_alt_change(alt_tracker.is_active());
                            stdout.write_all(&payload)?;
                            wrote_stdout = true;
                        }
                    }
                    FRAME_CONTROL => match decode_control::<DaemonResp>(&payload) {
                        Ok(DaemonResp::Exited { exit_code, .. }) => {
                            if pending_exit.is_none() {
                                pending_exit = Some(exit_code);
                                stdout.write_all(format_exit_banner(exit_code).as_bytes())?;
                                wrote_stdout = true;
                            }
                        }
                        Ok(DaemonResp::Err { message }) => {
                            if wrote_stdout {
                                let _ = stdout.flush();
                            }
                            bail!("mux daemon error during attach to '{name}': {message}");
                        }
                        Ok(DaemonResp::Clipboard { .. } | DaemonResp::Ok) => {
                            // Raw PTY stream already carries OSC 52 to the
                            // enclosing terminal; Ok acknowledges Resize.
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::debug!(
                                session = name,
                                error = %err,
                                "failed to decode daemon control frame during attach"
                            );
                        }
                    },
                    _ => {}
                }
            }
            if wrote_stdout {
                stdout.flush()?;
            }

            if sock_eof {
                return Ok(match pending_exit {
                    Some(code) => AttachOutcome::Exited(code),
                    None => AttachOutcome::Disconnected,
                });
            }
        }

        // 4. Read available stdin bytes (without setting O_NONBLOCK on stdin!).
        if stdin_revents.intersects(PollFlags::POLLIN | PollFlags::POLLHUP) {
            // SAFETY: `stdin_fd` is open and ready per `poll(2)`; `stdin_buf` is valid.
            let n = unsafe {
                libc::read(
                    stdin_fd,
                    stdin_buf.as_mut_ptr().cast::<libc::c_void>(),
                    stdin_buf.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted
                    || err.kind() == io::ErrorKind::WouldBlock
                {
                    continue;
                }
                return Err(err).context("read stdin during mux attach");
            }
            if n == 0 {
                // Stdin EOF: flush any partial outbound frame before detach.
                out_q.flush_best_effort_blocking(stream, Duration::from_millis(50));
                return Ok(match pending_exit {
                    Some(code) => AttachOutcome::Exited(code),
                    None => AttachOutcome::Detached,
                });
            }

            let chunk = &stdin_buf[..n as usize];
            if let Some(exit_code) = pending_exit {
                // Any keypress dismisses the dead-pane exit banner and detaches.
                let _ = chunk;
                out_q.flush_best_effort_blocking(stream, Duration::from_millis(50));
                return Ok(AttachOutcome::Exited(exit_code));
            }

            let res = detector.feed(chunk);
            if !res.forward.is_empty() {
                out_q.enqueue_frame(FRAME_RAW, &res.forward)?;
                if let Err(err) = out_q.flush_nonblocking(stream) {
                    tracing::debug!(session = name, error = %err, "mux attach send failed");
                    return Ok(AttachOutcome::Disconnected);
                }
            }
            if res.detach {
                out_q.flush_best_effort_blocking(stream, Duration::from_millis(50));
                return Ok(AttachOutcome::Detached);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream as StdUnixStream;

    #[test]
    fn detach_detector_ctrl_b_d_detaches_same_chunk_and_split_chunk() {
        // Split across two reads: `Ctrl+b`, then `d`.
        let mut d = DetachDetector::new(DetachKey::CtrlB);
        let r1 = d.feed(&[0x02]);
        assert!(r1.forward.is_empty());
        assert!(!r1.detach);
        assert!(d.is_armed());

        let r2 = d.feed(b"d");
        assert!(r2.forward.is_empty());
        assert!(r2.detach);
        assert!(!d.is_armed());

        // Same chunk with leading and trailing bytes.
        let mut d2 = DetachDetector::new(DetachKey::CtrlB);
        let r = d2.feed(b"abc\x02dxyz");
        assert_eq!(r.forward, b"abc");
        assert!(r.detach);
    }

    #[test]
    fn detach_detector_ctrl_b_ctrl_b_forwards_single_literal_0x02() {
        let mut d = DetachDetector::new(DetachKey::CtrlB);
        let r = d.feed(&[0x02, 0x02]);
        assert_eq!(r.forward, vec![0x02]);
        assert!(!r.detach);
        assert!(!d.is_armed());

        // Split across chunks with surrounding text.
        let r1 = d.feed(b"hi\x02");
        assert_eq!(r1.forward, b"hi");
        assert!(d.is_armed());
        let r2 = d.feed(b"\x02!");
        assert_eq!(r2.forward, b"\x02!");
        assert!(!r2.detach);
        assert!(!d.is_armed());
    }

    #[test]
    fn detach_detector_ctrl_b_other_forwards_prefix_plus_byte() {
        let mut d = DetachDetector::new(DetachKey::CtrlB);
        let r = d.feed(b"\x02x");
        assert_eq!(r.forward, b"\x02x");
        assert!(!r.detach);
        assert!(!d.is_armed());

        // Uppercase D is NOT detach; forwards both bytes.
        let r_upper = d.feed(b"\x02D");
        assert_eq!(r_upper.forward, b"\x02D");
        assert!(!r_upper.detach);

        // Ctrl+\ passes through by default under CtrlB.
        let r_bs = d.feed(&[0x1c]);
        assert_eq!(r_bs.forward, vec![0x1c]);
        assert!(!r_bs.detach);
    }

    #[test]
    fn detach_detector_ctrl_a_d_and_escape_and_other() {
        let mut d = DetachDetector::new(DetachKey::CtrlA);
        // Ctrl+a d -> detach
        let r = d.feed(&[0x01, b'd']);
        assert!(r.forward.is_empty());
        assert!(r.detach);

        // Ctrl+a Ctrl+a -> literal 0x01
        let mut d2 = DetachDetector::new(DetachKey::CtrlA);
        let r2 = d2.feed(&[0x01, 0x01]);
        assert_eq!(r2.forward, vec![0x01]);
        assert!(!r2.detach);

        // Ctrl+a x -> 0x01 + 'x'
        let r3 = d2.feed(b"\x01x");
        assert_eq!(r3.forward, b"\x01x");
        assert!(!r3.detach);

        // Ctrl+b passes straight through when configured for CtrlA
        let r4 = d2.feed(&[0x02, b'd']);
        assert_eq!(r4.forward, b"\x02d");
        assert!(!r4.detach);
    }

    #[test]
    fn detach_detector_ctrl_backslash_single_chord_and_optional_fallback() {
        // Standalone CtrlBackslash mode.
        let mut d = DetachDetector::new(DetachKey::CtrlBackslash);
        let r = d.feed(b"hello\x1cworld");
        assert_eq!(r.forward, b"hello");
        assert!(r.detach);

        // Ctrl+b d passes straight through under CtrlBackslash mode.
        let mut d2 = DetachDetector::new(DetachKey::CtrlBackslash);
        let r2 = d2.feed(b"\x02d");
        assert_eq!(r2.forward, b"\x02d");
        assert!(!r2.detach);

        // Optional Ctrl+\ alongside CtrlB.
        let mut d3 = DetachDetector::new(DetachKey::CtrlB).with_ctrl_backslash(true);
        let r3 = d3.feed(b"ok\x1c");
        assert_eq!(r3.forward, b"ok");
        assert!(r3.detach);
    }

    #[test]
    fn detach_key_parse_and_display_labels() {
        assert_eq!(DetachKey::parse("ctrl-b"), DetachKey::CtrlB);
        assert_eq!(DetachKey::parse("CTRL+A"), DetachKey::CtrlA);
        assert_eq!(DetachKey::parse("ctrl-backslash"), DetachKey::CtrlBackslash);
        assert_eq!(DetachKey::parse("ctrl+\\"), DetachKey::CtrlBackslash);
        assert_eq!(DetachKey::parse("unknown"), DetachKey::CtrlB);

        assert_eq!(DetachKey::CtrlB.display_label(), "Ctrl+b d");
        assert_eq!(DetachKey::CtrlA.display_label(), "Ctrl+a d");
        assert_eq!(DetachKey::CtrlBackslash.display_label(), "Ctrl+\\");
    }

    #[test]
    fn alt_screen_tracker_handles_split_escape_sequences() {
        let mut tracker = AltScreenTracker::new(false);
        assert!(!tracker.is_active());

        // Split `\x1b[?1049h` across chunks.
        tracker.feed(b"normal text \x1b[?10");
        assert!(!tracker.is_active());
        tracker.feed(b"49hinside alt");
        assert!(tracker.is_active());

        // Exit alt screen.
        tracker.feed(b"\x1b[?1049l");
        assert!(!tracker.is_active());

        // Multi-parameter DECSET / DECRST sequences must not lose 1049/1047/47
        // when combined with other private modes like bracketed paste (2004).
        tracker.feed(b"\x1b[?1049;2004h");
        assert!(tracker.is_active());
        tracker.feed(b"\x1b[?2004;1049l");
        assert!(!tracker.is_active());
        tracker.feed(b"\x1b[?2004;47h");
        assert!(tracker.is_active());
        tracker.feed(b"\x1b[?1047;25l");
        assert!(!tracker.is_active());
    }

    #[test]
    fn write_queue_enforces_byte_cap_and_compacts_cursor() {
        let mut q = WriteQueue::default();
        let chunk = vec![b'x'; 20 * 1024];
        q.enqueue(&chunk).expect("enqueue 20 KiB");
        q.enqueue(&chunk).expect("enqueue 40 KiB");
        // Simulate partial drain past QUEUE_COMPACT_THRESHOLD (32 KiB).
        q.offset = 36 * 1024;
        q.compact_if_needed();
        assert_eq!(q.offset, 0);
        assert_eq!(q.pending_len(), 4 * 1024);

        // Enqueueing beyond MAX_WRITE_QUEUE_BYTES must fail cleanly.
        let oversized = vec![b'y'; MAX_WRITE_QUEUE_BYTES];
        let err = q.enqueue(&oversized).unwrap_err();
        assert!(err.to_string().contains("outbound queue exceeded"));
    }

    #[test]
    fn frame_reader_cursor_compacts_after_draining_many_frames() {
        let mut reader = FrameReader::default();
        let payload = vec![b'a'; 1024];
        let frame = encode_frame(FRAME_RAW, &payload).expect("encode");
        for _ in 0..40 {
            reader.push(&frame);
        }
        let mut count = 0;
        while let Some((tag, body)) = reader.next_frame().expect("next_frame") {
            assert_eq!(tag, FRAME_RAW);
            assert_eq!(body.len(), 1024);
            count += 1;
        }
        assert_eq!(count, 40);
        assert_eq!(reader.offset, 0);
        assert!(reader.buf.is_empty());
    }

    #[test]
    fn cleanup_sequence_resets_modes_and_conditionally_exits_alt_screen() {
        let with_alt = std::str::from_utf8(cleanup_escape_sequence(true)).unwrap();
        assert!(with_alt.contains("\x1b[?1000l"));
        assert!(with_alt.contains("\x1b[?1002l"));
        assert!(with_alt.contains("\x1b[?1003l"));
        assert!(with_alt.contains("\x1b[?1006l"));
        assert!(with_alt.contains("\x1b[?2004l"));
        assert!(with_alt.contains("\x1b[?1049l"));
        assert!(with_alt.contains("\x1b[?25h"));
        assert!(with_alt.contains("\x1b[0m"));

        let without_alt = std::str::from_utf8(cleanup_escape_sequence(false)).unwrap();
        assert!(!without_alt.contains("\x1b[?1049l"));
        assert!(without_alt.contains("\x1b[?25h"));
        assert!(without_alt.contains("\x1b[0m"));
    }

    #[test]
    fn frame_reader_reassembles_fragmented_frames() {
        let f1 = encode_frame(FRAME_RAW, b"hello").unwrap();
        let f2 = encode_frame(FRAME_RAW, b" world").unwrap();
        let mut combined = Vec::new();
        combined.extend_from_slice(&f1);
        combined.extend_from_slice(&f2);

        let mut reader = FrameReader::default();
        // Feed 2 bytes at a time.
        let mut frames = Vec::new();
        for chunk in combined.chunks(2) {
            reader.push(chunk);
            while let Some(frame) = reader.next_frame().unwrap() {
                frames.push(frame);
            }
        }
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], (FRAME_RAW, b"hello".to_vec()));
        assert_eq!(frames[1], (FRAME_RAW, b" world".to_vec()));
    }

    #[test]
    fn attach_loop_forwards_io_propagates_winch_and_detaches_on_ctrl_b_d() {
        let (mut client_sock, mut server_sock) = StdUnixStream::pair().expect("socket pair");
        client_sock.set_nonblocking(true).expect("nonblocking");

        let (stdin_r, stdin_w) = create_nonblocking_pipe().expect("stdin pipe");
        let (winch_r, winch_w) = create_nonblocking_pipe().expect("winch pipe");

        // Drive server side in a background thread: push raw output, wait for
        // resize + forwarded input, then let client detach.
        let server_thread = std::thread::spawn(move || {
            super::super::protocol::write_raw_sync(&mut server_sock, b"hello from pty")
                .expect("write raw");
            let mut got_resize = None;
            let mut got_input = Vec::new();
            while let Ok(Some((tag, payload))) =
                super::super::protocol::read_frame_sync(&mut server_sock)
            {
                match tag {
                    FRAME_CONTROL => {
                        if let Ok(ClientReq::Resize {
                            cols, rows, role, ..
                        }) = decode_control(&payload)
                        {
                            got_resize = Some((cols, rows, role));
                        }
                    }
                    FRAME_RAW => {
                        got_input.extend_from_slice(&payload);
                    }
                    _ => {}
                }
            }
            (got_resize, got_input)
        });

        // Trigger a winch byte + stdin bytes (`hi`, escaped `Ctrl+b Ctrl+b`, then `Ctrl+b d`).
        let feeder = std::thread::spawn(move || {
            let mut winch_file = std::fs::File::from(winch_w);
            let mut stdin_file = std::fs::File::from(stdin_w);

            std::thread::sleep(Duration::from_millis(15));
            winch_file.write_all(&[1]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
            stdin_file.write_all(b"hi\x02\x02").unwrap();
            std::thread::sleep(Duration::from_millis(25));
            stdin_file.write_all(b"\x02d").unwrap();
        });

        let mut stdout_buf = Vec::new();
        let mut alt_tracker = AltScreenTracker::new(false);
        let outcome = run_attach_loop(
            "test-sess",
            &mut client_sock,
            stdin_r.as_raw_fd(),
            &mut stdout_buf,
            winch_r.as_fd(),
            || {
                drain_nonblocking_fd(winch_r.as_raw_fd());
                (132, 43)
            },
            (80, 24),
            DetachDetector::new(DetachKey::CtrlB),
            &mut alt_tracker,
            None,
            |_| {},
        )
        .expect("attach loop");

        // Close client end so the mock server loop observes EOF and exits.
        drop(client_sock);
        feeder.join().expect("feeder");
        let (got_resize, got_input) = server_thread.join().expect("server");

        assert_eq!(outcome, AttachOutcome::Detached);
        assert_eq!(stdout_buf, b"hello from pty");
        assert_eq!(got_resize, Some((132, 43, ClientRole::Fullscreen)));
        assert_eq!(got_input, b"hi\x02");
    }

    #[test]
    fn attach_loop_shows_exit_banner_and_detaches_on_keypress() {
        let (mut client_sock, mut server_sock) = StdUnixStream::pair().expect("socket pair");
        client_sock.set_nonblocking(true).expect("nonblocking");

        let (stdin_r, stdin_w) = create_nonblocking_pipe().expect("stdin pipe");
        let (winch_r, _winch_w) = create_nonblocking_pipe().expect("winch pipe");

        let server_thread = std::thread::spawn(move || {
            write_control_sync(
                &mut server_sock,
                &DaemonResp::Exited {
                    name: "dead-sess".into(),
                    exit_code: Some(42),
                },
            )
            .expect("send exited");
            // Keep socket alive until client finishes.
            std::thread::sleep(Duration::from_millis(200));
        });

        let feeder = std::thread::spawn(move || {
            let mut stdin_file = std::fs::File::from(stdin_w);
            std::thread::sleep(Duration::from_millis(30));
            stdin_file.write_all(b" ").unwrap();
        });

        let mut stdout_buf = Vec::new();
        let mut alt_tracker = AltScreenTracker::new(false);
        let outcome = run_attach_loop(
            "dead-sess",
            &mut client_sock,
            stdin_r.as_raw_fd(),
            &mut stdout_buf,
            winch_r.as_fd(),
            || (80, 24),
            (80, 24),
            DetachDetector::new(DetachKey::CtrlB),
            &mut alt_tracker,
            None,
            |_| {},
        )
        .expect("attach loop");

        feeder.join().expect("feeder");
        server_thread.join().expect("server");

        assert_eq!(outcome, AttachOutcome::Exited(Some(42)));
        let rendered = String::from_utf8_lossy(&stdout_buf);
        assert!(
            rendered.contains("[Process exited with code 42 — press any key to detach]"),
            "missing exit banner: {rendered:?}"
        );
    }

    #[test]
    fn write_rehydration_avoids_redundant_double_clear() {
        // Standard alt-screen rehydrate_vt payload already includes \x1b[?1049h\x1b[2J\x1b[H.
        let alt_vt = b"\x1b[0m\x1b[?25l\x1b[?1049h\x1b[2J\x1b[Hhello\x1b[?25h";
        let mut out = Vec::new();
        let mut tracker = AltScreenTracker::new(true);
        write_rehydration(&mut out, alt_vt, true, &mut tracker).unwrap();
        assert_eq!(
            out, alt_vt,
            "alt-screen rehydration must not emit redundant pre-clear"
        );
        assert!(tracker.is_active());

        // Standard normal-screen rehydrate_vt payload already includes \x1b[2J\x1b[H.
        let norm_vt = b"\x1b[0m\x1b[?25l\x1b[?1049l\x1b[2J\x1b[Hworld\x1b[?25h";
        let mut out = Vec::new();
        let mut tracker = AltScreenTracker::new(false);
        write_rehydration(&mut out, norm_vt, false, &mut tracker).unwrap();
        assert_eq!(
            out, norm_vt,
            "normal-screen rehydration must not emit redundant pre-clear"
        );
        assert!(!tracker.is_active());

        // Empty payload still clears (and enters alt screen when alternate_screen=true).
        let mut out = Vec::new();
        let mut tracker = AltScreenTracker::new(true);
        write_rehydration(&mut out, b"", true, &mut tracker).unwrap();
        assert_eq!(out, b"\x1b[?1049h\x1b[0m\x1b[2J\x1b[H");
    }

    #[test]
    fn attach_loop_caps_socket_drain_so_detach_is_not_starved_under_flood() {
        let (mut client_sock, mut server_sock) = UnixStream::pair().expect("socketpair");
        client_sock.set_nonblocking(true).expect("nonblocking");
        let (stdin_r, stdin_w) = create_nonblocking_pipe().expect("stdin pipe");
        let (winch_r, _winch_w) = create_nonblocking_pipe().expect("winch pipe");

        // Flood > 512 KiB of raw frames from the server in a background thread
        // while immediately queueing a `Ctrl+b d` detach chord on stdin.
        let stop_flood = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = std::sync::Arc::clone(&stop_flood);
        let server_thread = std::thread::spawn(move || {
            let chunk = vec![b'A'; 16 * 1024];
            for _ in 0..64 {
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                if super::super::protocol::write_raw_sync(&mut server_sock, &chunk).is_err() {
                    break;
                }
            }
        });

        let mut stdin_file = std::fs::File::from(stdin_w);
        stdin_file.write_all(&[0x02, b'd']).expect("write detach");
        stdin_file.flush().expect("flush detach");

        let mut stdout_buf = Vec::new();
        let mut alt_tracker = AltScreenTracker::new(false);
        let outcome = run_attach_loop(
            "flood-test",
            &mut client_sock,
            stdin_r.as_raw_fd(),
            &mut stdout_buf,
            winch_r.as_fd(),
            || (80, 24),
            (80, 24),
            DetachDetector::new(DetachKey::CtrlB),
            &mut alt_tracker,
            None,
            |_| {},
        )
        .expect("attach loop");

        stop_flood.store(true, Ordering::Relaxed);
        drop(client_sock);
        let _ = server_thread.join();

        assert_eq!(outcome, AttachOutcome::Detached);
    }
}
