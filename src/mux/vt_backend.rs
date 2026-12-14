//! Pluggable virtual terminal emulation backend for the native mux daemon.
//!
//! Defines the [`VtBackend`] trait, shared cursor/mode/effect types, the
//! always-available in-process [`Vt100Backend`] implementation (built on
//! `vt100`), and the [`create_vt_backend`] factory that selects
//! `libghostty-vt` dynamically when available and enabled.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::RwLock;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::mux::ghostty_vt;

/// Maximum base64 payload accepted for a single OSC 52 clipboard write.
/// Prevents unbounded memory growth on malformed streams.
const OSC52_MAX_PAYLOAD: usize = 2 * 1024 * 1024;

/// Maximum payload accepted by [`VtProtocolScanner`] for OSC 7501 / 133 / 7 / 9;4
/// or DCS `+q` (`XTGETTCAP`) sequences.
const PROTO_MAX_PAYLOAD: usize = 64 * 1024;

/// Maximum scrollback lines replayed during non-alt-screen fullscreen
/// rehydration so reconnect stays instantaneous even with large scrollback.
const REHYDRATE_MAX_SCROLLBACK: usize = 500;

/// Escape sequence that clears wedged TUI input/screen modes without killing
/// the underlying shell or agent process:
/// - disables mouse tracking (`?1000l`, `?1002l`, `?1003l`, `?1006l`)
/// - disables bracketed paste (`?2004l`)
/// - exits alternate screen buffer (`?1049l`)
/// - pops Kitty keyboard protocol (`>0u`)
pub const RESET_TERMINAL_SEQ: &str =
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[>0u";

/// Additional safe restore trailer applied alongside [`RESET_TERMINAL_SEQ`]
/// when resetting a wedged pane (disables focus events, DECCKM, DEC 2026 sync
/// update, shows cursor, and resets SGR).
const RESET_TERMINAL_RESTORE_EXTRA: &str = "\x1b[?1004l\x1b[?1l\x1b[?2026l\x1b[?25h\x1b[0m";

/// Default Kanagawa Wave foreground RGB (`#dcd7ba`, fujiWhite).
pub const KANAGAWA_WAVE_FG: (u8, u8, u8) = (0xdc, 0xd7, 0xba);
/// Default Kanagawa Wave background RGB (`#1f1f28`, sumiInk1).
pub const KANAGAWA_WAVE_BG: (u8, u8, u8) = (0x1f, 0x1f, 0x28);
/// Default Kanagawa Wave cursor RGB (`#c8c093`, oldWhite).
pub const KANAGAWA_WAVE_CURSOR: (u8, u8, u8) = (0xc8, 0xc0, 0x93);

/// Environment variable overriding the OSC 10 foreground color reply.
pub const GATO_VT_FG_ENV: &str = "GATO_VT_FG";
/// Environment variable overriding the OSC 11 background color reply.
pub const GATO_VT_BG_ENV: &str = "GATO_VT_BG";
/// Environment variable overriding the OSC 12 cursor color reply.
pub const GATO_VT_CURSOR_ENV: &str = "GATO_VT_CURSOR";

/// OSC 7501 capability probe reply advertising supported states and blocked kinds.
pub const OSC_7501_CAPABILITY_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

/// Theme RGB colors used when answering `OSC 10/11/12;?` terminal color queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtThemeColors {
    pub fg: (u8, u8, u8),
    pub bg: (u8, u8, u8),
    pub cursor: (u8, u8, u8),
}

impl Default for VtThemeColors {
    fn default() -> Self {
        Self {
            fg: KANAGAWA_WAVE_FG,
            bg: KANAGAWA_WAVE_BG,
            cursor: KANAGAWA_WAVE_CURSOR,
        }
    }
}

static CONFIGURED_THEME_COLORS: RwLock<Option<VtThemeColors>> = RwLock::new(None);

/// Configure the default theme RGB colors returned for `OSC 10/11/12;?` queries.
/// Environment variables (`GATO_VT_FG`, `GATO_VT_BG`, `GATO_VT_CURSOR`) still
/// take precedence when set.
pub fn set_configured_theme_colors(colors: VtThemeColors) {
    if let Ok(mut guard) = CONFIGURED_THEME_COLORS.write() {
        *guard = Some(colors);
    }
}

/// Clear any configured theme color override, reverting to Kanagawa Wave defaults.
pub fn clear_configured_theme_colors() {
    if let Ok(mut guard) = CONFIGURED_THEME_COLORS.write() {
        *guard = None;
    }
}

/// Parse an RGB color specification (`#rrggbb`, `rrggbb`, `#rgb`, `rgb:rrrr/gggg/bbbb`,
/// or `r,g,b`) into 8-bit `(r, g, b)` channels.
pub fn parse_rgb_color(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(rest) = s.strip_prefix("rgb:").or_else(|| s.strip_prefix("RGB:")) {
        let mut parts = rest.split('/');
        let r = parse_x11_hex_channel(parts.next()?)?;
        let g = parse_x11_hex_channel(parts.next()?)?;
        let b = parse_x11_hex_channel(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some((r, g, b));
    }

    if s.contains(',') {
        let mut parts = s.split(',');
        let r = parts.next()?.trim().parse::<u8>().ok()?;
        let g = parts.next()?.trim().parse::<u8>().ok()?;
        let b = parts.next()?.trim().parse::<u8>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        return Some((r, g, b));
    }

    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 0x11;
        let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 0x11;
        let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 0x11;
        return Some((r, g, b));
    }
    None
}

fn parse_x11_hex_channel(raw: &str) -> Option<u8> {
    if raw.is_empty() || raw.len() > 4 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u16::from_str_radix(raw, 16).ok()?;
    let scaled = match raw.len() {
        1 => (val as u8) * 0x11,
        2 => val as u8,
        3 => (val >> 4) as u8,
        4 => (val >> 8) as u8,
        _ => return None,
    };
    Some(scaled)
}

/// Resolve the active theme colors (`GATO_VT_{FG,BG,CURSOR}` env >
/// configured colors > Kanagawa Wave defaults).
pub fn active_theme_colors() -> VtThemeColors {
    let mut colors = CONFIGURED_THEME_COLORS
        .read()
        .ok()
        .and_then(|g| *g)
        .unwrap_or_default();

    if let Some(rgb) = env_rgb(GATO_VT_FG_ENV).or_else(|| env_rgb("GATO_THEME_FG")) {
        colors.fg = rgb;
    }
    if let Some(rgb) = env_rgb(GATO_VT_BG_ENV).or_else(|| env_rgb("GATO_THEME_BG")) {
        colors.bg = rgb;
    }
    if let Some(rgb) = env_rgb(GATO_VT_CURSOR_ENV).or_else(|| env_rgb("GATO_THEME_CURSOR")) {
        colors.cursor = rgb;
    }
    colors
}

fn env_rgb(key: &str) -> Option<(u8, u8, u8)> {
    std::env::var(key).ok().and_then(|v| parse_rgb_color(&v))
}

/// Format an XTerm 16-bit RGB OSC reply (`ESC ] <code> ; rgb:rrrr/gggg/bbbb ST`).
pub fn format_osc_color_reply(osc_code: u8, rgb: (u8, u8, u8)) -> Vec<u8> {
    let (r, g, b) = rgb;
    format!("\x1b]{osc_code};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\").into_bytes()
}

/// Return the raw byte slice for [`RESET_TERMINAL_SEQ`].
pub fn reset_terminal_bytes() -> &'static [u8] {
    RESET_TERMINAL_SEQ.as_bytes()
}

/// Reset wedged TUI modes on a [`VtBackend`] in place and return the full
/// reset byte stream suitable for writing to attached host terminals.
pub fn reset_wedged_terminal(vt: &mut dyn VtBackend) -> Vec<u8> {
    let mut seq = Vec::with_capacity(RESET_TERMINAL_SEQ.len() + RESET_TERMINAL_RESTORE_EXTRA.len());
    seq.extend_from_slice(RESET_TERMINAL_SEQ.as_bytes());
    seq.extend_from_slice(RESET_TERMINAL_RESTORE_EXTRA.as_bytes());
    let _ = vt.process(&seq);
    seq
}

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
    /// Any-event mouse motion tracking enabled (DECSET 1003).
    #[serde(default)]
    pub mouse_all: bool,
    /// SGR extended mouse coordinates enabled (DECSET 1006).
    pub mouse_sgr: bool,
    /// Synchronized output frame currently open (DECSET 2026).
    pub synchronized_update: bool,
    /// Cursor visibility (DECTCEM, DECSET 25).
    pub cursor_visible: bool,
}

/// Structured program status state reported via OSC 7501 (Program Status Protocol).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramStatusState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

/// Reason why a program reported [`ProgramStatusState::Blocked`] via OSC 7501.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramBlockedKind {
    Permission,
    Question,
    Auth,
}

/// Structured status update emitted by an application via OSC 7501.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatus {
    pub state: ProgramStatusState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<ProgramBlockedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

/// Shell prompt / command boundary event parsed from OSC 133 (`A`/`B`/`C`/`D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Osc133Event {
    /// `OSC 133;A` — prompt start.
    PromptStart,
    /// `OSC 133;B` — command input start (end of prompt).
    CommandStart,
    /// `OSC 133;C` — command execution start (output begins).
    CommandExecuted,
    /// `OSC 133;D[;exit_code]` — command finished with optional exit code.
    CommandFinished {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
}

/// Current shell prompt/command lifecycle phase tracked from OSC 133.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellPromptPhase {
    #[default]
    Unknown,
    Prompt,
    Input,
    Executing,
    Finished,
}

/// Progress indicator state reported via OSC 9;4 (ConEmu / Windows Terminal / Ghostty).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressState {
    Hidden,
    Normal,
    Error,
    Indeterminate,
    Paused,
}

/// Structured progress bar update parsed from OSC 9;4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalProgress {
    pub state: ProgressState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
}

/// Decision produced by [`CommandFinishArbiter`] when evaluating an `OSC 133;D`
/// command-finished marker against the pane's foreground process and screen mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandFinishDecision {
    /// Genuine outer-shell command completion.
    Accepted {
        exit_code: Option<i32>,
        /// `true` when stale active program status (`Working`/`Blocked`) should
        /// be retired because control returned to an interactive shell.
        retire_program_status: bool,
    },
    /// Suppressed because the pane is currently in alternate screen (a nested
    /// full-screen TUI emitted `133;D`).
    SuppressedAltScreen,
    /// Suppressed because a non-shell (or unverified while agent active)
    /// foreground process owns the PTY foreground process group.
    SuppressedNonShellForeground,
}

/// Check whether a process name corresponds to an interactive shell (stripping
/// any leading login-shell `-` or path prefix).
pub fn is_shell_process(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    let no_login = trimmed.strip_prefix('-').unwrap_or(trimmed);
    let base = Path::new(no_login)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(no_login);
    let base = base.strip_prefix('-').unwrap_or(base);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ash"
            | "ksh"
            | "mksh"
            | "tcsh"
            | "csh"
            | "nu"
            | "nushell"
            | "elvish"
            | "pwsh"
            | "xonsh"
    )
}

/// Arbitrates `OSC 133;D` command-finished markers against foreground-process
/// ownership and alternate-screen mode so nested TUIs / agents emitting their
/// own `133;D` never falsely retire active agent status.
pub struct CommandFinishArbiter;

impl CommandFinishArbiter {
    /// Decide whether an `OSC 133;D` marker should be honored as an outer-shell
    /// command finish or suppressed as nested-TUI noise.
    pub fn arbitrate(
        exit_code: Option<i32>,
        foreground_command: Option<&str>,
        alternate_screen: bool,
        active_program_status: Option<&ProgramStatus>,
    ) -> CommandFinishDecision {
        if alternate_screen {
            return CommandFinishDecision::SuppressedAltScreen;
        }
        let fg_clean = foreground_command.map(str::trim).filter(|s| !s.is_empty());
        let has_active_agent_status = active_program_status.is_some_and(|st| {
            matches!(
                st.state,
                ProgramStatusState::Working | ProgramStatusState::Blocked
            )
        });
        match fg_clean {
            Some(fg) if is_shell_process(fg) => CommandFinishDecision::Accepted {
                exit_code,
                retire_program_status: has_active_agent_status,
            },
            Some(_) => CommandFinishDecision::SuppressedNonShellForeground,
            None if has_active_agent_status => {
                // Fail-safe: do not retire active agent status if we could not
                // verify that an interactive shell regained the foreground.
                CommandFinishDecision::SuppressedNonShellForeground
            }
            None => CommandFinishDecision::Accepted {
                exit_code,
                retire_program_status: false,
            },
        }
    }
}

/// Side effects produced while processing a chunk of raw PTY output bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VtEffects {
    /// Bytes the VT engine needs written back to the PTY master fd (e.g.
    /// DSR cursor-position reports, DA1/DA2 responses, DECRPM, XTGETTCAP,
    /// OSC 10/11/12 theme RGB replies, OSC 7501 capability replies).
    pub write_pty: Vec<Vec<u8>>,
    /// Decoded UTF-8 payload from the most recent OSC 52 clipboard write.
    pub clipboard: Option<String>,
    /// New window/pane title when changed by OSC 0 or OSC 2.
    pub title: Option<String>,
    /// `true` when an audible bell (`0x07`) occurred outside an OSC terminator.
    pub bell: bool,
    /// Most recent structured program status update parsed from OSC 7501.
    pub program_status: Option<ProgramStatus>,
    /// Ordered shell integration markers parsed from OSC 133 (`A`/`B`/`C`/`D`).
    pub osc133: Vec<Osc133Event>,
    /// Most recent live working directory parsed from OSC 7 (`file://host/path`).
    pub cwd: Option<String>,
    /// Most recent progress bar update parsed from OSC 9;4.
    pub progress: Option<TerminalProgress>,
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
// Shared streaming scanner (OSC 52 clipboard)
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

