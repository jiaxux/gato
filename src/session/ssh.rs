//! Remote SSH session metadata, validation, and low-latency command builders.
//!
//! Remote SSH sessions run inside a local tmux pane (preserving Gato's live
//! VT preview, zero-fork live-send keystrokes, native `Enter` attach, and
//! pane-content status detection) while launching an optimized `ssh -t`
//! connection to the remote host:
//!
//! - OpenSSH `ControlMaster=auto` + `ControlPersist=600` over an owner-verified
//!   `0700` directory `/tmp/gato-cm-<euid>/%C` (< 104-byte macOS `sun_path`
//!   limit, shared across CLI, TUI, and Gato Desktop) so subsequent sessions,
//!   reconnects, tunnels, and paired `t` terminals connect in ~15–30ms without
//!   repeating TCP/SSH/MFA handshakes.
//! - `IPQoS=none` + `Compression=no` to avoid macOS/Wi-Fi DSCP packet stalls
//!   and compression flush jitter on interactive keystrokes.
//! - `ServerAliveInterval=10` + `ServerAliveCountMax=3` + `TCPKeepAlive=no`
//!   so brief Wi-Fi sleeps survive while truly dead links fail cleanly in ~30s.
//! - Dead-`ControlMaster` socket preflight (`ssh -O check` + stale socket
//!   cleanup confined to `/tmp/gato-cm-<euid>/`) so half-open sockets recover
//!   automatically.
//! - Zero-extra-RTT inline terminfo safety inside a shell-agnostic `sh -c`
//!   bootstrap (`infocmp "${TERM:-}" >/dev/null 2>&1 || export TERM=xterm-256color`)
//!   that preserves user `~/.ssh/config` `SetEnv` directives and works whether
//!   the remote login shell is bash, zsh, sh, or fish.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use super::environment::shell_escape;

/// Canonical POSIX `/bin/sh`-safe `PATH` export shared across CLI, TUI SSH
/// bootstraps, and Gato Desktop. Covers user bins, Linuxbrew, macOS Homebrew,
/// Cargo, Go, Bun, Volta, mise, asdf, npm-global, fnm, nvm (newest version
/// first), and Conda/Mamba without spawning subshells.
pub const REMOTE_PATH_EXPORT: &str = concat!(
    r#"export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$HOME/go/bin:$HOME/.bun/bin:$HOME/.volta/bin:"#,
    r#"$HOME/.local/share/mise/shims:$HOME/.mise/shims:$HOME/.asdf/shims:$HOME/.npm-global/bin:"#,
    r#"$HOME/.fnm/aliases/default/bin:$HOME/.local/share/fnm/aliases/default/bin:"#,
    r#"$HOME/miniforge3/bin:$HOME/mambaforge/bin:$HOME/miniconda3/bin:$HOME/anaconda3/bin:$HOME/.conda/bin:"#,
    r#"/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:$PATH"; "#,
    r#"for _gd in "$HOME/.nvm/versions/node"/*/bin "$HOME/.fnm/node-versions"/*/installation/bin "$HOME/.local/share/fnm/node-versions"/*/installation/bin; do "#,
    r#"[ -d "$_gd" ] && PATH="$_gd:$PATH"; done; export PATH"#,
);

/// POSIX helper function that checks systemd `loginctl` linger on Linux hosts,
/// attempts a non-interactive `loginctl enable-linger "$USER"` when disabled,
/// and prints one of `yes | enabled | no | na | unknown`.
pub const REMOTE_LINGER_CHECK_FN: &str = r#"gato_check_linger() {
  if [ "$(uname -s 2>/dev/null)" != "Linux" ] || [ ! -d /run/systemd/system ] || ! command -v loginctl >/dev/null 2>&1; then
    printf 'na'
    return 0
  fi
  _u="${USER:-$(id -un 2>/dev/null || true)}"
  [ -n "$_u" ] || { printf 'unknown'; return 0; }
  _l="$(loginctl show-user "$_u" -p Linger --value 2>/dev/null | tr -d '[:space:]' || true)"
  if [ "$_l" = "yes" ]; then
    printf 'yes'
    return 0
  fi
  if loginctl enable-linger "$_u" >/dev/null 2>&1; then
    _l="$(loginctl show-user "$_u" -p Linger --value 2>/dev/null | tr -d '[:space:]' || true)"
    if [ "$_l" = "yes" ]; then
      printf 'enabled'
      return 0
    fi
  fi
  if [ -z "$_l" ]; then
    printf 'unknown'
  else
    printf 'no'
  fi
}"#;

/// Default SSH `ServerAliveInterval` in seconds (3 probes = 30s dead-link detection).
pub const SSH_SERVER_ALIVE_INTERVAL: u16 = 10;
/// Default SSH `ServerAliveCountMax`.
pub const SSH_SERVER_ALIVE_COUNT_MAX: u16 = 3;
/// Default SSH `ControlPersist` idle lifetime in seconds (10 minutes).
pub const SSH_CONTROL_PERSIST_SECS: u64 = 600;
const CONTROL_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_EXIT_TIMEOUT: Duration = Duration::from_millis(800);

/// Result of checking or recovering an OpenSSH `ControlMaster` socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMasterState {
    /// ControlMaster socket exists and responded to `ssh -O check`.
    Alive,
    /// A dead/hung ControlMaster socket was found and cleaned up.
    CleanedStale,
    /// No ControlMaster socket currently exists for this destination.
    Absent,
    /// Per-user ControlMaster directory could not be verified safely.
    Unavailable,
}

