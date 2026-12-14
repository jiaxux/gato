//! Synthetic `$TMUX` shim translating Claude Agent Teams `tmux` CLI invocations
//! (`split-window`, `send-keys`, `list-panes`, `capture-pane`, `kill-pane`, etc.)
//! directly into native `gato __muxd` RPC operations without requiring `tmux`.
//!
//! When running tmux-free, Claude Code's Agent Teams checks `$TMUX` / `$TMUX_PANE`
//! and spawns/messages teammate panes via `tmux split-window`, `tmux send-keys`,
//! and `tmux list-panes`. [`TmuxShimDispatcher`] parses those commands, maintains
//! deterministic `%<n>` <-> native mux session name mappings, and executes them
//! against any [`MuxShimTransport`] (such as [`crate::mux::client::MuxClient`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use super::client::{CapturedPaneData, MuxClient};
use super::protocol::{CaptureFormat, ClientRole, PaneMeta, SpawnRequest};

/// User option stored on native mux panes recording their synthetic `%<id>`
/// pane identifier so stateless CLI invocations discover existing teammates.
pub const GATO_SHIM_PANE_ID_OPT: &str = "@gato_shim_pane_id";

/// User option recording the parent mux session that spawned a teammate pane.
pub const GATO_SHIM_PARENT_OPT: &str = "@gato_shim_parent";

/// Synthetic `$TMUX` / `$TMUX_PANE` environment bundle exported to agent panes
/// so Claude Agent Teams uses the native shim instead of requiring real `tmux`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticTmuxEnv {
    /// Value for `TMUX` (`<mux_socket>,<pid>,0`).
    pub tmux: String,
    /// Value for `TMUX_PANE` (e.g. `%0`).
    pub tmux_pane: String,
    /// Underlying `gato __muxd` Unix socket path.
    pub mux_socket: PathBuf,
    /// Native mux session name backing `%0`.
    pub parent_session: String,
}

impl SyntheticTmuxEnv {
    /// Construct synthetic tmux environment variables anchored to `mux_socket`
    /// and `parent_session`.
    pub fn for_session(mux_socket: &Path, parent_session: &str, pid: u32) -> Self {
        Self {
            tmux: format!("{},{pid},0", mux_socket.display()),
            tmux_pane: "%0".to_string(),
            mux_socket: mux_socket.to_path_buf(),
            parent_session: parent_session.to_string(),
        }
    }

    /// Convert to environment variable pairs ready for [`SpawnRequest::env`].
    pub fn to_env_map(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        map.insert("TMUX".to_string(), self.tmux.clone());
        map.insert("TMUX_PANE".to_string(), self.tmux_pane.clone());
        map.insert(
            super::GATO_MUX_SOCKET_ENV.to_string(),
            self.mux_socket.to_string_lossy().into_owned(),
        );
        map.insert(
            super::GATO_MUX_SESSION_ENV.to_string(),
            self.parent_session.clone(),
        );
        map
    }
}

/// Parse a synthetic `$TMUX` value (`<socket_path>,<pid>,<window_index>`) back
/// into `(socket_path, pid, window_index)`.
pub fn parse_synthetic_tmux_env(raw: &str) -> Option<(PathBuf, u32, u32)> {
    let trimmed = raw.trim();
    let (head, win_str) = trimmed.rsplit_once(',')?;
    let (sock_str, pid_str) = head.rsplit_once(',')?;
    if sock_str.is_empty() {
        return None;
    }
    let pid = pid_str.parse::<u32>().ok()?;
    let win = win_str.parse::<u32>().ok()?;
    Some((PathBuf::from(sock_str), pid, win))
}

/// Split direction requested by `tmux split-window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SplitOrientation {
    /// Side-by-side split (`-h`).
    Horizontal,
    /// Top/bottom split (`-v`, tmux default).
    #[default]
    Vertical,
}

/// Parsed representation of a `tmux` CLI invocation handled by the native shim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxShimCommand {
    SplitWindow {
        target: Option<String>,
        orientation: SplitOrientation,
        working_dir: Option<String>,
        detached: bool,
        print_info: bool,
        format: Option<String>,
        size: Option<String>,
        env: HashMap<String, String>,
        command: Option<String>,
    },
    SendKeys {
        target: Option<String>,
        literal: bool,
        hex: bool,
        repeat: usize,
        keys: Vec<String>,
    },
    ListPanes {
        target: Option<String>,
        all: bool,
        session_scope: bool,
        format: Option<String>,
    },
    CapturePane {
        target: Option<String>,
        stdout: bool,
        include_escapes: bool,
        start_line: Option<i64>,
        include_scrollback: bool,
    },
    KillPane {
        target: Option<String>,
        all_others: bool,
    },
    SelectPane {
        target: Option<String>,
        title: Option<String>,
    },
    ResizePane {
        target: Option<String>,
        cols: Option<u16>,
        rows: Option<u16>,
    },
    DisplayMessage {
        target: Option<String>,
        print: bool,
        format: String,
    },
    HasSession {
        target: String,
    },
    ListSessions {
        format: Option<String>,
    },
    SetOption {
        target: Option<String>,
        key: String,
        value: Option<String>,
    },
    /// Benign layout/window cosmetic commands (e.g. `select-layout`, `rename-window`)
    /// acknowledged as no-ops when running in single-pane-per-session native mux.
    NoOp {
        subcommand: String,
    },
}

/// Result returned by [`TmuxShimDispatcher::dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimOutput {
    pub stdout: String,
    pub exit_code: i32,
}

impl ShimOutput {
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            exit_code: 0,
        }
    }

    pub fn empty() -> Self {
        Self {
            stdout: String::new(),
            exit_code: 0,
        }
    }

    pub fn with_code(stdout: impl Into<String>, exit_code: i32) -> Self {
        Self {
            stdout: stdout.into(),
            exit_code,
        }
    }
}

