//! Pluggable virtual terminal emulation backend for the native mux daemon.
//!
//! Defines the [`VtBackend`] trait, shared cursor/mode/effect types, the
//! always-available in-process [`Vt100Backend`] implementation (built on
//! `vt100`), and the [`create_vt_backend`] factory that selects
//! `libghostty-vt` dynamically when available and enabled.

use std::fmt::Write as _;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::mux::ghostty_vt;

/// Maximum base64 payload accepted for a single OSC 52 clipboard write.
/// Prevents unbounded memory growth on malformed streams.
const OSC52_MAX_PAYLOAD: usize = 2 * 1024 * 1024;

/// Maximum scrollback lines replayed during non-alt-screen fullscreen
/// rehydration so reconnect stays instantaneous even with large scrollback.
const REHYDRATE_MAX_SCROLLBACK: usize = 500;

/// Configured virtual terminal emulation engine preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VtEngineMode {
    /// Prefer `libghostty-vt` if loadable at runtime; fall back to `vt100`.
    #[default]
    Auto,
    /// Explicitly request `libghostty-vt` (falls back to `vt100` with a
    /// warning if the shared library cannot be loaded).
    Ghostty,
    /// Always use the built-in `vt100` backend.
    Vt100,
}

impl VtEngineMode {
    /// Parse a case-insensitive engine mode name (`auto`, `ghostty`, `vt100`).
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "ghostty" | "libghostty" | "libghostty-vt" => Some(Self::Ghostty),
            "vt100" => Some(Self::Vt100),
            _ => None,
        }
    }

    /// Resolve engine mode from `GATO_VT_BACKEND` first, then an optional
    /// configured value, defaulting to [`VtEngineMode::Auto`].
    pub fn from_env_or_str(configured: Option<&str>) -> Self {
        if let Ok(env_val) = std::env::var("GATO_VT_BACKEND") {
            if let Some(parsed) = Self::parse_str(&env_val) {
                return parsed;
            }
        }
        if let Some(cfg) = configured {
            if let Some(parsed) = Self::parse_str(cfg) {
                return parsed;
            }
        }
        Self::Auto
    }

    /// Canonical lowercase name of this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ghostty => "ghostty",
            Self::Vt100 => "vt100",
        }
    }
}

impl std::fmt::Display for VtEngineMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cursor coordinates (0-indexed) and visibility state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtCursor {
    /// 0-indexed cursor row within the active viewport.
    pub row: u16,
    /// 0-indexed cursor column within the active viewport.
    pub col: u16,
    /// Whether the cursor is currently visible (DECTCEM).
    pub visible: bool,
}

/// Active terminal/DEC private modes tracked by the VT engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtModes {
    /// Alternate screen buffer active (DECSET 47/1047/1049).
    pub alternate_screen: bool,
    /// Application cursor keys mode active (DECCKM, DECSET 1).
    pub application_cursor: bool,
    /// Bracketed paste mode active (DECSET 2004).
    pub bracketed_paste: bool,
    /// Any mouse tracking mode enabled (DECSET 1000/1002/1003).
    pub mouse_any: bool,
    /// SGR extended mouse coordinates enabled (DECSET 1006).
    pub mouse_sgr: bool,
    /// Synchronized output frame currently open (DECSET 2026).
    pub synchronized_update: bool,
    /// Cursor visibility (DECTCEM, DECSET 25).
    pub cursor_visible: bool,
}

/// Side effects produced while processing a chunk of raw PTY output bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VtEffects {
    /// Bytes the VT engine needs written back to the PTY master fd (e.g.
    /// DSR cursor-position reports, DA1/DA2 responses, OSC 10/11 replies).
    pub write_pty: Vec<Vec<u8>>,
    /// Decoded UTF-8 payload from the most recent OSC 52 clipboard write.
    pub clipboard: Option<String>,
    /// New window/pane title when changed by OSC 0 or OSC 2.
    pub title: Option<String>,
    /// `true` when an audible bell (`0x07`) occurred outside an OSC terminator.
    pub bell: bool,
}

/// Abstract virtual terminal emulation engine owned by each mux pane.
pub trait VtBackend: Send {
    /// Feed raw PTY output bytes into the VT parser and return any side effects.
    fn process(&mut self, bytes: &[u8]) -> VtEffects;

    /// Resize the virtual screen grid to `(cols, rows)`.
    fn resize(&mut self, cols: u16, rows: u16);

    /// Current viewport dimensions as `(cols, rows)`.
    fn size(&self) -> (u16, u16);

    /// Current cursor position and visibility.
    fn cursor(&self) -> VtCursor;

    /// Current DEC/ANSI mode flags.
    fn modes(&self) -> VtModes;