/// Classification of an OpenSSH stderr failure to distinguish interactive MFA /
/// credential challenges from transient network or host-key errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshAuthFailureKind {
    /// Interactive login, password, MFA/2FA, or FIDO/YubiKey touch required.
    NeedsLogin,
    /// Remote host key failed verification or changed.
    HostKeyFailed,
    /// Non-auth error (network timeout, DNS, connection refused, etc.).
    Other,
}

/// Classify an OpenSSH stderr message so background reconnects and CLI commands
/// can stop hammering `sshd` when interactive MFA/login is required.
pub fn classify_ssh_auth_failure(stderr: &str) -> SshAuthFailureKind {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || lower.contains("offending ")
    {
        return SshAuthFailureKind::HostKeyFailed;
    }

    let is_auth_denial = lower.contains("permission denied (")
        || (lower.contains("permission denied")
            && (lower.contains("keyboard-interactive")
                || lower.contains("password")
                || lower.contains("publickey")
                || lower.contains("gssapi")
                || lower.contains("challenge-response")
                || lower.contains("pam")))
        || lower.contains("too many authentication failures")
        || lower.contains("no more authentication methods to try")
        || lower.contains("authentication failed")
        || lower.contains("verification code")
        || lower.contains("enter passcode")
        || lower.contains("passcode")
        || lower.contains("two-factor")
        || lower.contains("2fa")
        || lower.contains("mfa")
        || lower.contains("duo")
        || lower.contains("one-time password")
        || lower.contains("touch your")
        || lower.contains("security key")
        || lower.contains("yubikey")
        || lower.contains("fido");

    if is_auth_denial {
        SshAuthFailureKind::NeedsLogin
    } else {
        SshAuthFailureKind::Other
    }
}

/// Built-in remote tool identifier for launching a plain remote interactive
/// login shell instead of an AI coding agent.
pub const SSH_SHELL_TOOL: &str = "shell";

/// Default remote working directory when none is specified.
pub const DEFAULT_REMOTE_PATH: &str = "~";

/// Ordered list of well-known tools offered for remote SSH sessions.
///
/// Remote sessions are not gated on locally installed binaries because the
/// selected agent runs on the remote machine.
pub const REMOTE_SSH_TOOLS: &[&str] = &[
    "claude",
    "codex",
    "antigravity",
    SSH_SHELL_TOOL,
    "opencode",
    "gemini",
    "pi",
    "cursor",
];

/// Persistent SSH connection metadata stored on [`crate::session::Instance`].
///
/// Additive and backward-compatible: absent on local/sandboxed sessions, so
/// older `sessions.json` files deserialize unchanged without a migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshInfo {
    /// SSH host alias from `~/.ssh/config`, hostname, IP address, or
    /// `user@host` target. Validated to reject leading `-` and shell/control
    /// characters.
    pub host: String,
    /// Optional remote username override (when not embedded in `host` or
    /// `~/.ssh/config`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Optional SSH port override (`-p <port>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Optional extra arguments forwarded to `ssh` (parsed with `shell_words`
    /// and individually shell-escaped; never raw-interpolated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_ssh_args: Option<String>,
    /// When true, wrap the remote command in a lightweight detached-safe
    /// `tmux -L gato` session on the remote host (with `status off` and
    /// `escape-time 10`) so the remote agent survives network drops. Falls
    /// back transparently when the remote host lacks `tmux`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_tmux: bool,
}

impl SshInfo {
    /// Construct a validated [`SshInfo`] from raw user input such as
    /// `"gpu-box"`, `"ubuntu@10.0.0.5"`, `"ubuntu@10.0.0.5:2222"`,
    /// `"ssh://ubuntu@gpu-box:2222"`, or `"[::1]:2222"`.
    ///
    /// Explicit `user` and `port` overrides take precedence over values parsed
    /// from `raw_host`.
    pub fn from_input(
        raw_host: &str,
        user: Option<String>,
        port: Option<u16>,
        extra_ssh_args: Option<String>,
        remote_tmux: bool,
    ) -> Result<Self> {
        let (parsed_user, parsed_host, parsed_port) = parse_ssh_destination(raw_host)?;

        let final_user = user
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .or(parsed_user);
        let final_port = port.or(parsed_port);
        let final_extra = extra_ssh_args
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let info = Self {
            host: parsed_host,
            user: final_user,
            port: final_port,
            extra_ssh_args: final_extra,
            remote_tmux,
        };
        info.validate()?;
        Ok(info)
    }

    /// Validate all persisted fields before building an `ssh` invocation.
    pub fn validate(&self) -> Result<()> {
        validate_ssh_host(&self.host)?;
        if let Some(ref user) = self.user {
            validate_ssh_user(user)?;
        }
        if let Some(port) = self.port {
            if port == 0 {
                bail!("SSH port must be between 1 and 65535");
            }
        }
        if let Some(ref extra) = self.extra_ssh_args {
            validate_extra_ssh_args(extra)?;
        }
        Ok(())
    }