/// Parse `tmux` CLI arguments (everything after `argv[0]`, e.g.
/// `&["split-window", "-h", "-P", "-F", "#{pane_id}", "claude"]`) into a
/// structured [`TmuxShimCommand`].
pub fn parse_tmux_args(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut i = 0usize;
    // Skip global tmux flags before subcommand (`-L`, `-S`, `-f`, `-T`, `-u`, `-2`, `-v`, etc.).
    while i < args.len() {
        let tok = args[i];
        if !tok.starts_with('-') || tok == "--" {
            if tok == "--" {
                i += 1;
            }
            break;
        }
        match tok {
            "-L" | "-S" | "-f" | "-T" => {
                if i + 1 >= args.len() {
                    bail!("tmux global flag '{tok}' requires an argument");
                }
                i += 2;
            }
            "-u" | "-2" | "-8" | "-v" | "-l" | "-C" | "-CC" | "-D" | "-N" => {
                i += 1;
            }
            _ if tok.starts_with("-L") || tok.starts_with("-S") || tok.starts_with("-f") => {
                i += 1;
            }
            _ => break,
        }
    }

    if i >= args.len() {
        bail!("missing tmux subcommand");
    }
    let subcmd = args[i];
    let rest = &args[i + 1..];

    match subcmd {
        "split-window" | "splitw" => parse_split_window(rest),
        "send-keys" | "send" => parse_send_keys(rest),
        "list-panes" | "lsp" => parse_list_panes(rest),
        "capture-pane" | "capturep" => parse_capture_pane(rest),
        "kill-pane" | "killp" => parse_kill_pane(rest),
        "select-pane" | "selectp" => parse_select_pane(rest),
        "resize-pane" | "resizep" => parse_resize_pane(rest),
        "display-message" | "display" => parse_display_message(rest),
        "has-session" | "has" => parse_has_session(rest),
        "list-sessions" | "ls" => parse_list_sessions(rest),
        "set-option" | "set" | "set-window-option" | "setw" => parse_set_option(rest),
        "select-layout" | "selectl" | "rename-window" | "renamew" | "select-window" | "selectw"
        | "set-pane-title" | "swap-pane" | "swapp" => Ok(TmuxShimCommand::NoOp {
            subcommand: subcmd.to_string(),
        }),
        other => bail!("unsupported tmux shim subcommand: '{other}'"),
    }
}

fn next_flag_val<'a>(args: &[&'a str], idx: &mut usize, flag: &str) -> Result<&'a str> {
    *idx += 1;
    args.get(*idx)
        .copied()
        .ok_or_else(|| anyhow!("tmux flag '{flag}' requires a value"))
}

fn join_shell_command(tokens: &[&str]) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    if tokens.len() == 1 {
        let trimmed = tokens[0].trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    let escaped: Vec<String> = tokens.iter().map(|t| shell_quote_if_needed(t)).collect();
    Some(escaped.join(" "))
}

fn shell_quote_if_needed(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':' | b'=' | b'@')
        })
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn parse_split_window(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut orientation = SplitOrientation::Vertical;
    let mut working_dir = None;
    let mut detached = false;
    let mut print_info = false;
    let mut format = None;
    let mut size = None;
    let mut env = HashMap::new();
    let mut cmd_tokens: Vec<&str> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let tok = args[i];
        if tok == "--" {
            cmd_tokens.extend_from_slice(&args[i + 1..]);
            break;
        }
        if !tok.starts_with('-') || tok == "-" {
            cmd_tokens.extend_from_slice(&args[i..]);
            break;
        }
        match tok {
            "-h" => orientation = SplitOrientation::Horizontal,
            "-v" => orientation = SplitOrientation::Vertical,
            "-d" => detached = true,
            "-P" => print_info = true,
            "-b" | "-f" | "-I" | "-Z" => {}
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-c" => working_dir = Some(next_flag_val(args, &mut i, "-c")?.to_string()),
            "-F" => format = Some(next_flag_val(args, &mut i, "-F")?.to_string()),
            "-l" | "-p" => size = Some(next_flag_val(args, &mut i, tok)?.to_string()),
            "-e" => {
                let kv = next_flag_val(args, &mut i, "-e")?;
                if let Some((k, v)) = kv.split_once('=') {
                    env.insert(k.to_string(), v.to_string());
                }
            }
            combined if combined.len() > 2 && combined.starts_with('-') => {
                // Support combined short boolean flags like `-hdP` or `-hP`.
                let chars: Vec<char> = combined[1..].chars().collect();
                let mut handled = true;
                for &ch in &chars {
                    match ch {
                        'h' => orientation = SplitOrientation::Horizontal,
                        'v' => orientation = SplitOrientation::Vertical,
                        'd' => detached = true,
                        'P' => print_info = true,
                        'b' | 'f' | 'I' | 'Z' => {}
                        _ => {
                            handled = false;
                            break;
                        }
                    }
                }
                if !handled {
                    bail!("unrecognized split-window flag '{combined}'");
                }
            }
            other => bail!("unrecognized split-window flag '{other}'"),
        }
        i += 1;
    }

    Ok(TmuxShimCommand::SplitWindow {
        target,
        orientation,
        working_dir,
        detached,
        print_info,
        format,
        size,
        env,
        command: join_shell_command(&cmd_tokens),
    })
}