    /// Current pane title (from OSC 0/2).
    fn title(&self) -> String;

    /// Number of lines currently stored in scrollback history.
    fn history_size(&mut self) -> usize;

    /// Render scrollback + visible rows as newline-joined ANSI SGR strings.
    ///
    /// Returns `(ansi_text, total_lines)` where `total_lines = history_size + rows`.
    /// When `max_lines` is `Some(n)`, includes at least the visible viewport
    /// (`rows` lines) and caps scrollback so at most `n.max(rows)` trailing
    /// lines are returned (matching `tmux capture-pane` and `VtChannel` semantics
    /// so cursor row coordinates always stay valid).
    fn render_ansi_rows(&mut self, max_lines: Option<usize>) -> (String, usize);

    /// Render scrollback + visible rows as plain UTF-8 text (no SGR escapes).
    ///
    /// When `max_lines` is `Some(n)`, includes at least the visible viewport
    /// (`rows` lines) and caps scrollback so at most `n.max(rows)` trailing
    /// lines are returned.
    fn render_plain(&mut self, max_lines: Option<usize>) -> String;

    /// Serialize a self-contained VT escape stream that reproduces the current
    /// screen contents, SGR styling, active DEC modes, title, and cursor on a
    /// freshly attached host terminal.
    fn rehydrate_vt(&mut self) -> Vec<u8>;

    /// Static identifier for the active implementation (`"libghostty-vt"` or `"vt100"`).
    fn backend_name(&self) -> &'static str;
}

/// Instantiate a [`VtBackend`] according to the requested [`VtEngineMode`].
///
/// In [`VtEngineMode::Auto`] and [`VtEngineMode::Ghostty`], attempts to load
/// `libghostty-vt` dynamically via [`ghostty_vt::try_create_ghostty_backend`]
/// and falls back cleanly to [`Vt100Backend`] if unavailable.
pub fn create_vt_backend(
    cols: u16,
    rows: u16,
    scrollback_lines: usize,
    mode: VtEngineMode,
) -> Box<dyn VtBackend> {
    match mode {
        VtEngineMode::Vt100 => Box::new(Vt100Backend::new(cols, rows, scrollback_lines)),
        VtEngineMode::Auto => {
            if let Some(backend) =
                ghostty_vt::try_create_ghostty_backend(cols, rows, scrollback_lines)
            {
                return backend;
            }
            tracing::debug!("libghostty-vt not available locally; using built-in vt100 backend");
            Box::new(Vt100Backend::new(cols, rows, scrollback_lines))
        }
        VtEngineMode::Ghostty => {
            if let Some(backend) =
                ghostty_vt::try_create_ghostty_backend(cols, rows, scrollback_lines)
            {
                return backend;
            }
            tracing::warn!(
                "vt_engine=ghostty requested, but libghostty-vt could not be loaded; falling back to vt100"
            );
            Box::new(Vt100Backend::new(cols, rows, scrollback_lines))
        }
    }
}