    /// Destination passed as the positional target to `ssh` after `--`
    /// (e.g. `ubuntu@gpu-box` or `gpu-box`).
    pub fn destination(&self) -> String {
        let host = self.host.trim();
        if let Some(user) = self
            .user
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            if !host.contains('@') {
                return format!("{user}@{host}");
            }
        }
        host.to_string()
    }

    /// Human-friendly display string for badges, headers, and API responses
    /// (e.g. `gpu-box`, `ubuntu@gpu-box`, or `ubuntu@gpu-box:2222`).
    pub fn display_host(&self) -> String {
        let dest = self.destination();
        match self.port {
            Some(p) if p != 22 => {
                if self.host.contains(':') && !self.host.starts_with('[') {
                    // Bracket raw IPv6 literals when appending `:port`.
                    if let Some((u, h)) = dest.split_once('@') {
                        format!("{u}@[{h}]:{p}")
                    } else {
                        format!("[{dest}]:{p}")
                    }
                } else {
                    format!("{dest}:{p}")
                }
            }
            _ => dest,
        }
    }

    /// Short host identifier (omitting `user@` and default port) for compact
    /// sidebar badges.
    pub fn short_host(&self) -> &str {
        let trimmed = self.host.trim();
        trimmed.rsplit_once('@').map(|(_, h)| h).unwrap_or(trimmed)
    }
}

/// Parse user-supplied SSH host text into `(optional_user, host, optional_port)`.
///
/// Accepts:
/// - `alias`
/// - `user@host`
/// - `host:2222`
/// - `user@host:2222`
/// - `[2001:db8::1]:2222` / `user@[2001:db8::1]:2222`
/// - `2001:db8::1` (bare IPv6 without port)
/// - `ssh://user@host:2222` (leading `ssh://` stripped)
pub fn parse_ssh_destination(raw: &str) -> Result<(Option<String>, String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("SSH host cannot be empty");
    }
    let without_scheme = trimmed.strip_prefix("ssh://").unwrap_or(trimmed);
    let without_trailing_slash = without_scheme.trim_end_matches('/');

    let (user, host_port) = match without_trailing_slash.split_once('@') {
        Some((u, rest)) => {
            if u.is_empty() {
                bail!("SSH username before '@' cannot be empty");
            }
            (Some(u.to_string()), rest)
        }
        None => (None, without_trailing_slash),
    };

    let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            bail!("Invalid bracketed IPv6 SSH host: '{raw}'");
        };
        if after.is_empty() {
            (addr.to_string(), None)
        } else if let Some(port_str) = after.strip_prefix(':') {
            let p: u16 = port_str
                .parse()
                .map_err(|_| anyhow::anyhow!("Invalid SSH port '{port_str}' in '{raw}'"))?;
            if p == 0 {
                bail!("SSH port must be between 1 and 65535");
            }
            (addr.to_string(), Some(p))
        } else {
            bail!("Unexpected trailing characters in SSH host '{raw}'");
        }
    } else if host_port.matches(':').count() == 1 {
        let (h, port_str) = host_port.split_once(':').unwrap();
        let p: u16 = port_str
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid SSH port '{port_str}' in '{raw}'"))?;
        if p == 0 {
            bail!("SSH port must be between 1 and 65535");
        }
        (h.to_string(), Some(p))
    } else {
        (host_port.to_string(), None)
    };

    validate_ssh_host(&host)?;
    if let Some(ref u) = user {
        validate_ssh_user(u)?;
    }

    Ok((user, host, port))
}

/// Characters forbidden in SSH host/user identifiers to prevent option or
/// shell metacharacter injection.
fn is_forbidden_ssh_ident_char(c: char) -> bool {
    c.is_control()
        || c.is_whitespace()
        || matches!(
            c,
            '\'' | '"'
                | '`'
                | '$'
                | ';'
                | '|'
                | '&'
                | '<'
                | '>'
                | '('
                | ')'
                | '{'
                | '}'
                | '\\'
                | '*'
                | '?'
                | '!'
                | '#'
                | '/'
        )
}

/// Validate an SSH hostname or `~/.ssh/config` alias.
///
/// Rejects empty values, leading `-` (OpenSSH option injection), whitespace,
/// control characters, and shell metacharacters.
pub fn validate_ssh_host(host: &str) -> Result<()> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        bail!("SSH host cannot be empty");
    }
    if trimmed != host {
        bail!("SSH host cannot contain leading or trailing whitespace");
    }
    if trimmed.starts_with('-') {
        bail!("SSH host '{trimmed}' cannot start with '-'");
    }
    if trimmed.len() > 255 {
        bail!("SSH host is too long (max 255 characters)");
    }
    if let Some(bad) = trimmed.chars().find(|&c| is_forbidden_ssh_ident_char(c)) {
        bail!(
            "SSH host contains invalid character '{}'",
            bad.escape_default()
        );
    }
    // If embedded `user@host`, validate both halves cleanly.
    if let Some((u, h)) = trimmed.split_once('@') {
        validate_ssh_user(u)?;
        if h.is_empty() || h.starts_with('-') || h.contains('@') {
            bail!("Invalid SSH host '{trimmed}'");
        }
    }
    Ok(())
}

/// Validate an SSH username.
pub fn validate_ssh_user(user: &str) -> Result<()> {
    let trimmed = user.trim();
    if trimmed.is_empty() {
        bail!("SSH username cannot be empty");
    }
    if trimmed != user {
        bail!("SSH username cannot contain leading or trailing whitespace");
    }
    if trimmed.starts_with('-') {
        bail!("SSH username '{trimmed}' cannot start with '-'");
    }
    if trimmed.len() > 128 {
        bail!("SSH username is too long (max 128 characters)");
    }
    if let Some(bad) = trimmed
        .chars()
        .find(|&c| is_forbidden_ssh_ident_char(c) || matches!(c, '@' | ':'))
    {
        bail!(
            "SSH username contains invalid character '{}'",
            bad.escape_default()
        );
    }
    Ok(())
}