fn parse_send_keys(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut literal = false;
    let mut hex = false;
    let mut repeat: usize = 1;
    let mut keys: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let tok = args[i];
        if tok == "--" {
            keys.extend(args[i + 1..].iter().map(|s| (*s).to_string()));
            break;
        }
        if !tok.starts_with('-') || tok == "-" {
            keys.extend(args[i..].iter().map(|s| (*s).to_string()));
            break;
        }
        match tok {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-l" => literal = true,
            "-H" => hex = true,
            "-N" => {
                let raw = next_flag_val(args, &mut i, "-N")?;
                repeat = raw
                    .parse::<usize>()
                    .with_context(|| format!("invalid send-keys -N count '{raw}'"))?
                    .max(1);
            }
            "-F" | "-K" | "-M" | "-R" | "-X" => {}
            other => bail!("unrecognized send-keys flag '{other}'"),
        }
        i += 1;
    }

    Ok(TmuxShimCommand::SendKeys {
        target,
        literal,
        hex,
        repeat,
        keys,
    })
}

fn parse_list_panes(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut all = false;
    let mut session_scope = false;
    let mut format = None;

    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-a" => all = true,
            "-s" => session_scope = true,
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-F" => format = Some(next_flag_val(args, &mut i, "-F")?.to_string()),
            "-f" => {
                let _ = next_flag_val(args, &mut i, "-f")?;
            }
            other => bail!("unrecognized list-panes argument '{other}'"),
        }
        i += 1;
    }

    Ok(TmuxShimCommand::ListPanes {
        target,
        all,
        session_scope,
        format,
    })
}

fn parse_capture_pane(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut stdout = false;
    let mut include_escapes = false;
    let mut start_line: Option<i64> = None;
    let mut include_scrollback = false;

    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-p" => stdout = true,
            "-e" => include_escapes = true,
            "-S" => {
                let raw = next_flag_val(args, &mut i, "-S")?;
                if raw == "-" {
                    include_scrollback = true;
                } else if let Ok(v) = raw.parse::<i64>() {
                    start_line = Some(v);
                    if v < 0 {
                        include_scrollback = true;
                    }
                }
            }
            flag @ ("-E" | "-b") => {
                let _ = next_flag_val(args, &mut i, flag)?;
            }
            "-J" | "-N" | "-P" | "-q" | "-C" | "-a" | "-T" => {}
            other => bail!("unrecognized capture-pane argument '{other}'"),
        }
        i += 1;
    }

    Ok(TmuxShimCommand::CapturePane {
        target,
        stdout,
        include_escapes,
        start_line,
        include_scrollback,
    })
}

fn parse_kill_pane(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut all_others = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-a" => all_others = true,
            other => bail!("unrecognized kill-pane argument '{other}'"),
        }
        i += 1;
    }
    Ok(TmuxShimCommand::KillPane { target, all_others })
}

fn parse_select_pane(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut title = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-T" => title = Some(next_flag_val(args, &mut i, "-T")?.to_string()),
            "-P" => {
                let _ = next_flag_val(args, &mut i, "-P")?;
            }
            "-d" | "-e" | "-g" | "-L" | "-R" | "-U" | "-D" | "-l" | "-m" | "-M" | "-Z" => {}
            other => bail!("unrecognized select-pane argument '{other}'"),
        }
        i += 1;
    }
    Ok(TmuxShimCommand::SelectPane { target, title })
}

fn parse_resize_pane(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut cols = None;
    let mut rows = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-x" => {
                let raw = next_flag_val(args, &mut i, "-x")?;
                cols = raw.trim_end_matches('%').parse::<u16>().ok();
            }
            "-y" => {
                let raw = next_flag_val(args, &mut i, "-y")?;
                rows = raw.trim_end_matches('%').parse::<u16>().ok();
            }
            "-L" | "-R" | "-U" | "-D" | "-Z" | "-M" | "-T" => {}
            raw if raw.bytes().all(|b| b.is_ascii_digit()) => {}
            other => bail!("unrecognized resize-pane argument '{other}'"),
        }
        i += 1;
    }
    Ok(TmuxShimCommand::ResizePane { target, cols, rows })
}

fn parse_display_message(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut print = false;
    let mut format = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-p" => print = true,
            "-F" => format = next_flag_val(args, &mut i, "-F")?.to_string(),
            flag @ ("-c" | "-d") => {
                let _ = next_flag_val(args, &mut i, flag)?;
            }
            "-a" | "-I" | "-N" | "-v" => {}
            pos => {
                if format.is_empty() {
                    format = pos.to_string();
                } else {
                    format.push(' ');
                    format.push_str(pos);
                }
            }
        }
        i += 1;
    }
    Ok(TmuxShimCommand::DisplayMessage {
        target,
        print,
        format,
    })
}

fn parse_has_session(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            other => bail!("unrecognized has-session argument '{other}'"),
        }
        i += 1;
    }
    let target = target.ok_or_else(|| anyhow!("has-session requires -t <target>"))?;
    Ok(TmuxShimCommand::HasSession { target })
}

fn parse_list_sessions(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut format = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-F" => format = Some(next_flag_val(args, &mut i, "-F")?.to_string()),
            "-f" => {
                let _ = next_flag_val(args, &mut i, "-f")?;
            }
            other => bail!("unrecognized list-sessions argument '{other}'"),
        }
        i += 1;
    }
    Ok(TmuxShimCommand::ListSessions { format })
}

fn parse_set_option(args: &[&str]) -> Result<TmuxShimCommand> {
    let mut target = None;
    let mut unset = false;
    let mut pos: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-t" => target = Some(next_flag_val(args, &mut i, "-t")?.to_string()),
            "-u" => unset = true,
            "-g" | "-p" | "-w" | "-s" | "-o" | "-q" | "-a" | "-F" | "-U" => {}
            other => pos.push(other),
        }
        i += 1;
    }
    let Some(&key) = pos.first() else {
        return Ok(TmuxShimCommand::NoOp {
            subcommand: "set-option".to_string(),
        });
    };
    let value = if unset {
        None
    } else {
        pos.get(1).map(|v| (*v).to_string())
    };
    Ok(TmuxShimCommand::SetOption {
        target,
        key: key.to_string(),
        value,
    })
}

