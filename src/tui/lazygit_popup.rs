//! Floating interactive `lazygit` popup window backed by an embedded PTY and
//! `vt100` terminal emulator.
//!
//! Spawns `lazygit` directly inside the active session's git repository without
//! leaving Gato or detaching tmux, renders the live VT grid inside a centered
//! Kanagawa rounded frame, forwards keyboard + SGR 1006 mouse events, and
//! cleanly kills & reaps the child process on drop.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear};
use tokio::sync::Notify;

use super::styles::Theme;

const LAZYGIT_NOT_FOUND_MSG: &str =
    "lazygit not found — install with: brew install lazygit (macOS) or apt/pacman install lazygit";

const LAZYGIT_OVERLAY_FILENAME: &str = "gato-lazygit-popup.yml";
const LAZYGIT_OVERLAY_YAML: &str = "\
quitOnTopLevelReturn: true
confirmOnQuit: false
keybinding:
  universal:
    quit: q
    return: <esc>
";

/// Cached resolved `lazygit` executable path (only caches `Ok` results so
/// installing `lazygit` later works without restarting Gato).
static LAZYGIT_BIN_CACHE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Floating interactive `lazygit` session rendered over the TUI.
pub(crate) struct LazygitPopup {
    title: String,
    branch: Option<String>,
    parser: Arc<Mutex<vt100::Parser>>,
    exited: Arc<AtomicBool>,
    seen_output: Arc<AtomicBool>,
    cursor_hidden: Arc<AtomicBool>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    pty_size: Arc<Mutex<(u16, u16)>>,
    outer_area: Rect,
    inner_area: Rect,
    close_btn_area: Rect,
}

impl LazygitPopup {
    /// Resolve the git root for `project_path` and launch an interactive
    /// `lazygit` instance inside a PTY sized to `(cols, rows)`.
    pub(crate) fn open(
        project_path: &Path,
        session_title: &str,
        branch: Option<String>,
        cols: u16,
        rows: u16,
        wake: Arc<Notify>,
    ) -> Result<Self, String> {
        let lazygit_bin = resolve_lazygit_bin()?;
        let repo_root = resolve_git_root(project_path);

        let display_title = if !session_title.trim().is_empty() {
            session_title.trim().to_string()
        } else {
            repo_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("repo")
                .to_string()
        };

        let init_cols = cols.max(2);
        let init_rows = rows.max(2);

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: init_rows,
                cols: init_cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("Failed to open PTY for lazygit: {e}"))?;

        let mut cmd = CommandBuilder::new(&lazygit_bin);
        if let Some(ucf) = prepare_lazygit_ucf_arg() {
            cmd.arg("-ucf");
            cmd.arg(ucf);
        }
        cmd.cwd(&repo_root);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        struct ChildCleanupGuard(Option<Box<dyn Child + Send + Sync>>);
        impl Drop for ChildCleanupGuard {
            fn drop(&mut self) {
                if let Some(mut child) = self.0.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }

        let mut child_guard = ChildCleanupGuard(Some(
            pair.slave
                .spawn_command(cmd)
                .map_err(|e| format!("Failed to launch lazygit: {e}"))?,
        ));
        // Drop the slave handle in the parent so the master reader gets an
        // immediate EOF as soon as `lazygit` exits.
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("Failed to read lazygit PTY: {e}"))?;
        let writer =
            Arc::new(Mutex::new(pair.master.take_writer().map_err(|e| {
                format!("Failed to open lazygit PTY writer: {e}")
            })?));

        let parser = Arc::new(Mutex::new(vt100::Parser::new(init_rows, init_cols, 0)));
        let exited = Arc::new(AtomicBool::new(false));
        let seen_output = Arc::new(AtomicBool::new(false));
        let cursor_hidden = Arc::new(AtomicBool::new(false));
        let pty_size = Arc::new(Mutex::new((init_cols, init_rows)));

        let parser_bg = Arc::clone(&parser);
        let exited_bg = Arc::clone(&exited);
        let seen_output_bg = Arc::clone(&seen_output);
        let cursor_hidden_bg = Arc::clone(&cursor_hidden);
        let writer_bg = Arc::clone(&writer);
        let pty_size_bg = Arc::clone(&pty_size);
        let wake_bg = Arc::clone(&wake);

        std::thread::Builder::new()
            .name("gato-lazygit-pty".to_string())
            .spawn(move || {
                let mut buf = [0u8; 8192];
                let mut query_tail = Vec::new();
                let mut saw_output = false;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let cursor_1based = if let Ok(mut p) = parser_bg.lock() {
                                p.process(&buf[..n]);
                                let screen = p.screen();
                                cursor_hidden_bg.store(screen.hide_cursor(), Ordering::Release);
                                let (r, c) = screen.cursor_position();
                                (r.saturating_add(1), c.saturating_add(1))
                            } else {
                                (1, 1)
                            };
                            if !saw_output {
                                seen_output_bg.store(true, Ordering::Release);
                                saw_output = true;
                            }
                            let (cols, rows) = pty_size_bg
                                .lock()
                                .map(|sz| *sz)
                                .unwrap_or((init_cols, init_rows));
                            let replies = terminal_query_responses(
                                &buf[..n],
                                &mut query_tail,
                                cols,
                                rows,
                                cursor_1based,
                            );
                            if !replies.is_empty() {
                                if let Ok(mut w) = writer_bg.lock() {
                                    let _ = w.write_all(&replies);
                                    let _ = w.flush();
                                }
                            }
                            wake_bg.notify_one();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                exited_bg.store(true, Ordering::Release);
                wake_bg.notify_one();
            })
            .map_err(|e| format!("Failed to spawn lazygit reader thread: {e}"))?;

