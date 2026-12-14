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
use base64::Engine as _;
use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use serde::{Deserialize, Serialize};

use super::client::ensure_daemon_running;
use super::protocol::{
    decode_control, decode_frame, encode_frame, read_control_sync, write_control_sync,
    CaptureFormat, ClientReq, ClientRole, DaemonResp, FRAME_CONTROL, FRAME_RAW, MAX_FRAME_LEN,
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
    /// Alternate prefix `Ctrl+q` (`0x11`) followed by `d` (or `[` for copy-mode).
    /// Pressing `Ctrl+q` twice forwards a literal `0x11`.
    CtrlQ,
    /// Single-chord `Ctrl+\` (`0x1c`) detach.
    CtrlBackslash,
}

impl DetachKey {
    /// Parse a user-facing config string (`"ctrl-b"`, `"ctrl-a"`, `"ctrl-q"`,
    /// `"ctrl-backslash"`, `"ctrl-\\"`), defaulting to [`DetachKey::CtrlB`].
    pub fn parse(s: &str) -> Self {
        s.parse().unwrap_or(Self::CtrlB)
    }

    /// Human-readable label shown in TUI hints and status banners.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::CtrlB => "Ctrl+b d",
            Self::CtrlA => "Ctrl+a d",
            Self::CtrlQ => "Ctrl+q d",
            Self::CtrlBackslash => "Ctrl+\\",
        }
    }

    /// Short prefix label matching [`crate::tmux::tmux_prefix_display`] (e.g. `"Ctrl+b"`).
    pub fn prefix_label(self) -> &'static str {
        match self {
            Self::CtrlB => "Ctrl+b",
            Self::CtrlA => "Ctrl+a",
            Self::CtrlQ => "Ctrl+q",
            Self::CtrlBackslash => "Ctrl+\\",
        }
    }

    /// Prefix control byte for two-key chords, or `None` for single-chord detach.
    fn prefix_byte(self) -> Option<u8> {
        match self {
            Self::CtrlB => Some(0x02),
            Self::CtrlA => Some(0x01),
            Self::CtrlQ => Some(0x11),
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
            "ctrl-q" | "ctrl+q" | "c-q" | "ctrl+q d" | "ctrl-q d" => Ok(Self::CtrlQ),
            "ctrl-backslash" | "ctrl+\\" | "ctrl-\\" | "c-\\" | "backslash" => {
                Ok(Self::CtrlBackslash)
            }
            other => bail!(
                "unknown mux detach key '{other}' (expected ctrl-b, ctrl-a, ctrl-q, or ctrl-backslash)"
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
    /// `true` if the prefix copy-mode chord (e.g. `Ctrl+b [` or `Ctrl+q [`)
    /// was triggered.
    pub enter_copy_mode: bool,
    /// Any trailing bytes arriving in the same read after the copy-mode chord.
    pub remaining: Vec<u8>,
}

/// Stateful byte-level detach and copy-mode chord detector.
///
/// Handles:
/// - Prefix chords (`Ctrl+b d`, `Ctrl+a d`, `Ctrl+q d`) across arbitrary
///   read-chunk boundaries: prefix byte arms the detector, `d` detaches, `[`
///   enters vi copy-mode, a second prefix byte forwards a single literal prefix
///   byte, and any other byte forwards `[prefix, byte]`.
/// - Single-chord `Ctrl+\` (`0x1c`), either as the primary [`DetachKey`] or
///   enabled alongside a prefix chord via [`Self::with_ctrl_backslash`].
/// - Optional `Ctrl+q [` copy-mode trigger alongside any primary detach key
///   (enabled automatically under `CtrlBackslash` or via [`Self::with_ctrl_q_copy_mode`]).
#[derive(Debug, Clone)]
pub struct DetachDetector {
    key: DetachKey,
    armed: bool,
    ctrl_q_armed: bool,
    allow_ctrl_backslash: bool,
    allow_ctrl_q_copy_mode: bool,
}

impl DetachDetector {
    /// Create a detector for `key`.
    pub fn new(key: DetachKey) -> Self {
        Self {
            key,
            armed: false,
            ctrl_q_armed: false,
            allow_ctrl_backslash: matches!(key, DetachKey::CtrlBackslash),
            allow_ctrl_q_copy_mode: matches!(key, DetachKey::CtrlBackslash),
        }
    }

    /// Also recognize single-chord `Ctrl+\` (`0x1c`) as a detach trigger when
    /// using a prefix-based [`DetachKey`] (`CtrlB`, `CtrlA`, or `CtrlQ`).
    pub fn with_ctrl_backslash(mut self, enabled: bool) -> Self {
        self.allow_ctrl_backslash = enabled || matches!(self.key, DetachKey::CtrlBackslash);
        self
    }

    /// Also recognize `Ctrl+q [` as a copy-mode entry chord alongside the
    /// primary detach prefix.
    pub fn with_ctrl_q_copy_mode(mut self, enabled: bool) -> Self {
        self.allow_ctrl_q_copy_mode = enabled || matches!(self.key, DetachKey::CtrlBackslash);
        self
    }

    /// Whether a prefix byte (`Ctrl+b` / `Ctrl+a` / `Ctrl+q`) is currently pending.
    pub fn is_armed(&self) -> bool {
        self.armed || self.ctrl_q_armed
    }

    /// Flush and disarm any pending prefix byte, returning it if armed.
    pub fn flush_pending(&mut self) -> Option<u8> {
        if self.armed {
            self.armed = false;
            self.key.prefix_byte()
        } else if self.ctrl_q_armed {
            self.ctrl_q_armed = false;
            Some(0x11)
        } else {
            None
        }
    }

    /// Process an incoming slice of stdin bytes.
    pub fn feed(&mut self, input: &[u8]) -> DetachFeedResult {
        let mut forward = Vec::with_capacity(input.len() + usize::from(self.is_armed()));
        let prefix = self.key.prefix_byte();

        for (idx, &b) in input.iter().enumerate() {
            if self.ctrl_q_armed {
                self.ctrl_q_armed = false;
                if b == b'[' {
                    return DetachFeedResult {
                        forward,
                        detach: false,
                        enter_copy_mode: true,
                        remaining: input[idx + 1..].to_vec(),
                    };
                } else if b == 0x11 {
                    forward.push(0x11);
                    continue;
                } else if self.allow_ctrl_backslash && b == 0x1c {
                    return DetachFeedResult {
                        forward,
                        detach: true,
                        enter_copy_mode: false,
                        remaining: Vec::new(),
                    };
                } else {
                    forward.push(0x11);
                    forward.push(b);
                    continue;
                }
            }

            if let Some(prefix_byte) = prefix {
                if self.armed {
                    self.armed = false;
                    if b == b'd' {
                        return DetachFeedResult {
                            forward,
                            detach: true,
                            enter_copy_mode: false,
                            remaining: Vec::new(),
                        };
                    } else if b == b'[' {
                        return DetachFeedResult {
                            forward,
                            detach: false,
                            enter_copy_mode: true,
                            remaining: input[idx + 1..].to_vec(),
                        };
                    } else if b == prefix_byte {
                        // Escaped prefix: forward a single literal prefix byte.
                        forward.push(prefix_byte);
                    } else if self.allow_ctrl_backslash && b == 0x1c {
                        return DetachFeedResult {
                            forward,
                            detach: true,
                            enter_copy_mode: false,
                            remaining: Vec::new(),
                        };
                    } else {
                        // Not a recognized command: forward the buffered prefix + byte.
                        forward.push(prefix_byte);
                        forward.push(b);
                    }
                } else if b == prefix_byte {
                    self.armed = true;
                } else if self.allow_ctrl_q_copy_mode && prefix_byte != 0x11 && b == 0x11 {
                    self.ctrl_q_armed = true;
                } else if self.allow_ctrl_backslash && b == 0x1c {
                    return DetachFeedResult {
                        forward,
                        detach: true,
                        enter_copy_mode: false,
                        remaining: Vec::new(),
                    };
                } else {
                    forward.push(b);
                }
            } else if b == 0x1c {
                return DetachFeedResult {
                    forward,
                    detach: true,
                    enter_copy_mode: false,
                    remaining: Vec::new(),
                };
            } else if self.allow_ctrl_q_copy_mode && b == 0x11 {
                self.ctrl_q_armed = true;
            } else {
                forward.push(b);
            }
        }

        DetachFeedResult {
            forward,
            detach: false,
            enter_copy_mode: false,
            remaining: Vec::new(),
        }
    }
}

/// Escape sequence sent for PageUp (`\x1b[5~`) when translating mouse wheel up
/// in alternate-screen panes without mouse tracking.
pub const PAGE_UP_SEQ: &[u8] = b"\x1b[5~";

/// Escape sequence sent for PageDown (`\x1b[6~`) when translating mouse wheel
/// down in alternate-screen panes without mouse tracking.
pub const PAGE_DOWN_SEQ: &[u8] = b"\x1b[6~";

/// Return `PageUp` (`\x1b[5~`) or `PageDown` (`\x1b[6~`) for a mouse wheel
/// scroll event when the active pane is in alternate screen, or `None` when in
/// the normal scrollback buffer.
pub fn alt_screen_scroll_bytes(is_alternate_screen: bool, wheel_up: bool) -> Option<&'static [u8]> {
    if !is_alternate_screen {
        return None;
    }
    Some(if wheel_up { PAGE_UP_SEQ } else { PAGE_DOWN_SEQ })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum WheelScanState {
    #[default]
    Normal,
    Esc,
    Csi,
    /// Inside `CSI < ...` (SGR 1006 mouse sequence).
    Sgr,
    /// Inside `CSI M <cb> <cx> <cy>` (legacy X10 mouse sequence), storing bytes remaining.
    X10(u8),
}

/// Streaming input translator that intercepts SGR (`CSI < 64|65 ; col ; row M|m`)
/// and X10 (`CSI M \x60|\x61 col row`) mouse wheel events and forwards them as
/// `PageUp` (`\x1b[5~`) / `PageDown` (`\x1b[6~`) when the pane is in alternate
/// screen without native mouse tracking.
#[derive(Debug, Default, Clone)]
pub struct AltScreenScrollTranslator {
    state: WheelScanState,
    buf: Vec<u8>,
}

impl AltScreenScrollTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Translate incoming stdin bytes across arbitrary chunk boundaries.
    pub fn translate(
        &mut self,
        input: &[u8],
        is_alternate_screen: bool,
        mouse_tracking: bool,
    ) -> Vec<u8> {
        let should_translate = is_alternate_screen && !mouse_tracking;
        if !should_translate && self.state == WheelScanState::Normal {
            return input.to_vec();
        }
        let mut out = Vec::with_capacity(input.len() + self.buf.len());
        for &b in input {
            self.step(b, should_translate, &mut out);
        }
        out
    }

    /// Flush any incomplete buffered escape prefix verbatim.
    pub fn flush_pending(&mut self) -> Vec<u8> {
        self.state = WheelScanState::Normal;
        std::mem::take(&mut self.buf)
    }

    /// If a stdin `read(2)` ended on a bare `ESC` (`0x1b`), flush it promptly
    /// so interactive `Esc` keypresses are never delayed waiting for a second byte.
    pub fn flush_trailing_bare_esc(&mut self) -> Vec<u8> {
        if self.state == WheelScanState::Esc {
            self.flush_pending()
        } else {
            Vec::new()
        }
    }

    fn flush_buf_to(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.buf);
        self.buf.clear();
        self.state = WheelScanState::Normal;
    }

    fn step(&mut self, b: u8, should_translate: bool, out: &mut Vec<u8>) {
        match self.state {
            WheelScanState::Normal => {
                if should_translate && b == 0x1b {
                    self.buf.clear();
                    self.buf.push(b);
                    self.state = WheelScanState::Esc;
                } else {
                    out.push(b);
                }
            }
            WheelScanState::Esc => {
                if b == b'[' {
                    self.buf.push(b);
                    self.state = WheelScanState::Csi;
                } else if b == 0x1b {
                    out.extend_from_slice(&self.buf);
                    self.buf.clear();
                    self.buf.push(0x1b);
                } else {
                    self.buf.push(b);
                    self.flush_buf_to(out);
                }
            }
            WheelScanState::Csi => {
                if b == b'<' {
                    self.buf.push(b);
                    self.state = WheelScanState::Sgr;
                } else if b == b'M' {
                    self.buf.push(b);
                    self.state = WheelScanState::X10(3);
                } else if b == 0x1b {
                    out.extend_from_slice(&self.buf);
                    self.buf.clear();
                    self.buf.push(0x1b);
                    self.state = WheelScanState::Esc;
                } else {
                    self.buf.push(b);
                    self.flush_buf_to(out);
                }
            }
            WheelScanState::Sgr => {
                self.buf.push(b);
                if matches!(b, b'M' | b'm') {
                    if should_translate {
                        if let Some(wheel_up) = parse_sgr_wheel_direction(&self.buf) {
                            if let Some(seq) = alt_screen_scroll_bytes(true, wheel_up) {
                                out.extend_from_slice(seq);
                            }
                            self.buf.clear();
                            self.state = WheelScanState::Normal;
                            return;
                        }
                    }
                    self.flush_buf_to(out);
                } else if !(b.is_ascii_digit() || b == b';') || self.buf.len() > 32 {
                    self.flush_buf_to(out);
                }
            }
            WheelScanState::X10(rem) => {
                self.buf.push(b);
                if rem <= 1 {
                    if should_translate && self.buf.len() == 6 {
                        let cb = self.buf[3];
                        if cb == 96 || cb == 97 {
                            let wheel_up = cb == 96;
                            if let Some(seq) = alt_screen_scroll_bytes(true, wheel_up) {
                                out.extend_from_slice(seq);
                            }
                            self.buf.clear();
                            self.state = WheelScanState::Normal;
                            return;
                        }
                    }
                    self.flush_buf_to(out);
                } else {
                    self.state = WheelScanState::X10(rem - 1);
                }
            }
        }
    }
}