/// Abstract native mux transport used by [`TmuxShimDispatcher`]. Implemented by
/// [`MuxClient`] for live `gato __muxd` calls and mockable in unit tests.
pub trait MuxShimTransport {
    fn spawn(&mut self, req: SpawnRequest) -> Result<()>;
    fn send_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<()>;
    fn send_keys(&mut self, name: &str, tokens: Vec<String>, literal: bool) -> Result<()>;
    fn metadata(&mut self, names: Option<Vec<String>>) -> Result<Vec<PaneMeta>>;
    fn capture(
        &mut self,
        name: &str,
        lines: Option<usize>,
        format: CaptureFormat,
        include_scrollback: bool,
    ) -> Result<CapturedPaneData>;
    fn kill(&mut self, name: &str) -> Result<()>;
    fn resize(&mut self, name: &str, cols: u16, rows: u16) -> Result<()>;
    fn set_option(&mut self, name: &str, key: &str, value: Option<String>) -> Result<()>;
    fn get_option(&mut self, name: &str, key: &str) -> Result<Option<String>>;
    fn list_sessions(&mut self) -> Result<Vec<String>>;
}

impl MuxShimTransport for MuxClient {
    fn spawn(&mut self, req: SpawnRequest) -> Result<()> {
        MuxClient::spawn(self, req)
    }

    fn send_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        MuxClient::send_bytes(self, name, bytes)
    }

    fn send_keys(&mut self, name: &str, tokens: Vec<String>, literal: bool) -> Result<()> {
        MuxClient::send_keys(self, name, tokens, literal, None)
    }

    fn metadata(&mut self, names: Option<Vec<String>>) -> Result<Vec<PaneMeta>> {
        MuxClient::metadata(self, names)
    }

    fn capture(
        &mut self,
        name: &str,
        lines: Option<usize>,
        format: CaptureFormat,
        include_scrollback: bool,
    ) -> Result<CapturedPaneData> {
        MuxClient::capture(self, name, lines, format, include_scrollback)
    }

    fn kill(&mut self, name: &str) -> Result<()> {
        MuxClient::kill(self, name)
    }

    fn resize(&mut self, name: &str, cols: u16, rows: u16) -> Result<()> {
        MuxClient::resize(self, name, cols, rows, ClientRole::Fullscreen, None)
    }

    fn set_option(&mut self, name: &str, key: &str, value: Option<String>) -> Result<()> {
        MuxClient::set_option(self, name, key, value)
    }

    fn get_option(&mut self, name: &str, key: &str) -> Result<Option<String>> {
        MuxClient::get_option(self, name, key)
    }

    fn list_sessions(&mut self) -> Result<Vec<String>> {
        MuxClient::list_sessions(self)
    }
}

/// Expand standard tmux format placeholders (`#{pane_id}`, `#{session_name}`,
/// `#{pane_width}`, `#{pane_height}`, `#{pane_current_command}`,
/// `#{pane_current_path}`, `#{pane_pid}`, `#{pane_title}`, `#{pane_dead}`, etc.).
pub fn format_tmux_template(
    template: &str,
    pane_id: &str,
    index: usize,
    meta: &PaneMeta,
) -> String {
    let pid_str = meta.pid.map(|p| p.to_string()).unwrap_or_default();
    let tty_str = meta.slave_tty.as_deref().unwrap_or("");
    let cwd_str = meta.cwd.as_deref().unwrap_or("");
    let dead_flag = if meta.dead { "1" } else { "0" };
    let dead_status = meta.exit_code.map(|c| c.to_string()).unwrap_or_default();
    let active_flag = if index == 0 { "1" } else { "0" };

    template
        .replace("#{pane_id}", pane_id)
        .replace("#{session_name}", &meta.name)
        .replace("#{session_id}", "$0")
        .replace("#{window_id}", "@0")
        .replace("#{window_index}", "0")
        .replace("#{pane_index}", &index.to_string())
        .replace("#{pane_width}", &meta.cols.to_string())
        .replace("#{pane_height}", &meta.rows.to_string())
        .replace("#{pane_pid}", &pid_str)
        .replace("#{pane_tty}", tty_str)
        .replace("#{pane_title}", &meta.title)
        .replace("#{pane_current_command}", &meta.current_command)
        .replace("#{pane_current_path}", cwd_str)
        .replace("#{pane_dead}", dead_flag)
        .replace("#{pane_dead_status}", &dead_status)
        .replace("#{pane_active}", active_flag)
}

/// Stateful dispatcher translating parsed tmux commands into native `gato __muxd`
/// operations for tmux-free Claude Agent Teams panes.
pub struct TmuxShimDispatcher<T: MuxShimTransport> {
    transport: T,
    parent_session: String,
    default_working_dir: String,
    /// Map from synthetic tmux pane ID (`%0`, `%1`, ...) -> native mux session name.
    pane_to_session: HashMap<String, String>,
    /// Reverse map from native mux session name -> synthetic tmux pane ID.
    session_to_pane: HashMap<String, String>,
    next_pane_num: u32,
}

impl<T: MuxShimTransport> TmuxShimDispatcher<T> {
    /// Create a dispatcher anchored to `parent_session` (mapped as `%0`).
    pub fn new(
        transport: T,
        parent_session: impl Into<String>,
        default_working_dir: impl Into<String>,
    ) -> Self {
        let parent = parent_session.into();
        let mut pane_to_session = HashMap::new();
        let mut session_to_pane = HashMap::new();
        pane_to_session.insert("%0".to_string(), parent.clone());
        session_to_pane.insert(parent.clone(), "%0".to_string());
        Self {
            transport,
            parent_session: parent,
            default_working_dir: default_working_dir.into(),
            pane_to_session,
            session_to_pane,
            next_pane_num: 1,
        }
    }