/// Validate optional extra SSH flags before tokenizing and shell-escaping them.
pub fn validate_extra_ssh_args(extra: &str) -> Result<Vec<String>> {
    if extra.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        bail!("Extra SSH arguments cannot contain newlines or NUL bytes");
    }
    shell_words::split(extra).map_err(|e| anyhow::anyhow!("Invalid extra SSH arguments: {e}"))
}

/// Resolve and ensure the owner-verified `0700` per-user directory for SSH
/// `ControlMaster` sockets (`/tmp/gato-cm-<euid>`).
///
/// Returns `None` on non-Unix or if the path is unsafe (e.g. symlink or
/// foreign-owned), so callers cleanly degrade to `ControlMaster=no`.
#[cfg(unix)]
pub fn ssh_control_dir() -> Option<PathBuf> {
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let euid = nix::unistd::geteuid().as_raw();
    let dir = PathBuf::from(format!("/tmp/gato-cm-{euid}"));
    if !dir.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        if builder.create(&dir).is_err() && !dir.exists() {
            return None;
        }
    }
    let meta = fs::symlink_metadata(&dir).ok()?;
    if !meta.file_type().is_dir() || meta.uid() != euid {
        return None;
    }
    if (meta.mode() & 0o777) != 0o700 {
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Some(dir)
}

#[cfg(not(unix))]
pub fn ssh_control_dir() -> Option<PathBuf> {
    None
}

/// Return a verified per-user OpenSSH `ControlPath` under `/tmp/gato-cm-<euid>/%C`
/// when the private `0700` directory is safe, or `None` if unavailable.
pub fn verified_ssh_control_path() -> Option<String> {
    ssh_control_dir().map(|dir| format!("{}/%C", dir.to_string_lossy()))
}

/// Return the canonical per-user OpenSSH `ControlPath` template
/// (`/tmp/gato-cm-<euid>/%C`, shared with Gato Desktop).
///
/// Using `%C` (a 40-character hash of `%l%h%p%r`) keeps the full socket path
/// around ~57–64 bytes — safely below macOS's 104-byte `sockaddr_un.sun_path`
/// limit even for long EC2/GCP hostnames.
pub fn ssh_control_path() -> String {
    if let Some(verified) = verified_ssh_control_path() {
        return verified;
    }
    #[cfg(unix)]
    {
        let euid = nix::unistd::geteuid();
        format!("/tmp/gato-cm-{euid}/%C")
    }
    #[cfg(not(unix))]
    {
        "/tmp/gato-cm-%C".to_string()
    }
}

/// Extract the resolved `controlpath <path>` value from `ssh -G` stdout.
pub fn parse_ssh_g_controlpath(stdout: &str) -> Option<PathBuf> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("controlpath ")
            .or_else(|| trimmed.strip_prefix("controlpath\t"))
        else {
            continue;
        };
        let val = rest.trim();
        if val.is_empty() || val.eq_ignore_ascii_case("none") {
            return None;
        }
        return Some(PathBuf::from(val));
    }
    None
}

/// True iff `candidate` is a direct child of `control_dir` with no traversal
/// (`..`) components, guaranteeing stale-socket removal never escapes `/tmp/gato-cm-<euid>/`.
pub fn is_path_inside_control_dir(candidate: &Path, control_dir: &Path) -> bool {
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    candidate.parent() == Some(control_dir)
}

fn control_dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut it| it.next().is_none())
        .unwrap_or(true)
}

fn build_ssh_g_args(control_path: &str, dest: &str, port: Option<u16>) -> Vec<String> {
    let mut args = vec![
        "-G".to_string(),
        "-o".to_string(),
        format!("ControlPath={control_path}"),
    ];
    if let Some(p) = port {
        args.push("-p".to_string());
        args.push(p.to_string());
    }
    args.push("--".to_string());
    args.push(dest.to_string());
    args
}

fn build_control_ctl_args(
    verb: &str,
    control_path: &str,
    dest: &str,
    port: Option<u16>,
) -> Vec<String> {
    let mut args = vec![
        "-O".to_string(),
        verb.to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        format!("ControlPath={control_path}"),
    ];
    if let Some(p) = port {
        args.push("-p".to_string());
        args.push(p.to_string());
    }
    args.push("--".to_string());
    args.push(dest.to_string());
    args
}

fn remove_confined_stale_socket(socket_path: &Path, control_dir: &Path) -> bool {
    if !is_path_inside_control_dir(socket_path, control_dir) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(socket_path) else {
        return false;
    };
    if meta.file_type().is_dir() {
        return false;
    }
    std::fs::remove_file(socket_path).is_ok()
}