/// Parse an SGR mouse sequence (`\x1b[<btn;col;rowM` or `m`) and return
/// `Some(true)` for wheel up (button 64), `Some(false)` for wheel down
/// (button 65), or `None` for any other mouse event.
fn parse_sgr_wheel_direction(seq: &[u8]) -> Option<bool> {
    let body = seq.strip_prefix(b"\x1b[<")?;
    let (&last, rest) = body.split_last()?;
    if !matches!(last, b'M' | b'm') {
        return None;
    }
    let s = std::str::from_utf8(rest).ok()?;
    let mut parts = s.split(';');
    let btn: u16 = parts.next()?.parse().ok()?;
    let _col: u16 = parts.next()?.parse().ok()?;
    let _row: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    match btn {
        64 => Some(true),
        65 => Some(false),
        _ => None,
    }
}

/// Stateless helper translating a complete stdin byte slice via [`AltScreenScrollTranslator`].
pub fn translate_alt_screen_mouse_wheel(
    input: &[u8],
    is_alternate_screen: bool,
    mouse_tracking: bool,
) -> Vec<u8> {
    let mut tr = AltScreenScrollTranslator::new();
    let mut out = tr.translate(input, is_alternate_screen, mouse_tracking);
    out.extend_from_slice(&tr.flush_pending());
    out
}