        let child = child_guard
            .0
            .take()
            .expect("child cleanup guard still holds spawned child");
        Ok(Self {
            title: display_title,
            branch: branch.filter(|b| !b.trim().is_empty()),
            parser,
            exited,
            seen_output,
            cursor_hidden,
            writer,
            master: pair.master,
            child,
            pty_size,
            outer_area: Rect::default(),
            inner_area: Rect::default(),
            close_btn_area: Rect::default(),
        })
    }

    /// Last rendered outer border rectangle of the floating popup.
    pub(crate) fn outer_area(&self) -> Rect {
        self.outer_area
    }

    /// Returns `true` once the underlying `lazygit` process has exited (EOF).
    pub(crate) fn is_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// Handle a keyboard event. Returns `true` when the popup should close
    /// (`Ctrl+G`, or plain `q` outside active text inputs), otherwise forwards
    /// the encoded VT bytes to the PTY.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> bool {
        let seen_output = self.seen_output.load(Ordering::Acquire);
        let cursor_hidden = self.cursor_hidden.load(Ordering::Acquire);
        if should_close_on_key(key, seen_output, cursor_hidden) {
            return true;
        }
        if let Some(bytes) = encode_key_event(key) {
            if let Ok(mut w) = self.writer.lock() {
                let _ = w.write_all(&bytes);
                let _ = w.flush();
            }
        }
        false
    }

    /// Handle a mouse event. Returns `true` when the popup should close
    /// (left-click on `[ × ]` button or outside the popup frame), otherwise
    /// translates inner clicks/drags/scrolls into SGR 1006 sequences for PTY.
    pub(crate) fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        if should_close_on_mouse(mouse, self.outer_area, self.close_btn_area) {
            return true;
        }
        let mouse_mode = self
            .parser
            .lock()
            .ok()
            .map(|p| p.screen().mouse_protocol_mode())
            .unwrap_or(vt100::MouseProtocolMode::None);
        if let Some(seq) = encode_sgr_mouse(mouse, self.inner_area, mouse_mode) {
            if let Ok(mut w) = self.writer.lock() {
                let _ = w.write_all(seq.as_bytes());
                let _ = w.flush();
            }
        }
        false
    }

    /// Render the floating `lazygit` popup centered over `full_area`.
    pub(crate) fn render(&mut self, frame: &mut Frame, full_area: Rect, theme: &Theme) {
        if full_area.width < 4 || full_area.height < 4 {
            self.outer_area = Rect::default();
            self.inner_area = Rect::default();
            self.close_btn_area = Rect::default();
            return;
        }

        // Gently dim the underlying dashboard backdrop so the floating window pops.
        {
            let buf = frame.buffer_mut();
            for y in full_area.y..full_area.bottom() {
                for x in full_area.x..full_area.right() {
                    let cell = &mut buf[(x, y)];
                    cell.set_style(cell.style().add_modifier(Modifier::DIM));
                }
            }
        }

        let outer = popup_rect(full_area);
        self.outer_area = outer;
        frame.render_widget(Clear, outer);

        let mut left_spans = vec![
            Span::styled(" lazygit ", Style::default().fg(theme.accent).bold()),
            Span::styled("· ", Style::default().fg(theme.border)),
            Span::styled(self.title.as_str(), Style::default().fg(theme.text).bold()),
        ];
        if let Some(ref branch) = self.branch {
            left_spans.push(Span::styled(" · ", Style::default().fg(theme.border)));
            left_spans.push(Span::styled(
                branch.as_str(),
                Style::default().fg(theme.branch),
            ));
        }
        left_spans.push(Span::raw(" "));

        let right_title = Line::from(vec![
            Span::styled(
                " Esc / q / Ctrl+G close ",
                Style::default().fg(theme.dimmed),
            ),
            Span::styled(" × ", Style::default().fg(theme.error).bold()),
        ])
        .right_aligned();

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent).bg(theme.sidebar_bg()))
            .style(Style::default().bg(theme.sidebar_bg()))
            .title_top(Line::from(left_spans))
            .title_top(right_title);

        let inner = block.inner(outer);
        frame.render_widget(block, outer);

        self.inner_area = inner;
        self.close_btn_area = close_button_rect(outer);

        if inner.width == 0 || inner.height == 0 {
            return;
        }

        // Lazily resize PTY + vt100 grid ONLY when the inner dimensions change.
        let current_size = self.pty_size.lock().map(|sz| *sz).unwrap_or((0, 0));
        if (inner.width, inner.height) != current_size {
            let _ = self.master.resize(PtySize {
                rows: inner.height,
                cols: inner.width,
                pixel_width: 0,
                pixel_height: 0,
            });
            if let Ok(mut parser) = self.parser.lock() {
                parser.screen_mut().set_size(inner.height, inner.width);
            }
            if let Ok(mut sz) = self.pty_size.lock() {
                *sz = (inner.width, inner.height);
            }
        }

        let default_bg = theme.sidebar_bg();
        let cursor_pos = if let Ok(parser) = self.parser.lock() {
            let screen = parser.screen();
            paint_vt100_screen(screen, inner, frame.buffer_mut(), default_bg);
            if !screen.hide_cursor() {
                let (cy, cx) = screen.cursor_position();
                if cx < inner.width && cy < inner.height {
                    Some((inner.x.saturating_add(cx), inner.y.saturating_add(cy)))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some((cx, cy)) = cursor_pos {
            frame.set_cursor_position((cx, cy));
        }
    }
}

impl Drop for LazygitPopup {
    fn drop(&mut self) {
        self.exited.store(true, Ordering::Release);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn resolve_lazygit_bin() -> Result<PathBuf, String> {
    if let Ok(guard) = LAZYGIT_BIN_CACHE.lock() {
        if let Some(ref cached) = *guard {
            if cached.is_file() {
                return Ok(cached.clone());
            }
        }
    }
    let found = which::which("lazygit").map_err(|_| LAZYGIT_NOT_FOUND_MSG.to_string())?;
    if let Ok(mut guard) = LAZYGIT_BIN_CACHE.lock() {
        *guard = Some(found.clone());
    }
    Ok(found)
}

/// Walk `project_path.ancestors()` looking for a `.git` directory or worktree
/// `.git` file (~0.01ms, zero subprocesses on the UI thread). Falls back to
/// `project_path` if no git root is found.
fn resolve_git_root(project_path: &Path) -> PathBuf {
    for dir in project_path.ancestors() {
        if dir.join(".git").exists() {
            return dir.to_path_buf();
        }
    }
    project_path.to_path_buf()
}

/// Scan a PTY output chunk for terminal capability/geometry queries emitted by
/// TUI clients (notably `tcell` inside `lazygit`, which sends `\x1b[18t` +
/// `\x1b[c` at startup and blocks 1s if unanswered) and produce immediate VT
/// responses. Preserves trailing incomplete CSI prefixes in `tail` so queries
/// split across `read()` boundaries are still recognized.
///
/// `cursor_1based` is `(row, col)` (1-based) for `\x1b[6n` DSR replies.
fn terminal_query_responses(
    chunk: &[u8],
    tail: &mut Vec<u8>,
    cols: u16,
    rows: u16,
    cursor_1based: (u16, u16),
) -> Vec<u8> {
    if tail.is_empty() && !chunk.contains(&0x1b) {
        return Vec::new();
    }

    let combined;
    let data: &[u8] = if tail.is_empty() {
        chunk
    } else {
        let mut v = std::mem::take(tail);
        v.extend_from_slice(chunk);
        combined = v;
        &combined
    };

    let mut out = Vec::new();
    let len = data.len();
    let mut i = 0usize;
    while i < len {
        if data[i] != 0x1b {
            i += 1;
            continue;
        }
        if i + 1 == len {
            tail.extend_from_slice(&data[i..]);
            break;
        }
        if data[i + 1] != b'[' {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        while j < len && (0x20..=0x3f).contains(&data[j]) {
            j += 1;
        }
        if j == len {
            // Longest recognized query is 5 bytes (`\x1b[18t` / `\x1b[>0c`);
            // keep only short incomplete prefixes so malformed output can't grow `tail`.
            if len - i <= 8 {
                tail.extend_from_slice(&data[i..]);
            }
            break;
        }
        if (0x40..=0x7e).contains(&data[j]) {
            match &data[i..=j] {
                b"\x1b[18t" => {
                    out.extend_from_slice(format!("\x1b[8;{rows};{cols}t").as_bytes());
                }
                b"\x1b[c" | b"\x1b[0c" => {
                    out.extend_from_slice(b"\x1b[?62;22c");
                }
                b"\x1b[>c" | b"\x1b[>0c" => {
                    out.extend_from_slice(b"\x1b[>0;276;0c");
                }
                b"\x1b[6n" => {
                    let (row, col) = cursor_1based;
                    out.extend_from_slice(format!("\x1b[{row};{col}R").as_bytes());
                }
                _ => {}
            }
            i = j + 1;
        } else {
            i = j;
        }
    }
    out
}

/// Write (or reuse) the tiny lazygit overlay YAML that lets `Esc` exit from top
/// level (while still dismissing inner modals) and lets `q` quit immediately
/// without a confirmation prompt.
fn ensure_lazygit_overlay_config(overlay_path: &Path) -> Option<PathBuf> {
    if std::fs::read_to_string(overlay_path)
        .ok()
        .is_some_and(|existing| existing == LAZYGIT_OVERLAY_YAML)
    {
        return Some(overlay_path.to_path_buf());
    }
    std::fs::write(overlay_path, LAZYGIT_OVERLAY_YAML).ok()?;
    Some(overlay_path.to_path_buf())
}

/// Build the comma-separated `-ucf` config list for `lazygit`, placing any
/// existing user config(s) *before* `overlay_path` so user themes and custom
/// keybindings are preserved while our popup quit settings take precedence.
/// Returns `None` if `overlay_path` or a selected user config path cannot be
/// represented cleanly without commas.
fn build_lazygit_ucf_arg(
    lg_config_env: Option<&str>,
    default_candidates: &[PathBuf],
    overlay_path: &Path,
) -> Option<String> {
    let overlay_str = overlay_path.to_str()?;
    if overlay_str.is_empty() || overlay_str.contains(',') {
        return None;
    }

    let mut paths: Vec<String> = Vec::new();
    if let Some(env_val) = lg_config_env.map(str::trim).filter(|s| !s.is_empty()) {
        for entry in env_val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if entry != overlay_str {
                paths.push(entry.to_string());
            }
        }
    } else if let Some(user_cfg) = default_candidates.iter().find(|p| p.is_file()) {
        let user_str = user_cfg.to_str()?;
        if user_str.contains(',') {
            return None;
        }
        if !user_str.is_empty() && user_str != overlay_str {
            paths.push(user_str.to_string());
        }
    }

    paths.push(overlay_str.to_string());
    Some(paths.join(","))
}

fn prepare_lazygit_ucf_arg() -> Option<String> {
    let overlay =
        ensure_lazygit_overlay_config(&std::env::temp_dir().join(LAZYGIT_OVERLAY_FILENAME))?;
    let env_val = std::env::var("LG_CONFIG_FILE").ok();
    let mut candidates = Vec::new();
    if let Some(cfg) = dirs::config_dir() {
        candidates.push(cfg.join("lazygit").join("config.yml"));
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".config").join("lazygit").join("config.yml"));
    }
    build_lazygit_ucf_arg(env_val.as_deref(), &candidates, &overlay)
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.right()
        && row >= rect.y
        && row < rect.bottom()
}

/// Compute a centered `90% × 88%` popup rect (min `40×12`, clamped to `full_area`).
fn popup_rect(full_area: Rect) -> Rect {
    let target_w = ((u32::from(full_area.width) * 90) / 100) as u16;
    let target_h = ((u32::from(full_area.height) * 88) / 100) as u16;
    let w = target_w.max(40).min(full_area.width);
    let h = target_h.max(12).min(full_area.height);
    let x = full_area
        .x
        .saturating_add(full_area.width.saturating_sub(w) / 2);
    let y = full_area
        .y
        .saturating_add(full_area.height.saturating_sub(h) / 2);
    Rect::new(x, y, w, h)
}

/// Hit-test rect for the top-right ` × ` close button on the popup's top border.
fn close_button_rect(outer: Rect) -> Rect {
    if outer.width < 5 || outer.height == 0 {
        return Rect::default();
    }
    // Right-aligned title ends immediately before the top-right corner cell.
    let btn_w = 3u16;
    let x = outer.right().saturating_sub(1 + btn_w);
    Rect::new(x, outer.y, btn_w, 1)
}

/// Returns `true` when `key` represents `Ctrl+G` (including raw ASCII BEL
/// `0x07` sent by some legacy terminals/SSH hops) without `Alt`.
pub(crate) fn is_ctrl_g_key(key: KeyEvent) -> bool {
    !key.modifiers.contains(KeyModifiers::ALT)
        && (matches!(key.code, KeyCode::Char('\x07'))
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('g' | 'G'))))
}