/// Return the name of the backend that [`create_vt_backend`] would select for
/// `mode` on this machine right now.
pub fn active_vt_backend_name(mode: VtEngineMode) -> &'static str {
    match mode {
        VtEngineMode::Vt100 => "vt100",
        VtEngineMode::Auto | VtEngineMode::Ghostty => {
            if ghostty_vt::probe_ghostty_vt_library().is_some() {
                "libghostty-vt"
            } else {
                "vt100"
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Shared streaming scanners (OSC 52 clipboard & DEC 2026 synchronized update)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Osc52State {
    Idle,
    Esc,
    OscStart,
    Five,
    Two,
    Params,
    Payload,
    PayloadEsc,
}

/// Incremental byte-by-byte extractor for OSC 52 clipboard writes
/// (`ESC ] 52 ; <targets> ; <base64> (BEL | ST)`).
///
/// Works across arbitrary PTY chunk boundaries and supports payloads up to
/// 2 MiB (far larger than `vte`'s internal 1 KiB OSC buffer). Queries (`?`)
/// and empty writes are ignored so they never clear the host clipboard.
pub(crate) struct Osc52Scanner {
    state: Osc52State,
    params_len: usize,
    payload: Vec<u8>,
}

impl Default for Osc52Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc52Scanner {
    pub(crate) fn new() -> Self {
        Self {
            state: Osc52State::Idle,
            params_len: 0,
            payload: Vec::new(),
        }
    }

    pub(crate) fn feed(&mut self, chunk: &[u8]) -> Option<String> {
        use Osc52State::*;
        if self.state == Idle && !chunk.contains(&0x1b) {
            return None;
        }
        let mut found = None;
        for &b in chunk {
            self.state = match (self.state, b) {
                (Idle, 0x1b) => Esc,
                (Idle, _) => Idle,
                (Esc, b']') => OscStart,
                (OscStart, b'5') => Five,
                (Five, b'2') => Two,
                (Two, b';') => {
                    self.params_len = 0;
                    Params
                }
                (Params, b';') => {
                    self.payload.clear();
                    Payload
                }
                (Params, 0x07) => Idle,
                (Params, 0x1b) => Esc,
                (Params, _) => {
                    self.params_len += 1;
                    if self.params_len > 16 {
                        Idle
                    } else {
                        Params
                    }
                }
                (Payload, 0x07) => {
                    if let Some(text) = self.complete() {
                        found = Some(text);
                    }
                    Idle
                }
                (Payload, 0x1b) => PayloadEsc,
                (Payload, c) if is_osc52_payload_byte(c) => {
                    if self.payload.len() >= OSC52_MAX_PAYLOAD {
                        self.payload.clear();
                        Idle
                    } else {
                        self.payload.push(c);
                        Payload
                    }
                }
                (Payload, _) => {
                    self.payload.clear();
                    Idle
                }
                (PayloadEsc, b'\\') => {
                    if let Some(text) = self.complete() {
                        found = Some(text);
                    }
                    Idle
                }
                (PayloadEsc, 0x1b) => PayloadEsc,
                (PayloadEsc, _) => {
                    self.payload.clear();
                    Idle
                }
                (Esc | OscStart | Five | Two, 0x1b) => Esc,
                (Esc | OscStart | Five | Two, _) => Idle,
            };
        }
        found
    }

    fn complete(&mut self) -> Option<String> {
        let payload = std::mem::take(&mut self.payload);
        if payload.is_empty() || payload.contains(&b'?') {
            return None;
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&payload)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&payload))
            .ok()?;
        if decoded.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&decoded).into_owned())
    }
}

fn is_osc52_payload_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'?')
}

const SYNC_UPDATE_PREFIX: &[u8] = b"\x1b[?2026";

/// Streaming recognizer for DEC synchronized-update markers
/// (`CSI ? 2026 h` / `CSI ? 2026 l`), carrying prefix state across chunk splits.
#[derive(Debug, Default)]
pub(crate) struct SyncUpdateScanner {
    prefix_len: usize,
    active: bool,
}

impl SyncUpdateScanner {
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        if self.prefix_len == 0 && !bytes.contains(&0x1b) {
            return;
        }
        for &byte in bytes {
            if self.prefix_len < SYNC_UPDATE_PREFIX.len() {
                if byte == SYNC_UPDATE_PREFIX[self.prefix_len] {
                    self.prefix_len += 1;
                } else {
                    self.prefix_len = usize::from(byte == SYNC_UPDATE_PREFIX[0]);
                }
                continue;
            }
            self.prefix_len = 0;
            match byte {
                b'h' => self.active = true,
                b'l' => self.active = false,
                _ => {
                    self.prefix_len = usize::from(byte == SYNC_UPDATE_PREFIX[0]);
                }
            }
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }
}

// ---------------------------------------------------------------------------
// Vt100Backend
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Vt100Callbacks {
    title: String,
    synchronized_update: bool,
    pending: VtEffects,
}

impl Vt100Callbacks {
    fn take_effects(&mut self) -> VtEffects {
        std::mem::take(&mut self.pending)
    }
}

impl vt100::Callbacks for Vt100Callbacks {
    fn audible_bell(&mut self, _screen: &mut vt100::Screen) {
        self.pending.bell = true;
    }