/// Synchronously check and clean up a dead/hung OpenSSH `ControlMaster` socket
/// for `(dest, port)` before dialing. Fast-paths with zero subprocesses when
/// `/tmp/gato-cm-<euid>` is empty.
pub fn recover_stale_control_master_sync(dest: &str, port: Option<u16>) -> ControlMasterState {
    let Some(control_dir) = ssh_control_dir() else {
        return ControlMasterState::Unavailable;
    };
    if control_dir_is_empty(&control_dir) {
        return ControlMasterState::Absent;
    }
    let cp = format!("{}/%C", control_dir.to_string_lossy());

    let mut g_cmd = Command::new("ssh");
    g_cmd.args(build_ssh_g_args(&cp, dest, port));
    let Some(g_out) = crate::process::run_with_timeout(&mut g_cmd, CONTROL_CHECK_TIMEOUT)
        .ok()
        .flatten()
    else {
        return ControlMasterState::Absent;
    };
    if !g_out.status.success() {
        return ControlMasterState::Absent;
    }
    let Some(socket_path) = parse_ssh_g_controlpath(&String::from_utf8_lossy(&g_out.stdout)) else {
        return ControlMasterState::Absent;
    };
    if !is_path_inside_control_dir(&socket_path, &control_dir)
        || std::fs::symlink_metadata(&socket_path).is_err()
    {
        return ControlMasterState::Absent;
    }

    let mut check_cmd = Command::new("ssh");
    check_cmd.args(build_control_ctl_args("check", &cp, dest, port));
    if let Ok(Some(out)) = crate::process::run_with_timeout(&mut check_cmd, CONTROL_CHECK_TIMEOUT) {
        if out.status.success() {
            return ControlMasterState::Alive;
        }
    }

    let mut exit_cmd = Command::new("ssh");
    exit_cmd.args(build_control_ctl_args("exit", &cp, dest, port));
    let _ = crate::process::run_with_timeout(&mut exit_cmd, CONTROL_EXIT_TIMEOUT);

    if remove_confined_stale_socket(&socket_path, &control_dir)
        || std::fs::symlink_metadata(&socket_path).is_err()
    {
        ControlMasterState::CleanedStale
    } else {
        ControlMasterState::Absent
    }
}

/// Async helper running `ssh` with bounded timeout and `kill_on_drop(true)`.
async fn run_ssh_ctl_async(args: &[String], timeout: Duration) -> Option<std::process::Output> {
    let mut cmd = tokio::process::Command::new("ssh");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().ok()?;
    tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .ok()?
        .ok()
}

/// Passively check whether a live shared `ControlMaster` socket exists for
/// `(dest, port)` without initiating any network traffic.
pub async fn check_control_master_alive(dest: &str, port: Option<u16>) -> bool {
    let Some(control_dir) = ssh_control_dir() else {
        return false;
    };
    if control_dir_is_empty(&control_dir) {
        return false;
    }
    let cp = format!("{}/%C", control_dir.to_string_lossy());
    let args = build_control_ctl_args("check", &cp, dest, port);
    run_ssh_ctl_async(&args, CONTROL_CHECK_TIMEOUT)
        .await
        .is_some_and(|out| out.status.success())
}

/// Async preflight that verifies any existing `ControlMaster` socket for
/// `(dest, port)` via `ssh -O check` and cleans up dead/stale sockets confined
/// strictly to `/tmp/gato-cm-<euid>/`.
pub async fn recover_stale_control_master(dest: &str, port: Option<u16>) -> ControlMasterState {
    let Some(control_dir) = ssh_control_dir() else {
        return ControlMasterState::Unavailable;
    };
    if control_dir_is_empty(&control_dir) {
        return ControlMasterState::Absent;
    }
    let cp = format!("{}/%C", control_dir.to_string_lossy());

    let g_args = build_ssh_g_args(&cp, dest, port);
    let Some(g_out) = run_ssh_ctl_async(&g_args, CONTROL_CHECK_TIMEOUT).await else {
        return ControlMasterState::Absent;
    };
    if !g_out.status.success() {
        return ControlMasterState::Absent;
    }
    let Some(socket_path) = parse_ssh_g_controlpath(&String::from_utf8_lossy(&g_out.stdout)) else {
        return ControlMasterState::Absent;
    };
    if !is_path_inside_control_dir(&socket_path, &control_dir)
        || std::fs::symlink_metadata(&socket_path).is_err()
    {
        return ControlMasterState::Absent;
    }

    let check_args = build_control_ctl_args("check", &cp, dest, port);
    if run_ssh_ctl_async(&check_args, CONTROL_CHECK_TIMEOUT)
        .await
        .is_some_and(|out| out.status.success())
    {
        return ControlMasterState::Alive;
    }

    let exit_args = build_control_ctl_args("exit", &cp, dest, port);
    let _ = run_ssh_ctl_async(&exit_args, CONTROL_EXIT_TIMEOUT).await;

    if remove_confined_stale_socket(&socket_path, &control_dir)
        || std::fs::symlink_metadata(&socket_path).is_err()
    {
        ControlMasterState::CleanedStale
    } else {
        ControlMasterState::Absent
    }
}

/// Gracefully close an active `ControlMaster` for `(dest, port)` via `ssh -O exit`
/// and unlink any leftover socket file confined to `/tmp/gato-cm-<euid>/`.
pub async fn close_control_master(dest: &str, port: Option<u16>) -> Result<()> {
    let Some(control_dir) = ssh_control_dir() else {
        return Ok(());
    };
    let cp = format!("{}/%C", control_dir.to_string_lossy());
    let g_args = build_ssh_g_args(&cp, dest, port);
    let socket_path = run_ssh_ctl_async(&g_args, CONTROL_CHECK_TIMEOUT)
        .await
        .filter(|o| o.status.success())
        .and_then(|o| parse_ssh_g_controlpath(&String::from_utf8_lossy(&o.stdout)));

    let exit_args = build_control_ctl_args("exit", &cp, dest, port);
    let _ = run_ssh_ctl_async(&exit_args, CONTROL_EXIT_TIMEOUT).await;

    if let Some(ref sock) = socket_path {
        let _ = remove_confined_stale_socket(sock, &control_dir);
    }
    Ok(())
}