// ---------------------------------------------------------------------------
// Shared streaming protocol scanner (DCS +q XTGETTCAP, OSC 7501/133/7/9;4)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ProtoScanEffects {
    write_pty: Vec<Vec<u8>>,
    program_status: Option<ProgramStatus>,
    osc133: Vec<Osc133Event>,
    cwd: Option<String>,
    progress: Option<TerminalProgress>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum ProtoScanState {
    #[default]
    Ground,
    Esc,
    /// Reading OSC command digits up to first `;` (e.g. `7501`, `133`, `7`, `9`).
    OscCmd,
    /// Collecting OSC payload for a tracked command (`7501`, `133`, `7`, `9`).
    OscPayload,
    /// Skipping an untracked OSC (e.g. `52`, `0`, `2`, `8`) without allocating.
    OscSkip,
    /// Saw `ESC` inside `OscCmd` / `OscPayload` waiting for `\` (ST).
    OscEsc,
    /// Saw `ESC` inside `OscSkip` waiting for `\` (ST).
    OscSkipEsc,
    /// Saw `ESC P` (DCS start); expecting `+` for XTGETTCAP.
    DcsPlus,
    /// Saw `ESC P +`; expecting `q` for XTGETTCAP.
    DcsQ,
    /// Collecting hex capability query bytes inside `DCS + q ... ST`.
    DcsCollect,
    /// Saw `ESC` inside `DcsCollect` waiting for `\` (ST).
    DcsEsc,
    /// Skipping a non-XTGETTCAP DCS string until ST.
    DcsSkip,
    /// Saw `ESC` inside `DcsSkip` waiting for `\` (ST).
    DcsSkipEsc,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TrackedOsc {
    Osc7,
    Osc9,
    Osc133,
    Osc7501,
}

/// Incremental byte-by-byte extractor for:
/// - `DCS + q <hex-cap>[;<hex-cap>...] ST` (`XTGETTCAP` terminfo probes)
/// - `OSC 7501` Program Status Protocol updates
/// - `OSC 133` (`A`/`B`/`C`/`D`) shell integration markers
/// - `OSC 7` live CWD (`file://host/path`)
/// - `OSC 9;4` ConEmu/Windows Terminal/Ghostty progress indicator
///
/// Handles arbitrary PTY chunk splits with zero allocations on plain text or
/// untracked OSCs (such as large OSC 52 clipboard payloads).
pub(crate) struct VtProtocolScanner {
    state: ProtoScanState,
    osc_cmd_buf: [u8; 8],
    osc_cmd_len: usize,
    tracked_osc: Option<TrackedOsc>,
    payload: Vec<u8>,
}

impl Default for VtProtocolScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl VtProtocolScanner {
    pub(crate) fn new() -> Self {
        Self {
            state: ProtoScanState::Ground,
            osc_cmd_buf: [0; 8],
            osc_cmd_len: 0,
            tracked_osc: None,
            payload: Vec::new(),
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> ProtoScanEffects {
        let mut out = ProtoScanEffects::default();
        if self.state == ProtoScanState::Ground && !chunk.contains(&0x1b) {
            return out;
        }
        for &b in chunk {
            self.step(b, &mut out);
        }
        out
    }

    fn start_esc_dispatch(&mut self, b: u8) {
        match b {
            b']' => {
                self.osc_cmd_len = 0;
                self.tracked_osc = None;
                self.payload.clear();
                self.state = ProtoScanState::OscCmd;
            }
            b'P' => {
                self.payload.clear();
                self.state = ProtoScanState::DcsPlus;
            }
            0x1b => {
                self.state = ProtoScanState::Esc;
            }
            _ => {
                self.state = ProtoScanState::Ground;
            }
        }
    }

    fn step(&mut self, b: u8, out: &mut ProtoScanEffects) {
        use ProtoScanState::*;
        match self.state {
            Ground => {
                if b == 0x1b {
                    self.state = Esc;
                }
            }
            Esc => {
                self.start_esc_dispatch(b);
            }
            OscCmd => match b {
                b'0'..=b'9' => {
                    if self.osc_cmd_len < self.osc_cmd_buf.len() {
                        self.osc_cmd_buf[self.osc_cmd_len] = b;
                        self.osc_cmd_len += 1;
                    } else {
                        self.state = OscSkip;
                    }
                }
                b';' => {
                    let cmd = &self.osc_cmd_buf[..self.osc_cmd_len];
                    self.tracked_osc = match cmd {
                        b"7" => Some(TrackedOsc::Osc7),
                        b"9" => Some(TrackedOsc::Osc9),
                        b"133" => Some(TrackedOsc::Osc133),
                        b"7501" => Some(TrackedOsc::Osc7501),
                        _ => None,
                    };
                    self.payload.clear();
                    self.state = if self.tracked_osc.is_some() {
                        OscPayload
                    } else {
                        OscSkip
                    };
                }
                0x07 | 0x18 | 0x1a => {
                    self.state = Ground;
                }
                0x1b => {
                    self.state = OscSkipEsc;
                }
                _ => {
                    self.state = OscSkip;
                }
            },
            OscPayload => match b {
                0x07 => {
                    self.complete_osc(out);
                    self.state = Ground;
                }
                0x18 | 0x1a => {
                    self.payload.clear();
                    self.tracked_osc = None;
                    self.state = Ground;
                }
                0x1b => {
                    self.state = OscEsc;
                }
                _ => {
                    if self.payload.len() < PROTO_MAX_PAYLOAD {
                        self.payload.push(b);
                    } else {
                        self.payload.clear();
                        self.tracked_osc = None;
                        self.state = OscSkip;
                    }
                }
            },
            OscEsc => match b {
                b'\\' => {
                    self.complete_osc(out);
                    self.state = Ground;
                }
                0x1b => {
                    // Stay waiting for ST or next ESC dispatch.
                }
                _ => {
                    self.payload.clear();
                    self.tracked_osc = None;
                    self.start_esc_dispatch(b);
                }
            },
            OscSkip => match b {
                0x07 | 0x18 | 0x1a => {
                    self.state = Ground;
                }
                0x1b => {
                    self.state = OscSkipEsc;
                }
                _ => {}
            },
            OscSkipEsc => match b {
                b'\\' => {
                    self.state = Ground;
                }
                0x1b => {}
                _ => {
                    self.start_esc_dispatch(b);
                }
            },
            DcsPlus => match b {
                b'+' => self.state = DcsQ,
                0x18 | 0x1a => self.state = Ground,
                0x1b => self.state = DcsSkipEsc,
                _ => self.state = DcsSkip,
            },
            DcsQ => match b {
                b'q' => {
                    self.payload.clear();
                    self.state = DcsCollect;
                }
                0x18 | 0x1a => self.state = Ground,
                0x1b => self.state = DcsSkipEsc,
                _ => self.state = DcsSkip,
            },
            DcsCollect => match b {
                0x18 | 0x1a => {
                    self.payload.clear();
                    self.state = Ground;
                }
                0x1b => {
                    self.state = DcsEsc;
                }
                _ => {
                    if self.payload.len() < PROTO_MAX_PAYLOAD {
                        self.payload.push(b);
                    } else {
                        self.payload.clear();
                        self.state = DcsSkip;
                    }
                }
            },
            DcsEsc => match b {
                b'\\' => {
                    self.complete_xtgettcap(out);
                    self.state = Ground;
                }
                0x1b => {}
                _ => {
                    self.payload.clear();
                    self.start_esc_dispatch(b);
                }
            },
            DcsSkip => match b {
                0x18 | 0x1a => self.state = Ground,
                0x1b => self.state = DcsSkipEsc,
                _ => {}
            },
            DcsSkipEsc => match b {
                b'\\' => self.state = Ground,
                0x1b => {}
                _ => self.start_esc_dispatch(b),
            },
        }
    }

    fn complete_osc(&mut self, out: &mut ProtoScanEffects) {
        let Some(kind) = self.tracked_osc.take() else {
            self.payload.clear();
            return;
        };
        let payload = std::mem::take(&mut self.payload);
        match kind {
            TrackedOsc::Osc7501 => {
                // `OSC 7501;?` capability probe is answered in `Vt100Callbacks::unhandled_osc`
                // so its reply preserves exact byte-stream ordering relative to a trailing DA1 (`CSI c`).
                if payload.as_slice() != b"?" {
                    if let Some(status) = parse_osc7501(&payload) {
                        out.program_status = Some(status);
                    }
                }
            }
            TrackedOsc::Osc133 => {
                if let Some(ev) = parse_osc133(&payload) {
                    out.osc133.push(ev);
                }
            }
            TrackedOsc::Osc7 => {
                if let Some(cwd) = parse_osc7_cwd(&payload) {
                    out.cwd = Some(cwd);
                }
            }
            TrackedOsc::Osc9 => {
                if let Some(prog) = parse_osc9_4_progress(&payload) {
                    out.progress = Some(prog);
                }
            }
        }
    }

    fn complete_xtgettcap(&mut self, out: &mut ProtoScanEffects) {
        let payload = std::mem::take(&mut self.payload);
        for reply in build_xtgettcap_replies(&payload) {
            out.write_pty.push(reply);
        }
    }
}

/// Encode bytes as lowercase ASCII hexadecimal for `XTGETTCAP` responses.
fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Decode an even-length ASCII hex string into raw bytes.
fn decode_hex_bytes(hex: &[u8]) -> Option<Vec<u8>> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Look up a terminfo capability name for `DCS + q` (`XTGETTCAP`) queries.
///
/// Returns:
/// - `Some(Some(val))` for a string/numeric capability with value `val`
/// - `Some(None)` for a supported boolean capability (e.g. `Tc`, `Su`)
/// - `None` for an unknown/unsupported capability (generates `0+r`)
pub fn xtgettcap_lookup(cap_name: &str) -> Option<Option<&'static str>> {
    match cap_name {
        "TN" | "name" => Some(Some("xterm-256color")),
        "Co" | "colors" => Some(Some("256")),
        "RGB" => Some(Some("8/8/8")),
        "Tc" | "Su" | "Sync" => Some(None),
        "Ms" => Some(Some("\x1b]52;%p1%s;%p2%s\x07")),
        "setrgbf" => Some(Some("\x1b[38;2;%p1%d;%p2%d;%p3%dm")),
        "setrgbb" => Some(Some("\x1b[48;2;%p1%d;%p2%d;%p3%dm")),
        "Se" => Some(Some("\x1b[2 q")),
        "Ss" => Some(Some("\x1b[%p1%d q")),
        "Smulx" => Some(Some("\x1b[4:%p1%dm")),
        "query-os-name" => Some(Some(std::env::consts::OS)),
        _ => None,
    }
}

/// Build `DCS 1+r` / `DCS 0+r` responses for a semicolon-separated `XTGETTCAP` payload.
pub fn build_xtgettcap_replies(payload: &[u8]) -> Vec<Vec<u8>> {
    let mut replies = Vec::new();
    for raw_hex in payload.split(|&b| b == b';') {
        if raw_hex.is_empty() {
            continue;
        }
        let Some(decoded_name) = decode_hex_bytes(raw_hex) else {
            // Preserve valid printable hex echo on malformed query or skip control bytes.
            if raw_hex.iter().all(|b| b.is_ascii_graphic()) {
                let mut reply = Vec::with_capacity(raw_hex.len() + 7);
                reply.extend_from_slice(b"\x1bP0+r");
                reply.extend_from_slice(raw_hex);
                reply.extend_from_slice(b"\x1b\\");
                replies.push(reply);
            }
            continue;
        };
        let Ok(name_str) = std::str::from_utf8(&decoded_name) else {
            let hex_name = encode_hex_lower(&decoded_name);
            replies.push(format!("\x1bP0+r{hex_name}\x1b\\").into_bytes());
            continue;
        };
        let hex_name = String::from_utf8_lossy(raw_hex);
        match xtgettcap_lookup(name_str) {
            Some(Some(val)) => {
                let hex_val = encode_hex_lower(val.as_bytes());
                replies.push(format!("\x1bP1+r{hex_name}={hex_val}\x1b\\").into_bytes());
            }
            Some(None) => {
                replies.push(format!("\x1bP1+r{hex_name}\x1b\\").into_bytes());
            }
            None => {
                replies.push(format!("\x1bP0+r{hex_name}\x1b\\").into_bytes());
            }
        }
    }
    replies
}

/// Decode an OSC 7501 `msg=` or `title=` value. Per the Program Status Protocol
/// specification, text fields are base64-encoded UTF-8; falls back safely to
/// plain UTF-8 if an emitter sent unencoded readable text.
fn decode_osc7501_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let looks_b64 = trimmed.len() >= 2
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
    if looks_b64 {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(trimmed))
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed));
        if let Ok(bytes) = decoded {
            if let Ok(text) = String::from_utf8(bytes) {
                if !text.is_empty()
                    && text
                        .chars()
                        .all(|c| !c.is_control() || matches!(c, '\t' | '\n'))
                {
                    return Some(text);
                }
            }
        }
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .collect();
    (!clean.is_empty()).then_some(clean)
}

