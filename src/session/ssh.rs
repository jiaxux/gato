//! Remote SSH session metadata, validation, and low-latency command builders.
//!
//! Remote SSH sessions run inside a local tmux pane (preserving Gato's live
//! VT preview, zero-fork live-send keystrokes, native `Enter` attach, and
//! pane-content status detection) while launching an optimized `ssh -t`
//! connection to the remote host:
//!
//! - OpenSSH `ControlMaster=auto` + `ControlPersist=600` over a short
//!   `/tmp/gato-ssh-<euid>-%C` socket (< 104-byte macOS `sun_path` limit) so
//!   subsequent sessions, reconnects, and paired `t` terminals connect in
//!   ~15–30ms without repeating TCP/SSH handshakes.
//! - `IPQoS=none` + `Compression=no` to avoid macOS/Wi-Fi DSCP packet stalls
//!   and compression flush jitter on interactive keystrokes.
//! - `ServerAliveInterval=15` + `ServerAliveCountMax=3` + `TCPKeepAlive=no`
//!   so brief Wi-Fi sleeps survive while truly dead links fail cleanly.
//! - Zero-extra-RTT inline terminfo safety inside a shell-agnostic `sh -c`
//!   bootstrap (`infocmp "${TERM:-}" >/dev/null 2>&1 || export TERM=xterm-256color`)
//!   that preserves user `~/.ssh/config` `SetEnv` directives and works whether
//!   the remote login shell is bash, zsh, sh, or fish.

use std::path::PathBuf;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use super::environment::shell_escape;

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

/// Return a short per-user OpenSSH `ControlPath` under `/tmp`.
///
/// Using `%C` (a 40-character hash of `%l%h%p%r`) keeps the full socket path
/// around ~62 bytes — safely below macOS's 104-byte `sockaddr_un.sun_path`
/// limit even for long EC2/GCP hostnames.
pub fn ssh_control_path() -> String {
    #[cfg(unix)]
    {
        let euid = nix::unistd::geteuid();
        format!("/tmp/gato-ssh-{euid}-%C")
    }
    #[cfg(not(unix))]
    {
        "/tmp/gato-ssh-%C".to_string()
    }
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

    let control_path = ssh_control_path();
    let mut args: Vec<String> = vec![
        "ssh".to_string(),
        "-t".to_string(),
        "-o".to_string(),
        "ControlMaster=auto".to_string(),
        "-o".to_string(),
        "ControlPersist=600".to_string(),
        "-o".to_string(),
        format!("ControlPath={control_path}"),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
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
    ];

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
        assert!(path.starts_with("/tmp/gato-ssh-"));
        assert!(path.ends_with("-%C"));
        // `%C` expands to 40 hex chars; macOS sockaddr_un.sun_path limit is 104 bytes.
        let expanded_len = path.len() - 2 + 40;
        assert!(
            expanded_len < 104,
            "expanded control path length {expanded_len} must stay under 104 bytes"
        );
    }

    #[test]
    fn build_ssh_launch_command_includes_low_latency_flags_and_inline_terminfo() {
        let info = SshInfo::from_input("ubuntu@gpu-box:2222", None, None, None, false).unwrap();
        let cmd = build_ssh_launch_command(&info, "~/Code/my repo", Some("claude"), "abc12345def")
            .unwrap();

        for expected in [
            "ControlMaster=auto",
            "ControlPersist=600",
            "ControlPath=/tmp/gato-ssh-",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
            "TCPKeepAlive=no",
            "IPQoS=none",
            "Compression=no",
            "ConnectTimeout=10",
            "SendEnv=COLORTERM",
            "'-p' '2222'",
            "'--' 'ubuntu@gpu-box'",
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