/// Return an existing local directory for the local tmux pane that hosts the
/// `ssh` client process. Never uses the session's remote `project_path`.
pub fn local_ssh_working_dir() -> String {
    let dir: PathBuf = dirs::home_dir()
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    dir.to_string_lossy().into_owned()
}

/// Normalize a user-provided remote path (trimmed; defaults to `~` when blank).
/// Never resolves or canonicalizes against the local filesystem.
pub fn normalize_remote_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        DEFAULT_REMOTE_PATH.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Build the POSIX `cd` statement for `remote_path`, preserving remote-side
/// `$HOME` expansion for `~` and `~/...` without expanding locally.
fn build_remote_cd(remote_path: &str) -> Option<String> {
    let trimmed = remote_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return Some("cd \"${HOME}\" || exit 1".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            return Some("cd \"${HOME}\" || exit 1".to_string());
        }
        return Some(format!("cd \"${{HOME}}\"/{} || exit 1", shell_escape(rest)));
    }
    Some(format!("cd {} || exit 1", shell_escape(trimmed)))
}

/// Build the remote command executed inside POSIX `sh -c '...'`.
///
/// Wrapping the bootstrap in `sh -c '...'` guarantees valid syntax regardless
/// of whether the remote user's login shell is bash, zsh, dash, or fish, while
/// still invoking `"${SHELL:-/bin/sh}" -l` so the remote user's login `$PATH`
/// (nvm, cargo, homebrew, `~/.local/bin`, etc.) is loaded.
fn build_remote_bootstrap_script(
    remote_path: &str,
    remote_cmd: Option<&str>,
    remote_tmux_session: Option<&str>,
) -> String {
    let mut parts: Vec<String> = vec![
        REMOTE_PATH_EXPORT.to_string(),
        // Zero-extra-RTT Ghostty/tmux terminfo guard: keep the forwarded TERM
        // when the remote host knows it, otherwise fall back cleanly to
        // xterm-256color without running `tic` or clobbering ~/.ssh/config SetEnv.
        "infocmp \"${TERM:-}\" >/dev/null 2>&1 || export TERM=xterm-256color".to_string(),
        "export COLORTERM=\"${COLORTERM:-truecolor}\"".to_string(),
    ];

    if let Some(cd_stmt) = build_remote_cd(remote_path) {
        parts.push(cd_stmt);
    }

    let inner_exec = match remote_cmd.map(str::trim).filter(|c| !c.is_empty()) {
        Some(cmd) => format!("exec \"${{SHELL:-/bin/sh}}\" -l -c {}", shell_escape(cmd)),
        None => "exec \"${SHELL:-/bin/sh}\" -l".to_string(),
    };

    if let Some(tmux_name) = remote_tmux_session.filter(|s| !s.is_empty()) {
        let name_q = shell_escape(tmux_name);
        let exact_q = shell_escape(&format!("={tmux_name}"));
        // Wrap `inner_exec` in POSIX `sh -c` so `tmux new-session` works even
        // when the remote user's default-shell is fish or csh/tcsh, and pass
        // `-c "$PWD"` so multiple remote sessions on the same host start in
        // their own remote directory.
        let inner_cmd_q = shell_escape(&format!("sh -c {}", shell_escape(&inner_exec)));
        // Create on a dedicated `-L gato` socket with status off & fast
        // escape-time so it never collides with the user's own remote tmux or
        // paints a double status bar. Fall back to direct exec if tmux is absent.
        parts.push(format!(
            "if command -v tmux >/dev/null 2>&1; then \
             if ! tmux -L gato has-session -t {exact_q} 2>/dev/null; then \
               tmux -L gato new-session -d -s {name_q} -c \"$PWD\" {inner_cmd_q}; \
               tmux -L gato set-option -t {exact_q} status off 2>/dev/null || true; \
               tmux -L gato set-option -s escape-time 10 2>/dev/null || true; \
             fi; \
             exec tmux -L gato attach-session -t {exact_q}; \
             fi; \
             {inner_exec}"
        ));
    } else {
        parts.push(inner_exec);
    }

    let posix_script = parts.join("; ");
    format!("sh -c {}", shell_escape(&posix_script))
}