    fn set_window_title(&mut self, _screen: &mut vt100::Screen, title: &[u8]) {
        let decoded = String::from_utf8_lossy(title).into_owned();
        if self.title != decoded {
            self.title = decoded.clone();
            self.pending.title = Some(decoded);
        }
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        match (i1, i2, c) {
            // DSR (Device Status Report):
            //   CSI 5 n -> terminal OK (`ESC [ 0 n`)
            //   CSI 6 n -> Cursor Position Report (`ESC [ row ; col R`, 1-based)
            (None, None, 'n') => {
                let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                match first {
                    5 => self.pending.write_pty.push(b"\x1b[0n".to_vec()),
                    6 => {
                        let (row, col) = screen.cursor_position();
                        let reply =
                            format!("\x1b[{};{}R", row.saturating_add(1), col.saturating_add(1));
                        self.pending.write_pty.push(reply.into_bytes());
                    }
                    _ => {}
                }
            }
            // DA1 (Primary Device Attributes): CSI c or CSI 0 c
            // Report VT220 + ANSI color support.
            (None, None, 'c') => {
                let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                if first == 0 {
                    self.pending.write_pty.push(b"\x1b[?62;22c".to_vec());
                }
            }
            // DA2 (Secondary Device Attributes): CSI > c or CSI > 0 c
            (Some(b'>'), None, 'c') => {
                let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                if first == 0 {
                    self.pending.write_pty.push(b"\x1b[>1;10;0c".to_vec());
                }
            }
            // DECSET/DECRST 2026 (Synchronized Output)
            (Some(b'?'), None, 'h') => {
                for p in params {
                    if p.first().copied() == Some(2026) {
                        self.synchronized_update = true;
                    }
                }
            }
            (Some(b'?'), None, 'l') => {
                for p in params {
                    if p.first().copied() == Some(2026) {
                        self.synchronized_update = false;
                    }
                }
            }
            // XTWINOPS 18 t: report text area size in characters
            (None, None, 't') => {
                if params.first().and_then(|p| p.first()).copied() == Some(18) {
                    let (rows, cols) = screen.size();
                    let reply = format!("\x1b[8;{rows};{cols}t");
                    self.pending.write_pty.push(reply.into_bytes());
                }
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _screen: &mut vt100::Screen, params: &[&[u8]]) {
        // Respond to foreground/background color queries (OSC 10/11 `?`) so
        // modern TUIs (Bubbletea/lipgloss/Ink/Claude) do not stall waiting for
        // a query timeout when no client is attached.
        match params {
            [b"10", b"?"] => {
                self.pending
                    .write_pty
                    .push(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\".to_vec());
            }
            [b"11", b"?"] => {
                self.pending
                    .write_pty
                    .push(b"\x1b]11;rgb:0000/0000/0000\x1b\\".to_vec());
            }
            _ => {}
        }
    }
}

/// Built-in pure-Rust virtual terminal backend powered by `vt100`.
pub struct Vt100Backend {
    parser: vt100::Parser<Vt100Callbacks>,
    cols: u16,
    rows: u16,
    osc52: Osc52Scanner,
    sync_update: SyncUpdateScanner,
}

impl Vt100Backend {
    /// Create a new `vt100`-backed terminal with the given geometry and
    /// scrollback line capacity.
    pub fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        // vt100 0.16 panics on line wrap inside a 1-row grid; keep at least 2
        // rows internally while tracking the caller's logical `rows`.
        let parser_rows = rows.max(2);
        let parser = vt100::Parser::new_with_callbacks(
            parser_rows,
            cols,
            scrollback_lines,
            Vt100Callbacks::default(),
        );
        Self {
            parser,
            cols,
            rows,
            osc52: Osc52Scanner::new(),
            sync_update: SyncUpdateScanner::default(),
        }
    }
}

impl VtBackend for Vt100Backend {
    fn process(&mut self, bytes: &[u8]) -> VtEffects {
        if bytes.is_empty() {
            return VtEffects::default();
        }
        let clipboard = self.osc52.feed(bytes);
        self.sync_update.feed(bytes);

        self.parser.process(bytes);
        let mut effects = self.parser.callbacks_mut().take_effects();
        if clipboard.is_some() {
            effects.clipboard = clipboard;
        }
        effects
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.parser.screen_mut().set_size(rows.max(2), cols);
    }

    fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    fn cursor(&self) -> VtCursor {
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        VtCursor {
            row: row.min(self.rows.saturating_sub(1)),
            col: col.min(self.cols.saturating_sub(1)),
            visible: !screen.hide_cursor(),
        }
    }

    fn modes(&self) -> VtModes {
        let screen = self.parser.screen();
        let cb = self.parser.callbacks();
        VtModes {
            alternate_screen: screen.alternate_screen(),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            mouse_any: screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
            mouse_sgr: screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Sgr,
            synchronized_update: self.sync_update.is_active() || cb.synchronized_update,
            cursor_visible: !screen.hide_cursor(),
        }
    }

    fn title(&self) -> String {
        self.parser.callbacks().title.clone()
    }

    fn history_size(&mut self) -> usize {
        let saved = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(usize::MAX >> 4);
        let total_sb = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(saved);
        total_sb
    }

    fn render_ansi_rows(&mut self, max_lines: Option<usize>) -> (String, usize) {
        render_grid_rows(&mut self.parser, self.cols, self.rows, max_lines, true)
    }

    fn render_plain(&mut self, max_lines: Option<usize>) -> String {
        render_grid_rows(&mut self.parser, self.cols, self.rows, max_lines, false).0
    }

    fn rehydrate_vt(&mut self) -> Vec<u8> {
        let h = self.rows as usize;
        let cols = self.cols;

        let saved = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(usize::MAX >> 4);
        let total_sb = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(0);

        let alt_screen = self.parser.screen().alternate_screen();
        let app_cursor = self.parser.screen().application_cursor();
        let bracketed_paste = self.parser.screen().bracketed_paste();
        let mouse_mode = self.parser.screen().mouse_protocol_mode();
        let mouse_enc = self.parser.screen().mouse_protocol_encoding();
        let cursor_visible = !self.parser.screen().hide_cursor();
        let (cur_row, cur_col) = self.parser.screen().cursor_position();
        let cur_row = cur_row.min(self.rows.saturating_sub(1));
        let cur_col = cur_col.min(self.cols.saturating_sub(1));
        let title = self.parser.callbacks().title.clone();

        let sb_keep = if alt_screen {
            0
        } else {
            total_sb.min(REHYDRATE_MAX_SCROLLBACK)
        };
        let mut out = String::with_capacity((sb_keep + h) * usize::from(cols) + 256);

        // Reset SGR and hide cursor during repaint to eliminate flicker.
        out.push_str("\x1b[0m\x1b[?25l");

        if alt_screen {
            out.push_str("\x1b[?1049h\x1b[2J\x1b[H");
            let screen = self.parser.screen();
            for row in 0..self.rows {
                let _ = write!(out, "\x1b[{};1H", row + 1);
                append_row_ansi(&mut out, screen, row, cols);
                out.push_str("\x1b[0m\x1b[K");
            }
        } else if sb_keep > 0 {
            // Replay up to REHYDRATE_MAX_SCROLLBACK lines of history followed by
            // the live viewport directly into `out` (zero per-row String allocs).
            out.push_str("\x1b[?1049l\x1b[2J\x1b[H");
            let parser_h = usize::from(self.parser.screen().size().0.max(1));
            let mut next_abs = total_sb - sb_keep;
            let mut first = true;
            while next_abs < total_sb {
                let real = total_sb - next_abs;
                self.parser.screen_mut().set_scrollback(real);
                let count = parser_h.min(real);
                let screen = self.parser.screen();
                for r in 0..count {
                    if !first {
                        out.push_str("\x1b[0m\r\n");
                    }
                    first = false;
                    append_row_ansi(&mut out, screen, r as u16, cols);
                    out.push_str("\x1b[0m\x1b[K");
                }
                next_abs += count;
            }
            self.parser.screen_mut().set_scrollback(0);
            let screen = self.parser.screen();
            for row in 0..self.rows {
                if !first {
                    out.push_str("\x1b[0m\r\n");
                }
                first = false;
                append_row_ansi(&mut out, screen, row, cols);
                out.push_str("\x1b[0m\x1b[K");
            }
        } else {
            out.push_str("\x1b[?1049l\x1b[2J\x1b[H");
            let screen = self.parser.screen();
            for row in 0..self.rows {
                let _ = write!(out, "\x1b[{};1H", row + 1);
                append_row_ansi(&mut out, screen, row, cols);
                out.push_str("\x1b[0m\x1b[K");
            }
        }

        self.parser.screen_mut().set_scrollback(saved);

        // Restore DEC modes so attached input/mouse/paste works immediately.
        out.push_str(if app_cursor { "\x1b[?1h" } else { "\x1b[?1l" });
        out.push_str(if bracketed_paste {
            "\x1b[?2004h"
        } else {
            "\x1b[?2004l"
        });
        out.push_str("\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l");
        match mouse_mode {
            vt100::MouseProtocolMode::None => {}
            vt100::MouseProtocolMode::Press | vt100::MouseProtocolMode::PressRelease => {
                out.push_str("\x1b[?1000h");
            }
            vt100::MouseProtocolMode::ButtonMotion => {
                out.push_str("\x1b[?1002h");
            }
            vt100::MouseProtocolMode::AnyMotion => {
                out.push_str("\x1b[?1003h");
            }
        }
        if mouse_enc == vt100::MouseProtocolEncoding::Sgr {
            out.push_str("\x1b[?1006h");
        }

        if !title.is_empty() {
            // Strip any stray control characters so the OSC sequence cannot break out.
            let clean: String = title.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                let _ = write!(out, "\x1b]0;{clean}\x07");
            }
        }

        // Reset SGR, place cursor, and restore cursor visibility.
        let _ = write!(out, "\x1b[0m\x1b[{};{}H", cur_row + 1, cur_col + 1);
        out.push_str(if cursor_visible {
            "\x1b[?25h"
        } else {
            "\x1b[?25l"
        });

        out.into_bytes()
    }

    fn backend_name(&self) -> &'static str {
        "vt100"
    }
}