    /// Borrow the underlying transport (useful for assertions in tests).
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Parse raw `tmux` CLI args and execute them against the native mux daemon.
    pub fn dispatch(&mut self, args: &[&str]) -> Result<ShimOutput> {
        let cmd = parse_tmux_args(args)?;
        self.execute(cmd)
    }

    /// Execute a parsed [`TmuxShimCommand`].
    pub fn execute(&mut self, cmd: TmuxShimCommand) -> Result<ShimOutput> {
        self.sync_existing_panes();
        match cmd {
            TmuxShimCommand::SplitWindow {
                target: _,
                orientation: _,
                working_dir,
                detached: _,
                print_info,
                format,
                size: _,
                mut env,
                command,
            } => {
                let pane_num = self.allocate_pane_num();
                let pane_id = format!("%{pane_num}");
                let session_name = format!("{}__pane_{pane_num}", self.parent_session);
                let wd = working_dir.unwrap_or_else(|| self.default_working_dir.clone());
                env.entry("TMUX_PANE".to_string())
                    .or_insert_with(|| pane_id.clone());

                let (cols, rows) = self.parent_geometry();
                self.transport.spawn(SpawnRequest {
                    name: session_name.clone(),
                    working_dir: wd,
                    command,
                    env,
                    cols,
                    rows,
                    scrollback_lines: Some(super::configured_scrollback_lines()),
                    unset_env: Vec::new(),
                    exclude_desktop_env: false,
                })?;
                let _ = self.transport.set_option(
                    &session_name,
                    GATO_SHIM_PANE_ID_OPT,
                    Some(pane_id.clone()),
                );
                let _ = self.transport.set_option(
                    &session_name,
                    GATO_SHIM_PARENT_OPT,
                    Some(self.parent_session.clone()),
                );
                self.pane_to_session
                    .insert(pane_id.clone(), session_name.clone());
                self.session_to_pane
                    .insert(session_name.clone(), pane_id.clone());

                if print_info {
                    let tpl = format.as_deref().unwrap_or("#{pane_id}");
                    let meta = self
                        .transport
                        .metadata(Some(vec![session_name.clone()]))
                        .ok()
                        .and_then(|mut v| v.pop())
                        .unwrap_or_else(|| fallback_pane_meta(&session_name, cols, rows));
                    let rendered = format_tmux_template(tpl, &pane_id, pane_num as usize, &meta);
                    Ok(ShimOutput::ok(format!("{rendered}\n")))
                } else {
                    Ok(ShimOutput::empty())
                }
            }
            TmuxShimCommand::SendKeys {
                target,
                literal,
                hex,
                repeat,
                keys,
            } => {
                let session_name = self.resolve_target(target.as_deref());
                if keys.is_empty() {
                    return Ok(ShimOutput::empty());
                }
                if hex {
                    let mut raw = Vec::with_capacity(keys.len());
                    for tok in &keys {
                        let byte = u8::from_str_radix(tok.trim(), 16)
                            .with_context(|| format!("invalid hex byte '{tok}' in send-keys -H"))?;
                        raw.push(byte);
                    }
                    let repeated = raw.repeat(repeat);
                    self.transport.send_bytes(&session_name, &repeated)?;
                } else if literal {
                    let joined = keys.join(" ").repeat(repeat);
                    self.transport
                        .send_bytes(&session_name, joined.as_bytes())?;
                } else {
                    let mut expanded = Vec::with_capacity(keys.len() * repeat);
                    for _ in 0..repeat {
                        expanded.extend(keys.iter().cloned());
                    }
                    self.transport.send_keys(&session_name, expanded, false)?;
                }
                Ok(ShimOutput::empty())
            }
            TmuxShimCommand::ListPanes {
                target,
                all,
                session_scope: _,
                format,
            } => {
                let metas = self.transport.metadata(None)?;
                let target_filter = if all {
                    None
                } else {
                    target.as_deref().map(|t| self.resolve_target(Some(t)))
                };
                let tpl = format.as_deref().unwrap_or(
                    "#{pane_id}: [#{pane_width}x#{pane_height}] #{pane_current_command}",
                );
                let mut lines = Vec::new();
                let mut pane_idx = 0usize;
                for meta in &metas {
                    let belongs = if all {
                        true
                    } else if let Some(ref tf) = target_filter {
                        meta.name == *tf
                            || meta.name.starts_with(&format!("{tf}__pane_"))
                            || self.session_to_pane.contains_key(&meta.name)
                    } else {
                        meta.name == self.parent_session
                            || meta
                                .name
                                .starts_with(&format!("{}__pane_", self.parent_session))
                    };
                    if !belongs {
                        continue;
                    }
                    let pane_id = self.pane_id_for_session(&meta.name);
                    lines.push(format_tmux_template(tpl, &pane_id, pane_idx, meta));
                    pane_idx += 1;
                }
                let out = if lines.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", lines.join("\n"))
                };
                Ok(ShimOutput::ok(out))
            }
            TmuxShimCommand::CapturePane {
                target,
                stdout,
                include_escapes,
                start_line,
                include_scrollback,
            } => {
                let session_name = self.resolve_target(target.as_deref());
                let fmt = if include_escapes {
                    CaptureFormat::Ansi
                } else {
                    CaptureFormat::Plain
                };
                let lines = start_line.and_then(|s| (s < 0).then(|| s.unsigned_abs() as usize));
                let cap = self
                    .transport
                    .capture(&session_name, lines, fmt, include_scrollback)?;
                if stdout {
                    Ok(ShimOutput::ok(cap.text))
                } else {
                    Ok(ShimOutput::empty())
                }
            }
            TmuxShimCommand::KillPane { target, all_others } => {
                let resolved = self.resolve_target(target.as_deref());
                if all_others {
                    let to_kill: Vec<String> = self
                        .session_to_pane
                        .keys()
                        .filter(|s| **s != resolved)
                        .cloned()
                        .collect();
                    for name in to_kill {
                        self.transport.kill(&name)?;
                        if let Some(pid) = self.session_to_pane.remove(&name) {
                            self.pane_to_session.remove(&pid);
                        }
                    }
                } else {
                    self.transport.kill(&resolved)?;
                    if let Some(pid) = self.session_to_pane.remove(&resolved) {
                        self.pane_to_session.remove(&pid);
                    }
                }
                Ok(ShimOutput::empty())
            }
            TmuxShimCommand::SelectPane { target, title } => {
                if let Some(t) = title {
                    let session_name = self.resolve_target(target.as_deref());
                    let _ = self
                        .transport
                        .set_option(&session_name, "@aoe_title", Some(t));
                }
                Ok(ShimOutput::empty())
            }
            TmuxShimCommand::ResizePane { target, cols, rows } => {
                let session_name = self.resolve_target(target.as_deref());
                let (cur_c, cur_r) = self.parent_geometry();
                let c = cols.unwrap_or(cur_c).max(1);
                let r = rows.unwrap_or(cur_r).max(1);
                self.transport.resize(&session_name, c, r)?;
                Ok(ShimOutput::empty())
            }
            TmuxShimCommand::DisplayMessage {
                target,
                print,
                format,
            } => {
                if !print {
                    return Ok(ShimOutput::empty());
                }
                let session_name = self.resolve_target(target.as_deref());
                let pane_id = self.pane_id_for_session(&session_name);
                let meta = self
                    .transport
                    .metadata(Some(vec![session_name.clone()]))?
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| fallback_pane_meta(&session_name, 80, 24));
                let rendered = format_tmux_template(&format, &pane_id, 0, &meta);
                Ok(ShimOutput::ok(format!("{rendered}\n")))
            }
            TmuxShimCommand::HasSession { target } => {
                let resolved = self.resolve_target(Some(&target));
                let sessions = self.transport.list_sessions()?;
                if sessions.iter().any(|s| s == &resolved || s == &target) {
                    Ok(ShimOutput::empty())
                } else {
                    Ok(ShimOutput::with_code("", 1))
                }
            }
            TmuxShimCommand::ListSessions { format } => {
                let metas = self.transport.metadata(None)?;
                let tpl = format.as_deref().unwrap_or("#{session_name}");
                let lines: Vec<String> = metas
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let pid = self.pane_id_for_session(&m.name);
                        format_tmux_template(tpl, &pid, i, m)
                    })
                    .collect();
                let out = if lines.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", lines.join("\n"))
                };
                Ok(ShimOutput::ok(out))
            }
            TmuxShimCommand::SetOption { target, key, value } => {
                let session_name = self.resolve_target(target.as_deref());
                let _ = self.transport.set_option(&session_name, &key, value);
                Ok(ShimOutput::empty())
            }
            TmuxShimCommand::NoOp { .. } => Ok(ShimOutput::empty()),
        }
    }

    fn sync_existing_panes(&mut self) {
        let Ok(sessions) = self.transport.list_sessions() else {
            return;
        };
        let prefix = format!("{}__pane_", self.parent_session);
        for sess in sessions {
            if self.session_to_pane.contains_key(&sess) {
                continue;
            }
            if let Ok(Some(pid)) = self.transport.get_option(&sess, GATO_SHIM_PANE_ID_OPT) {
                if let Some(num) = pid.strip_prefix('%').and_then(|n| n.parse::<u32>().ok()) {
                    self.next_pane_num = self.next_pane_num.max(num + 1);
                    self.pane_to_session.insert(pid.clone(), sess.clone());
                    self.session_to_pane.insert(sess, pid);
                    continue;
                }
            }
            if let Some(suffix) = sess.strip_prefix(&prefix) {
                if let Ok(num) = suffix.parse::<u32>() {
                    let pid = format!("%{num}");
                    self.next_pane_num = self.next_pane_num.max(num + 1);
                    self.pane_to_session.insert(pid.clone(), sess.clone());
                    self.session_to_pane.insert(sess, pid);
                }
            }
        }
    }

    fn allocate_pane_num(&mut self) -> u32 {
        while self
            .pane_to_session
            .contains_key(&format!("%{}", self.next_pane_num))
        {
            self.next_pane_num += 1;
        }
        let num = self.next_pane_num;
        self.next_pane_num += 1;
        num
    }

    fn resolve_target(&self, raw: Option<&str>) -> String {
        let Some(target) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.parent_session.clone();
        };
        if let Some(sess) = self.pane_to_session.get(target) {
            return sess.clone();
        }
        // Strip tmux `session:window.pane` suffix when referencing a session name.
        if let Some((sess_part, pane_part)) = target.split_once(':') {
            if let Some(dot_pane) = pane_part.rsplit_once('.').map(|(_, p)| p) {
                if let Ok(idx) = dot_pane.parse::<u32>() {
                    if let Some(sess) = self.pane_to_session.get(&format!("%{idx}")) {
                        return sess.clone();
                    }
                }
            }
            if !sess_part.is_empty() {
                return sess_part.to_string();
            }
        }
        target.to_string()
    }

    fn pane_id_for_session(&self, session: &str) -> String {
        if let Some(pid) = self.session_to_pane.get(session) {
            return pid.clone();
        }
        if session == self.parent_session {
            return "%0".to_string();
        }
        let prefix = format!("{}__pane_", self.parent_session);
        if let Some(suffix) = session.strip_prefix(&prefix) {
            if let Ok(num) = suffix.parse::<u32>() {
                return format!("%{num}");
            }
        }
        format!("%{}", session)
    }

    fn parent_geometry(&mut self) -> (u16, u16) {
        self.transport
            .metadata(Some(vec![self.parent_session.clone()]))
            .ok()
            .and_then(|mut v| v.pop())
            .map(|m| (m.cols.max(1), m.rows.max(1)))
            .unwrap_or((120, 36))
    }
}