/// Build the full low-latency `ssh -t ...` command line for launching a remote
/// agent or interactive shell inside a local tmux pane.
pub fn build_ssh_launch_command(
    ssh: &SshInfo,
    remote_path: &str,
    remote_cmd: Option<&str>,
    instance_id: &str,
) -> Result<String> {
    ssh.validate()?;

    let mut args: Vec<String> = vec!["ssh".to_string(), "-t".to_string()];
    if let Some(control_path) = verified_ssh_control_path() {
        args.extend([
            "-o".to_string(),
            "ControlMaster=auto".to_string(),
            "-o".to_string(),
            format!("ControlPersist={SSH_CONTROL_PERSIST_SECS}"),
            "-o".to_string(),
            format!("ControlPath={control_path}"),
        ]);
    } else {
        args.extend([
            "-o".to_string(),
            "ControlMaster=no".to_string(),
            "-o".to_string(),
            "ControlPath=none".to_string(),
        ]);
    }
    args.extend([
        "-o".to_string(),
        format!("ServerAliveInterval={SSH_SERVER_ALIVE_INTERVAL}"),
        "-o".to_string(),
        format!("ServerAliveCountMax={SSH_SERVER_ALIVE_COUNT_MAX}"),
        "-o".to_string(),
        "TCPKeepAlive=no".to_string(),
        "-o".to_string(),
        "IPQoS=none".to_string(),
        "-o".to_string(),
        "Compression=no".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "SendEnv=COLORTERM".to_string(),
    ]);

    if let Some(port) = ssh.port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }

    if let Some(ref extra) = ssh.extra_ssh_args {
        let tokens = validate_extra_ssh_args(extra)?;
        args.extend(tokens);
    }

    let remote_tmux_name = if ssh.remote_tmux {
        let short_id: String = instance_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        let suffix = if short_id.is_empty() {
            "session".to_string()
        } else {
            short_id
        };
        Some(format!("gato_{suffix}"))
    } else {
        None
    };

    let destination = ssh.destination();
    let remote_command =
        build_remote_bootstrap_script(remote_path, remote_cmd, remote_tmux_name.as_deref());

    args.push("--".to_string());
    args.push(destination);
    args.push(remote_command);

    Ok(args
        .into_iter()
        .map(|arg| shell_escape(&arg))
        .collect::<Vec<_>>()
        .join(" "))
}