/// Lightweight byte scanner tracking whether the remote pane has entered or
/// left the alternate screen buffer (`CSI ? 1049/1047/47 h/l`) and mouse
/// tracking (`CSI ? 1000/1002/1003 h/l`), even when escape sequences split
/// across read chunks.
#[derive(Debug, Default)]
struct AltScreenTracker {
    active: bool,
    mouse_tracking: bool,
    state: AltScanState,
    param: u16,
    alt_seen: bool,
    mouse_seen: bool,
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
    #[cfg(test)]
    fn new(initial_active: bool) -> Self {
        Self::with_modes(initial_active, false)
    }

    fn with_modes(initial_active: bool, initial_mouse_tracking: bool) -> Self {
        Self {
            active: initial_active,
            mouse_tracking: initial_mouse_tracking,
            state: AltScanState::Normal,
            param: 0,
            alt_seen: false,
            mouse_seen: false,
        }
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn is_alternate_screen(&self) -> bool {
        self.active
    }

    fn is_mouse_tracking(&self) -> bool {
        self.mouse_tracking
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
                        self.mouse_seen = false;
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
                        // Record alt-screen / mouse mode before resetting for next param
                        // in multi-param CSI sequences (e.g. `CSI ? 1049 ; 2004 h`).
                        if matches!(self.param, 47 | 1047 | 1049) {
                            self.alt_seen = true;
                        }
                        if matches!(self.param, 1000 | 1002 | 1003) {
                            self.mouse_seen = true;
                        }
                        self.param = 0;
                    } else if b == b'h' {
                        if self.alt_seen || matches!(self.param, 47 | 1047 | 1049) {
                            self.active = true;
                        }
                        if self.mouse_seen || matches!(self.param, 1000 | 1002 | 1003) {
                            self.mouse_tracking = true;
                        }
                        self.alt_seen = false;
                        self.mouse_seen = false;
                        self.state = AltScanState::Normal;
                    } else if b == b'l' {
                        if self.alt_seen || matches!(self.param, 47 | 1047 | 1049) {
                            self.active = false;
                        }
                        if self.mouse_seen || matches!(self.param, 1000 | 1002 | 1003) {
                            self.mouse_tracking = false;
                        }
                        self.alt_seen = false;
                        self.mouse_seen = false;
                        self.state = AltScanState::Normal;
                    } else if b == 0x1b {
                        self.alt_seen = false;
                        self.mouse_seen = false;
                        self.state = AltScanState::Esc;
                    } else {
                        self.alt_seen = false;
                        self.mouse_seen = false;
                        self.state = AltScanState::Normal;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fullscreen Vi-Style Copy-Mode & Scrollback Search
// ---------------------------------------------------------------------------

/// Selection granularity active inside [`CopyModeState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopySelectionMode {
    /// Character-wise selection toggled via `v`.
    Char,
    /// Line-wise selection toggled via `V`.
    Line,
}

/// Active selection anchor inside [`CopyModeState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopySelection {
    pub mode: CopySelectionMode,
    pub anchor_line: usize,
    pub anchor_col: usize,
}

/// Search match span `(line_idx, start_char_col, char_len)` inside [`CopyModeState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopySearchMatch {
    pub line: usize,
    pub col: usize,
    pub len: usize,
}

/// High-level action produced by feeding input into [`CopyModeState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyModeAction {
    /// Remain in copy-mode and repaint the viewport.
    Continue,
    /// Yank `text` to host clipboard via OSC 52, optionally exiting copy-mode.
    Yank { text: String, exit: bool },
    /// Exit copy-mode and return to the live pane.
    Exit,
}

/// Encode `text` as a standard OSC 52 host clipboard write sequence
/// (`ESC ] 52 ; c ; <base64> ST`).
pub fn encode_osc52_clipboard(text: &str) -> Vec<u8> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{b64}\x1b\\").into_bytes()
}

/// Decoded key event inside vi copy-mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyModeKey {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Backspace,
    Escape,
    Ctrl(char),
    WheelUp,
    WheelDown,
}

/// Vi-style fullscreen scrollback copy-mode & search state machine.
///
/// Supports:
/// - Navigation: `j`/`k`/arrows, `h`/`l`, `0`/`$`/`Home`/`End`, `PgUp`/`PgDn`,
///   `Ctrl+u`/`Ctrl+d`/`Ctrl+b`/`Ctrl+f`, `g`/`G`, and mouse wheel.
/// - Forward search: `/` to enter query, `Enter` to jump, `n`/`N` next/prev match.
/// - Selection & yank: `v` (char) / `V` (line) selection, `y` yank via OSC 52.
/// - Exit: `q` or `Esc`.
#[derive(Debug, Clone)]
pub struct CopyModeState {
    lines: Vec<String>,
    cols: u16,
    rows: u16,
    top_line: usize,
    cursor_line: usize,
    cursor_col: usize,
    selection: Option<CopySelection>,
    search_input: Option<String>,
    last_search: Option<String>,
    matches: Vec<CopySearchMatch>,
    current_match: Option<usize>,
    status_message: Option<String>,
}

impl CopyModeState {
    /// Build a copy-mode viewer over captured plain-text scrollback + screen lines.
    pub fn from_captured(text: &str, cols: u16, rows: u16) -> Self {
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let cols = cols.max(1);
        let rows = rows.max(2);
        let content_rows = usize::from(rows.saturating_sub(1).max(1));
        let cursor_line = lines.len().saturating_sub(1);
        let top_line = lines.len().saturating_sub(content_rows);
        Self {
            lines,
            cols,
            rows,
            top_line,
            cursor_line,
            cursor_col: 0,
            selection: None,
            search_input: None,
            last_search: None,
            matches: Vec::new(),
            current_match: None,
            status_message: None,
        }
    }

    /// Number of scrollback + viewport lines captured in this copy-mode buffer.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Current 0-indexed `(line, char_col)` cursor coordinates in the buffer.
    pub fn cursor(&self) -> (usize, usize) {
        (self.cursor_line, self.cursor_col)
    }

    /// Current 0-indexed top visible buffer line.
    pub fn top_line(&self) -> usize {
        self.top_line
    }

    /// Current selection anchor, if active.
    pub fn selection(&self) -> Option<CopySelection> {
        self.selection
    }

    /// Current active search prompt text (`Some(...)` while typing after `/`).
    pub fn search_input(&self) -> Option<&str> {
        self.search_input.as_deref()
    }

    /// Last committed search query.
    pub fn last_search(&self) -> Option<&str> {
        self.last_search.as_deref()
    }

    /// All matches found for [`Self::last_search`].
    pub fn matches(&self) -> &[CopySearchMatch] {
        &self.matches
    }

    /// Index of the active match inside [`Self::matches`].
    pub fn current_match_index(&self) -> Option<usize> {
        self.current_match
    }