/// Parse an `OSC 7501` Program Status Protocol payload (everything after `7501;`).
///
/// Accepts canonical colon-delimited `key=value:key=value` pairs (as well as
/// `;`-delimited pairs and bare `clear`).
pub fn parse_osc7501(payload: &[u8]) -> Option<ProgramStatus> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text.is_empty() || text == "?" {
        return None;
    }
    if text.eq_ignore_ascii_case("clear") {
        return Some(ProgramStatus {
            state: ProgramStatusState::Clear,
            blocked_kind: None,
            app: None,
            id: None,
            progress: None,
            title: None,
            msg: None,
        });
    }

    let mut state: Option<ProgramStatusState> = None;
    let mut blocked_kind: Option<ProgramBlockedKind> = None;
    let mut app: Option<String> = None;
    let mut id: Option<String> = None;
    let mut progress: Option<u8> = None;
    let mut title: Option<String> = None;
    let mut msg: Option<String> = None;

    for pair in text.split([':', ';']) {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            if pair.eq_ignore_ascii_case("clear") {
                state = Some(ProgramStatusState::Clear);
            }
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "state" => {
                state = match val.to_ascii_lowercase().as_str() {
                    "idle" => Some(ProgramStatusState::Idle),
                    "working" | "running" | "busy" => Some(ProgramStatusState::Working),
                    "blocked" | "waiting" => Some(ProgramStatusState::Blocked),
                    "done" | "complete" | "completed" => Some(ProgramStatusState::Done),
                    "error" | "failed" => Some(ProgramStatusState::Error),
                    "clear" => Some(ProgramStatusState::Clear),
                    _ => state,
                };
            }
            "action" if val.eq_ignore_ascii_case("clear") => {
                state = Some(ProgramStatusState::Clear);
            }
            "kind" | "blocked" => {
                let parsed = match val.to_ascii_lowercase().as_str() {
                    "permission" => Some(ProgramBlockedKind::Permission),
                    "question" => Some(ProgramBlockedKind::Question),
                    "auth" => Some(ProgramBlockedKind::Auth),
                    _ => None,
                };
                if parsed.is_some() {
                    blocked_kind = parsed;
                    if key == "blocked" && state.is_none() {
                        state = Some(ProgramStatusState::Blocked);
                    }
                }
            }
            "app" => {
                let clean: String = val.chars().filter(|c| !c.is_control()).take(64).collect();
                if !clean.is_empty() {
                    app = Some(clean);
                }
            }
            "id" => {
                let clean: String = val.chars().filter(|c| !c.is_control()).take(128).collect();
                if !clean.is_empty() {
                    id = Some(clean);
                }
            }
            "progress" => {
                if let Ok(p) = val.parse::<u16>() {
                    progress = Some(p.min(100) as u8);
                }
            }
            "title" => {
                title = decode_osc7501_text(val);
            }
            "msg" | "message" => {
                msg = decode_osc7501_text(val);
            }
            _ => {}
        }
    }

    Some(ProgramStatus {
        state: state?,
        blocked_kind,
        app,
        id,
        progress,
        title,
        msg,
    })
}

/// Parse an `OSC 133` (`A`/`B`/`C`/`D[;exit_code]`) shell integration payload.
pub fn parse_osc133(payload: &[u8]) -> Option<Osc133Event> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    let mut parts = text.split(';');
    let first = parts.next()?.trim();
    let marker = first.split(':').next().unwrap_or(first).trim();
    match marker {
        "A" => Some(Osc133Event::PromptStart),
        "B" => Some(Osc133Event::CommandStart),
        "C" => Some(Osc133Event::CommandExecuted),
        "D" => {
            let exit_code = parts.next().and_then(|raw| {
                let token = raw.split(':').next().unwrap_or(raw).trim();
                if token.is_empty() {
                    None
                } else {
                    token.parse::<i32>().ok()
                }
            });
            Some(Osc133Event::CommandFinished { exit_code })
        }
        _ => None,
    }
}

/// Parse an `OSC 7` current-working-directory URI (`file://<host>/<path>`) with
/// percent-decoding (`%20` -> space, UTF-8 multi-byte percent escapes, etc.).
pub fn parse_osc7_cwd(payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text.len() < 8 {
        return None;
    }
    let scheme = &text[..7];
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }
    let after_scheme = &text[7..];
    let slash_idx = after_scheme.find('/')?;
    let raw_path = &after_scheme[slash_idx..];
    let decoded = percent_decode_path(raw_path)?;
    if decoded.is_empty() || decoded.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    Some(decoded)
}

fn percent_decode_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Parse an `OSC 9;4;<state>[;<percent>]` progress payload (everything after `9;`).
///
/// Ignores plain iTerm2 `OSC 9;<notification>` messages where the subcommand is not `4`.
pub fn parse_osc9_4_progress(payload: &[u8]) -> Option<TerminalProgress> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    let rest = text.strip_prefix("4;")?;
    let mut parts = rest.split(';');
    let state_code = parts.next()?.trim();
    let state = match state_code {
        "0" => ProgressState::Hidden,
        "1" => ProgressState::Normal,
        "2" => ProgressState::Error,
        "3" => ProgressState::Indeterminate,
        "4" => ProgressState::Paused,
        _ => return None,
    };
    let percent = match state {
        ProgressState::Hidden | ProgressState::Indeterminate => None,
        ProgressState::Normal | ProgressState::Error | ProgressState::Paused => parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u16>().ok())
            .map(|p| p.min(100) as u8),
    };
    Some(TerminalProgress { state, percent })
}

// ---------------------------------------------------------------------------
// Vt100Backend
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Vt100Callbacks {
    title: String,
    synchronized_update: bool,
    focus_events: bool,
    insert_mode: bool,
    theme_colors: Option<VtThemeColors>,
    pending: VtEffects,
}

impl Vt100Callbacks {
    fn take_effects(&mut self) -> VtEffects {
        std::mem::take(&mut self.pending)
    }

    fn effective_theme_colors(&self) -> VtThemeColors {
        self.theme_colors.unwrap_or_else(active_theme_colors)
    }

    fn decrqm_private_status(&self, screen: &vt100::Screen, mode: u16) -> u8 {
        match mode {
            1 => {
                if screen.application_cursor() {
                    1
                } else {
                    2
                }
            }
            6 => 2,
            7 => 1,
            25 => {
                if !screen.hide_cursor() {
                    1
                } else {
                    2
                }
            }
            47 | 1047 | 1049 => {
                if screen.alternate_screen() {
                    1
                } else {
                    2
                }
            }
            1000 => {
                if matches!(
                    screen.mouse_protocol_mode(),
                    vt100::MouseProtocolMode::Press | vt100::MouseProtocolMode::PressRelease
                ) {
                    1
                } else {
                    2
                }
            }
            1002 => {
                if matches!(
                    screen.mouse_protocol_mode(),
                    vt100::MouseProtocolMode::ButtonMotion
                ) {
                    1
                } else {
                    2
                }
            }
            1003 => {
                if matches!(
                    screen.mouse_protocol_mode(),
                    vt100::MouseProtocolMode::AnyMotion
                ) {
                    1
                } else {
                    2
                }
            }
            1004 => {
                if self.focus_events {
                    1
                } else {
                    2
                }
            }
            1006 => {
                if matches!(
                    screen.mouse_protocol_encoding(),
                    vt100::MouseProtocolEncoding::Sgr
                ) {
                    1
                } else {
                    2
                }
            }
            2004 => {
                if screen.bracketed_paste() {
                    1
                } else {
                    2
                }
            }
            2026 => {
                if self.synchronized_update {
                    1
                } else {
                    2
                }
            }
            _ => 0,
        }
    }