// ---------------------------------------------------------------------------
// Cell & grid serialization helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
struct CellStyle {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    fg: vt100::Color,
    bg: vt100::Color,
}

impl CellStyle {
    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
        }
    }

    fn has_style(self) -> bool {
        self.bold
            || self.dim
            || self.italic
            || self.underline
            || self.inverse
            || !matches!(self.fg, vt100::Color::Default)
            || !matches!(self.bg, vt100::Color::Default)
    }
}

fn write_color_params(out: &mut String, wrote_any: &mut bool, color: vt100::Color, bg: bool) {
    let sep = |out: &mut String, wrote_any: &mut bool| {
        if *wrote_any {
            out.push(';');
        } else {
            *wrote_any = true;
        }
    };
    match color {
        vt100::Color::Default => {}
        vt100::Color::Idx(n) if n < 8 => {
            sep(out, wrote_any);
            let _ = write!(out, "{}", u16::from(n) + if bg { 40 } else { 30 });
        }
        vt100::Color::Idx(n) if n < 16 => {
            sep(out, wrote_any);
            let _ = write!(out, "{}", u16::from(n - 8) + if bg { 100 } else { 90 });
        }
        vt100::Color::Idx(n) => {
            sep(out, wrote_any);
            let _ = write!(out, "{};5;{}", if bg { 48 } else { 38 }, n);
        }
        vt100::Color::Rgb(r, g, b) => {
            sep(out, wrote_any);
            let _ = write!(out, "{};2;{};{};{}", if bg { 48 } else { 38 }, r, g, b);
        }
    }
}