/// Build an instant multiplexed `ssh -t` interactive shell command targeting
/// the same remote host and directory (used for paired `t` terminal panes and
/// `tool == "shell"` sessions). Never wraps in remote tmux so paired shells
/// always open a fresh interactive shell in ~15–30ms over the warm master.
pub fn build_ssh_shell_command(ssh: &SshInfo, remote_path: &str) -> Result<String> {
    let mut shell_ssh = ssh.clone();
    shell_ssh.remote_tmux = false;
    build_ssh_launch_command(&shell_ssh, remote_path, None, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ssh_destination_handles_common_forms() {
        assert_eq!(
            parse_ssh_destination("gpu-box").unwrap(),
            (None, "gpu-box".to_string(), None)
        );
        assert_eq!(
            parse_ssh_destination("ubuntu@10.0.0.5").unwrap(),
            (Some("ubuntu".to_string()), "10.0.0.5".to_string(), None)
        );
        assert_eq!(
            parse_ssh_destination("ubuntu@10.0.0.5:2222").unwrap(),
            (
                Some("ubuntu".to_string()),
                "10.0.0.5".to_string(),
                Some(2222)
            )
        );
        assert_eq!(
            parse_ssh_destination("ssh://alice@dev.example.com:2200/").unwrap(),
            (
                Some("alice".to_string()),
                "dev.example.com".to_string(),
                Some(2200)
            )
        );
        assert_eq!(
            parse_ssh_destination("[2001:db8::1]:2222").unwrap(),
            (None, "2001:db8::1".to_string(), Some(2222))
        );
        assert_eq!(
            parse_ssh_destination("root@[::1]:2200").unwrap(),
            (Some("root".to_string()), "::1".to_string(), Some(2200))
        );
        assert_eq!(
            parse_ssh_destination("2001:db8::1").unwrap(),
            (None, "2001:db8::1".to_string(), None)
        );
    }

    #[test]
    fn validate_ssh_host_rejects_option_and_shell_injection() {
        for bad in [
            "",
            "   ",
            "-oProxyCommand=evil",
            "host name",
            "host;rm -rf /",
            "host$(whoami)",
            "host`id`",
            "host\nevil",
            "host|cat",
            "host&bg",
            "host/path",
        ] {
            assert!(
                validate_ssh_host(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
        for good in [
            "devbox",
            "gpu-01.internal",
            "10.0.0.5",
            "ubuntu@devbox",
            "::1",
        ] {
            assert!(
                validate_ssh_host(good).is_ok(),
                "expected '{good}' to be accepted"
            );
        }
    }

    #[test]
    fn ssh_control_path_is_well_under_macos_sun_path_limit() {
        let path = ssh_control_path();
        assert!(path.starts_with("/tmp/gato-cm-"), "got: {path}");
        assert!(
            path.ends_with("/%C") || path.ends_with("-%C"),
            "got: {path}"
        );
        // `%C` expands to 40 hex chars; macOS sockaddr_un.sun_path limit is 104 bytes.
        let expanded_len = path.len() - 2 + 40;
        assert!(
            expanded_len < 104,
            "expanded control path length {expanded_len} must stay under 104 bytes"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let dir = ssh_control_dir().expect("private control dir");
            let meta = std::fs::symlink_metadata(&dir).unwrap();
            assert!(meta.file_type().is_dir());
            assert_eq!(meta.uid(), nix::unistd::geteuid().as_raw());
            assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn build_ssh_launch_command_includes_low_latency_flags_and_inline_terminfo() {
        let info = SshInfo::from_input("ubuntu@gpu-box:2222", None, None, None, false).unwrap();
        let cmd = build_ssh_launch_command(&info, "~/Code/my repo", Some("claude"), "abc12345def")
            .unwrap();

        for expected in [
            "ControlMaster=auto",
            "ControlPersist=600",
            "ControlPath=/tmp/gato-cm-",
            "ServerAliveInterval=10",
            "ServerAliveCountMax=3",
            "TCPKeepAlive=no",
            "IPQoS=none",
            "Compression=no",
            "ConnectTimeout=10",
            "SendEnv=COLORTERM",
            "'-p' '2222'",
            "'--' 'ubuntu@gpu-box'",
            "/home/linuxbrew/.linuxbrew/bin",
            "infocmp",
            "xterm-256color",
            "COLORTERM",
            "cd \"${HOME}\"/",
            "Code/my repo",
            "claude",
        ] {
            assert!(
                cmd.contains(expected),
                "command missing '{expected}':\n{cmd}"
            );
        }
        // Must never pass SetEnv=TERM=... which clobbers ~/.ssh/config SetEnv.
        assert!(!cmd.contains("SetEnv=TERM"));
        // remote_tmux is false, so no remote tmux wrapper.
        assert!(!cmd.contains("tmux -L gato"));
    }

    #[test]
    fn classify_ssh_auth_failure_distinguishes_mfa_hostkey_and_network_errors() {
        for needs_login in [
            "Permission denied (publickey,keyboard-interactive).",
            "Permission denied (password).",
            "Received disconnect from 10.0.0.1: Too many authentication failures",
            "Duo two-factor login for alice\nEnter a passcode:",
            "Confirm user presence for key ED25519-SK (touch your security key)",
            "No more authentication methods to try.",
        ] {
            assert_eq!(
                classify_ssh_auth_failure(needs_login),
                SshAuthFailureKind::NeedsLogin,
                "expected NeedsLogin for: {needs_login}"
            );
        }

        assert_eq!(
            classify_ssh_auth_failure("Host key verification failed."),
            SshAuthFailureKind::HostKeyFailed
        );
        assert_eq!(
            classify_ssh_auth_failure(
                "ssh: connect to host 10.0.0.5 port 22: Connection timed out"
            ),
            SshAuthFailureKind::Other
        );
    }

    #[test]
    fn parse_ssh_g_controlpath_and_confinement_guard() {
        let out = "user alice\ncontrolpath /tmp/gato-cm-1000/0123456789abcdef\nport 22\n";
        let sock = parse_ssh_g_controlpath(out).unwrap();
        assert_eq!(sock, PathBuf::from("/tmp/gato-cm-1000/0123456789abcdef"));
        assert!(is_path_inside_control_dir(
            &sock,
            Path::new("/tmp/gato-cm-1000")
        ));
        assert!(!is_path_inside_control_dir(
            Path::new("/tmp/gato-cm-1000/../etc/passwd"),
            Path::new("/tmp/gato-cm-1000")
        ));
        assert!(!is_path_inside_control_dir(
            Path::new("/tmp/other/sock"),
            Path::new("/tmp/gato-cm-1000")
        ));
        assert_eq!(parse_ssh_g_controlpath("controlpath none\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn remote_path_export_and_linger_fn_pass_posix_sh_syntax() {
        use std::io::Write as _;
        let script = format!("{REMOTE_PATH_EXPORT}; {REMOTE_LINGER_CHECK_FN}; gato_check_linger\n");
        let mut child = Command::new("/bin/sh")
            .arg("-n")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn /bin/sh -n");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait /bin/sh -n");
        assert!(
            out.status.success(),
            "POSIX sh syntax check failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn build_ssh_launch_command_supports_remote_tmux_with_fallback() {
        let info = SshInfo::from_input("devbox", None, None, None, true).unwrap();
        let cmd =
            build_ssh_launch_command(&info, "/srv/app", Some("codex"), "deadbeef9999").unwrap();

        assert!(cmd.contains("tmux -L gato has-session -t"));
        assert!(cmd.contains("gato_deadbeef"));
        assert!(cmd.contains("-c \"$PWD\""));
        assert!(cmd.contains("status off"));
        assert!(cmd.contains("escape-time 10"));
        assert!(cmd.contains("attach-session"));
        assert!(cmd.contains("codex"));
    }

    #[test]
    fn build_ssh_shell_command_launches_remote_login_shell_without_remote_tmux() {
        let info = SshInfo::from_input("devbox", Some("alice".into()), None, None, true).unwrap();
        let cmd = build_ssh_shell_command(&info, "~").unwrap();

        assert!(cmd.contains("'--' 'alice@devbox'"));
        assert!(cmd.contains("exec \"${SHELL:-/bin/sh}\" -l"));
        assert!(!cmd.contains("tmux -L gato"));
    }

    #[test]
    fn ssh_info_serde_omits_empty_optional_fields() {
        let info = SshInfo {
            host: "devbox".to_string(),
            user: None,
            port: None,
            extra_ssh_args: None,
            remote_tmux: false,
        };
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(json, r#"{"host":"devbox"}"#);
        let parsed: SshInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, info);
    }

    #[test]
    fn display_host_formats_user_port_and_ipv6() {
        let a = SshInfo::from_input("devbox", None, None, None, false).unwrap();
        assert_eq!(a.display_host(), "devbox");
        assert_eq!(a.short_host(), "devbox");

        let b = SshInfo::from_input("ubuntu@gpu:22", None, None, None, false).unwrap();
        assert_eq!(b.display_host(), "ubuntu@gpu");
        assert_eq!(b.short_host(), "gpu");

        let c = SshInfo::from_input("ubuntu@gpu:2222", None, None, None, false).unwrap();
        assert_eq!(c.display_host(), "ubuntu@gpu:2222");

        let d = SshInfo::from_input("root@[::1]:2222", None, None, None, false).unwrap();
        assert_eq!(d.display_host(), "root@[::1]:2222");
    }
}