/// Whether `key` should close the popup directly on the host side.
///
/// - `Ctrl+G` (including raw ASCII BEL `0x07`, without `Alt`) always closes the popup.
/// - Plain `q` closes when either no PTY output has arrived yet or `lazygit`
///   currently has the terminal cursor hidden (`\x1b[?25l`), which is true on
///   every panel/diff/staging/non-git-prompt view and false whenever a text
///   input (commit message, search `/`, rename, `$EDITOR`) is active.
fn should_close_on_key(key: KeyEvent, seen_output: bool, cursor_hidden: bool) -> bool {
    if is_ctrl_g_key(key) {
        return true;
    }
    if key.modifiers.is_empty() && matches!(key.code, KeyCode::Char('q')) {
        return !seen_output || cursor_hidden;
    }
    false
}

/// Whether `mouse` should close the popup (left-click on `[ × ]` or outside `outer_area`).
fn should_close_on_mouse(mouse: MouseEvent, outer_area: Rect, close_btn_area: Rect) -> bool {
    if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
        return false;
    }
    if rect_contains(close_btn_area, mouse.column, mouse.row) {
        return true;
    }
    outer_area.width > 0
        && outer_area.height > 0
        && !rect_contains(outer_area, mouse.column, mouse.row)
}

/// Encode a `crossterm::event::KeyEvent` into VT/xterm input bytes for a child PTY.
fn encode_key_event(key: KeyEvent) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    let mut out = Vec::with_capacity(8);
    match key.code {
        KeyCode::Enter => {
            if alt {
                out.push(0x1b);
            }
            out.push(b'\r');
        }
        KeyCode::Tab => {
            out.push(b'\t');
        }
        KeyCode::BackTab => {
            out.extend_from_slice(b"\x1b[Z");
        }
        KeyCode::Backspace => {
            if alt {
                out.push(0x1b);
            }
            out.push(0x7f);
        }
        KeyCode::Esc => {
            out.push(0x1b);
        }
        KeyCode::Up => encode_csi_cursor(&mut out, b'A', shift, alt, ctrl),
        KeyCode::Down => encode_csi_cursor(&mut out, b'B', shift, alt, ctrl),
        KeyCode::Right => encode_csi_cursor(&mut out, b'C', shift, alt, ctrl),
        KeyCode::Left => encode_csi_cursor(&mut out, b'D', shift, alt, ctrl),
        KeyCode::Home => encode_csi_cursor(&mut out, b'H', shift, alt, ctrl),
        KeyCode::End => encode_csi_cursor(&mut out, b'F', shift, alt, ctrl),
        KeyCode::PageUp => encode_csi_tilde(&mut out, 5, shift, alt, ctrl),
        KeyCode::PageDown => encode_csi_tilde(&mut out, 6, shift, alt, ctrl),
        KeyCode::Delete => encode_csi_tilde(&mut out, 3, shift, alt, ctrl),
        KeyCode::Insert => encode_csi_tilde(&mut out, 2, shift, alt, ctrl),
        KeyCode::F(n) => {
            let seq: &[u8] = match n {
                1 => b"\x1bOP",
                2 => b"\x1bOQ",
                3 => b"\x1bOR",
                4 => b"\x1bOS",
                5 => b"\x1b[15~",
                6 => b"\x1b[17~",
                7 => b"\x1b[18~",
                8 => b"\x1b[19~",
                9 => b"\x1b[20~",
                10 => b"\x1b[21~",
                11 => b"\x1b[23~",
                12 => b"\x1b[24~",
                _ => return None,
            };
            out.extend_from_slice(seq);
        }
        KeyCode::Char(c) => {
            if ctrl {
                let ctrl_byte = match c {
                    'a'..='z' => Some((c as u8) - b'a' + 1),
                    'A'..='Z' => Some((c as u8) - b'A' + 1),
                    '@' | ' ' => Some(0x00),
                    '[' => Some(0x1b),
                    '\\' => Some(0x1c),
                    ']' => Some(0x1d),
                    '^' => Some(0x1e),
                    '_' | '/' => Some(0x1f),
                    _ => None,
                };
                let b = ctrl_byte?;
                if alt {
                    out.push(0x1b);
                }
                out.push(b);
            } else {
                if alt {
                    out.push(0x1b);
                }
                let mut utf8 = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes());
            }
        }
        _ => return None,
    }
    Some(out)
}