fn write_cell_sgr(out: &mut String, style: CellStyle) {
    if !style.has_style() {
        return;
    }
    out.push_str("\x1b[");
    let mut wrote_any = false;
    let mut push_code = |code: &str| {
        if wrote_any {
            out.push(';');
        } else {
            wrote_any = true;
        }
        out.push_str(code);
    };
    if style.bold {
        push_code("1");
    }
    if style.dim {
        push_code("2");
    }
    if style.italic {
        push_code("3");
    }
    if style.underline {
        push_code("4");
    }
    if style.inverse {
        push_code("7");
    }
    write_color_params(out, &mut wrote_any, style.fg, false);
    write_color_params(out, &mut wrote_any, style.bg, true);
    out.push('m');
}

fn row_last_col(screen: &vt100::Screen, row: u16, cols: u16, include_styled_blanks: bool) -> u16 {
    for col in (0..cols).rev() {
        if let Some(cell) = screen.cell(row, col) {
            if cell.is_wide_continuation() {
                continue;
            }
            let has_content = cell.has_contents()
                || (include_styled_blanks && CellStyle::from_cell(cell).has_style());
            if has_content {
                let width = if cell.is_wide() { 2 } else { 1 };
                return col.saturating_add(width).min(cols);
            }
        }
    }
    0
}

fn append_row_ansi(out: &mut String, screen: &vt100::Screen, row: u16, cols: u16) {
    let last = row_last_col(screen, row, cols, true);
    let mut cur_style: Option<CellStyle> = None;
    let mut col = 0u16;
    while col < last {
        let Some(cell) = screen.cell(row, col) else {
            out.push(' ');
            col += 1;
            continue;
        };
        if cell.is_wide_continuation() {
            col += 1;
            continue;
        }
        let style = CellStyle::from_cell(cell);
        if cur_style != Some(style) {
            if cur_style.is_some() {
                out.push_str("\x1b[0m");
            }
            write_cell_sgr(out, style);
            cur_style = Some(style);
        }
        if cell.has_contents() {
            out.push_str(cell.contents());
        } else {
            out.push(' ');
        }
        col += if cell.is_wide() { 2 } else { 1 };
    }
    if cur_style.is_some_and(CellStyle::has_style) {
        out.push_str("\x1b[0m");
    }
}

fn append_row_plain(out: &mut String, screen: &vt100::Screen, row: u16, cols: u16) {
    let start_len = out.len();
    let last = row_last_col(screen, row, cols, false);
    let mut col = 0u16;
    while col < last {
        let Some(cell) = screen.cell(row, col) else {
            out.push(' ');
            col += 1;
            continue;
        };
        if cell.is_wide_continuation() {
            col += 1;
            continue;
        }
        if cell.has_contents() {
            out.push_str(cell.contents());
        } else {
            out.push(' ');
        }
        col += if cell.is_wide() { 2 } else { 1 };
    }
    let trimmed_len = start_len + out[start_len..].trim_end().len();
    out.truncate(trimmed_len);
}