fn fallback_pane_meta(name: &str, cols: u16, rows: u16) -> PaneMeta {
    PaneMeta {
        name: name.to_string(),
        dead: false,
        exit_code: None,
        current_command: String::new(),
        pid: None,
        slave_tty: None,
        title: String::new(),
        created_at_ms: 0,
        last_activity_secs: 0,
        cols,
        rows,
        attached_clients: 0,
        modes: Default::default(),
        cursor: Default::default(),
        history_size: 0,
        start_command_protected: false,
        cwd: None,
        program_status: None,
        shell_phase: Default::default(),
        last_command_exit_code: None,
        progress: None,
    }
}

/// Convenience entry point executing a single synthetic `tmux` invocation
/// directly against the `gato __muxd` daemon listening on `sock`.
pub fn dispatch_on_socket(
    sock: &Path,
    parent_session: &str,
    default_working_dir: &str,
    args: &[&str],
) -> Result<ShimOutput> {
    let client = MuxClient::connect(sock)?;
    let mut dispatcher = TmuxShimDispatcher::new(client, parent_session, default_working_dir);
    dispatcher.dispatch(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::vt_backend::{ShellPromptPhase, VtCursor, VtModes};

    #[derive(Default)]
    struct MockTransport {
        panes: HashMap<String, PaneMeta>,
        options: HashMap<(String, String), String>,
        sent_bytes: Vec<(String, Vec<u8>)>,
        sent_keys: Vec<(String, Vec<String>, bool)>,
        captures: HashMap<String, String>,
        spawned: Vec<SpawnRequest>,
        killed: Vec<String>,
        resized: Vec<(String, u16, u16)>,
    }

    impl MockTransport {
        fn add_pane(&mut self, name: &str, cmd: &str, cwd: &str) {
            self.panes.insert(
                name.to_string(),
                PaneMeta {
                    name: name.to_string(),
                    dead: false,
                    exit_code: None,
                    current_command: cmd.to_string(),
                    pid: Some(1000 + self.panes.len() as u32),
                    slave_tty: Some("/dev/ttys001".to_string()),
                    title: name.to_string(),
                    created_at_ms: 1_700_000_000_000,
                    last_activity_secs: 1_700_000_001,
                    cols: 120,
                    rows: 40,
                    attached_clients: 1,
                    modes: VtModes::default(),
                    cursor: VtCursor::default(),
                    history_size: 10,
                    start_command_protected: false,
                    cwd: Some(cwd.to_string()),
                    program_status: None,
                    shell_phase: ShellPromptPhase::Unknown,
                    last_command_exit_code: None,
                    progress: None,
                },
            );
        }
    }

    impl MuxShimTransport for MockTransport {
        fn spawn(&mut self, req: SpawnRequest) -> Result<()> {
            let cmd = req
                .command
                .as_deref()
                .and_then(|c| c.split_whitespace().next())
                .unwrap_or("sh")
                .to_string();
            self.add_pane(&req.name, &cmd, &req.working_dir);
            self.spawned.push(req);
            Ok(())
        }

        fn send_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
            self.sent_bytes.push((name.to_string(), bytes.to_vec()));
            Ok(())
        }

        fn send_keys(&mut self, name: &str, tokens: Vec<String>, literal: bool) -> Result<()> {
            self.sent_keys.push((name.to_string(), tokens, literal));
            Ok(())
        }

        fn metadata(&mut self, names: Option<Vec<String>>) -> Result<Vec<PaneMeta>> {
            let mut out: Vec<PaneMeta> = match names {
                Some(filter) => filter
                    .iter()
                    .filter_map(|n| self.panes.get(n).cloned())
                    .collect(),
                None => self.panes.values().cloned().collect(),
            };
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        }

        fn capture(
            &mut self,
            name: &str,
            _lines: Option<usize>,
            _format: CaptureFormat,
            _include_scrollback: bool,
        ) -> Result<CapturedPaneData> {
            let text = self.captures.get(name).cloned().unwrap_or_default();
            Ok(CapturedPaneData {
                total_lines: text.lines().count(),
                text,
                cursor: VtCursor::default(),
                modes: VtModes::default(),
                cols: 120,
                rows: 40,
                history_size: 0,
                dead: false,
                exit_code: None,
            })
        }

        fn kill(&mut self, name: &str) -> Result<()> {
            self.panes.remove(name);
            self.killed.push(name.to_string());
            Ok(())
        }

        fn resize(&mut self, name: &str, cols: u16, rows: u16) -> Result<()> {
            if let Some(p) = self.panes.get_mut(name) {
                p.cols = cols;
                p.rows = rows;
            }
            self.resized.push((name.to_string(), cols, rows));
            Ok(())
        }

        fn set_option(&mut self, name: &str, key: &str, value: Option<String>) -> Result<()> {
            match value {
                Some(v) => {
                    self.options.insert((name.to_string(), key.to_string()), v);
                }
                None => {
                    self.options.remove(&(name.to_string(), key.to_string()));
                }
            }
            Ok(())
        }

        fn get_option(&mut self, name: &str, key: &str) -> Result<Option<String>> {
            Ok(self
                .options
                .get(&(name.to_string(), key.to_string()))
                .cloned())
        }

        fn list_sessions(&mut self) -> Result<Vec<String>> {
            let mut names: Vec<String> = self.panes.keys().cloned().collect();
            names.sort();
            Ok(names)
        }
    }

    #[test]
    fn synthetic_tmux_env_roundtrips() {
        let env = SyntheticTmuxEnv::for_session(
            Path::new("/tmp/gato-mux-501.sock"),
            "aoe_lead_12345678",
            4242,
        );
        assert_eq!(env.tmux, "/tmp/gato-mux-501.sock,4242,0");
        assert_eq!(env.tmux_pane, "%0");
        assert_eq!(
            parse_synthetic_tmux_env(&env.tmux),
            Some((PathBuf::from("/tmp/gato-mux-501.sock"), 4242, 0))
        );
        let map = env.to_env_map();
        assert_eq!(map.get("TMUX").map(String::as_str), Some(env.tmux.as_str()));
        assert_eq!(map.get("TMUX_PANE").map(String::as_str), Some("%0"));
        assert_eq!(
            map.get(crate::mux::GATO_MUX_SESSION_ENV)
                .map(String::as_str),
            Some("aoe_lead_12345678")
        );
    }

    #[test]
    fn parses_split_window_send_keys_and_list_panes_with_global_flags() {
        let split = parse_tmux_args(&[
            "-L",
            "gato-shim",
            "split-window",
            "-h",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-c",
            "/repo/worktree",
            "-e",
            "CLAUDE_TEAMMATE=worker-1",
            "claude",
            "--model",
            "opus",
        ])
        .unwrap();
        assert_eq!(
            split,
            TmuxShimCommand::SplitWindow {
                target: None,
                orientation: SplitOrientation::Horizontal,
                working_dir: Some("/repo/worktree".to_string()),
                detached: true,
                print_info: true,
                format: Some("#{pane_id}".to_string()),
                size: None,
                env: HashMap::from([("CLAUDE_TEAMMATE".to_string(), "worker-1".to_string())]),
                command: Some("claude --model opus".to_string()),
            }
        );

        let send = parse_tmux_args(&["send-keys", "-t", "%1", "-l", "--", "hello world"]).unwrap();
        assert_eq!(
            send,
            TmuxShimCommand::SendKeys {
                target: Some("%1".to_string()),
                literal: true,
                hex: false,
                repeat: 1,
                keys: vec!["hello world".to_string()],
            }
        );

        let send_hex = parse_tmux_args(&["send", "-t", "%1", "-H", "1b", "5b", "41"]).unwrap();
        assert_eq!(
            send_hex,
            TmuxShimCommand::SendKeys {
                target: Some("%1".to_string()),
                literal: false,
                hex: true,
                repeat: 1,
                keys: vec!["1b".to_string(), "5b".to_string(), "41".to_string()],
            }
        );

        let list = parse_tmux_args(&[
            "lsp",
            "-t",
            "%0",
            "-F",
            "#{pane_id} #{pane_current_command}",
        ])
        .unwrap();
        assert_eq!(
            list,
            TmuxShimCommand::ListPanes {
                target: Some("%0".to_string()),
                all: false,
                session_scope: false,
                format: Some("#{pane_id} #{pane_current_command}".to_string()),
            }
        );
    }

    #[test]
    fn dispatcher_handles_claude_agent_teams_teammate_lifecycle() {
        let mut transport = MockTransport::default();
        transport.add_pane("aoe_lead", "claude", "/repo");

        let mut shim = TmuxShimDispatcher::new(transport, "aoe_lead", "/repo");

        // 1. Spawn teammate pane via `tmux split-window -hP -F #{pane_id} -c /repo claude`
        let split_out = shim
            .dispatch(&[
                "split-window",
                "-hP",
                "-F",
                "#{pane_id}",
                "-c",
                "/repo/sub",
                "claude --teammate",
            ])
            .unwrap();
        assert_eq!(split_out.exit_code, 0);
        assert_eq!(split_out.stdout, "%1\n");
        assert_eq!(shim.transport().spawned.len(), 1);
        assert_eq!(shim.transport().spawned[0].name, "aoe_lead__pane_1");
        assert_eq!(shim.transport().spawned[0].working_dir, "/repo/sub");
        assert_eq!(
            shim.transport().spawned[0]
                .env
                .get("TMUX_PANE")
                .map(String::as_str),
            Some("%1")
        );

        // 2. List panes and check formatted template output
        let list_out = shim
            .dispatch(&[
                "list-panes",
                "-F",
                "#{pane_id} #{session_name} #{pane_current_command} #{pane_current_path}",
            ])
            .unwrap();
        assert!(list_out.stdout.contains("%0 aoe_lead claude /repo"));
        assert!(list_out
            .stdout
            .contains("%1 aoe_lead__pane_1 claude /repo/sub"));

        // 3. Send literal text, named Enter, and hex bytes to `%1`
        shim.dispatch(&["send-keys", "-t", "%1", "-l", "fix tests"])
            .unwrap();
        shim.dispatch(&["send-keys", "-t", "%1", "-N", "2", "Enter"])
            .unwrap();
        shim.dispatch(&["send-keys", "-t", "%1", "-H", "03"])
            .unwrap();
        assert_eq!(
            shim.transport().sent_bytes,
            vec![
                ("aoe_lead__pane_1".to_string(), b"fix tests".to_vec()),
                ("aoe_lead__pane_1".to_string(), vec![0x03]),
            ]
        );
        assert_eq!(
            shim.transport().sent_keys,
            vec![(
                "aoe_lead__pane_1".to_string(),
                vec!["Enter".to_string(), "Enter".to_string()],
                false,
            )]
        );

        // 4. Rename title (`select-pane -T`) & benign layout command (`select-layout`)
        shim.dispatch(&["select-pane", "-t", "%1", "-T", "researcher"])
            .unwrap();
        assert_eq!(
            shim.transport()
                .options
                .get(&("aoe_lead__pane_1".to_string(), "@aoe_title".to_string()))
                .map(String::as_str),
            Some("researcher")
        );
        let noop = shim.dispatch(&["select-layout", "tiled"]).unwrap();
        assert_eq!(noop.exit_code, 0);

        // 5. Kill teammate pane
        shim.dispatch(&["kill-pane", "-t", "%1"]).unwrap();
        assert_eq!(shim.transport().killed, vec!["aoe_lead__pane_1"]);
    }
}