    /// Resize the copy-mode viewport (e.g. on `SIGWINCH`).
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols.max(1);
        self.rows = rows.max(2);
        self.ensure_cursor_visible();
    }

    fn content_rows(&self) -> usize {
        usize::from(self.rows.saturating_sub(1).max(1))
    }

    fn current_line_char_len(&self) -> usize {
        self.lines
            .get(self.cursor_line)
            .map(|l| l.chars().count())
            .unwrap_or(0)
    }

    fn clamp_cursor_col(&mut self) {
        let len = self.current_line_char_len();
        if len == 0 {
            self.cursor_col = 0;
        } else if self.cursor_col >= len {
            self.cursor_col = len - 1;
        }
    }

    fn ensure_cursor_visible(&mut self) {
        let visible = self.content_rows();
        if self.cursor_line < self.top_line {
            self.top_line = self.cursor_line;
        } else if self.cursor_line >= self.top_line + visible {
            self.top_line = self.cursor_line.saturating_sub(visible - 1);
        }
        let max_top = self.lines.len().saturating_sub(visible);
        if self.top_line > max_top {
            self.top_line = max_top;
        }
    }

    fn move_vertical(&mut self, delta: isize) {
        let max_line = self.lines.len().saturating_sub(1);
        if delta < 0 {
            self.cursor_line = self.cursor_line.saturating_sub(delta.unsigned_abs());
        } else {
            self.cursor_line = self
                .cursor_line
                .saturating_add(delta as usize)
                .min(max_line);
        }
        self.clamp_cursor_col();
        self.ensure_cursor_visible();
    }

    /// Extract currently selected text (or `None` if no selection is active).
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        match sel.mode {
            CopySelectionMode::Line => {
                let start = sel.anchor_line.min(self.cursor_line);
                let end = sel
                    .anchor_line
                    .max(self.cursor_line)
                    .min(self.lines.len() - 1);
                Some(self.lines[start..=end].join("\n"))
            }
            CopySelectionMode::Char => {
                let (s_line, s_col, e_line, e_col) =
                    if (sel.anchor_line, sel.anchor_col) <= (self.cursor_line, self.cursor_col) {
                        (
                            sel.anchor_line,
                            sel.anchor_col,
                            self.cursor_line,
                            self.cursor_col,
                        )
                    } else {
                        (
                            self.cursor_line,
                            self.cursor_col,
                            sel.anchor_line,
                            sel.anchor_col,
                        )
                    };
                if s_line == e_line {
                    let chars: Vec<char> = self.lines[s_line].chars().collect();
                    if chars.is_empty() || s_col >= chars.len() {
                        return Some(String::new());
                    }
                    let hi = e_col.min(chars.len() - 1);
                    return Some(chars[s_col..=hi].iter().collect());
                }
                let mut out = String::new();
                for idx in s_line..=e_line.min(self.lines.len() - 1) {
                    if idx > s_line {
                        out.push('\n');
                    }
                    let chars: Vec<char> = self.lines[idx].chars().collect();
                    if idx == s_line {
                        if s_col < chars.len() {
                            out.extend(&chars[s_col..]);
                        }
                    } else if idx == e_line {
                        if !chars.is_empty() {
                            let hi = e_col.min(chars.len() - 1);
                            out.extend(&chars[..=hi]);
                        }
                    } else {
                        out.push_str(&self.lines[idx]);
                    }
                }
                Some(out)
            }
        }
    }

    fn execute_search(&mut self, query: String) {
        self.search_input = None;
        if query.is_empty() {
            self.last_search = None;
            self.matches.clear();
            self.current_match = None;
            self.status_message = None;
            return;
        }
        let case_sensitive = query.chars().any(char::is_uppercase);
        let needle_chars: Vec<char> = if case_sensitive {
            query.chars().collect()
        } else {
            query.to_lowercase().chars().collect()
        };
        let needle_len = needle_chars.len();
        self.matches.clear();

        if needle_len > 0 {
            for (line_idx, line) in self.lines.iter().enumerate() {
                let hay: Vec<char> = if case_sensitive {
                    line.chars().collect()
                } else {
                    line.to_lowercase().chars().collect()
                };
                if hay.len() < needle_len {
                    continue;
                }
                let mut col = 0;
                while col + needle_len <= hay.len() {
                    if hay[col..col + needle_len] == needle_chars[..] {
                        self.matches.push(CopySearchMatch {
                            line: line_idx,
                            col,
                            len: needle_len,
                        });
                        col += needle_len;
                    } else {
                        col += 1;
                    }
                }
            }
        }

        self.last_search = Some(query.clone());
        if self.matches.is_empty() {
            self.current_match = None;
            self.status_message = Some(format!("Pattern not found: {query}"));
            return;
        }

        // Jump to first match at or after cursor; wrap around to top if none after.
        let idx = self
            .matches
            .iter()
            .position(|m| (m.line, m.col) >= (self.cursor_line, self.cursor_col))
            .unwrap_or(0);
        self.jump_to_match(idx);
    }

    fn jump_to_match(&mut self, idx: usize) {
        let Some(m) = self.matches.get(idx).copied() else {
            return;
        };
        self.current_match = Some(idx);
        self.cursor_line = m.line;
        self.cursor_col = m.col;
        self.ensure_cursor_visible();
        self.status_message = Some(format!(
            "/{} [{}/{}]",
            self.last_search.as_deref().unwrap_or(""),
            idx + 1,
            self.matches.len()
        ));
    }

    fn next_match(&mut self, forward: bool) {
        if self.matches.is_empty() {
            if let Some(q) = self.last_search.clone() {
                self.status_message = Some(format!("Pattern not found: {q}"));
            }
            return;
        }
        let len = self.matches.len();
        let next = match (self.current_match, forward) {
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.jump_to_match(next);
    }

    /// Handle a single decoded [`CopyModeKey`].
    pub fn handle_key(&mut self, key: CopyModeKey) -> CopyModeAction {
        if self.search_input.is_some() {
            return match key {
                CopyModeKey::Escape | CopyModeKey::Ctrl('c') => {
                    self.search_input = None;
                    self.status_message = None;
                    CopyModeAction::Continue
                }
                CopyModeKey::Enter => {
                    let query = self.search_input.take().unwrap_or_default();
                    self.execute_search(query);
                    CopyModeAction::Continue
                }
                CopyModeKey::Backspace => {
                    if let Some(ref mut buf) = self.search_input {
                        buf.pop();
                    }
                    CopyModeAction::Continue
                }
                CopyModeKey::Char(ch) => {
                    if let Some(ref mut buf) = self.search_input {
                        buf.push(ch);
                    }
                    CopyModeAction::Continue
                }
                _ => CopyModeAction::Continue,
            };
        }

        let page = self.content_rows() as isize;
        let half_page = (page / 2).max(1);

        match key {
            CopyModeKey::Char('q') | CopyModeKey::Escape | CopyModeKey::Ctrl('c') => {
                CopyModeAction::Exit
            }
            CopyModeKey::Char('j') | CopyModeKey::Down => {
                self.move_vertical(1);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('k') | CopyModeKey::Up => {
                self.move_vertical(-1);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('h') | CopyModeKey::Left => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('l') | CopyModeKey::Right => {
                let max_col = self.current_line_char_len().saturating_sub(1);
                self.cursor_col = (self.cursor_col + 1).min(max_col);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('0') | CopyModeKey::Home => {
                self.cursor_col = 0;
                CopyModeAction::Continue
            }
            CopyModeKey::Char('$') | CopyModeKey::End => {
                self.cursor_col = self.current_line_char_len().saturating_sub(1);
                CopyModeAction::Continue
            }
            CopyModeKey::PageUp | CopyModeKey::Ctrl('b') => {
                self.move_vertical(-page);
                CopyModeAction::Continue
            }
            CopyModeKey::PageDown | CopyModeKey::Ctrl('f') => {
                self.move_vertical(page);
                CopyModeAction::Continue
            }
            CopyModeKey::Ctrl('u') => {
                self.move_vertical(-half_page);
                CopyModeAction::Continue
            }
            CopyModeKey::Ctrl('d') => {
                self.move_vertical(half_page);
                CopyModeAction::Continue
            }
            CopyModeKey::WheelUp => {
                self.move_vertical(-3);
                CopyModeAction::Continue
            }
            CopyModeKey::WheelDown => {
                self.move_vertical(3);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('g') => {
                self.cursor_line = 0;
                self.cursor_col = 0;
                self.ensure_cursor_visible();
                CopyModeAction::Continue
            }
            CopyModeKey::Char('G') => {
                self.cursor_line = self.lines.len().saturating_sub(1);
                self.cursor_col = 0;
                self.ensure_cursor_visible();
                CopyModeAction::Continue
            }
            CopyModeKey::Char('/') => {
                self.search_input = Some(String::new());
                self.status_message = None;
                CopyModeAction::Continue
            }
            CopyModeKey::Char('n') => {
                self.next_match(true);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('N') => {
                self.next_match(false);
                CopyModeAction::Continue
            }
            CopyModeKey::Char('v') | CopyModeKey::Char(' ') => {
                if self.selection.is_some() {
                    self.selection = None;
                } else {
                    self.selection = Some(CopySelection {
                        mode: CopySelectionMode::Char,
                        anchor_line: self.cursor_line,
                        anchor_col: self.cursor_col,
                    });
                }
                CopyModeAction::Continue
            }
            CopyModeKey::Char('V') => {
                if matches!(
                    self.selection,
                    Some(CopySelection {
                        mode: CopySelectionMode::Line,
                        ..
                    })
                ) {
                    self.selection = None;
                } else {
                    self.selection = Some(CopySelection {
                        mode: CopySelectionMode::Line,
                        anchor_line: self.cursor_line,
                        anchor_col: 0,
                    });
                }
                CopyModeAction::Continue
            }
            CopyModeKey::Char('y') | CopyModeKey::Enter => {
                let text = self
                    .selected_text()
                    .unwrap_or_else(|| self.lines[self.cursor_line].clone());
                self.selection = None;
                CopyModeAction::Yank { text, exit: true }
            }
            _ => CopyModeAction::Continue,
        }
    }

    /// Decode raw terminal stdin bytes and dispatch each key through [`Self::handle_key`].
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<CopyModeAction> {
        let mut actions = Vec::new();
        for key in decode_copy_mode_keys(bytes) {
            let act = self.handle_key(key);
            let done = matches!(
                act,
                CopyModeAction::Exit | CopyModeAction::Yank { exit: true, .. }
            );
            actions.push(act);
            if done {
                break;
            }
        }
        actions
    }

    /// Render the current copy-mode viewport and bottom status/search bar as an
    /// ANSI escape stream ready to write directly to the attached host stdout.
    pub fn render_ansi(&self) -> Vec<u8> {
        use std::fmt::Write as _;
        let content_rows = self.content_rows();
        let cols = usize::from(self.cols);
        let mut out = String::with_capacity(content_rows * (cols + 16) + 256);

        out.push_str("\x1b[?25l\x1b[0m\x1b[H");
        let sel_range = self.normalized_selection();

        for row in 0..content_rows {
            let _ = write!(out, "\x1b[{};1H\x1b[0m", row + 1);
            let buf_line = self.top_line + row;
            if let Some(line) = self.lines.get(buf_line) {
                let mut col_idx = 0usize;
                for ch in line.chars().take(cols) {
                    let selected = Self::cell_in_selection(sel_range, buf_line, col_idx);
                    let is_match = self.cell_in_match(buf_line, col_idx);
                    if selected {
                        out.push_str("\x1b[48;2;45;79;103m\x1b[38;2;220;215;186m");
                        out.push(ch);
                        out.push_str("\x1b[0m");
                    } else if is_match {
                        out.push_str("\x1b[48;2;230;195;132m\x1b[38;2;31;31;40m");
                        out.push(ch);
                        out.push_str("\x1b[0m");
                    } else {
                        out.push(ch);
                    }
                    col_idx += 1;
                }
            }
            out.push_str("\x1b[K");
        }

        // Bottom status / search bar (Kanagawa Wave accent bar).
        let _ = write!(out, "\x1b[{};1H\x1b[0m\x1b[7m", self.rows);
        let bar = if let Some(ref query) = self.search_input {
            format!("/{query}")
        } else {
            let total = self.lines.len().max(1);
            let pct = ((self.cursor_line + 1) * 100) / total;
            let sel_tag = match self.selection {
                Some(CopySelection {
                    mode: CopySelectionMode::Char,
                    ..
                }) => " [VISUAL]",
                Some(CopySelection {
                    mode: CopySelectionMode::Line,
                    ..
                }) => " [V-LINE]",
                None => "",
            };
            let extra = self
                .status_message
                .as_deref()
                .map(|m| format!(" | {m}"))
                .unwrap_or_default();
            format!(
                " [COPY]{sel_tag} {}/{total} ({pct}%){extra}  j/k:move /:search n/N:next v:sel y:yank q:exit",
                self.cursor_line + 1
            )
        };
        let truncated: String = bar.chars().take(cols).collect();
        out.push_str(&truncated);
        out.push_str("\x1b[K\x1b[0m");

        // Place hardware cursor either at the end of the search prompt or on the buffer cell.
        if let Some(ref query) = self.search_input {
            let prompt_col = (query.chars().count() + 2).min(cols.max(1));
            let _ = write!(out, "\x1b[{};{}H\x1b[?25h", self.rows, prompt_col);
        } else {
            let vis_row = self
                .cursor_line
                .saturating_sub(self.top_line)
                .min(content_rows.saturating_sub(1))
                + 1;
            let vis_col = (self.cursor_col + 1).min(cols.max(1));
            let _ = write!(out, "\x1b[{vis_row};{vis_col}H\x1b[?25h");
        }
        out.into_bytes()
    }

    fn normalized_selection(&self) -> Option<(CopySelectionMode, usize, usize, usize, usize)> {
        let sel = self.selection?;
        let (sl, sc, el, ec) =
            if (sel.anchor_line, sel.anchor_col) <= (self.cursor_line, self.cursor_col) {
                (
                    sel.anchor_line,
                    sel.anchor_col,
                    self.cursor_line,
                    self.cursor_col,
                )
            } else {
                (
                    self.cursor_line,
                    self.cursor_col,
                    sel.anchor_line,
                    sel.anchor_col,
                )
            };
        Some((sel.mode, sl, sc, el, ec))
    }

    fn cell_in_selection(
        range: Option<(CopySelectionMode, usize, usize, usize, usize)>,
        line: usize,
        col: usize,
    ) -> bool {
        let Some((mode, sl, sc, el, ec)) = range else {
            return false;
        };
        if line < sl || line > el {
            return false;
        }
        match mode {
            CopySelectionMode::Line => true,
            CopySelectionMode::Char => {
                if sl == el {
                    col >= sc && col <= ec
                } else if line == sl {
                    col >= sc
                } else if line == el {
                    col <= ec
                } else {
                    true
                }
            }
        }
    }

    fn cell_in_match(&self, line: usize, col: usize) -> bool {
        self.matches
            .iter()
            .any(|m| m.line == line && col >= m.col && col < m.col + m.len)
    }
}

/// Decode a raw stdin read chunk into [`CopyModeKey`] events.
pub fn decode_copy_mode_keys(bytes: &[u8]) -> Vec<CopyModeKey> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            if i + 1 >= bytes.len() {
                keys.push(CopyModeKey::Escape);
                i += 1;
                continue;
            }
            match bytes[i + 1] {
                b'[' => {
                    // SGR mouse wheel (`CSI < btn ; col ; row M|m`)
                    if bytes.get(i + 2) == Some(&b'<') {
                        if let Some(end_rel) = bytes[i + 3..]
                            .iter()
                            .position(|&c| matches!(c, b'M' | b'm'))
                        {
                            let end = i + 3 + end_rel;
                            if let Some(up) = parse_sgr_wheel_direction(&bytes[i..=end]) {
                                keys.push(if up {
                                    CopyModeKey::WheelUp
                                } else {
                                    CopyModeKey::WheelDown
                                });
                            }
                            i = end + 1;
                            continue;
                        }
                    }
                    // X10 mouse wheel (`CSI M cb cx cy`)
                    if bytes.get(i + 2) == Some(&b'M') && i + 5 < bytes.len() {
                        let cb = bytes[i + 3];
                        if cb == 96 {
                            keys.push(CopyModeKey::WheelUp);
                        } else if cb == 97 {
                            keys.push(CopyModeKey::WheelDown);
                        }
                        i += 6;
                        continue;
                    }
                    // Standard CSI sequence: scan up to final byte `0x40..=0x7e`.
                    let mut end = i + 2;
                    while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
                        end += 1;
                    }
                    if end < bytes.len() {
                        let params = &bytes[i + 2..end];
                        let fin = bytes[end];
                        match (params, fin) {
                            (b"", b'A') => keys.push(CopyModeKey::Up),
                            (b"", b'B') => keys.push(CopyModeKey::Down),
                            (b"", b'C') => keys.push(CopyModeKey::Right),
                            (b"", b'D') => keys.push(CopyModeKey::Left),
                            (b"", b'H') | (b"1", b'~') => keys.push(CopyModeKey::Home),
                            (b"", b'F') | (b"4", b'~') => keys.push(CopyModeKey::End),
                            (b"5", b'~') => keys.push(CopyModeKey::PageUp),
                            (b"6", b'~') => keys.push(CopyModeKey::PageDown),
                            _ => {}
                        }
                        i = end + 1;
                        continue;
                    }
                    keys.push(CopyModeKey::Escape);
                    i += 1;
                }
                b'O' if i + 2 < bytes.len() => {
                    match bytes[i + 2] {
                        b'A' => keys.push(CopyModeKey::Up),
                        b'B' => keys.push(CopyModeKey::Down),
                        b'C' => keys.push(CopyModeKey::Right),
                        b'D' => keys.push(CopyModeKey::Left),
                        b'H' => keys.push(CopyModeKey::Home),
                        b'F' => keys.push(CopyModeKey::End),
                        _ => {}
                    }
                    i += 3;
                }
                _ => {
                    keys.push(CopyModeKey::Escape);
                    i += 1;
                }
            }
        } else if b == b'\r' || b == b'\n' {
            keys.push(CopyModeKey::Enter);
            i += 1;
        } else if b == 0x7f || b == 0x08 {
            keys.push(CopyModeKey::Backspace);
            i += 1;
        } else if (0x01..=0x1a).contains(&b) {
            let letter = (b'a' + (b - 1)) as char;
            keys.push(CopyModeKey::Ctrl(letter));
            i += 1;
        } else if b < 0x80 {
            if b >= 0x20 {
                keys.push(CopyModeKey::Char(b as char));
            }
            i += 1;
        } else {
            // Decode UTF-8 multi-byte character (e.g. searching non-ASCII text).
            let rest = &bytes[i..];
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    if let Some(ch) = s.chars().next() {
                        keys.push(CopyModeKey::Char(ch));
                        i += ch.len_utf8();
                    } else {
                        i += 1;
                    }
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        if let Ok(s) = std::str::from_utf8(&rest[..valid]) {
                            for ch in s.chars() {
                                keys.push(CopyModeKey::Char(ch));
                            }
                        }
                        i += valid;
                    } else {
                        i += e.error_len().unwrap_or(1);
                    }
                }
            }
        }
    }
    keys
}