/// Stitch scrollback + live visible rows in chronological order (oldest first)
/// directly into a single pre-sized buffer with zero per-row heap allocations.
fn render_grid_rows(
    parser: &mut vt100::Parser<Vt100Callbacks>,
    cols: u16,
    rows: u16,
    max_lines: Option<usize>,
    ansi: bool,
) -> (String, usize) {
    let h = usize::from(rows.max(1));
    let saved = parser.screen().scrollback();

    parser.screen_mut().set_scrollback(usize::MAX >> 4);
    let total_sb = parser.screen().scrollback();
    let total = total_sb + h;

    let want = match max_lines {
        Some(n) => n.clamp(h.min(total), total),
        None => total,
    };
    let target_low = total - want;
    let parser_h = usize::from(parser.screen().size().0.max(1));

    let est_per_row = usize::from(cols.min(120)) + if ansi { 16 } else { 1 };
    let mut out = String::with_capacity(want.saturating_mul(est_per_row).min(2 * 1024 * 1024));
    let mut first = true;

    let mut next_abs = target_low;
    while next_abs < total_sb {
        let real = total_sb - next_abs;
        parser.screen_mut().set_scrollback(real);
        let count = parser_h.min(real);
        let screen = parser.screen();
        for r in 0..count {
            if !first {
                out.push('\n');
            }
            first = false;
            if ansi {
                append_row_ansi(&mut out, screen, r as u16, cols);
            } else {
                append_row_plain(&mut out, screen, r as u16, cols);
            }
        }
        next_abs += count;
    }

    parser.screen_mut().set_scrollback(0);
    let screen = parser.screen();
    let live_start = next_abs.saturating_sub(total_sb);
    for r in live_start..h {
        if !first {
            out.push('\n');
        }
        first = false;
        if ansi {
            append_row_ansi(&mut out, screen, r as u16, cols);
        } else {
            append_row_plain(&mut out, screen, r as u16, cols);
        }
    }

    parser.screen_mut().set_scrollback(saved);
    (out, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_mode_parsing() {
        assert_eq!(VtEngineMode::parse_str("auto"), Some(VtEngineMode::Auto));
        assert_eq!(VtEngineMode::parse_str("AUTO"), Some(VtEngineMode::Auto));
        assert_eq!(
            VtEngineMode::parse_str("ghostty"),
            Some(VtEngineMode::Ghostty)
        );
        assert_eq!(
            VtEngineMode::parse_str("libghostty-vt"),
            Some(VtEngineMode::Ghostty)
        );
        assert_eq!(VtEngineMode::parse_str("vt100"), Some(VtEngineMode::Vt100));
        assert_eq!(VtEngineMode::parse_str("unknown"), None);
    }

    #[test]
    fn vt100_basic_text_colors_and_cursor() {
        let mut vt = Vt100Backend::new(40, 10, 100);
        assert_eq!(vt.backend_name(), "vt100");
        assert_eq!(vt.size(), (40, 10));

        vt.process(b"Hello, \x1b[1;32mworld\x1b[0m!\r\nSecond line");

        let plain = vt.render_plain(Some(2));
        assert!(plain.contains("Hello, world!"), "plain was: {plain:?}");
        assert!(plain.contains("Second line"), "plain was: {plain:?}");

        let (ansi, total) = vt.render_ansi_rows(None);
        assert_eq!(total, 10);
        assert!(
            ansi.contains("\x1b[1;32mworld\x1b[0m"),
            "ansi was: {ansi:?}"
        );

        let cur = vt.cursor();
        assert_eq!(cur.row, 1);
        assert_eq!(cur.col, 11);
        assert!(cur.visible);
    }

    #[test]
    fn vt100_tracks_modes_title_bell_and_sync_update() {
        let mut vt = Vt100Backend::new(80, 24, 100);

        let e1 = vt.process(b"\x1b]0;my-agent\x07");
        assert_eq!(e1.title.as_deref(), Some("my-agent"));
        assert!(!e1.bell, "OSC BEL terminator must not trigger audible bell");
        assert_eq!(vt.title(), "my-agent");

        let e2 = vt.process(b"\x07");
        assert!(e2.bell);

        vt.process(b"\x1b[?1049h\x1b[?1h\x1b[?2004h\x1b[?1003h\x1b[?1006h\x1b[?25l");
        let m = vt.modes();
        assert!(m.alternate_screen);
        assert!(m.application_cursor);
        assert!(m.bracketed_paste);
        assert!(m.mouse_any);
        assert!(m.mouse_sgr);
        assert!(!m.cursor_visible);
        assert!(!vt.cursor().visible);

        // DEC 2026 split across chunk boundaries
        vt.process(b"\x1b[?20");
        assert!(!vt.modes().synchronized_update);
        vt.process(b"26h");
        assert!(vt.modes().synchronized_update);
        vt.process(b"\x1b[?2026l");
        assert!(!vt.modes().synchronized_update);
    }

    #[test]
    fn vt100_osc52_split_chunks_and_ignores_query() {
        let mut vt = Vt100Backend::new(80, 24, 100);
        let payload = base64::engine::general_purpose::STANDARD.encode("copied text!");
        let seq = format!("\x1b]52;c;{payload}\x1b\\");
        let mid = seq.len() / 2;

        let e1 = vt.process(&seq.as_bytes()[..mid]);
        assert_eq!(e1.clipboard, None);
        let e2 = vt.process(&seq.as_bytes()[mid..]);
        assert_eq!(e2.clipboard.as_deref(), Some("copied text!"));

        // Query `?` and empty writes must be ignored
        let q = vt.process(b"\x1b]52;c;?\x07");
        assert_eq!(q.clipboard, None);
        let empty = vt.process(b"\x1b]52;c;\x07");
        assert_eq!(empty.clipboard, None);
    }

    #[test]
    fn vt100_query_replies_dsr_da_and_osc11() {
        let mut vt = Vt100Backend::new(80, 24, 100);
        // Move cursor to 1-based (5, 12) then ask DSR 6n
        let e = vt.process(b"\x1b[5;12H\x1b[6n\x1b[5n\x1b[c\x1b[>c\x1b]11;?\x07");
        assert!(
            e.write_pty.contains(&b"\x1b[5;12R".to_vec()),
            "{:?}",
            e.write_pty
        );
        assert!(e.write_pty.contains(&b"\x1b[0n".to_vec()));
        assert!(e.write_pty.contains(&b"\x1b[?62;22c".to_vec()));
        assert!(e.write_pty.contains(&b"\x1b[>1;10;0c".to_vec()));
        assert!(e.write_pty.iter().any(|r| r.starts_with(b"\x1b]11;rgb:")));
    }

    #[test]
    fn vt100_scrollback_and_max_lines() {
        let mut vt = Vt100Backend::new(40, 4, 50);
        for i in 1..=10 {
            vt.process(format!("line-{i}\r\n").as_bytes());
        }
        assert!(vt.history_size() >= 6, "history_size={}", vt.history_size());

        let (all, total) = vt.render_ansi_rows(None);
        assert_eq!(total, vt.history_size() + 4);
        assert!(all.contains("line-1"));
        assert!(all.contains("line-10"));

        let tail = vt.render_plain(Some(3));
        assert!(tail.contains("line-10"), "tail={tail:?}");
        assert!(!tail.contains("line-1\n"), "tail={tail:?}");

        // Requesting 6 lines on a 4-row screen returns 2 scrollback + 4 visible rows.
        let six = vt.render_plain(Some(6));
        assert_eq!(six.split('\n').count(), 6, "six={six:?}");
        assert!(six.contains("line-10"), "six={six:?}");
        assert!(!six.contains("line-1\n"), "six={six:?}");
    }

    #[test]
    fn vt100_one_row_wrap_does_not_panic() {
        let mut vt = Vt100Backend::new(10, 1, 10);
        vt.process(b"0123456789abcdefghij");
        assert_eq!(vt.size(), (10, 1));
        let _ = vt.render_plain(None);
        let _ = vt.render_ansi_rows(None);
        let _ = vt.rehydrate_vt();
    }

    #[test]
    fn vt100_rehydrate_roundtrips_into_fresh_terminal() {
        let mut src = Vt100Backend::new(40, 6, 50);
        src.process(
            b"\x1b]0;build-pane\x07\x1b[1;36mSTATUS:\x1b[0m OK\r\nRow 2\x1b[?2004h\x1b[?1h",
        );
        let snapshot = src.rehydrate_vt();

        let mut dst = Vt100Backend::new(40, 6, 50);
        dst.process(&snapshot);

        assert_eq!(dst.cursor(), src.cursor());
        assert_eq!(dst.modes().bracketed_paste, true);
        assert_eq!(dst.modes().application_cursor, true);
        assert_eq!(dst.title(), "build-pane");
        assert!(dst.render_plain(None).contains("STATUS: OK"));
        assert!(dst.render_plain(None).contains("Row 2"));
    }

    #[test]
    fn factory_falls_back_cleanly() {
        let vt = create_vt_backend(80, 24, 200, VtEngineMode::Vt100);
        assert_eq!(vt.backend_name(), "vt100");
        let auto_vt = create_vt_backend(80, 24, 200, VtEngineMode::Auto);
        assert!(matches!(auto_vt.backend_name(), "vt100" | "libghostty-vt"));
    }
}