    fn decrqm_ansi_status(&self, mode: u16) -> u8 {
        match mode {
            4 => {
                if self.insert_mode {
                    1
                } else {
                    2
                }
            }
            20 => 2,
            _ => 0,
        }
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
            //   CSI 6 n -> Cursor Position Report (`ESC [ row ; col R`, 1-based,
            //              clamped to screen bounds so pending-wrap never reports cols+1)
            (None, None, 'n') => {
                let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                match first {
                    5 => self.pending.write_pty.push(b"\x1b[0n".to_vec()),
                    6 => {
                        let (row, col) = screen.cursor_position();
                        let (rows, cols) = screen.size();
                        let clamped_row = row.min(rows.saturating_sub(1));
                        let clamped_col = col.min(cols.saturating_sub(1));
                        let reply = format!(
                            "\x1b[{};{}R",
                            clamped_row.saturating_add(1),
                            clamped_col.saturating_add(1)
                        );
                        self.pending.write_pty.push(reply.into_bytes());
                    }
                    _ => {}
                }
            }
            // DECXCPR (Extended Cursor Position Report): CSI ? 6 n -> `ESC [ ? row ; col R`
            (Some(b'?'), None, 'n') => {
                let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                if first == 6 {
                    let (row, col) = screen.cursor_position();
                    let (rows, cols) = screen.size();
                    let clamped_row = row.min(rows.saturating_sub(1));
                    let clamped_col = col.min(cols.saturating_sub(1));
                    let reply = format!(
                        "\x1b[?{};{}R",
                        clamped_row.saturating_add(1),
                        clamped_col.saturating_add(1)
                    );
                    self.pending.write_pty.push(reply.into_bytes());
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
            // DECRQM (DEC Private Mode Query): CSI ? Ps $ p -> CSI ? Ps ; Pm $ y
            (Some(b'?'), Some(b'$'), 'p') => {
                let ps = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                let pm = self.decrqm_private_status(screen, ps);
                self.pending
                    .write_pty
                    .push(format!("\x1b[?{ps};{pm}$y").into_bytes());
            }
            // DECRQM (ANSI Mode Query): CSI Ps $ p -> CSI Ps ; Pm $ y
            (Some(b'$'), None, 'p') => {
                let ps = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                let pm = self.decrqm_ansi_status(ps);
                self.pending
                    .write_pty
                    .push(format!("\x1b[{ps};{pm}$y").into_bytes());
            }
            // Kitty Keyboard Protocol query: CSI ? u -> CSI ? 0 u (legacy flags)
            (Some(b'?'), None, 'u') => {
                let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
                if first == 0 {
                    self.pending.write_pty.push(b"\x1b[?0u".to_vec());
                }
            }
            // ANSI SM/RM 4 (IRM) forwarded by normalizer for accurate DECRQM status
            (None, None, 'h') => {
                for p in params {
                    if p.first().copied() == Some(4) {
                        self.insert_mode = true;
                    }
                }
            }
            (None, None, 'l') => {
                for p in params {
                    if p.first().copied() == Some(4) {
                        self.insert_mode = false;
                    }
                }
            }
            // DECSET/DECRST 1004 (Focus Events) & 2026 (Synchronized Output)
            (Some(b'?'), None, 'h') => {
                for p in params {
                    match p.first().copied() {
                        Some(1004) => self.focus_events = true,
                        Some(2026) => self.synchronized_update = true,
                        _ => {}
                    }
                }
            }
            (Some(b'?'), None, 'l') => {
                for p in params {
                    match p.first().copied() {
                        Some(1004) => self.focus_events = false,
                        Some(2026) => self.synchronized_update = false,
                        _ => {}
                    }
                }
            }
            // XTWINOPS 18 t: report text area size in characters
            (None, None, 't') if params.first().and_then(|p| p.first()).copied() == Some(18) => {
                let (rows, cols) = screen.size();
                let reply = format!("\x1b[8;{rows};{cols}t");
                self.pending.write_pty.push(reply.into_bytes());
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _screen: &mut vt100::Screen, params: &[&[u8]]) {
        // Respond to:
        // - OSC 10/11/12 `?` color queries with active theme-matched RGB
        //   (default Kanagawa Wave, overrideable via env/config) so modern TUIs
        //   (OpenCode/Claude/Codex/Bubbletea/lipgloss) detect dark/light mode
        //   accurately and never stall waiting on query timeouts.
        // - OSC 7501 `?` Program Status Protocol capability probe.
        let Some((&first, rest)) = params.split_first() else {
            return;
        };
        match first {
            b"10" | b"11" | b"12" => {
                let start_code: u8 = match first {
                    b"10" => 10,
                    b"11" => 11,
                    _ => 12,
                };
                let colors = self.effective_theme_colors();
                for (offset, param) in rest.iter().enumerate() {
                    if *param != b"?" {
                        continue;
                    }
                    let code = start_code.saturating_add(offset as u8);
                    let rgb = match code {
                        10 => colors.fg,
                        11 => colors.bg,
                        12 => colors.cursor,
                        _ => break,
                    };
                    self.pending
                        .write_pty
                        .push(format_osc_color_reply(code, rgb));
                }
            }
            b"7501" if rest == [b"?"] => {
                self.pending
                    .write_pty
                    .push(OSC_7501_CAPABILITY_REPLY.to_vec());
            }
            _ => {}
        }
    }
}

/// Target column for CSI Ps Z (CBT, Cursor Backward Tabulation) matching xterm
/// / tmux 3.x: a pending-wrap column (`col == cols`) clamps to `cols - 1`
/// before stepping back to the preceding 8-column tab stop, and each additional
/// count steps back another 8 columns, saturating at column 0.
pub(crate) fn cbt_target_col(col: u16, cols: u16, count: u16) -> u16 {
    let clamped = col.min(cols.saturating_sub(1));
    if clamped == 0 {
        return 0;
    }
    let steps = count.max(1);
    let first_stop = ((clamped - 1) / 8) * 8;
    first_stop.saturating_sub(steps.saturating_sub(1).saturating_mul(8))
}

/// Target column for CSI Ps I (CHT, Cursor Forward Tabulation) matching xterm
/// / tmux 3.x: clamps a pending-wrap column (`col == cols`) to `cols - 1`,
/// advances `count.max(1)` 8-column tab stops forward, and clamps to `cols - 1`.
pub(crate) fn cht_target_col(col: u16, cols: u16, count: u16) -> u16 {
    let max_col = cols.saturating_sub(1);
    let clamped = col.min(max_col);
    let steps = count.max(1);
    (clamped / 8)
        .saturating_add(steps)
        .saturating_mul(8)
        .min(max_col)
}

/// Parse up to two decimal `;`-separated CSI parameters (defaulting empty or
/// `0` entries to `1`). Returns `(p1, p2, is_empty)`.
fn parse_csi_params(params: &[u8]) -> (u16, u16, bool) {
    if params.is_empty() {
        return (1, 1, true);
    }
    let mut parts = params.split(|&b| b == b';');
    let parse_one = |slice: Option<&[u8]>| -> u16 {
        let Some(s) = slice else { return 1 };
        if s.is_empty() {
            return 1;
        }
        let mut val: u16 = 0;
        for &b in s {
            val = val.saturating_mul(10).saturating_add(u16::from(b - b'0'));
        }
        if val == 0 {
            1
        } else {
            val
        }
    };
    let p1 = parse_one(parts.next());
    let p2 = parse_one(parts.next());
    (p1, p2, false)
}

/// Parse a raw single decimal CSI parameter (without turning `0` into `1`).
fn parse_csi_param_raw(params: &[u8]) -> Option<u16> {
    if params.is_empty() || params.contains(&b';') {
        return None;
    }
    let mut val: u16 = 0;
    for &b in params {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.saturating_mul(10).saturating_add(u16::from(b - b'0'));
    }
    Some(val)
}

/// Check whether a `;`-separated CSI parameter list contains an exact parameter value.
fn csi_params_contain(params: &[u8], target: u16) -> bool {
    if params.is_empty() {
        return false;
    }
    params
        .split(|&b| b == b';')
        .any(|part| parse_csi_param_raw(part) == Some(target))
}

/// Check whether a `CSI ? ... h/l` private parameter list includes a mode that
/// `vt100 0.16` drops (1047 alternate screen, 1048 save/restore cursor).
fn private_params_need_translation(params: &[u8]) -> bool {
    if params.is_empty() {
        return false;
    }
    params
        .split(|&b| b == b';')
        .any(|part| matches!(parse_csi_param_raw(part), Some(1047 | 1048)))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NormState {
    #[default]
    Normal,
    Esc,
    EscIntermediate,
    Csi,
    CsiPrivate,
    CsiBang,
    CsiPassthrough,
    OscPayload,
    StringPayload,
    StringEsc,
}

/// Maximum buffered length of a partial escape sequence split across reads
/// before falling back to verbatim pass-through.
const NORM_MAX_PENDING: usize = 64;

/// Erase normal-screen scrollback (`CSI 3 J`) on a `vt100::Parser` while
/// preserving the visible screen, SGR attributes, cursor position, DEC input
/// modes, and callback state. Zero-cost no-op when scrollback is already empty
/// or the alternate screen is active.
fn clear_vt100_scrollback<CB: vt100::Callbacks + Default>(
    parser: &mut vt100::Parser<CB>,
    scrollback_lines: usize,
) {
    if parser.screen().alternate_screen() {
        return;
    }
    let saved = parser.screen().scrollback();
    parser.screen_mut().set_scrollback(usize::MAX >> 4);
    let total_sb = parser.screen().scrollback();
    parser.screen_mut().set_scrollback(saved);
    if total_sb == 0 {
        return;
    }
    let (parser_rows, cols) = parser.screen().size();
    let state = parser.screen().state_formatted();
    let mut fresh =
        vt100::Parser::new_with_callbacks(parser_rows, cols, scrollback_lines, CB::default());
    fresh.process(&state);
    std::mem::swap(fresh.callbacks_mut(), parser.callbacks_mut());
    *parser = fresh;
}

/// Streaming adapter sitting in front of `vt100::Parser::process`.
///
/// `vt100 0.16` omits several ECMA-48 / xterm / terminfo cursor, edit, and
/// mode sequences that tmux and modern TUIs execute:
/// - `CSI Ps I` (CHT — cursor forward tabulation)
/// - `CSI Ps Z` (CBT — cursor backward tabulation)
/// - `CSI Ps b` (REP — repeat preceding graphic character)
/// - `CSI Ps \`` (HPA — character position absolute)
/// - `CSI Ps a` (HPR — character position relative)
/// - `CSI Ps e` (VPR — line position relative)
/// - `CSI Ps ; Ps f` (HVP — horizontal and vertical position)
/// - `CSI Ps j` (HPB — character position backward)
/// - `CSI Ps k` (VPB — line position backward)
/// - `CSI s` / `CSI u` (SCOSC / SCORC — save / restore cursor)
/// - `CSI 3 J` (ED 3 — erase scrollback)
/// - `CSI 4 h` / `CSI 4 l` (SM/RM IRM — insert / replace mode)
/// - `CSI ? 1047 h/l` (alternate screen buffer, clearing on exit)
/// - `CSI ? 1048 h/l` (save / restore cursor)
/// - `CSI ! p` (DECSTR — soft terminal reset preserving screen and cursor)
/// - `ESC D` (IND) and `ESC E` (NEL)
///
/// Fast path: chunks containing none of these sequences pass straight through
/// to `vt100::Parser::process` as a single slice with zero allocations.
#[derive(Debug, Default)]
pub(crate) struct VtSequenceNormalizer {
    state: NormState,
    pending: Vec<u8>,
    last_graphic: Option<char>,
    utf8_buf: [u8; 4],
    utf8_len: u8,
    insert_mode: bool,
}

impl VtSequenceNormalizer {
    pub(crate) fn reset(&mut self) {
        self.state = NormState::Normal;
        self.pending.clear();
        self.last_graphic = None;
        self.utf8_len = 0;
        self.insert_mode = false;
    }

    fn record_normal_byte(&mut self, b: u8) {
        if (0x20..=0x7e).contains(&b) {
            self.utf8_len = 0;
            self.last_graphic = Some(b as char);
        } else if b >= 0x80 {
            let len = usize::from(self.utf8_len);
            if len >= self.utf8_buf.len() {
                self.utf8_len = 0;
            }
            let idx = usize::from(self.utf8_len);
            self.utf8_buf[idx] = b;
            self.utf8_len += 1;
            let cur_len = usize::from(self.utf8_len);
            match std::str::from_utf8(&self.utf8_buf[..cur_len]) {
                Ok(s) => {
                    if let Some(ch) = s.chars().next() {
                        if ch != '\u{fffd}'
                            && !('\u{80}'..'\u{a0}').contains(&ch)
                            && unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1) > 0
                        {
                            self.last_graphic = Some(ch);
                        }
                    }
                    self.utf8_len = 0;
                }
                Err(e) if e.error_len().is_none() => {}
                Err(_) => {
                    if cur_len > 1 && b >= 0xc0 {
                        self.utf8_buf[0] = b;
                        self.utf8_len = 1;
                    } else {
                        self.utf8_len = 0;
                    }
                }
            }
        } else {
            self.utf8_len = 0;
        }
    }

    fn flush_incomplete_utf8<CB: vt100::Callbacks + Default>(
        &mut self,
        parser: &mut vt100::Parser<CB>,
    ) {
        if self.utf8_len > 0 {
            let len = usize::from(self.utf8_len);
            parser.process(&self.utf8_buf[..len]);
            self.utf8_len = 0;
        }
    }

    fn emit_insert_cells<CB: vt100::Callbacks + Default>(
        parser: &mut vt100::Parser<CB>,
        width: usize,
    ) {
        if width == 0 {
            return;
        }
        let (_, col) = parser.screen().cursor_position();
        let (_, cols) = parser.screen().size();
        if cols == 0 {
            return;
        }
        let w = u16::try_from(width).unwrap_or(u16::MAX);
        if col.saturating_add(w) > cols {
            if w > cols {
                return;
            }
            // Match vt100's `col_wrap`: move to column 0 of the next row
            // (scrolling if at scroll_bottom) before inserting so wrapped
            // characters shift existing cells on the destination row instead
            // of overwriting them.
            parser.process(b"\r\n");
        }
        if w == 1 {
            parser.process(b"\x1b[@");
        } else {
            let seq = format!("\x1b[{w}@");
            parser.process(seq.as_bytes());
        }
    }

    fn process_insert_mode_byte<CB: vt100::Callbacks + Default>(
        &mut self,
        parser: &mut vt100::Parser<CB>,
        b: u8,
    ) {
        if (0x20..=0x7e).contains(&b) {
            self.flush_incomplete_utf8(parser);
            Self::emit_insert_cells(parser, 1);
            parser.process(&[b]);
            self.last_graphic = Some(b as char);
        } else if b >= 0x80 {
            if usize::from(self.utf8_len) >= self.utf8_buf.len() {
                self.flush_incomplete_utf8(parser);
            }
            let idx = usize::from(self.utf8_len);
            self.utf8_buf[idx] = b;
            self.utf8_len += 1;
            let cur_len = usize::from(self.utf8_len);
            match std::str::from_utf8(&self.utf8_buf[..cur_len]) {
                Ok(s) => {
                    if let Some(ch) = s.chars().next() {
                        if ch != '\u{fffd}' && !('\u{80}'..'\u{a0}').contains(&ch) {
                            let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                            Self::emit_insert_cells(parser, w);
                            if w > 0 {
                                self.last_graphic = Some(ch);
                            }
                        }
                    }
                    parser.process(&self.utf8_buf[..cur_len]);
                    self.utf8_len = 0;
                }
                Err(e) if e.error_len().is_none() => {}
                Err(_) => {
                    if cur_len > 1 && b >= 0xc0 {
                        parser.process(&self.utf8_buf[..cur_len - 1]);
                        self.utf8_buf[0] = b;
                        self.utf8_len = 1;
                    } else {
                        parser.process(&self.utf8_buf[..cur_len]);
                        self.utf8_len = 0;
                    }
                }
            }
        } else {
            self.flush_incomplete_utf8(parser);
            parser.process(&[b]);
        }
    }

    fn emit_decstr<CB: vt100::Callbacks + Default>(&mut self, parser: &mut vt100::Parser<CB>) {
        self.last_graphic = None;
        self.insert_mode = false;
        let (row, col) = parser.screen().cursor_position();
        let (_, cols) = parser.screen().size();
        let clamped_col = col.min(cols.saturating_sub(1));
        // Reset DECOM, DECSTBM, SGR, saved cursor (to 0,0), DECTCEM, DECCKM,
        // and DECKPNM while keeping existing screen contents and cursor position.
        let seq = format!(
            "\x1b[?6l\x1b[r\x1b[0m\x1b7\x1b[?25h\x1b[?1l\x1b>\x1b[{};{}H",
            row.saturating_add(1),
            clamped_col.saturating_add(1),
        );
        parser.process(seq.as_bytes());
    }

    fn emit_private_csi_translation<CB: vt100::Callbacks + Default>(
        parser: &mut vt100::Parser<CB>,
        final_byte: u8,
        params: &[u8],
    ) {
        let is_set = final_byte == b'h';
        for part in params.split(|&b| b == b';') {
            let Some(code) = parse_csi_param_raw(part) else {
                continue;
            };
            match (code, is_set) {
                (1047, true) => parser.process(b"\x1b[?47h"),
                (1047, false) => {
                    if parser.screen().alternate_screen() {
                        parser.process(b"\x1b[2J\x1b[H\x1b[?47l");
                    }
                }
                (1048, true) => parser.process(b"\x1b7"),
                (1048, false) => parser.process(b"\x1b8"),
                (other, true) => {
                    let seq = format!("\x1b[?{other}h");
                    parser.process(seq.as_bytes());
                }
                (other, false) => {
                    let seq = format!("\x1b[?{other}l");
                    parser.process(seq.as_bytes());
                }
            }
        }
    }

    fn emit_csi_translation<CB: vt100::Callbacks + Default>(
        &mut self,
        parser: &mut vt100::Parser<CB>,
        scrollback_lines: Option<usize>,
        final_byte: u8,
        params: &[u8],
    ) {
        if final_byte == b'J' {
            if let Some(sb_cap) = scrollback_lines {
                if parse_csi_param_raw(params) == Some(3) {
                    clear_vt100_scrollback(parser, sb_cap);
                }
            }
            return;
        }
        if matches!(final_byte, b'h' | b'l') {
            if csi_params_contain(params, 4) {
                self.insert_mode = final_byte == b'h';
                // Mirror ANSI mode 4 to parser callbacks so DECRQM (`CSI 4 $ p`)
                // reflects insert mode state in exact byte-stream order.
                let seq = [0x1b, b'[', b'4', final_byte];
                parser.process(&seq);
            }
            return;
        }
        let (p1, p2, empty) = parse_csi_params(params);
        match final_byte {
            b'I' => {
                let (_, col) = parser.screen().cursor_position();
                let (_, cols) = parser.screen().size();
                let target_col = cht_target_col(col, cols, p1);
                let seq = format!("\x1b[{}G", target_col.saturating_add(1));
                parser.process(seq.as_bytes());
            }
            b'Z' => {
                let (_, col) = parser.screen().cursor_position();
                let (_, cols) = parser.screen().size();
                let target_col = cbt_target_col(col, cols, p1);
                let seq = format!("\x1b[{}G", target_col.saturating_add(1));
                parser.process(seq.as_bytes());
            }
            b'b' => {
                if let Some(ch) = self.last_graphic {
                    let (rows, cols) = parser.screen().size();
                    let max_cells = usize::from(rows)
                        .saturating_mul(usize::from(cols))
                        .max(usize::from(cols))
                        .min(usize::from(u16::MAX));
                    let count = usize::from(p1).min(max_cells);
                    if count > 0 {
                        let mut encoded = [0u8; 4];
                        let s = ch.encode_utf8(&mut encoded);
                        if self.insert_mode {
                            let char_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                            if char_w == 0 {
                                let mut repeated = Vec::with_capacity(s.len() * count);
                                for _ in 0..count {
                                    repeated.extend_from_slice(s.as_bytes());
                                }
                                parser.process(&repeated);
                            } else if let Ok(char_w_u16) = u16::try_from(char_w) {
                                let mut remaining = count;
                                let mut row_buf = Vec::new();
                                while remaining > 0 {
                                    let (_, mut col) = parser.screen().cursor_position();
                                    if col.saturating_add(char_w_u16) > cols {
                                        if char_w_u16 > cols {
                                            break;
                                        }
                                        parser.process(b"\r\n");
                                        col = 0;
                                    }
                                    let avail_chars =
                                        usize::from(cols.saturating_sub(col)) / char_w;
                                    if avail_chars == 0 {
                                        break;
                                    }
                                    let chunk_chars = remaining.min(avail_chars);
                                    Self::emit_insert_cells(parser, chunk_chars * char_w);
                                    row_buf.clear();
                                    row_buf.reserve(s.len() * chunk_chars);
                                    for _ in 0..chunk_chars {
                                        row_buf.extend_from_slice(s.as_bytes());
                                    }
                                    parser.process(&row_buf);
                                    remaining -= chunk_chars;
                                }
                            }
                        } else {
                            let mut repeated = Vec::with_capacity(s.len() * count);
                            for _ in 0..count {
                                repeated.extend_from_slice(s.as_bytes());
                            }
                            parser.process(&repeated);
                        }
                    }
                }
            }
            b'`' => {
                let seq = format!("\x1b[{p1}G");
                parser.process(seq.as_bytes());
            }
            b'a' => {
                let seq = format!("\x1b[{p1}C");
                parser.process(seq.as_bytes());
            }
            b'e' => {
                let seq = format!("\x1b[{p1}B");
                parser.process(seq.as_bytes());
            }
            b'f' => {
                let seq = format!("\x1b[{p1};{p2}H");
                parser.process(seq.as_bytes());
            }
            b'j' => {
                let seq = format!("\x1b[{p1}D");
                parser.process(seq.as_bytes());
            }
            b'k' => {
                let seq = format!("\x1b[{p1}A");
                parser.process(seq.as_bytes());
            }
            b's' if empty => parser.process(b"\x1b7"),
            b'u' if empty => parser.process(b"\x1b8"),
            _ => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn process<CB: vt100::Callbacks + Default>(
        &mut self,
        parser: &mut vt100::Parser<CB>,
        bytes: &[u8],
    ) {
        self.process_with_scrollback(parser, None, bytes);
    }

    pub(crate) fn process_with_scrollback<CB: vt100::Callbacks + Default>(
        &mut self,
        parser: &mut vt100::Parser<CB>,
        scrollback_lines: Option<usize>,
        bytes: &[u8],
    ) {
        if bytes.is_empty() {
            return;
        }
        let mut flush_from: usize = 0;
        let mut esc_start: Option<usize> = None;

        for (i, &b) in bytes.iter().enumerate() {
            match self.state {
                NormState::Normal => {
                    if b == 0x1b {
                        if self.insert_mode {
                            if i > flush_from {
                                parser.process(&bytes[flush_from..i]);
                                flush_from = i;
                            }
                            self.flush_incomplete_utf8(parser);
                        } else {
                            self.utf8_len = 0;
                        }
                        esc_start = Some(i);
                        self.state = NormState::Esc;
                    } else if self.insert_mode {
                        if i > flush_from {
                            parser.process(&bytes[flush_from..i]);
                        }
                        self.process_insert_mode_byte(parser, b);
                        flush_from = i + 1;
                    } else {
                        self.record_normal_byte(b);
                    }
                }
                NormState::EscIntermediate => {
                    if b == 0x1b {
                        // Reset `vt100` back to ground via silent ST before
                        // starting the interrupting escape so a no-op or plain
                        // translation never gets swallowed by the aborted ESC.
                        if i > flush_from {
                            parser.process(&bytes[flush_from..i]);
                        }
                        parser.process(b"\x1b\\");
                        flush_from = i;
                        esc_start = Some(i);
                        self.state = NormState::Esc;
                    } else if (0x20..=0x2f).contains(&b) {
                        // Stay in EscIntermediate for multi-byte intermediates.
                    } else {
                        // Final byte (0x30..=0x7e) or control abort; do not record as graphic.
                        self.state = NormState::Normal;
                    }
                }
                NormState::CsiPassthrough => {
                    if b == 0x1b {
                        if i > flush_from {
                            parser.process(&bytes[flush_from..i]);
                        }
                        parser.process(b"\x1b\\");
                        flush_from = i;
                        esc_start = Some(i);
                        self.state = NormState::Esc;
                    } else if (0x40..=0x7e).contains(&b) || b < 0x20 {
                        self.state = NormState::Normal;
                    }
                }
                NormState::OscPayload => {
                    if b == 0x07 || b == 0x18 || b == 0x1a {
                        self.state = NormState::Normal;
                    } else if b == 0x1b {
                        esc_start = Some(i);
                        self.state = NormState::StringEsc;
                    }
                }
                NormState::StringPayload => {
                    if b == 0x18 || b == 0x1a {
                        self.state = NormState::Normal;
                    } else if b == 0x1b {
                        esc_start = Some(i);
                        self.state = NormState::StringEsc;
                    }
                }
                NormState::StringEsc => {
                    if b == b'\\' {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = NormState::Normal;
                    } else if b == 0x1b {
                        if esc_start.is_none() {
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i;
                        }
                        esc_start = Some(i);
                    } else {
                        // An ESC sequence interrupted an unterminated OSC/DCS/APC/PM/SOS
                        // string. Close the string cleanly in `vt100` with ST before
                        // dispatching the new ESC sequence.
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        parser.process(b"\x1b\\");
                        flush_from = i + 1;
                        match b {
                            b'[' => {
                                self.pending.extend_from_slice(b"\x1b[");
                                self.state = NormState::Csi;
                            }
                            b'D' => {
                                parser.process(b"\n");
                                self.state = NormState::Normal;
                            }
                            b'E' => {
                                parser.process(b"\r\n");
                                self.state = NormState::Normal;
                            }
                            b']' => {
                                parser.process(b"\x1b]");
                                self.state = NormState::OscPayload;
                            }
                            b'P' | b'_' | b'^' | b'X' => {
                                parser.process(&[0x1b, b]);
                                self.state = NormState::StringPayload;
                            }
                            0x20..=0x2f => {
                                parser.process(&[0x1b, b]);
                                self.state = NormState::EscIntermediate;
                            }
                            b'c' => {
                                self.last_graphic = None;
                                self.insert_mode = false;
                                parser.process(b"\x1bc");
                                self.state = NormState::Normal;
                            }
                            _ => {
                                parser.process(&[0x1b, b]);
                                self.state = NormState::Normal;
                            }
                        }
                    }
                }
                NormState::Esc => match b {
                    b'[' => {
                        if esc_start.is_none() {
                            self.pending.push(b);
                        }
                        self.state = NormState::Csi;
                    }
                    b'D' | b'E' => {
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        if b == b'D' {
                            parser.process(b"\n");
                        } else {
                            parser.process(b"\r\n");
                        }
                        flush_from = i + 1;
                        self.state = NormState::Normal;
                    }
                    0x1b => {
                        // Discard the aborted ESC prefix instead of forwarding
                        // it to `vt100` so an interrupting silent/plain
                        // translation cannot leave `vte` in Escape state.
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        flush_from = i;
                        esc_start = Some(i);
                    }
                    b']' => {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = NormState::OscPayload;
                    }
                    b'P' | b'_' | b'^' | b'X' => {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = NormState::StringPayload;
                    }
                    0x20..=0x2f => {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = NormState::EscIntermediate;
                    }
                    b'c' => {
                        self.last_graphic = None;
                        self.insert_mode = false;
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = NormState::Normal;
                    }
                    _ => {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = NormState::Normal;
                    }
                },
                NormState::Csi => {
                    if b.is_ascii_digit() || b == b';' {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            if self.pending.len() >= NORM_MAX_PENDING {
                                parser.process(&self.pending);
                                self.pending.clear();
                                flush_from = i + 1;
                                self.state = NormState::CsiPassthrough;
                            }
                        } else if let Some(s) = esc_start {
                            if i - s >= NORM_MAX_PENDING {
                                esc_start = None;
                                self.state = NormState::CsiPassthrough;
                            }
                        }
                    } else if b == 0x1b {
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        flush_from = i;
                        esc_start = Some(i);
                        self.state = NormState::Esc;
                    } else {
                        let params_slice = match esc_start {
                            Some(s) => &bytes[s + 2..i],
                            None => &self.pending[2..],
                        };
                        let params_empty = params_slice.is_empty();
                        if params_empty && b == b'?' {
                            if esc_start.is_none() {
                                self.pending.push(b);
                            }
                            self.state = NormState::CsiPrivate;
                        } else if params_empty && b == b'!' {
                            if esc_start.is_none() {
                                self.pending.push(b);
                            }
                            self.state = NormState::CsiBang;
                        } else {
                            let is_ed3 = b == b'J'
                                && scrollback_lines.is_some()
                                && parse_csi_param_raw(params_slice) == Some(3);
                            let is_irm =
                                matches!(b, b'h' | b'l') && csi_params_contain(params_slice, 4);
                            let should_translate = matches!(
                                b,
                                b'I' | b'Z' | b'b' | b'`' | b'a' | b'e' | b'f' | b'j' | b'k'
                            ) || (matches!(b, b's' | b'u') && params_empty)
                                || is_ed3
                                || is_irm;
                            if should_translate {
                                if let Some(s) = esc_start.take() {
                                    if s > flush_from {
                                        parser.process(&bytes[flush_from..s]);
                                    }
                                    self.emit_csi_translation(
                                        parser,
                                        scrollback_lines,
                                        b,
                                        &bytes[s + 2..i],
                                    );
                                } else {
                                    let params = std::mem::take(&mut self.pending);
                                    self.emit_csi_translation(
                                        parser,
                                        scrollback_lines,
                                        b,
                                        &params[2..],
                                    );
                                }
                                flush_from = i + 1;
                                self.state = NormState::Normal;
                            } else {
                                if esc_start.is_none() {
                                    self.pending.push(b);
                                    parser.process(&self.pending);
                                    self.pending.clear();
                                    flush_from = i + 1;
                                } else {
                                    esc_start = None;
                                }
                                self.state = if (0x40..=0x7e).contains(&b) || b < 0x20 {
                                    NormState::Normal
                                } else {
                                    NormState::CsiPassthrough
                                };
                            }
                        }
                    }
                }
                NormState::CsiPrivate => {
                    if b.is_ascii_digit() || b == b';' {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            if self.pending.len() >= NORM_MAX_PENDING {
                                parser.process(&self.pending);
                                self.pending.clear();
                                flush_from = i + 1;
                                self.state = NormState::CsiPassthrough;
                            }
                        } else if let Some(s) = esc_start {
                            if i - s >= NORM_MAX_PENDING {
                                esc_start = None;
                                self.state = NormState::CsiPassthrough;
                            }
                        }
                    } else if b == 0x1b {
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        flush_from = i;
                        esc_start = Some(i);
                        self.state = NormState::Esc;
                    } else {
                        let params_slice = match esc_start {
                            Some(s) => &bytes[s + 3..i],
                            None => &self.pending[3..],
                        };
                        if matches!(b, b'h' | b'l') && private_params_need_translation(params_slice)
                        {
                            if let Some(s) = esc_start.take() {
                                if s > flush_from {
                                    parser.process(&bytes[flush_from..s]);
                                }
                                Self::emit_private_csi_translation(parser, b, &bytes[s + 3..i]);
                            } else {
                                let params = std::mem::take(&mut self.pending);
                                Self::emit_private_csi_translation(parser, b, &params[3..]);
                            }
                            flush_from = i + 1;
                            self.state = NormState::Normal;
                        } else {
                            if esc_start.is_none() {
                                self.pending.push(b);
                                parser.process(&self.pending);
                                self.pending.clear();
                                flush_from = i + 1;
                            } else {
                                esc_start = None;
                            }
                            self.state = if (0x40..=0x7e).contains(&b) || b < 0x20 {
                                NormState::Normal
                            } else {
                                NormState::CsiPassthrough
                            };
                        }
                    }
                }
                NormState::CsiBang => {
                    if b == b'p' {
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        self.emit_decstr(parser);
                        flush_from = i + 1;
                        self.state = NormState::Normal;
                    } else if b == 0x1b {
                        if let Some(s) = esc_start.take() {
                            if s > flush_from {
                                parser.process(&bytes[flush_from..s]);
                            }
                        } else {
                            self.pending.clear();
                        }
                        flush_from = i;
                        esc_start = Some(i);
                        self.state = NormState::Esc;
                    } else {
                        if esc_start.is_none() {
                            self.pending.push(b);
                            parser.process(&self.pending);
                            self.pending.clear();
                            flush_from = i + 1;
                        } else {
                            esc_start = None;
                        }
                        self.state = if (0x40..=0x7e).contains(&b) || b < 0x20 {
                            NormState::Normal
                        } else {
                            NormState::CsiPassthrough
                        };
                    }
                }
            }
        }

        if let Some(s) = esc_start {
            if s > flush_from {
                parser.process(&bytes[flush_from..s]);
            }
            self.pending.extend_from_slice(&bytes[s..]);
        } else if self.pending.is_empty() && flush_from < bytes.len() {
            parser.process(&bytes[flush_from..]);
        }
    }
}

/// Built-in pure-Rust virtual terminal backend powered by `vt100`.
pub struct Vt100Backend {
    parser: vt100::Parser<Vt100Callbacks>,
    cols: u16,
    rows: u16,
    scrollback_lines: usize,
    normalizer: VtSequenceNormalizer,
    osc52: Osc52Scanner,
    proto: VtProtocolScanner,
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
            scrollback_lines,
            normalizer: VtSequenceNormalizer::default(),
            osc52: Osc52Scanner::new(),
            proto: VtProtocolScanner::new(),
        }
    }

    /// Override the theme RGB palette used for `OSC 10/11/12;?` replies on this
    /// backend instance.
    pub fn with_theme_colors(mut self, colors: VtThemeColors) -> Self {
        self.parser.callbacks_mut().theme_colors = Some(colors);
        self
    }

    /// Update or clear the per-instance theme RGB palette used for `OSC 10/11/12;?`.
    pub fn set_theme_colors(&mut self, colors: Option<VtThemeColors>) {
        self.parser.callbacks_mut().theme_colors = colors;
    }
}

impl VtBackend for Vt100Backend {
    fn process(&mut self, bytes: &[u8]) -> VtEffects {
        if bytes.is_empty() {
            return VtEffects::default();
        }
        let clipboard = self.osc52.feed(bytes);
        let proto = self.proto.feed(bytes);

        self.normalizer.process_with_scrollback(
            &mut self.parser,
            Some(self.scrollback_lines),
            bytes,
        );
        let mut effects = self.parser.callbacks_mut().take_effects();
        if !proto.write_pty.is_empty() {
            // Place XTGETTCAP replies ahead of any trailing DA1 sentinel in the same chunk.
            let mut merged = proto.write_pty;
            merged.extend(effects.write_pty);
            effects.write_pty = merged;
        }
        if clipboard.is_some() {
            effects.clipboard = clipboard;
        }
        if proto.program_status.is_some() {
            effects.program_status = proto.program_status;
        }
        if !proto.osc133.is_empty() {
            effects.osc133 = proto.osc133;
        }
        if proto.cwd.is_some() {
            effects.cwd = proto.cwd;
        }
        if proto.progress.is_some() {
            effects.progress = proto.progress;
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
            mouse_all: screen.mouse_protocol_mode() == vt100::MouseProtocolMode::AnyMotion,
            mouse_sgr: screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Sgr,
            synchronized_update: cb.synchronized_update,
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
                let last = append_row_ansi(&mut out, screen, row, cols);
                if last < cols {
                    out.push_str("\x1b[0m\x1b[K");
                } else {
                    out.push_str("\x1b[0m");
                }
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
                    let last = append_row_ansi(&mut out, screen, r as u16, cols);
                    if last < cols {
                        out.push_str("\x1b[0m\x1b[K");
                    } else {
                        out.push_str("\x1b[0m");
                    }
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
                let last = append_row_ansi(&mut out, screen, row, cols);
                if last < cols {
                    out.push_str("\x1b[0m\x1b[K");
                } else {
                    out.push_str("\x1b[0m");
                }
            }
        } else {
            out.push_str("\x1b[?1049l\x1b[2J\x1b[H");
            let screen = self.parser.screen();
            for row in 0..self.rows {
                let _ = write!(out, "\x1b[{};1H", row + 1);
                let last = append_row_ansi(&mut out, screen, row, cols);
                if last < cols {
                    out.push_str("\x1b[0m\x1b[K");
                } else {
                    out.push_str("\x1b[0m");
                }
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

fn append_row_ansi(out: &mut String, screen: &vt100::Screen, row: u16, cols: u16) -> u16 {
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
        if cell.is_wide() && col.saturating_add(1) >= last {
            // vt100's `Row::resize` can leave an orphaned wide lead cell on the
            // last column after narrowing; emit a single space so the row never
            // overflows `cols` display columns in ratatui or rehydration.
            out.push(' ');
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
    if cur_style.is_some_and(CellStyle::has_style) {
        out.push_str("\x1b[0m");
    }
    last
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
        if cell.is_wide() && col.saturating_add(1) >= last {
            out.push(' ');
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
            if ansi {
                let row_start = out.len();
                append_row_ansi(&mut out, screen, r as u16, cols);
                // Terminate every ANSI row with reset + newline (matching
                // `tmux::vt::grid_content`) so trailing blank rows are never
                // stripped by `str::lines()` or `ansi-to-tui`, keeping cursor
                // row anchoring and bottom-aligned scrolling exact.
                if out.len() == row_start || !out[row_start..].ends_with("\x1b[0m") {
                    out.push_str("\x1b[0m\n");
                } else {
                    out.push('\n');
                }
            } else {
                if !first {
                    out.push('\n');
                }
                first = false;
                append_row_plain(&mut out, screen, r as u16, cols);
            }
        }
        next_abs += count;
    }

    parser.screen_mut().set_scrollback(0);
    let screen = parser.screen();
    let live_start = next_abs.saturating_sub(total_sb);
    for r in live_start..h {
        if ansi {
            let row_start = out.len();
            append_row_ansi(&mut out, screen, r as u16, cols);
            if out.len() == row_start || !out[row_start..].ends_with("\x1b[0m") {
                out.push_str("\x1b[0m\n");
            } else {
                out.push('\n');
            }
        } else {
            if !first {
                out.push('\n');
            }
            first = false;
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
        assert!(dst.modes().bracketed_paste);
        assert!(dst.modes().application_cursor);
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

    #[test]
    fn vt100_normalizer_handles_cbt_rep_hpa_hvp_scosc_scorc_ind_nel_and_ed3() {
        let mut vt = Vt100Backend::new(40, 6, 50);

        // Antigravity CLI emits CSI Ps Z (CBT) mid-typing to step back across
        // 8-column tab stops. Without normalization, vt100 drops CBT and shifts
        // subsequent characters & cursor horizontally.
        vt.process(b"0123456789abcdef\x1b[2ZX");
        // From col 16 -> 1st stop 8, 2nd stop 0 -> 'X' overwrites col 0, cursor at col 1.
        assert_eq!(vt.cursor().col, 1);
        assert!(
            vt.render_plain(Some(6)).starts_with("X123456789abcdef"),
            "plain={:?}",
            vt.render_plain(Some(6))
        );

        // REP, HPA, HVP, SCOSC/SCORC, HPR, VPR
        vt.process(b"\x1b[2;3fA\x1b[3b"); // row 1, col 2: "AAAA" -> col 6
        assert_eq!((vt.cursor().row, vt.cursor().col), (1, 6));
        vt.process(b"\x1b[s\x1b[4;10H\x1b[u"); // save at (1,6), jump away, restore to (1,6)
        assert_eq!((vt.cursor().row, vt.cursor().col), (1, 6));
        vt.process(b"\x1b[12`"); // HPA col 11 (0-based)
        assert_eq!((vt.cursor().row, vt.cursor().col), (1, 11));
        vt.process(b"\x1b[2a\x1b[1e"); // HPR +2 -> col 13, VPR +1 -> row 2
        assert_eq!((vt.cursor().row, vt.cursor().col), (2, 13));

        // Build scrollback, then clear it with CSI 3 J while preserving screen + modes + title.
        vt.process(b"\x1b]0;agent-title\x07\x1b[?2004h\x1b[?1003h");
        for i in 1..=12 {
            vt.process(format!("\r\nsb-{i}").as_bytes());
        }
        assert!(vt.history_size() > 0);
        let cur_before = vt.cursor();
        vt.process(b"\x1b[3J");
        assert_eq!(vt.history_size(), 0, "CSI 3 J must clear scrollback");
        assert_eq!(vt.cursor(), cur_before);
        assert_eq!(vt.title(), "agent-title");
        assert!(vt.modes().bracketed_paste);
        assert!(vt.modes().mouse_any);
        assert!(vt.modes().mouse_all);
        assert!(vt.render_plain(Some(6)).contains("sb-12"));
    }

    #[test]
    fn vt100_render_ansi_rows_preserves_trailing_blank_rows_exact_line_count() {
        let mut vt = Vt100Backend::new(40, 10, 50);
        vt.process(b"Row 0\r\nRow 1");

        // Bottom 8 rows are blank; ANSI output must still yield exact 10 lines
        // for `str::lines()` so cursor row anchoring never drifts by 1 row.
        let (ansi, total) = vt.render_ansi_rows(None);
        assert_eq!(total, 10);
        assert_eq!(ansi.lines().count(), 10, "ansi={ansi:?}");
        assert!(ansi.ends_with("\x1b[0m\n"), "ansi={ansi:?}");

        // With scrollback AND blank bottom rows, bounded max_lines still yields exact count.
        for i in 0..15 {
            vt.process(format!("line-{i}\r\n").as_bytes());
        }
        vt.process(b"\x1b[1;1Htop-live\x1b[2J\x1b[1;1Honly-row-0");
        assert!(vt.history_size() > 0);
        let (window, _) = vt.render_ansi_rows(Some(14));
        assert_eq!(window.lines().count(), 14, "window={window:?}");
    }

    #[test]
    fn cht_target_col_matches_xterm_and_tmux_tab_stops() {
        let cases = [
            // (col, cols, count, expected)
            (0, 40, 1, 8),
            (0, 40, 0, 8),
            (1, 40, 1, 8),
            (7, 40, 1, 8),
            (8, 40, 1, 16),
            (8, 40, 2, 24),
            (15, 40, 2, 24),
            (31, 40, 1, 32),
            (32, 40, 1, 39),
            (39, 40, 1, 39),
            // Pending wrap (`col == cols`) clamps to `cols - 1` cleanly.
            (40, 40, 1, 39),
            (40, 40, 2, 39),
            (41, 41, 1, 40),
            // Overshoot and extreme counts saturate safely at `cols - 1`.
            (0, 40, 10, 39),
            (5, 40, u16::MAX, 39),
            // Degenerate narrow widths never underflow or overflow.
            (0, 1, 1, 0),
            (1, 1, 1, 0),
            (0, 0, 1, 0),
        ];
        for (col, cols, count, expected) in cases {
            assert_eq!(
                cht_target_col(col, cols, count),
                expected,
                "col={col} cols={cols} count={count}"
            );
        }
    }

    #[test]
    fn normalizer_handles_cht_hpb_vpb_zero_and_missing_params_across_split_chunks() {
        let stream = concat!(
            // CHT: empty param (default 1) -> col 8, `0` param (default 1) -> col 16, `2` -> col 32
            "A\x1b[IB\x1b[0IC\x1b[2ID",
            // HVP with missing first param (`;5f` -> row 0, col 4) and `0;0f` -> row 0, col 0
            "\x1b[;5fE",
            // Jump to row 4 (1-based 5), col 10 (1-based 11), then HPB (`j`) and VPB (`k`)
            "\x1b[5;11H",
            "\x1b[3j", // col 10 -> 7
            "\x1b[0j", // col 7 -> 6 (0 defaults to 1)
            "\x1b[2k", // row 4 -> 2
            "\x1b[0k", // row 2 -> 1 (0 defaults to 1)
            "X",       // writes 'X' at (1, 6), cursor -> (1, 7)
            // CBT with `0` param (default 1) from col 7 -> col 0
            "\x1b[0ZY", // writes 'Y' at (1, 0), cursor -> (1, 1)
        )
        .as_bytes();

        for chunk_size in [stream.len(), 5, 2, 1] {
            let mut vt = Vt100Backend::new(40, 6, 0);
            for chunk in stream.chunks(chunk_size) {
                vt.process(chunk);
            }
            let screen = vt.parser.screen();
            assert_eq!(
                screen.cell(0, 0).map(|c| c.contents()),
                Some("A"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                screen.cell(0, 4).map(|c| c.contents()),
                Some("E"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                screen.cell(0, 8).map(|c| c.contents()),
                Some("B"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                screen.cell(0, 16).map(|c| c.contents()),
                Some("C"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                screen.cell(0, 32).map(|c| c.contents()),
                Some("D"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                screen.cell(1, 6).map(|c| c.contents()),
                Some("X"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                screen.cell(1, 0).map(|c| c.contents()),
                Some("Y"),
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                (vt.cursor().row, vt.cursor().col),
                (1, 1),
                "chunk_size={chunk_size}"
            );
        }
    }

    #[test]
    fn normalizer_pending_wrap_cht_cbt_hpb_and_dsr_clamp() {
        // Fill entire 10-column row to enter pending-wrap (`raw pos.col == 10`).
        let mut vt = Vt100Backend::new(10, 4, 0);
        vt.process(b"0123456789");
        assert_eq!(vt.parser.screen().cursor_position(), (0, 10));

        // DSR 6n and DECXCPR ?6n at pending wrap must clamp to 1-based col 10, never 11.
        let eff = vt.process(b"\x1b[6n\x1b[?6n");
        assert_eq!(
            eff.write_pty,
            vec![b"\x1b[1;10R".to_vec(), b"\x1b[?1;10R".to_vec()]
        );

        // CHT from pending wrap stays on right margin (col 9) and clears pending wrap.
        vt.process(b"\x1b[I");
        assert_eq!(vt.parser.screen().cursor_position(), (0, 9));
        vt.process(b"Z");
        assert_eq!(
            vt.parser.screen().cell(0, 9).map(|c| c.contents()),
            Some("Z")
        );
        // Writing 'Z' at col 9 re-enters pending wrap without wrapping to row 1.
        assert_eq!(vt.parser.screen().cursor_position(), (0, 10));

        // HPB 1 from pending wrap clears pending wrap onto col 9 (matches CUB 1 / tmux).
        vt.process(b"\x1b[1j");
        assert_eq!(vt.parser.screen().cursor_position(), (0, 9));

        // Re-enter pending wrap and step back with CBT 1 -> col 8.
        vt.process(b"W\x1b[Z");
        assert_eq!(vt.parser.screen().cursor_position(), (0, 8));
    }

    #[test]
    fn normalizer_handles_irm_decstr_alt1047_save1048_esc_intermediates_and_sync_update() {
        // 1. IRM (`CSI 4 h` / `CSI 4 l`): mid-line insertion for ASCII, split UTF-8 CJK, and REP.
        let irm_stream = "hello world\x1b[1;6H\x1b[4h\x1b[32m!\x1b[2b中\x1b[4l".as_bytes();
        for chunk_size in [irm_stream.len(), 3, 1] {
            let mut vt = Vt100Backend::new(24, 4, 0);
            for chunk in irm_stream.chunks(chunk_size) {
                vt.process(chunk);
            }
            let row0 = vt.render_plain(Some(4));
            assert_eq!(
                row0.lines().next().unwrap_or_default(),
                "hello!!!中 world",
                "chunk_size={chunk_size}"
            );
            assert_eq!(vt.cursor().col, 10, "chunk_size={chunk_size}");
        }

        // 2. `ESC ( B` (`sgr0` / `rmacs`) must NOT overwrite `last_graphic` for REP.
        for chunk_size in [16, 2, 1] {
            let mut vt = Vt100Backend::new(20, 4, 0);
            let s = b"=\x1b(B\x1b[m\x1b[3b";
            for chunk in s.chunks(chunk_size) {
                vt.process(chunk);
            }
            assert_eq!(
                vt.render_plain(Some(4)).lines().next().unwrap_or_default(),
                "====",
                "chunk_size={chunk_size}"
            );
        }

        // 3. `CSI ? 1048 ; 1047 h` and `CSI ? 1047 ; 1048 l` (save+alt / clear-alt+restore)
        //    plus `CSI ? 1047 l` no-op when already on normal screen.
        let mut vt = Vt100Backend::new(30, 4, 0);
        vt.process(b"normal\x1b[?1047l"); // must NOT wipe normal screen
        assert!(vt.render_plain(Some(4)).contains("normal"));
        assert!(!vt.modes().alternate_screen);
        assert_eq!((vt.cursor().row, vt.cursor().col), (0, 6));

        for chunk in b"\x1b[?1048;1047hALT\x1b[2;5H".chunks(2) {
            vt.process(chunk);
        }
        assert!(vt.modes().alternate_screen);
        assert!(vt.render_plain(Some(4)).contains("ALT"));
        for chunk in b"\x1b[?1047;1048l".chunks(2) {
            vt.process(chunk);
        }
        assert!(!vt.modes().alternate_screen);
        assert_eq!((vt.cursor().row, vt.cursor().col), (0, 6));
        assert!(vt.render_plain(Some(4)).contains("normal"));
        // Re-entering alt screen with ?47h confirms ?1047l cleared the previous alt buffer.
        vt.process(b"\x1b[?47h");
        assert!(!vt.render_plain(Some(4)).contains("ALT"));
        vt.process(b"\x1b[?47l");

        // 4. Combined `CSI ? 25 ; 2026 l` properly closes synchronized update opened by `CSI ? 2026 h`.
        vt.process(b"\x1b[?2026h");
        assert!(vt.modes().synchronized_update);
        vt.process(b"\x1b[?25;2026l");
        assert!(!vt.modes().synchronized_update);
        assert!(!vt.modes().cursor_visible);

        // 5. `CSI ! p` (DECSTR) resets hidden cursor, app-cursor, scroll region, origin mode, and IRM
        //    while preserving screen contents and exact cursor position.
        vt.process(b"\x1b[2;3r\x1b[?6h\x1b[?1h\x1b[?25l\x1b[4h\x1b[2;4H");
        // With scroll_top=1 (1-based 2) and DECOM on, CUP(2,4) lands at absolute (2,3).
        assert_eq!((vt.cursor().row, vt.cursor().col), (2, 3));
        for chunk in b"\x1b[!p".chunks(1) {
            vt.process(chunk);
        }
        assert_eq!((vt.cursor().row, vt.cursor().col), (2, 3));
        assert!(vt.modes().cursor_visible);
        assert!(!vt.modes().application_cursor);
        assert!(vt.render_plain(Some(4)).contains("normal"));
        // Verify IRM was cleared (next char overwrites instead of inserting) and DECOM cleared.
        vt.process(b"\x1b[1;1HZ");
        assert!(vt.render_plain(Some(4)).starts_with("Zormal"));

        // 6. Unterminated OSC interrupted by CSI CBT across split chunks still translates cleanly.
        let mut vt2 = Vt100Backend::new(40, 4, 0);
        vt2.process(b"0123456789abcdef\x1b]0;unterminated\x1b");
        vt2.process(b"[2ZQ");
        assert_eq!(vt2.cursor().col, 1);
        assert!(vt2.render_plain(Some(4)).starts_with("Q123456789abcdef"));
    }

    #[test]
    fn append_row_ansi_handles_wide_chars_and_narrow_resize_without_overflow() {
        use unicode_width::UnicodeWidthStr as _;

        // Strip CSI SGR sequences to verify rendered visual column width matches vt100 columns.
        fn strip_sgr(s: &str) -> String {
            let mut out = String::with_capacity(s.len());
            let mut chars = s.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\x1b' && chars.peek() == Some(&'[') {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == 'm' {
                            break;
                        }
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }

        // Row with mixed ASCII, CJK wide chars, styled wide char, and trailing wide char.
        let mut vt = Vt100Backend::new(10, 4, 0);
        vt.process("ab\x1b[31m中文\x1b[0mcd界".as_bytes());
        assert_eq!(vt.parser.screen().cursor_position(), (0, 10));

        let mut row_ansi = String::new();
        let last = append_row_ansi(&mut row_ansi, vt.parser.screen(), 0, 10);
        assert_eq!(last, 10);
        let stripped = strip_sgr(&row_ansi);
        assert_eq!(stripped, "ab中文cd界");
        assert_eq!(
            stripped.width(),
            10,
            "wide continuation cells must not double-count"
        );
        assert_eq!(vt.render_plain(Some(4)).lines().next(), Some("ab中文cd界"));

        // Narrowing from 10 cols to 9 cols splits the trailing wide char '界' at col 8.
        // `append_row_ansi` and `append_row_plain` must stay <= 9 display columns.
        vt.resize(9, 4);
        let mut narrowed_ansi = String::new();
        let narrowed_last = append_row_ansi(&mut narrowed_ansi, vt.parser.screen(), 0, 9);
        assert_eq!(narrowed_last, 9);
        let narrowed_stripped = strip_sgr(&narrowed_ansi);
        assert_eq!(
            narrowed_stripped.width(),
            9,
            "narrowed={narrowed_stripped:?}"
        );
        assert_eq!(narrowed_stripped, "ab中文cd ");

        let mut narrowed_plain = String::new();
        append_row_plain(&mut narrowed_plain, vt.parser.screen(), 0, 9);
        assert!(narrowed_plain.width() <= 9, "plain={narrowed_plain:?}");
        assert_eq!(narrowed_plain, "ab中文cd");
    }

    #[test]
    fn normalizer_discards_aborted_escape_prefixes_before_silent_and_plain_translations() {
        let cases: &[(&[u8], &str)] = &[
            // Aborted bare ESC before silent IRM reset (CSI 4 l)
            (b"hello\x1b\x1b[4lworld", "helloworld"),
            // Aborted CSI params before silent IRM reset
            (b"hello\x1b[31\x1b[4lworld", "helloworld"),
            // Aborted CsiPrivate before no-op CSI ? 1047 l on normal screen
            (b"hello\x1b[?25\x1b[?1047lworld", "helloworld"),
            // Aborted CsiBang before silent IRM reset
            (b"hello\x1b[!\x1b[4lworld", "helloworld"),
            // Aborted bare ESC before plain-byte REP translation
            (b"A\x1b\x1b[2bX", "AAAX"),
            // Aborted EscIntermediate before silent IRM reset
            (b"A\x1b(\x1b[4lworld", "Aworld"),
            // Aborted CsiPassthrough (private prefix `>`) before silent IRM reset
            (b"A\x1b[>0\x1b[4lworld", "Aworld"),
        ];

        for &(stream, expected) in cases {
            for chunk_size in [stream.len(), 3, 2, 1] {
                let mut vt = Vt100Backend::new(40, 4, 0);
                for chunk in stream.chunks(chunk_size) {
                    vt.process(chunk);
                }
                let row0 = vt.render_plain(Some(4));
                assert_eq!(
                    row0.lines().next().unwrap_or_default(),
                    expected,
                    "stream={stream:?} chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn normalizer_irm_wraps_and_shifts_next_row_for_chars_wide_and_multiline_rep() {
        // 1. Pending-wrap ASCII insertion in IRM shifts existing cells on row 1.
        let s1 = b"0123456789abcdefghij\x1b[1;10H9\x1b[4hX\x1b[4l";
        for chunk_size in [s1.len(), 3, 1] {
            let mut vt = Vt100Backend::new(10, 4, 0);
            for chunk in s1.chunks(chunk_size) {
                vt.process(chunk);
            }
            let plain = vt.render_plain(Some(4));
            let lines: Vec<&str> = plain.lines().collect();
            assert_eq!(lines.first().copied(), Some("0123456789"));
            assert_eq!(
                lines.get(1).copied(),
                Some("Xabcdefghi"),
                "pending-wrap IRM must insert on row 1 (chunk_size={chunk_size})"
            );
            assert_eq!((vt.cursor().row, vt.cursor().col), (1, 1));
        }

        // 2. Wide char at right margin (`col = 9`) in IRM wraps and shifts row 1 by 2 cells.
        let s2 = "0123456789abcdefghij\x1b[1;10H\x1b[4h中\x1b[4l".as_bytes();
        for chunk_size in [s2.len(), 3, 1] {
            let mut vt = Vt100Backend::new(10, 4, 0);
            for chunk in s2.chunks(chunk_size) {
                vt.process(chunk);
            }
            let plain = vt.render_plain(Some(4));
            let lines: Vec<&str> = plain.lines().collect();
            assert_eq!(lines.first().copied(), Some("0123456789"));
            assert_eq!(
                lines.get(1).copied(),
                Some("中abcdefgh"),
                "wide char wrapping in IRM must insert 2 cells on row 1 (chunk_size={chunk_size})"
            );
            assert_eq!((vt.cursor().row, vt.cursor().col), (1, 2));
        }

        // 3. Multi-line REP in IRM fills remainder of row 0 and inserts wrapped tail on row 1.
        let s3 = b"0123456789abcdefghij\x1b[1;8H!\x1b[4h\x1b[4b\x1b[4l";
        for chunk_size in [s3.len(), 3, 1] {
            let mut vt = Vt100Backend::new(10, 4, 0);
            for chunk in s3.chunks(chunk_size) {
                vt.process(chunk);
            }
            let plain = vt.render_plain(Some(4));
            let lines: Vec<&str> = plain.lines().collect();
            assert_eq!(lines.first().copied(), Some("0123456!!!"));
            assert_eq!(
                lines.get(1).copied(),
                Some("!!abcdefgh"),
                "wrapped REP tail in IRM must insert on row 1 (chunk_size={chunk_size})"
            );
            assert_eq!((vt.cursor().row, vt.cursor().col), (1, 2));
        }

        // 4. Multi-line wide REP in IRM at right margin wraps cleanly and shifts row 1 by 4 cells.
        let s4 = "0123456789abcdefghij\x1b[1;8H中\x1b[1;10H\x1b[4h\x1b[2b\x1b[4l".as_bytes();
        for chunk_size in [s4.len(), 3, 1] {
            let mut vt = Vt100Backend::new(10, 4, 0);
            for chunk in s4.chunks(chunk_size) {
                vt.process(chunk);
            }
            let plain = vt.render_plain(Some(4));
            let lines: Vec<&str> = plain.lines().collect();
            assert_eq!(
                lines.get(1).copied(),
                Some("中中abcdef"),
                "wrapped wide REP in IRM must insert 4 cells on row 1 (chunk_size={chunk_size})"
            );
            assert_eq!((vt.cursor().row, vt.cursor().col), (1, 4));
        }
    }

    #[test]
    #[serial_test::serial]
    fn theme_matched_osc_10_11_12_defaults_kanagawa_wave_and_supports_overrides() {
        let prev_fg = std::env::var_os(GATO_VT_FG_ENV);
        let prev_bg = std::env::var_os(GATO_VT_BG_ENV);
        let prev_cur = std::env::var_os(GATO_VT_CURSOR_ENV);
        unsafe {
            std::env::remove_var(GATO_VT_FG_ENV);
            std::env::remove_var(GATO_VT_BG_ENV);
            std::env::remove_var(GATO_VT_CURSOR_ENV);
        }
        clear_configured_theme_colors();

        // Default Kanagawa Wave RGB replies for OSC 10, 11, 12.
        let mut vt = Vt100Backend::new(80, 24, 100);
        let eff = vt.process(b"\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]12;?\x07");
        assert_eq!(
            eff.write_pty,
            vec![
                b"\x1b]10;rgb:dcdc/d7d7/baba\x1b\\".to_vec(),
                b"\x1b]11;rgb:1f1f/1f1f/2828\x1b\\".to_vec(),
                b"\x1b]12;rgb:c8c8/c0c0/9393\x1b\\".to_vec(),
            ]
        );

        // Chained query `OSC 10;?;?;?` replies to 10, 11, 12 in order.
        let chained = vt.process(b"\x1b]10;?;?;?\x07");
        assert_eq!(chained.write_pty.len(), 3);
        assert_eq!(chained.write_pty[0], b"\x1b]10;rgb:dcdc/d7d7/baba\x1b\\");
        assert_eq!(chained.write_pty[1], b"\x1b]11;rgb:1f1f/1f1f/2828\x1b\\");
        assert_eq!(chained.write_pty[2], b"\x1b]12;rgb:c8c8/c0c0/9393\x1b\\");

        // Config override (light theme) and env override take precedence properly.
        set_configured_theme_colors(VtThemeColors {
            fg: (0x20, 0x20, 0x20),
            bg: (0xf8, 0xf8, 0xf2),
            cursor: (0x10, 0x20, 0x30),
        });
        let cfg_eff = vt.process(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07");
        assert_eq!(cfg_eff.write_pty[0], b"\x1b]10;rgb:2020/2020/2020\x1b\\");
        assert_eq!(cfg_eff.write_pty[1], b"\x1b]11;rgb:f8f8/f8f8/f2f2\x1b\\");
        assert_eq!(cfg_eff.write_pty[2], b"\x1b]12;rgb:1010/2020/3030\x1b\\");

        unsafe {
            std::env::set_var(GATO_VT_BG_ENV, "#ffffff");
            std::env::set_var(GATO_VT_CURSOR_ENV, "rgb:1212/3434/5656");
        }
        let env_eff = vt.process(b"\x1b]11;?\x07\x1b]12;?\x07");
        assert_eq!(env_eff.write_pty[0], b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
        assert_eq!(env_eff.write_pty[1], b"\x1b]12;rgb:1212/3434/5656\x1b\\");

        // Per-instance override beats global config/env.
        let mut custom = Vt100Backend::new(80, 24, 100).with_theme_colors(VtThemeColors {
            fg: (0xaa, 0xbb, 0xcc),
            bg: (0x11, 0x22, 0x33),
            cursor: (0x44, 0x55, 0x66),
        });
        let inst_eff = custom.process(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07");
        assert_eq!(inst_eff.write_pty[0], b"\x1b]10;rgb:aaaa/bbbb/cccc\x1b\\");
        assert_eq!(inst_eff.write_pty[1], b"\x1b]11;rgb:1111/2222/3333\x1b\\");
        assert_eq!(inst_eff.write_pty[2], b"\x1b]12;rgb:4444/5555/6666\x1b\\");

        // Parse helper edge cases.
        assert_eq!(parse_rgb_color("#abc"), Some((0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_rgb_color("10, 20, 30"), Some((10, 20, 30)));
        assert_eq!(parse_rgb_color("rgb:f/0/a"), Some((0xff, 0x00, 0xaa)));
        assert_eq!(parse_rgb_color("not-a-color"), None);

        // Restore env & global config.
        clear_configured_theme_colors();
        unsafe {
            match prev_fg {
                Some(v) => std::env::set_var(GATO_VT_FG_ENV, v),
                None => std::env::remove_var(GATO_VT_FG_ENV),
            }
            match prev_bg {
                Some(v) => std::env::set_var(GATO_VT_BG_ENV, v),
                None => std::env::remove_var(GATO_VT_BG_ENV),
            }
            match prev_cur {
                Some(v) => std::env::set_var(GATO_VT_CURSOR_ENV, v),
                None => std::env::remove_var(GATO_VT_CURSOR_ENV),
            }
        }
    }

    #[test]
    fn decrqm_xtgettcap_kitty_query_and_reset_terminal_seq() {
        let mut vt = Vt100Backend::new(80, 24, 100);

        // Toggle modes on, then probe via DECRQM (private + ANSI) & Kitty `?u`.
        let eff = vt.process(
            b"\x1b[?2026h\x1b[?2004h\x1b[?1004h\x1b[?1049h\x1b[4h\
              \x1b[?2026$p\x1b[?2004$p\x1b[?1004$p\x1b[?1049$p\x1b[?1$p\x1b[?9999$p\
              \x1b[4$p\x1b[4l\x1b[4$p\x1b[?u",
        );
        assert_eq!(
            eff.write_pty,
            vec![
                b"\x1b[?2026;1$y".to_vec(),
                b"\x1b[?2004;1$y".to_vec(),
                b"\x1b[?1004;1$y".to_vec(),
                b"\x1b[?1049;1$y".to_vec(),
                b"\x1b[?1;2$y".to_vec(),
                b"\x1b[?9999;0$y".to_vec(),
                b"\x1b[4;1$y".to_vec(),
                b"\x1b[4;2$y".to_vec(),
                b"\x1b[?0u".to_vec(),
            ]
        );

        // XTGETTCAP (`DCS + q`) across 1-byte splits, paired with trailing DA1 sentinel.
        // 544e = "TN", 5463 = "Tc", 524742 = "RGB", 6e6f7065 = "nope"
        let query = b"\x1bP+q544e;5463;524742;6e6f7065\x1b\\\x1b[c";
        let mut all_replies = Vec::new();
        for chunk in query.chunks(1) {
            all_replies.extend(vt.process(chunk).write_pty);
        }
        assert_eq!(all_replies.len(), 5, "replies={all_replies:?}");
        assert!(all_replies[0].starts_with(b"\x1bP1+r544e="));
        assert_eq!(all_replies[1], b"\x1bP1+r5463\x1b\\");
        assert_eq!(all_replies[2], b"\x1bP1+r524742=382f382f38\x1b\\");
        assert_eq!(all_replies[3], b"\x1bP0+r6e6f7065\x1b\\");
        assert_eq!(all_replies[4], b"\x1b[?62;22c");

        // Verify RESET_TERMINAL_SEQ constant and reset_wedged_terminal helper.
        assert_eq!(
            RESET_TERMINAL_SEQ,
            "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[>0u"
        );
        vt.process(b"\x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[?1049h\x1b[?2026h\x1b[?25l");
        assert!(vt.modes().alternate_screen);
        assert!(vt.modes().mouse_any);
        assert!(vt.modes().bracketed_paste);
        assert!(vt.modes().synchronized_update);

        let reset_bytes = reset_wedged_terminal(&mut vt);
        assert!(reset_bytes.starts_with(RESET_TERMINAL_SEQ.as_bytes()));
        let m = vt.modes();
        assert!(!m.alternate_screen);
        assert!(!m.mouse_any);
        assert!(!m.mouse_sgr);
        assert!(!m.bracketed_paste);
        assert!(!m.synchronized_update);
        assert!(m.cursor_visible);
    }

    #[test]
    fn osc_7501_133_7_and_9_4_parsing_across_split_chunks_and_arbitration() {
        let mut vt = Vt100Backend::new(80, 24, 100);

        // 1. OSC 7501 capability probe paired with trailing DA1 sentinel (`CSI c`).
        let probe = vt.process(b"\x1b]7501;?\x1b\\\x1b[c");
        assert_eq!(
            probe.write_pty,
            vec![OSC_7501_CAPABILITY_REPLY.to_vec(), b"\x1b[?62;22c".to_vec()]
        );

        // 2. OSC 7501 structured blocked status with base64 msg/title, split 1 byte at a time.
        let msg_b64 = base64::engine::general_purpose::STANDARD.encode("Allow bash: cargo test?");
        let title_b64 = base64::engine::general_purpose::STANDARD.encode("Claude Code");
        let seq7501 = format!(
            "\x1b]7501;state=blocked:kind=permission:app=claude:id=sub/1:progress=50:title={title_b64}:msg={msg_b64}\x1b\\"
        );
        let mut got_status = None;
        for chunk in seq7501.as_bytes().chunks(3) {
            let e = vt.process(chunk);
            if e.program_status.is_some() {
                got_status = e.program_status;
            }
        }
        assert_eq!(
            got_status,
            Some(ProgramStatus {
                state: ProgramStatusState::Blocked,
                blocked_kind: Some(ProgramBlockedKind::Permission),
                app: Some("claude".into()),
                id: Some("sub/1".into()),
                progress: Some(50),
                title: Some("Claude Code".into()),
                msg: Some("Allow bash: cargo test?".into()),
            })
        );

        // Clear action
        let clear_eff = vt.process(b"\x1b]7501;state=clear\x07");
        assert_eq!(
            clear_eff.program_status.map(|s| s.state),
            Some(ProgramStatusState::Clear)
        );

        // 3. OSC 133 A/B/C/D sequence ordering + exit codes.
        let eff133 = vt.process(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\x1b]133;C\x07out\x1b]133;D;0\x1b\\\x1b]133;D;130\x07\x1b]133;D\x07");
        assert_eq!(
            eff133.osc133,
            vec![
                Osc133Event::PromptStart,
                Osc133Event::CommandStart,
                Osc133Event::CommandExecuted,
                Osc133Event::CommandFinished { exit_code: Some(0) },
                Osc133Event::CommandFinished {
                    exit_code: Some(130)
                },
                Osc133Event::CommandFinished { exit_code: None },
            ]
        );

        // 4. OSC 7 CWD percent-decoding across split chunks.
        let osc7 = b"\x1b]7;file://macbook.local/Users/dev/My%20Repo/caf%C3%A9\x07";
        let mut got_cwd = None;
        for chunk in osc7.chunks(5) {
            let e = vt.process(chunk);
            if e.cwd.is_some() {
                got_cwd = e.cwd;
            }
        }
        assert_eq!(got_cwd.as_deref(), Some("/Users/dev/My Repo/café"));
        assert_eq!(
            parse_osc7_cwd(b"file:///tmp/plain"),
            Some("/tmp/plain".into())
        );
        assert_eq!(parse_osc7_cwd(b"https://example.com/a"), None);

        // 5. OSC 9;4 progress bar states + ignoring plain iTerm2 OSC 9 notifications.
        assert_eq!(
            vt.process(b"\x1b]9;Build finished!\x07").progress,
            None,
            "plain OSC 9 notification must not parse as OSC 9;4 progress"
        );
        assert_eq!(
            vt.process(b"\x1b]9;4;1;42\x07").progress,
            Some(TerminalProgress {
                state: ProgressState::Normal,
                percent: Some(42),
            })
        );
        assert_eq!(
            vt.process(b"\x1b]9;4;1;250\x1b\\").progress,
            Some(TerminalProgress {
                state: ProgressState::Normal,
                percent: Some(100),
            })
        );
        assert_eq!(
            vt.process(b"\x1b]9;4;2;80\x07").progress,
            Some(TerminalProgress {
                state: ProgressState::Error,
                percent: Some(80),
            })
        );
        assert_eq!(
            vt.process(b"\x1b]9;4;3\x07").progress,
            Some(TerminalProgress {
                state: ProgressState::Indeterminate,
                percent: None,
            })
        );
        assert_eq!(
            vt.process(b"\x1b]9;4;4;55\x07").progress,
            Some(TerminalProgress {
                state: ProgressState::Paused,
                percent: Some(55),
            })
        );
        assert_eq!(
            vt.process(b"\x1b]9;4;0\x07").progress,
            Some(TerminalProgress {
                state: ProgressState::Hidden,
                percent: None,
            })
        );

        // 6. CommandFinishArbiter foreground-process arbitration.
        let working = ProgramStatus {
            state: ProgramStatusState::Working,
            blocked_kind: None,
            app: Some("claude".into()),
            id: None,
            progress: None,
            title: None,
            msg: None,
        };
        assert!(is_shell_process("zsh"));
        assert!(is_shell_process("-bash"));
        assert!(is_shell_process("/bin/fish"));
        assert!(!is_shell_process("claude"));
        assert!(!is_shell_process("node"));

        // Nested TUI in alt-screen -> suppressed.
        assert_eq!(
            CommandFinishArbiter::arbitrate(Some(0), Some("zsh"), true, Some(&working)),
            CommandFinishDecision::SuppressedAltScreen
        );
        // Active non-shell agent foreground emitting 133;D -> suppressed (keeps Working status!).
        assert_eq!(
            CommandFinishArbiter::arbitrate(Some(0), Some("claude"), false, Some(&working)),
            CommandFinishDecision::SuppressedNonShellForeground
        );
        // Unknown foreground while agent status is active -> fail-safe suppressed.
        assert_eq!(
            CommandFinishArbiter::arbitrate(Some(0), None, false, Some(&working)),
            CommandFinishDecision::SuppressedNonShellForeground
        );
        // Interactive shell back in foreground -> accepted & retires stale Working status.
        assert_eq!(
            CommandFinishArbiter::arbitrate(Some(0), Some("-zsh"), false, Some(&working)),
            CommandFinishDecision::Accepted {
                exit_code: Some(0),
                retire_program_status: true,
            }
        );
        // Shell in foreground with no active status -> accepted without retirement.
        assert_eq!(
            CommandFinishArbiter::arbitrate(Some(1), Some("bash"), false, None),
            CommandFinishDecision::Accepted {
                exit_code: Some(1),
                retire_program_status: false,
            }
        );
    }
}