fn xterm_modifier_param(shift: bool, alt: bool, ctrl: bool) -> u8 {
    let mut param = 1u8;
    if shift {
        param += 1;
    }
    if alt {
        param += 2;
    }
    if ctrl {
        param += 4;
    }
    param
}

fn encode_csi_cursor(out: &mut Vec<u8>, final_byte: u8, shift: bool, alt: bool, ctrl: bool) {
    let m = xterm_modifier_param(shift, alt, ctrl);
    if m == 1 {
        out.extend_from_slice(&[0x1b, b'[', final_byte]);
    } else {
        out.extend_from_slice(format!("\x1b[1;{m}{}", final_byte as char).as_bytes());
    }
}

fn encode_csi_tilde(out: &mut Vec<u8>, code: u8, shift: bool, alt: bool, ctrl: bool) {
    let m = xterm_modifier_param(shift, alt, ctrl);
    if m == 1 {
        out.extend_from_slice(format!("\x1b[{code}~").as_bytes());
    } else {
        out.extend_from_slice(format!("\x1b[{code};{m}~").as_bytes());
    }
}

/// Translate a `crossterm::event::MouseEvent` inside `inner_area` into an SGR
/// 1006 escape sequence (`\x1b[<btn;col;rowM` or `m`) using 1-based inner coords.
fn encode_sgr_mouse(
    mouse: MouseEvent,
    inner_area: Rect,
    mouse_mode: vt100::MouseProtocolMode,
) -> Option<String> {
    if !rect_contains(inner_area, mouse.column, mouse.row) {
        return None;
    }
    if mouse_mode == vt100::MouseProtocolMode::None {
        return None;
    }

    let (base_btn, suffix) = match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => (0u8, 'M'),
        MouseEventKind::Down(MouseButton::Middle) => (1, 'M'),
        MouseEventKind::Down(MouseButton::Right) => (2, 'M'),
        MouseEventKind::Up(MouseButton::Left) => (0, 'm'),
        MouseEventKind::Up(MouseButton::Middle) => (1, 'm'),
        MouseEventKind::Up(MouseButton::Right) => (2, 'm'),
        MouseEventKind::Drag(MouseButton::Left)
            if matches!(
                mouse_mode,
                vt100::MouseProtocolMode::ButtonMotion | vt100::MouseProtocolMode::AnyMotion
            ) =>
        {
            (32, 'M')
        }
        MouseEventKind::Drag(MouseButton::Middle)
            if matches!(
                mouse_mode,
                vt100::MouseProtocolMode::ButtonMotion | vt100::MouseProtocolMode::AnyMotion
            ) =>
        {
            (33, 'M')
        }
        MouseEventKind::Drag(MouseButton::Right)
            if matches!(
                mouse_mode,
                vt100::MouseProtocolMode::ButtonMotion | vt100::MouseProtocolMode::AnyMotion
            ) =>
        {
            (34, 'M')
        }
        MouseEventKind::Moved if mouse_mode == vt100::MouseProtocolMode::AnyMotion => (35, 'M'),
        MouseEventKind::ScrollUp => (64, 'M'),
        MouseEventKind::ScrollDown => (65, 'M'),
        MouseEventKind::ScrollLeft => (66, 'M'),
        MouseEventKind::ScrollRight => (67, 'M'),
        _ => return None,
    };

    let mut code = base_btn;
    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
        code |= 4;
    }
    if mouse.modifiers.contains(KeyModifiers::ALT) {
        code |= 8;
    }
    if mouse.modifiers.contains(KeyModifiers::CONTROL) {
        code |= 16;
    }

    let col = mouse.column.saturating_sub(inner_area.x).saturating_add(1);
    let row = mouse.row.saturating_sub(inner_area.y).saturating_add(1);
    Some(format!("\x1b[<{code};{col};{row}{suffix}"))
}