/// Escape sequence emitted when restoring the host terminal after fullscreen attach.
pub(crate) fn cleanup_escape_sequence(exit_alt_screen: bool) -> &'static [u8] {
    if exit_alt_screen {
        // Disable mouse tracking (1000/1002/1003/1006), focus reporting (1004),
        // bracketed paste (2004), application cursor keys (1), sync update (2026),
        // leave alternate screen (1049), pop Kitty keyboard (>0u), show cursor (25), reset SGR (0m).
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b[?2026l\x1b[?1049l\x1b[>0u\x1b[?25h\x1b[0m"
    } else {
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b[?2026l\x1b[>0u\x1b[?25h\x1b[0m"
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

    let mut alt_tracker = AltScreenTracker::with_modes(modes.alternate_screen, modes.mouse_any);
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
    let mut wheel_translator = AltScreenScrollTranslator::new();
    let mut copy_mode: Option<CopyModeState> = None;
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PendingCapture {
        EnterCopyMode,
        RestoreLive,
    }
    let mut pending_capture: Option<PendingCapture> = None;
    let mut pending_copy_input: Vec<u8> = Vec::new();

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
                if let Some(ref mut cm) = copy_mode {
                    cm.resize(new_size.0, new_size.1);
                    stdout.write_all(&cm.render_ansi())?;
                    stdout.flush()?;
                }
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
                            if copy_mode.is_none() && pending_capture.is_none() {
                                stdout.write_all(&payload)?;
                                wrote_stdout = true;
                            }
                        }
                    }
                    FRAME_CONTROL => match decode_control::<DaemonResp>(&payload) {
                        Ok(DaemonResp::Captured { text, modes, .. }) => {
                            match pending_capture.take() {
                                Some(PendingCapture::EnterCopyMode) => {
                                    let mut cm =
                                        CopyModeState::from_captured(&text, cur_size.0, cur_size.1);
                                    let queued = std::mem::take(&mut pending_copy_input);
                                    let mut exited = false;
                                    if !queued.is_empty() {
                                        for action in cm.feed_bytes(&queued) {
                                            match action {
                                                CopyModeAction::Continue => {}
                                                CopyModeAction::Yank { text, exit } => {
                                                    stdout.write_all(&encode_osc52_clipboard(
                                                        &text,
                                                    ))?;
                                                    wrote_stdout = true;
                                                    if exit {
                                                        exited = true;
                                                    }
                                                }
                                                CopyModeAction::Exit => {
                                                    exited = true;
                                                }
                                            }
                                        }
                                    }
                                    if exited {
                                        pending_capture = Some(PendingCapture::RestoreLive);
                                        out_q.enqueue_control(&ClientReq::Capture {
                                            name: name.to_string(),
                                            lines: None,
                                            format: CaptureFormat::Vt,
                                            include_scrollback: false,
                                        })?;
                                        let _ = out_q.flush_nonblocking(stream);
                                    } else {
                                        stdout.write_all(&cm.render_ansi())?;
                                        wrote_stdout = true;
                                        copy_mode = Some(cm);
                                    }
                                }
                                Some(PendingCapture::RestoreLive) => {
                                    write_rehydration(
                                        stdout,
                                        text.as_bytes(),
                                        modes.alternate_screen,
                                        alt_tracker,
                                    )?;
                                    on_alt_change(alt_tracker.is_active());
                                    wrote_stdout = false;
                                }
                                None => {}
                            }
                        }
                        Ok(DaemonResp::Exited { exit_code, .. }) => {
                            if pending_exit.is_none() {
                                pending_exit = Some(exit_code);
                                copy_mode = None;
                                pending_capture = None;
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

            if let Some(ref mut cm) = copy_mode {
                let actions = cm.feed_bytes(chunk);
                let mut exit_copy = false;
                for action in actions {
                    match action {
                        CopyModeAction::Continue => {}
                        CopyModeAction::Yank { text, exit } => {
                            stdout.write_all(&encode_osc52_clipboard(&text))?;
                            if exit {
                                exit_copy = true;
                            }
                        }
                        CopyModeAction::Exit => {
                            exit_copy = true;
                        }
                    }
                }
                if exit_copy {
                    copy_mode = None;
                    pending_capture = Some(PendingCapture::RestoreLive);
                    out_q.enqueue_control(&ClientReq::Capture {
                        name: name.to_string(),
                        lines: None,
                        format: CaptureFormat::Vt,
                        include_scrollback: false,
                    })?;
                    let _ = out_q.flush_nonblocking(stream);
                    stdout.flush()?;
                } else {
                    stdout.write_all(&cm.render_ansi())?;
                    stdout.flush()?;
                }
                continue;
            }

            if pending_capture == Some(PendingCapture::EnterCopyMode) {
                if pending_copy_input.len() < 4096 {
                    let take = (4096 - pending_copy_input.len()).min(chunk.len());
                    pending_copy_input.extend_from_slice(&chunk[..take]);
                }
                continue;
            }

            let res = detector.feed(chunk);
            if !res.forward.is_empty() {
                let mut translated = wheel_translator.translate(
                    &res.forward,
                    alt_tracker.is_alternate_screen(),
                    alt_tracker.is_mouse_tracking(),
                );
                translated.extend_from_slice(&wheel_translator.flush_trailing_bare_esc());
                if !translated.is_empty() {
                    out_q.enqueue_frame(FRAME_RAW, &translated)?;
                    if let Err(err) = out_q.flush_nonblocking(stream) {
                        tracing::debug!(session = name, error = %err, "mux attach send failed");
                        return Ok(AttachOutcome::Disconnected);
                    }
                }
            }
            if res.detach {
                out_q.flush_best_effort_blocking(stream, Duration::from_millis(50));
                return Ok(AttachOutcome::Detached);
            }
            if res.enter_copy_mode {
                pending_capture = Some(PendingCapture::EnterCopyMode);
                pending_copy_input.clear();
                pending_copy_input.extend_from_slice(&res.remaining);
                out_q.enqueue_control(&ClientReq::Capture {
                    name: name.to_string(),
                    lines: None,
                    format: CaptureFormat::Plain,
                    include_scrollback: true,
                })?;
                if let Err(err) = out_q.flush_nonblocking(stream) {
                    tracing::debug!(session = name, error = %err, "mux attach copy-mode capture failed");
                    return Ok(AttachOutcome::Disconnected);
                }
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

    #[test]
    fn alt_screen_mouse_scroll_translates_sgr_and_x10_wheel_to_page_keys() {
        assert_eq!(alt_screen_scroll_bytes(true, true), Some(PAGE_UP_SEQ));
        assert_eq!(alt_screen_scroll_bytes(true, false), Some(PAGE_DOWN_SEQ));
        assert_eq!(alt_screen_scroll_bytes(false, true), None);

        // SGR wheel up (64) and wheel down (65) in alt-screen without mouse tracking -> PgUp/PgDn.
        let sgr_up = b"\x1b[<64;20;10M";
        let sgr_down = b"\x1b[<65;20;10M";
        assert_eq!(
            translate_alt_screen_mouse_wheel(sgr_up, true, false),
            b"\x1b[5~"
        );
        assert_eq!(
            translate_alt_screen_mouse_wheel(sgr_down, true, false),
            b"\x1b[6~"
        );

        // X10 wheel up (0x60) and wheel down (0x61) in alt-screen without mouse tracking -> PgUp/PgDn.
        assert_eq!(
            translate_alt_screen_mouse_wheel(b"\x1b[M\x60!!", true, false),
            b"\x1b[5~"
        );
        assert_eq!(
            translate_alt_screen_mouse_wheel(b"\x1b[M\x61!!", true, false),
            b"\x1b[6~"
        );

        // Normal screen or explicit mouse tracking passes mouse sequences through verbatim.
        assert_eq!(
            translate_alt_screen_mouse_wheel(sgr_up, false, false),
            sgr_up
        );
        assert_eq!(translate_alt_screen_mouse_wheel(sgr_up, true, true), sgr_up);

        // Streaming across arbitrary 2-byte splits preserves non-wheel sequences & translates wheel.
        let mut tr = AltScreenScrollTranslator::new();
        let stream = b"a\x1b[<64;5;5M\x1b[A\x1b[<65;5;5Mb";
        let mut out = Vec::new();
        for chunk in stream.chunks(2) {
            out.extend_from_slice(&tr.translate(chunk, true, false));
        }
        out.extend_from_slice(&tr.flush_pending());
        assert_eq!(out, b"a\x1b[5~\x1b[A\x1b[6~b");

        // Bare Esc keypress flushes immediately via flush_trailing_bare_esc.
        let mut tr_esc = AltScreenScrollTranslator::new();
        let mut esc_out = tr_esc.translate(b"\x1b", true, false);
        esc_out.extend_from_slice(&tr_esc.flush_trailing_bare_esc());
        assert_eq!(esc_out, b"\x1b");
    }

    #[test]
    fn detach_detector_recognizes_copy_mode_chords_ctrl_b_and_ctrl_q() {
        // Ctrl+B [
        let mut d_b = DetachDetector::new(DetachKey::CtrlB);
        let r1 = d_b.feed(b"hi\x02[jj");
        assert_eq!(r1.forward, b"hi");
        assert!(!r1.detach);
        assert!(r1.enter_copy_mode);
        assert_eq!(r1.remaining, b"jj");

        // Ctrl+Q [ (explicit DetachKey::CtrlQ and fallback under CtrlBackslash)
        let mut d_q = DetachDetector::new(DetachKey::CtrlQ);
        let rq = d_q.feed(&[0x11, b'[']);
        assert!(rq.enter_copy_mode);
        assert!(!rq.detach);

        let mut d_bs = DetachDetector::new(DetachKey::CtrlBackslash);
        let r_bs1 = d_bs.feed(&[0x11]);
        assert!(d_bs.is_armed());
        assert!(!r_bs1.enter_copy_mode);
        let r_bs2 = d_bs.feed(b"[");
        assert!(r_bs2.enter_copy_mode);
        assert!(!d_bs.is_armed());
    }

    #[test]
    fn copy_mode_navigation_search_selection_and_osc52_yank() {
        let scrollback = (0..30)
            .map(|i| {
                if i == 5 {
                    "line 05 alpha needle here".to_string()
                } else if i == 15 {
                    "line 15 beta NEEDLE again".to_string()
                } else if i == 25 {
                    "line 25 gamma needle end".to_string()
                } else {
                    format!("line {i:02} normal output")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let mut cm = CopyModeState::from_captured(&scrollback, 40, 10);
        assert_eq!(cm.line_count(), 30);
        assert_eq!(cm.cursor(), (29, 0));

        // Top (`g`) and bottom (`G`) navigation + arrows / j / k / PgUp / PgDn.
        assert_eq!(
            cm.handle_key(CopyModeKey::Char('g')),
            CopyModeAction::Continue
        );
        assert_eq!(cm.cursor(), (0, 0));
        assert_eq!(cm.top_line(), 0);

        cm.feed_bytes(b"jj\x1b[B"); // down 3 lines -> line 3
        assert_eq!(cm.cursor().0, 3);
        cm.feed_bytes(b"k\x1b[A"); // up 2 lines -> line 1
        assert_eq!(cm.cursor().0, 1);
        cm.feed_bytes(b"\x1b[6~"); // PageDown (+9 content rows -> line 10)
        assert_eq!(cm.cursor().0, 10);
        cm.feed_bytes(b"\x1b[5~"); // PageUp (-9 -> line 1)
        assert_eq!(cm.cursor().0, 1);

        assert_eq!(
            cm.handle_key(CopyModeKey::Char('G')),
            CopyModeAction::Continue
        );
        assert_eq!(cm.cursor().0, 29);

        // Forward search `/` (lowercase -> case-insensitive finds lines 5, 15, 25) + `n`/`N`.
        cm.handle_key(CopyModeKey::Char('g'));
        cm.feed_bytes(b"/needle\r");
        assert_eq!(cm.last_search(), Some("needle"));
        assert_eq!(cm.matches().len(), 3);
        assert_eq!(cm.current_match_index(), Some(0));
        assert_eq!(cm.cursor(), (5, 14));

        // `n` cycles to match 1 (line 15), then match 2 (line 25), then wraps to 0 (line 5).
        cm.handle_key(CopyModeKey::Char('n'));
        assert_eq!(cm.cursor().0, 15);
        cm.handle_key(CopyModeKey::Char('n'));
        assert_eq!(cm.cursor().0, 25);
        cm.handle_key(CopyModeKey::Char('n'));
        assert_eq!(cm.cursor().0, 5);

        // `N` cycles backward to match 2 (line 25).
        cm.handle_key(CopyModeKey::Char('N'));
        assert_eq!(cm.cursor().0, 25);

        // `v` char selection + `l` movement + `y` yank.
        cm.handle_key(CopyModeKey::Char('v'));
        assert!(cm.selection().is_some());
        cm.feed_bytes(b"lllll"); // select 6 chars: "needle"
        let yanked = cm.handle_key(CopyModeKey::Char('y'));
        assert_eq!(
            yanked,
            CopyModeAction::Yank {
                text: "needle".to_string(),
                exit: true,
            }
        );
        let osc52 = encode_osc52_clipboard("needle");
        assert_eq!(osc52, b"\x1b]52;c;bmVlZGxl\x1b\\");

        // Render produces valid ANSI status bar; `q` and `Esc` exit copy-mode.
        let rendered = String::from_utf8(cm.render_ansi()).unwrap();
        assert!(rendered.contains("[COPY]"));
        assert_eq!(cm.handle_key(CopyModeKey::Char('q')), CopyModeAction::Exit);
        assert_eq!(cm.feed_bytes(b"\x1b"), vec![CopyModeAction::Exit]);
    }

    #[test]
    fn attach_loop_copy_mode_search_yank_emits_osc52_and_restores_live_screen() {
        let (mut client_sock, mut server_sock) = StdUnixStream::pair().expect("socket pair");
        client_sock.set_nonblocking(true).expect("nonblocking");
        let (stdin_r, stdin_w) = create_nonblocking_pipe().expect("stdin pipe");
        let (winch_r, _winch_w) = create_nonblocking_pipe().expect("winch pipe");

        let server_thread = std::thread::spawn(move || {
            let mut plain_cap_seen = false;
            let mut vt_restore_seen = false;
            while let Ok(Some((tag, payload))) =
                super::super::protocol::read_frame_sync(&mut server_sock)
            {
                if tag == FRAME_CONTROL {
                    if let Ok(ClientReq::Capture { format, .. }) = decode_control(&payload) {
                        match format {
                            CaptureFormat::Plain => {
                                plain_cap_seen = true;
                                write_control_sync(
                                    &mut server_sock,
                                    &DaemonResp::Captured {
                                        text: "first line\nsecret token here\nthird line".into(),
                                        total_lines: 3,
                                        cursor: Default::default(),
                                        modes: Default::default(),
                                        cols: 80,
                                        rows: 24,
                                        history_size: 0,
                                        dead: false,
                                        exit_code: None,
                                    },
                                )
                                .unwrap();
                            }
                            CaptureFormat::Vt => {
                                vt_restore_seen = true;
                                write_control_sync(
                                    &mut server_sock,
                                    &DaemonResp::Captured {
                                        text: "\x1b[2J\x1b[HLIVE-RESTORED".into(),
                                        total_lines: 1,
                                        cursor: Default::default(),
                                        modes: Default::default(),
                                        cols: 80,
                                        rows: 24,
                                        history_size: 0,
                                        dead: false,
                                        exit_code: None,
                                    },
                                )
                                .unwrap();
                            }
                            _ => {}
                        }
                    }
                }
            }
            (plain_cap_seen, vt_restore_seen)
        });

        let feeder = std::thread::spawn(move || {
            let mut stdin_file = std::fs::File::from(stdin_w);
            // Enter copy mode (`Ctrl+b [`), wait briefly for capture, search `/token`, select `vllll`, yank `y`, then detach `Ctrl+b d`.
            std::thread::sleep(Duration::from_millis(15));
            stdin_file.write_all(b"\x02[").unwrap();
            std::thread::sleep(Duration::from_millis(40));
            stdin_file.write_all(b"g/token\r").unwrap();
            std::thread::sleep(Duration::from_millis(25));
            stdin_file.write_all(b"vlllly").unwrap();
            std::thread::sleep(Duration::from_millis(40));
            stdin_file.write_all(b"\x02d").unwrap();
        });

        let mut stdout_buf = Vec::new();
        let mut alt_tracker = AltScreenTracker::new(false);
        let outcome = run_attach_loop(
            "copy-mode-sess",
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

        drop(client_sock);
        feeder.join().expect("feeder");
        let (plain_cap_seen, vt_restore_seen) = server_thread.join().expect("server");

        assert_eq!(outcome, AttachOutcome::Detached);
        assert!(
            plain_cap_seen,
            "entering copy-mode must request Plain scrollback capture"
        );
        assert!(
            vt_restore_seen,
            "exiting copy-mode must request Vt live screen restore"
        );

        let rendered = String::from_utf8_lossy(&stdout_buf);
        let expected_osc52 = String::from_utf8(encode_osc52_clipboard("token")).unwrap();
        assert!(
            rendered.contains(&expected_osc52),
            "expected OSC 52 yank of 'token' in stdout, got: {rendered:?}"
        );
        assert!(
            rendered.contains("LIVE-RESTORED"),
            "expected live VT rehydration after exiting copy-mode"
        );
    }
}