/// Convert a `vt100::Color` into a `ratatui::style::Color`.
fn vt100_color_to_ratatui(color: vt100::Color, default_color: Color) -> Color {
    match color {
        vt100::Color::Default => default_color,
        vt100::Color::Idx(idx) => Color::Indexed(idx),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Paint every cell of `screen` into `buf` clipped to `inner`.
fn paint_vt100_screen(screen: &vt100::Screen, inner: Rect, buf: &mut Buffer, default_bg: Color) {
    for r in 0..inner.height {
        let y = inner.y.saturating_add(r);
        for c in 0..inner.width {
            let x = inner.x.saturating_add(c);
            let Some(vt_cell) = screen.cell(r, c) else {
                continue;
            };
            if vt_cell.is_wide_continuation() {
                continue;
            }
            let fg = vt100_color_to_ratatui(vt_cell.fgcolor(), Color::Reset);
            let bg = vt100_color_to_ratatui(vt_cell.bgcolor(), default_bg);
            let mut style = Style::default().fg(fg).bg(bg);
            if vt_cell.bold() {
                style = style.add_modifier(Modifier::BOLD);
            }
            if vt_cell.dim() {
                style = style.add_modifier(Modifier::DIM);
            }
            if vt_cell.italic() {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if vt_cell.underline() {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            if vt_cell.inverse() {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let sym = vt_cell.contents();
            let dst = &mut buf[(x, y)];
            dst.set_symbol(if sym.is_empty() { " " } else { sym });
            dst.set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    #[test]
    fn key_encoding_covers_printable_navigation_ctrl_and_alt() {
        assert_eq!(
            encode_key_event(key(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(b"q".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Char('é'), KeyModifiers::NONE)),
            Some("é".as_bytes().to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Enter, KeyModifiers::NONE)),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Tab, KeyModifiers::NONE)),
            Some(b"\t".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Backspace, KeyModifiers::NONE)),
            Some(vec![0x7f])
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Esc, KeyModifiers::NONE)),
            Some(vec![0x1b])
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Up, KeyModifiers::NONE)),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Down, KeyModifiers::NONE)),
            Some(b"\x1b[B".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Right, KeyModifiers::NONE)),
            Some(b"\x1b[C".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Left, KeyModifiers::NONE)),
            Some(b"\x1b[D".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Home, KeyModifiers::NONE)),
            Some(b"\x1b[H".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::End, KeyModifiers::NONE)),
            Some(b"\x1b[F".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::PageUp, KeyModifiers::NONE)),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::PageDown, KeyModifiers::NONE)),
            Some(b"\x1b[6~".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Delete, KeyModifiers::NONE)),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Char('z'), KeyModifiers::CONTROL)),
            Some(vec![0x1a])
        );
        assert_eq!(
            encode_key_event(key(KeyCode::Char('x'), KeyModifiers::ALT)),
            Some(b"\x1bx".to_vec())
        );
    }

    #[test]
    fn sgr_mouse_translation_and_close_hit_testing() {
        let outer = popup_rect(Rect::new(0, 0, 100, 40));
        // 90% x 88% of 100x40 = 90x35 centered at (5, 2)
        assert_eq!(outer, Rect::new(5, 2, 90, 35));
        let inner = Rect::new(outer.x + 1, outer.y + 1, outer.width - 2, outer.height - 2);
        let close_btn = close_button_rect(outer);
        assert_eq!(close_btn, Rect::new(outer.right() - 4, outer.y, 3, 1));

        // Clicking `[ × ]` closes the popup.
        assert!(should_close_on_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                close_btn.x + 1,
                close_btn.y,
                KeyModifiers::NONE,
            ),
            outer,
            close_btn,
        ));
        // Clicking outside the popup closes it.
        assert!(should_close_on_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                1,
                1,
                KeyModifiers::NONE
            ),
            outer,
            close_btn,
        ));
        // Clicking inside does NOT close it.
        assert!(!should_close_on_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                inner.x + 3,
                inner.y + 4,
                KeyModifiers::NONE,
            ),
            outer,
            close_btn,
        ));
        // Non-left-down outside does NOT close it.
        assert!(!should_close_on_mouse(
            mouse(MouseEventKind::Moved, 1, 1, KeyModifiers::NONE),
            outer,
            close_btn,
        ));

        // Inner coordinates translate to 1-based SGR 1006 sequences.
        let down = mouse(
            MouseEventKind::Down(MouseButton::Left),
            inner.x + 4,
            inner.y + 2,
            KeyModifiers::NONE,
        );
        assert_eq!(
            encode_sgr_mouse(down, inner, vt100::MouseProtocolMode::PressRelease),
            Some("\x1b[<0;5;3M".to_string())
        );
        let up = mouse(
            MouseEventKind::Up(MouseButton::Left),
            inner.x + 4,
            inner.y + 2,
            KeyModifiers::NONE,
        );
        assert_eq!(
            encode_sgr_mouse(up, inner, vt100::MouseProtocolMode::PressRelease),
            Some("\x1b[<0;5;3m".to_string())
        );
        let scroll = mouse(
            MouseEventKind::ScrollDown,
            inner.x,
            inner.y,
            KeyModifiers::NONE,
        );
        assert_eq!(
            encode_sgr_mouse(scroll, inner, vt100::MouseProtocolMode::PressRelease),
            Some("\x1b[<65;1;1M".to_string())
        );
        let drag = mouse(
            MouseEventKind::Drag(MouseButton::Left),
            inner.x + 1,
            inner.y + 1,
            KeyModifiers::NONE,
        );
        assert_eq!(
            encode_sgr_mouse(drag, inner, vt100::MouseProtocolMode::ButtonMotion),
            Some("\x1b[<32;2;2M".to_string())
        );
        // When mouse protocol is disabled, no SGR bytes are emitted.
        assert_eq!(
            encode_sgr_mouse(down, inner, vt100::MouseProtocolMode::None),
            None
        );
    }

    #[test]
    fn vt100_color_mapping_and_screen_paint_preserve_styles() {
        assert_eq!(
            vt100_color_to_ratatui(vt100::Color::Default, Color::Rgb(31, 31, 40)),
            Color::Rgb(31, 31, 40)
        );
        assert_eq!(
            vt100_color_to_ratatui(vt100::Color::Idx(42), Color::Reset),
            Color::Indexed(42)
        );
        assert_eq!(
            vt100_color_to_ratatui(vt100::Color::Rgb(126, 156, 216), Color::Reset),
            Color::Rgb(126, 156, 216)
        );

        let mut parser = vt100::Parser::new(4, 12, 0);
        parser.process(b"\x1b[1;3;4;38;2;230;195;132;48;5;235mHi\x1b[0m");
        let inner = Rect::new(2, 1, 12, 4);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 8));
        let default_bg = Color::Rgb(31, 31, 40);
        paint_vt100_screen(parser.screen(), inner, &mut buf, default_bg);

        let h_cell = &buf[(2, 1)];
        assert_eq!(h_cell.symbol(), "H");
        assert_eq!(h_cell.fg, Color::Rgb(230, 195, 132));
        assert_eq!(h_cell.bg, Color::Indexed(235));
        assert!(h_cell.modifier.contains(Modifier::BOLD));
        assert!(h_cell.modifier.contains(Modifier::ITALIC));
        assert!(h_cell.modifier.contains(Modifier::UNDERLINED));

        // Unstyled trailing cell gets the popup default background cleanly.
        let space_cell = &buf[(4, 1)];
        assert_eq!(space_cell.symbol(), " ");
        assert_eq!(space_cell.bg, default_bg);
    }

    #[test]
    fn popup_rect_clamps_safely_on_tiny_terminals() {
        let tiny = popup_rect(Rect::new(0, 0, 10, 6));
        assert_eq!(tiny, Rect::new(0, 0, 10, 6));
        let zero = close_button_rect(Rect::new(0, 0, 3, 1));
        assert_eq!(zero, Rect::default());
    }

    #[test]
    fn ucf_config_stacking_preserves_user_config_and_rejects_commas() {
        let tmp = tempfile::tempdir().unwrap();
        let overlay = ensure_lazygit_overlay_config(&tmp.path().join(LAZYGIT_OVERLAY_FILENAME))
            .expect("overlay config should write");
        let overlay_text = std::fs::read_to_string(&overlay).unwrap();
        assert_eq!(overlay_text, LAZYGIT_OVERLAY_YAML);
        assert!(overlay_text.contains("quitOnTopLevelReturn: true"));
        assert!(overlay_text.contains("confirmOnQuit: false"));
        assert!(overlay_text.contains("quit: q"));
        assert!(overlay_text.contains("return: <esc>"));

        // No LG_CONFIG_FILE and no existing default candidate -> overlay only.
        let missing = tmp.path().join("missing.yml");
        assert_eq!(
            build_lazygit_ucf_arg(None, std::slice::from_ref(&missing), &overlay),
            Some(overlay.to_str().unwrap().to_string())
        );

        // Existing default user config is stacked BEFORE the overlay.
        let user_cfg = tmp.path().join("user-config.yml");
        std::fs::write(&user_cfg, "gui:\n  theme: {}\n").unwrap();
        assert_eq!(
            build_lazygit_ucf_arg(None, &[missing.clone(), user_cfg.clone()], &overlay),
            Some(format!(
                "{},{}",
                user_cfg.to_str().unwrap(),
                overlay.to_str().unwrap()
            ))
        );

        // LG_CONFIG_FILE takes precedence over default candidates, preserves
        // multiple entries in order, and deduplicates the overlay before
        // appending it last.
        let env_list = format!(" /a/one.yml , {}, /b/two.yml ", overlay.to_str().unwrap());
        assert_eq!(
            build_lazygit_ucf_arg(Some(&env_list), std::slice::from_ref(&user_cfg), &overlay),
            Some(format!(
                "/a/one.yml,/b/two.yml,{}",
                overlay.to_str().unwrap()
            ))
        );

        // Paths containing commas are rejected gracefully so `-ucf` is omitted.
        let comma_overlay = tmp.path().join("bad,overlay.yml");
        assert_eq!(build_lazygit_ucf_arg(None, &[], &comma_overlay), None);

        let comma_user = tmp.path().join("bad,user.yml");
        std::fs::write(&comma_user, "gui: {}\n").unwrap();
        assert_eq!(build_lazygit_ucf_arg(None, &[comma_user], &overlay), None);
    }

    #[test]
    fn terminal_query_responses_handles_combined_and_split_chunks() {
        let mut tail = Vec::new();

        // Plain output without ESC emits nothing and leaves tail empty.
        assert!(terminal_query_responses(b"hello lazygit", &mut tail, 100, 40, (1, 1)).is_empty());
        assert!(tail.is_empty());

        // Typical `tcell` startup burst: XTWINOPS (`\x1b[18t`) + DA1 (`\x1b[c`) together.
        let burst =
            terminal_query_responses(b"\x1b[?1049h\x1b[18t\x1b[c", &mut tail, 120, 36, (1, 1));
        assert_eq!(burst, b"\x1b[8;36;120t\x1b[?62;22c");
        assert!(tail.is_empty());

        // Explicit DA1 (`\x1b[0c`), DA2 (`\x1b[>c`, `\x1b[>0c`), and DSR (`\x1b[6n`).
        let all =
            terminal_query_responses(b"\x1b[0c\x1b[>c\x1b[>0c\x1b[6n", &mut tail, 80, 24, (7, 15));
        assert_eq!(all, b"\x1b[?62;22c\x1b[>0;276;0c\x1b[>0;276;0c\x1b[7;15R");
        assert!(tail.is_empty());

        // Split across read boundaries: `\x1b[` then `c`.
        assert!(terminal_query_responses(b"frame\x1b[", &mut tail, 90, 30, (2, 3)).is_empty());
        assert_eq!(tail, b"\x1b[");
        assert_eq!(
            terminal_query_responses(b"c", &mut tail, 90, 30, (2, 3)),
            b"\x1b[?62;22c"
        );
        assert!(tail.is_empty());

        // Split across three chunks: `\x1b`, `[18`, `t` followed by `\x1b[6n`.
        assert!(terminal_query_responses(b"abc\x1b", &mut tail, 90, 30, (4, 9)).is_empty());
        assert!(terminal_query_responses(b"[18", &mut tail, 90, 30, (4, 9)).is_empty());
        assert_eq!(
            terminal_query_responses(b"t\x1b[6n", &mut tail, 90, 30, (4, 9)),
            b"\x1b[8;30;90t\x1b[4;9R"
        );
        assert!(tail.is_empty());
    }

    #[test]
    fn resolve_git_root_handles_git_dir_and_worktree_file() {
        let tmp = tempfile::tempdir().unwrap();

        // Standard `.git/` directory: nested path resolves up to repo root.
        let repo = tmp.path().join("normal-repo");
        let nested = repo.join("src").join("tui");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(resolve_git_root(&nested), repo);
        assert_eq!(resolve_git_root(&repo), repo);

        // Worktree `.git` file: nested path resolves up to worktree root.
        let wt = tmp.path().join("worktree-repo");
        let wt_nested = wt.join("crates").join("core");
        std::fs::create_dir_all(&wt_nested).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /some/repo/.git/worktrees/wt\n").unwrap();
        assert_eq!(resolve_git_root(&wt_nested), wt);

        // Non-git directory falls back to `project_path` itself.
        let plain = tmp.path().join("no-git-here");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(resolve_git_root(&plain), plain);
    }

    #[test]
    fn should_close_on_key_handles_q_and_ctrl_g_across_input_states() {
        let plain_q = key(KeyCode::Char('q'), KeyModifiers::NONE);
        let ctrl_g = key(KeyCode::Char('g'), KeyModifiers::CONTROL);
        let ctrl_upper_g = key(KeyCode::Char('G'), KeyModifiers::CONTROL);
        let ctrl_q = key(KeyCode::Char('q'), KeyModifiers::CONTROL);
        let alt_q = key(KeyCode::Char('q'), KeyModifiers::ALT);
        let shift_q = key(KeyCode::Char('Q'), KeyModifiers::SHIFT);
        let upper_q = key(KeyCode::Char('Q'), KeyModifiers::NONE);
        let esc = key(KeyCode::Esc, KeyModifiers::NONE);

        // Plain `q` closes before first PTY output and whenever cursor is hidden.
        assert!(should_close_on_key(plain_q, false, false));
        assert!(should_close_on_key(plain_q, false, true));
        assert!(should_close_on_key(plain_q, true, true));

        // Plain `q` does NOT close when output has arrived and cursor is visible (text input).
        assert!(!should_close_on_key(plain_q, true, false));

        // Modified / uppercase Q and Esc do not trigger host-side close.
        for k in [ctrl_q, alt_q, shift_q, upper_q, esc] {
            assert!(!should_close_on_key(k, false, true));
            assert!(!should_close_on_key(k, true, true));
            assert!(!should_close_on_key(k, true, false));
        }

        // Ctrl+G (and raw ASCII BEL `\x07` without Alt) always closes regardless
        // of output or cursor visibility; Alt+Ctrl+G and Alt+\x07 do not.
        let raw_bel = key(KeyCode::Char('\x07'), KeyModifiers::NONE);
        let alt_ctrl_g = key(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        let alt_bel = key(KeyCode::Char('\x07'), KeyModifiers::ALT);
        for k in [ctrl_g, ctrl_upper_g, raw_bel] {
            assert!(should_close_on_key(k, false, false));
            assert!(should_close_on_key(k, true, true));
            assert!(should_close_on_key(k, true, false));
        }
        for k in [alt_ctrl_g, alt_bel] {
            assert!(!should_close_on_key(k, false, false));
            assert!(!should_close_on_key(k, true, true));
            assert!(!should_close_on_key(k, true, false));
        }
    }
}
