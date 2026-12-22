//! Background remote-machine supervisor, SSH loopback tunnel manager, session
//! sync poller, async lifecycle RPC client, and interactive attach command
//! builder for the Gato TUI.
//!
//! Discovers configured remote hosts from `<app_dir>/desktop-state/remote-machines.json`
//! (hot-reloading mtime changes without restarting the TUI), bootstraps or adopts
//! each machine's loopback `gato serve` daemon over the shared OpenSSH
//! `ControlMaster` (`/tmp/gato-cm-<euid>/%C`), establishes a managed loopback
//! tunnel (`ssh -N -T -L` with automatic `GATO_STDIO_V1` stdio-bridge fallback
//! for `--via` or restricted `sshd` hosts), polls `GET /api/sessions`, and
//! dispatches non-blocking lifecycle RPCs (`start`/`stop`/`restart`/`ensure`/
//! `send`/`trash`/`delete`/`create`).

use std::collections::{HashMap, HashSet};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::session::environment::shell_escape;
use crate::session::remote_machines::{
    build_target_exec_argv, default_machine_group_label, load_remote_machines,
    remote_machines_path, resolve_shared_app_dir, run_tokio_command_bounded, RemoteMachineConfig,
    RemoteTarget,
};
use crate::session::ssh::{
    check_control_master_alive, classify_ssh_auth_failure, parse_ssh_destination,
    recover_stale_control_master, verified_ssh_control_path, SshAuthFailureKind, SshInfo,
    REMOTE_PATH_EXPORT, SSH_CONTROL_PERSIST_SECS, SSH_SERVER_ALIVE_COUNT_MAX,
    SSH_SERVER_ALIVE_INTERVAL,
};
use crate::session::stdio_transport::{
    run_stdio_bridge_client, ConnectedBridgeInfo, PortForwardSpec, StdioTransportSpec,
};
use crate::session::{
    is_safe_remote_session_id, make_remote_session_id, Instance, RemoteSessionOrigin, Status,
    TerminalInfo, View, REMOTE_SESSION_ID_PREFIX,
};

/// Header sent on federated daemon-to-daemon requests so the remote daemon
/// returns local sessions only and never recurses into transitive federation.
pub const FEDERATED_REQUEST_HEADER: &str = "x-gato-federated";

/// Cached raw JSON session objects polled from one connected remote daemon.
/// Preserves every `SessionResponse` field losslessly for server-side
/// federation without blocking `GET /api/sessions` on remote network I/O.
#[derive(Debug, Clone)]
pub struct CachedRemoteMachineSnapshot {
    pub machine_host: String,
    pub machine_label: String,
    pub sessions: Vec<serde_json::Value>,
}

const REMOTE_BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(25);
const TUNNEL_READY_TIMEOUT: Duration = Duration::from_secs(8);
const TUNNEL_PING_TIMEOUT: Duration = Duration::from_millis(1200);
const SESSION_POLL_INTERVAL: Duration = Duration::from_millis(2500);
const SESSION_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const ACTION_HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const CONFIG_WATCH_INTERVAL: Duration = Duration::from_secs(10);
const MAX_CONSECUTIVE_POLL_FAILURES: u32 = 3;
const NEEDS_LOGIN_CONTROL_POLL: Duration = Duration::from_secs(5);
const NEEDS_LOGIN_RETRY_SECS: u64 = 600;
const BOOTSTRAP_STDOUT_CAP: usize = 256 * 1024;

/// Local loopback endpoint of a connected remote machine's tunneled `gato serve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDaemonEndpoint {
    /// Loopback HTTP base URL (e.g. `"http://127.0.0.1:41234"`).
    pub base_url: String,
    /// Optional bearer token read from remote `serve.token` / `serve.url`.
    pub token: Option<String>,
    /// Discovered remote `gato` binary path (e.g. `"/home/jixing/.local/bin/gato"`).
    pub remote_bin: Option<String>,
    /// Optional custom `--via` stdio transport command.
    pub via: Option<String>,
}

impl RemoteDaemonEndpoint {
    /// Build an HTTP URL for `path` (e.g. `"/api/sessions"`).
    pub fn api_url(&self, path: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        }
    }

    /// Build a WebSocket URL for `path` with query parameters and optional
    /// `?token=` authentication.
    pub fn ws_url(&self, path: &str, query_pairs: &[(&str, &str)]) -> String {
        let base = self.base_url.trim_end_matches('/');
        let ws_base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            base.to_string()
        };
        let normalized_path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        let mut params: Vec<String> = query_pairs
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    utf8_percent_encode(k, NON_ALPHANUMERIC),
                    utf8_percent_encode(v, NON_ALPHANUMERIC)
                )
            })
            .collect();
        if let Some(tok) = self
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params.push(format!(
                "token={}",
                utf8_percent_encode(tok, NON_ALPHANUMERIC)
            ));
        }
        if params.is_empty() {
            format!("{ws_base}{normalized_path}")
        } else {
            format!("{ws_base}{normalized_path}?{}", params.join("&"))
        }
    }

    /// Convert into an ACP [`crate::acp::client::discovery::DaemonEndpoint`] so
    /// remote `View::Structured` sessions mount cleanly in `EmbeddedView`.
    #[cfg(feature = "serve")]
    pub fn to_acp_daemon_endpoint(&self) -> crate::acp::client::discovery::DaemonEndpoint {
        crate::acp::client::discovery::DaemonEndpoint::new(
            self.base_url.clone(),
            self.token.clone(),
            crate::acp::client::discovery::Source::Env,
        )
    }
}

/// Payload for creating a new session natively on a connected remote machine
/// via `POST /api/sessions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCreateSession {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub path: String,
    pub tool: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub yolo_mode: bool,
    #[serde(default)]
    pub extra_args: String,
    #[serde(default)]
    pub command_override: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

/// Non-blocking remote lifecycle / refresh commands dispatched to
/// [`RemoteMachineManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteAction {
    Start {
        host: String,
        remote_id: String,
    },
    Stop {
        host: String,
        remote_id: String,
    },
    Restart {
        host: String,
        remote_id: String,
    },
    Ensure {
        host: String,
        remote_id: String,
    },
    SendMessage {
        host: String,
        remote_id: String,
        message: String,
    },
    Trash {
        host: String,
        remote_id: String,
    },
    Delete {
        host: String,
        remote_id: String,
    },
    CreateSession {
        host: String,
        payload: RemoteCreateSession,
    },
    RefreshHost {
        host: String,
    },
    RefreshAll,
}

impl RemoteAction {
    fn target_host(&self) -> Option<&str> {
        match self {
            Self::Start { host, .. }
            | Self::Stop { host, .. }
            | Self::Restart { host, .. }
            | Self::Ensure { host, .. }
            | Self::SendMessage { host, .. }
            | Self::Trash { host, .. }
            | Self::Delete { host, .. }
            | Self::CreateSession { host, .. }
            | Self::RefreshHost { host } => Some(host.as_str()),
            Self::RefreshAll => None,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Start { .. } => "start",
            Self::Stop { .. } => "stop",
            Self::Restart { .. } => "restart",
            Self::Ensure { .. } => "ensure",
            Self::SendMessage { .. } => "send",
            Self::Trash { .. } => "trash",
            Self::Delete { .. } => "delete",
            Self::CreateSession { .. } => "create",
            Self::RefreshHost { .. } => "refresh",
            Self::RefreshAll => "refresh_all",
        }
    }
}

/// Events emitted by [`RemoteMachineManager`] to the TUI main loop.
#[derive(Debug, Clone)]
pub enum RemoteMachineEvent {
    /// Updated full list of synced remote sessions for one machine.
    Snapshot {
        machine_host: String,
        machine_label: String,
        instances: Vec<Instance>,
    },
    /// A machine's loopback daemon endpoint came online (`Some`) or went
    /// offline (`None`).
    EndpointUpdated {
        machine_host: String,
        machine_label: String,
        endpoint: Option<RemoteDaemonEndpoint>,
    },
    /// Non-interactive SSH hit an MFA / password / passphrase prompt. The
    /// supervisor enters passive ControlMaster waiting until the user runs
    /// `gato ssh login <host>`.
    NeedsLogin {
        machine_host: String,
        machine_label: String,
    },
    /// Tunnel dropped or daemon became unreachable; supervisor will reconnect
    /// with backoff.
    Disconnected {
        machine_host: String,
        machine_label: String,
        error: String,
    },
    /// Non-fatal diagnostic notice for a remote machine.
    Error {
        machine_host: String,
        machine_label: String,
        message: String,
    },
    /// Completion of an async [`RemoteAction`] RPC.
    ///
    /// `result` carries `Ok(Some(created_composite_id))` for `CreateSession`,
    /// `Ok(None)` for other mutations, or `Err(message)` on failure.
    ActionComplete {
        machine_host: String,
        machine_label: String,
        action: &'static str,
        remote_id: Option<String>,
        result: Result<Option<String>, String>,
    },
    /// Machine was removed from `remote-machines.json` (or `auto_connect`
    /// disabled); the TUI should drop its synced rows.
    MachineRemoved { machine_host: String },
}

/// Subset of `GET /api/sessions` response deserialized from a remote daemon.
/// Unknown fields are ignored so newer/older remote daemons interoperate safely.
#[derive(Debug, Clone, Deserialize)]
struct RemoteSessionsEnvelope {
    #[serde(default)]
    sessions: Vec<RemoteSessionDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RemoteSessionDto {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub group_path: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub dormant: bool,
    #[serde(default)]
    pub yolo_mode: bool,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_accessed_at: Option<String>,
    #[serde(default)]
    pub idle_entered_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub favorited: bool,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub workspace_status: Option<String>,
    #[serde(default)]
    pub hibernated: bool,
    #[serde(default)]
    pub pinned_at: Option<String>,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub snoozed_until: Option<String>,
    #[serde(default)]
    pub trashed_at: Option<String>,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub has_terminal: bool,
    #[serde(default)]
    pub view: View,
    #[serde(default)]
    pub acp_session_id: Option<String>,
    #[serde(default)]
    pub acp_agent: Option<String>,
}

/// Parsed outcome of [`build_remote_daemon_bootstrap_script`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapOutcome {
    Daemon {
        port: u16,
        token: Option<String>,
        remote_bin: Option<String>,
        hostname: Option<String>,
    },
    MissingGato {
        os: String,
        arch: String,
        hostname: String,
    },
    DaemonUnavailable {
        remote_bin: Option<String>,
        hostname: Option<String>,
    },
}

/// Build the single-round-trip POSIX script that finds or starts a loopback
/// `gato serve --daemon --host 127.0.0.1 --port <free>` on a remote host
/// without touching `gato __muxd` or existing agent PTYs.
pub fn build_remote_daemon_bootstrap_script(remote_bin_override: Option<&str>) -> String {
    let bin_override_line = match remote_bin_override
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
    {
        Some(bin) => format!(
            "BIN={}\nif [ ! -x \"$BIN\" ]; then BIN=\"$(command -v gato 2>/dev/null || command -v aoe 2>/dev/null || true)\"; fi",
            shell_escape(bin)
        ),
        None => "BIN=\"$(command -v gato 2>/dev/null || command -v aoe 2>/dev/null || true)\"".to_string(),
    };

    format!(
        r#"{REMOTE_PATH_EXPORT}
HNAME="$(hostname -s 2>/dev/null || hostname 2>/dev/null || echo remote)"
XDG="${{XDG_CONFIG_HOME:-$HOME/.config}}"
{bin_override_line}
if [ -z "$BIN" ]; then
  UNAME_S="$(uname -s 2>/dev/null || echo unknown)"
  UNAME_M="$(uname -m 2>/dev/null || echo unknown)"
  printf 'GATO_REMOTE_MISSING\t%s\t%s\t%s\n' "$UNAME_S" "$UNAME_M" "$HNAME"
  exit 0
fi

extract_token_from_url() {{
  printf '%s' "$1" | sed -nE 's|.*[?&]token=([^&#[:space:]]+).*|\1|p'
}}

find_daemon() {{
  for d in "${{GATO_APP_DIR:-}}" "$XDG/gato" "$HOME/.gato" "$XDG/armada" "$HOME/.armada" "$XDG/agent-of-empires" "$HOME/.agent-of-empires"; do
    [ -n "$d" ] || continue
    if [ -f "$d/serve.pid" ] && [ -f "$d/serve.url" ]; then
      pid="$(tr -d '[:space:]' < "$d/serve.pid" 2>/dev/null || true)"
      if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
        url="$(grep -E '^(localhost|local)	' "$d/serve.url" 2>/dev/null | head -n1 | cut -f2 || true)"
        if [ -z "$url" ]; then
          url="$(head -n1 "$d/serve.url" 2>/dev/null | tr -d '[:space:]' || true)"
        fi
        port="$(printf '%s' "$url" | sed -nE 's|^https?://[^/:]+:([0-9]+).*|\1|p')"
        if [ -n "$port" ] && [ "$port" -gt 0 ] 2>/dev/null; then
          tok=""
          if [ -f "$d/serve.token" ]; then
            tok="$(tr -d '[:space:]' < "$d/serve.token" 2>/dev/null || true)"
          fi
          if [ -z "$tok" ]; then
            tok="$(extract_token_from_url "$url")"
          fi
          printf '%s\t%s\n' "$port" "$tok"
          return 0
        fi
      fi
    fi
  done
  return 1
}}

pick_free_port() {{
  if command -v python3 >/dev/null 2>&1; then
    p="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()' 2>/dev/null || true)"
    if [ -n "$p" ] && [ "$p" -gt 0 ] 2>/dev/null; then
      printf '%s' "$p"
      return 0
    fi
  fi
  printf '%s' "18080"
}}

FOUND="$(find_daemon || true)"
if [ -z "$FOUND" ]; then
  TARGET_PORT="$(pick_free_port)"
  "$BIN" serve --daemon --host 127.0.0.1 --port "$TARGET_PORT" >/dev/null 2>&1 </dev/null &
  i=0
  while [ "$i" -lt 60 ]; do
    FOUND="$(find_daemon || true)"
    if [ -n "$FOUND" ]; then
      break
    fi
    sleep 0.1
    i=$((i + 1))
  done
fi

if [ -n "$FOUND" ]; then
  PORT="$(printf '%s' "$FOUND" | cut -f1)"
  TOK="$(printf '%s' "$FOUND" | cut -f2)"
  printf 'GATO_REMOTE_DAEMON\t%s\t%s\t%s\t%s\n' "$PORT" "$TOK" "$BIN" "$HNAME"
  exit 0
fi

printf 'GATO_REMOTE_CLI_ONLY\t%s\t%s\n' "$BIN" "$HNAME"
"#
    )
}

/// Parse stdout emitted by [`build_remote_daemon_bootstrap_script`], ignoring
/// any leading MOTD or shell profile lines.
pub fn parse_bootstrap_output(stdout: &str) -> Option<BootstrapOutcome> {
    for raw in stdout.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("GATO_REMOTE_DAEMON\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if let Some(port) = parts.first().and_then(|p| p.trim().parse::<u16>().ok()) {
                if port > 0 {
                    let token = parts
                        .get(1)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let remote_bin = parts
                        .get(2)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let hostname = parts
                        .get(3)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    return Some(BootstrapOutcome::Daemon {
                        port,
                        token,
                        remote_bin,
                        hostname,
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("GATO_REMOTE_MISSING\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 3 {
                return Some(BootstrapOutcome::MissingGato {
                    os: parts[0].trim().to_string(),
                    arch: parts[1].trim().to_string(),
                    hostname: parts[2].trim().to_string(),
                });
            }
        } else if let Some(rest) = line.strip_prefix("GATO_REMOTE_CLI_ONLY\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            let remote_bin = parts
                .first()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let hostname = parts
                .get(1)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return Some(BootstrapOutcome::DaemonUnavailable {
                remote_bin,
                hostname,
            });
        }
    }
    None
}

/// Build the argv for a background `ssh -N -T -L` loopback tunnel reusing our
/// shared private `ControlMaster`.
pub fn build_ssh_tunnel_args(
    dest: &str,
    ssh_port: Option<u16>,
    local_port: u16,
    remote_port: u16,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-N".into(),
        "-T".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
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
        "-L".into(),
        format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"),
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
    if let Some(p) = ssh_port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(dest.to_string());
    args
}

/// Build an interactive `(program, argv)` to attach directly to a remote
/// session (`exec <remote_bin> session attach <remote_id>`) or open an
/// interactive remote shell in `project_path` (`is_terminal_pane == true`).
///
/// Reuses the shared private `ControlMaster`, disables Nagle/DSCP jitter
/// (`IPQoS=none`, `Compression=no`), exports `REMOTE_PATH_EXPORT`, and safely
/// validates/escapes `remote_id`.
pub fn build_remote_attach_command(
    origin: &RemoteSessionOrigin,
    is_terminal_pane: bool,
) -> Result<(String, Vec<String>)> {
    build_remote_attach_command_with_path(origin, is_terminal_pane, None)
}

/// Variant of [`build_remote_attach_command`] accepting an optional remote
/// `project_path` for `is_terminal_pane == true` shells.
pub fn build_remote_attach_command_with_path(
    origin: &RemoteSessionOrigin,
    is_terminal_pane: bool,
    project_path: Option<&str>,
) -> Result<(String, Vec<String>)> {
    if !is_safe_remote_session_id(&origin.remote_id) {
        bail!("Invalid remote session id '{}'", origin.remote_id);
    }

    let remote_bin = origin
        .remote_bin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
        .unwrap_or("gato");

    let term_preamble = r#"infocmp "${TERM:-}" >/dev/null 2>&1 || export TERM=xterm-256color; export COLORTERM="${COLORTERM:-truecolor}""#;
    let body = if is_terminal_pane {
        let cd_stmt = match project_path.map(str::trim).filter(|p| !p.is_empty()) {
            Some("~") => r#"cd "${HOME}" 2>/dev/null || true; "#.to_string(),
            Some(p) if p.starts_with("~/") => {
                let tail = p.trim_start_matches("~/");
                format!(
                    r#"cd "${{HOME}}/"{} 2>/dev/null || true; "#,
                    shell_escape(tail)
                )
            }
            Some(p) => format!("cd {} 2>/dev/null || true; ", shell_escape(p)),
            None => String::new(),
        };
        format!(r#"{REMOTE_PATH_EXPORT}; {term_preamble}; {cd_stmt}exec "${{SHELL:-/bin/sh}}" -l"#)
    } else {
        format!(
            "{REMOTE_PATH_EXPORT}; {term_preamble}; exec {} session attach {}",
            shell_escape(remote_bin),
            shell_escape(&origin.remote_id)
        )
    };

    if let Some(via_cmd) = origin
        .via
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut tokens = shell_words::split(via_cmd)
            .map_err(|e| anyhow!("Invalid --via command '{via_cmd}': {e}"))?;
        if tokens.is_empty() {
            bail!("--via command cannot be empty");
        }
        let program = tokens.remove(0);
        tokens.push("/bin/sh".to_string());
        tokens.push("-c".to_string());
        tokens.push(body);
        return Ok((program, tokens));
    }

    let (user, host, port) = parse_ssh_destination(&origin.machine_host)?;
    let dest = match user {
        Some(u) => format!("{u}@{host}"),
        None => host,
    };

    let mut args: Vec<String> = vec![
        "-t".into(),
        "-o".into(),
        "IPQoS=none".into(),
        "-o".into(),
        "Compression=no".into(),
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
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(dest);
    args.push(format!("/bin/sh -c {}", shell_escape(&body)));
    Ok(("ssh".to_string(), args))
}

fn parse_rfc3339_opt(raw: Option<&str>) -> Option<DateTime<Utc>> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_remote_status(raw: &str) -> Status {
    if let Some(st) = Status::from_api_str(raw.trim()) {
        return st;
    }
    match raw.trim().to_ascii_lowercase().as_str() {
        "running" => Status::Running,
        "waiting" => Status::Waiting,
        "idle" => Status::Idle,
        "unknown" => Status::Unknown,
        "stopped" => Status::Stopped,
        "error" => Status::Error,
        "starting" => Status::Starting,
        "deleting" => Status::Deleting,
        "creating" => Status::Creating,
        _ => Status::Unknown,
    }
}

/// Map a remote daemon's `SessionResponse` DTO into an in-memory [`Instance`]
/// tagged with [`RemoteSessionOrigin`] and existing `ssh_info` so `HomeView`
/// renders it with zero visual redesign while keeping it strictly out of local
/// `sessions.json`.
pub(crate) fn map_remote_session_to_instance(
    machine_host: &str,
    machine_label: &str,
    via: Option<&str>,
    remote_bin: Option<&str>,
    dto: RemoteSessionDto,
) -> Option<Instance> {
    if dto.id.starts_with(REMOTE_SESSION_ID_PREFIX) || !is_safe_remote_session_id(&dto.id) {
        return None;
    }

    let composite_id = make_remote_session_id(machine_host, &dto.id);
    let title = if dto.title.trim().is_empty() {
        dto.id.clone()
    } else {
        dto.title
    };
    let project_path = if dto.project_path.trim().is_empty() {
        "~".to_string()
    } else {
        dto.project_path
    };

    let mut inst = Instance::new(&title, &project_path);
    inst.id = composite_id;
    let trimmed_group = dto.group_path.trim().trim_matches('/');
    inst.group_path = if trimmed_group.is_empty() {
        machine_label.to_string()
    } else {
        format!("{machine_label}/{trimmed_group}")
    };
    inst.tool = if dto.tool.trim().is_empty() {
        "claude".to_string()
    } else {
        dto.tool
    };
    inst.status = parse_remote_status(&dto.status);
    inst.yolo_mode = dto.yolo_mode;
    inst.created_at = parse_rfc3339_opt(Some(&dto.created_at)).unwrap_or_else(Utc::now);
    inst.last_accessed_at = parse_rfc3339_opt(dto.last_accessed_at.as_deref());
    inst.idle_entered_at = parse_rfc3339_opt(dto.idle_entered_at.as_deref());
    inst.archived_at = parse_rfc3339_opt(dto.archived_at.as_deref());
    inst.snoozed_until = parse_rfc3339_opt(dto.snoozed_until.as_deref());
    inst.pinned_at = parse_rfc3339_opt(dto.pinned_at.as_deref());
    inst.trashed_at = parse_rfc3339_opt(dto.trashed_at.as_deref());
    inst.favorited_at = dto.favorited.then_some(inst.created_at);
    inst.idle_dormant_since = dto.dormant.then_some(inst.created_at);
    inst.unread = dto.unread;
    inst.last_error = dto.last_error;
    inst.color = dto.color;
    inst.comment = dto.comment;
    inst.workspace_status = dto.workspace_status;
    inst.hibernated = dto.hibernated;
    if dto.has_terminal {
        inst.terminal_info = Some(TerminalInfo { created: true });
    }
    inst.view = dto.view;
    inst.acp_session_id = dto.acp_session_id;
    inst.agent_name = dto.acp_agent;
    inst.source_profile = format!("remote:{machine_label}");
    inst.ssh_info = Some(SshInfo {
        host: machine_label.to_string(),
        user: None,
        port: None,
        extra_ssh_args: None,
        remote_tmux: false,
    });
    inst.remote_origin = Some(RemoteSessionOrigin {
        machine_host: machine_host.to_string(),
        machine_label: machine_label.to_string(),
        remote_id: dto.id,
        via: via.map(str::to_string),
        remote_bin: remote_bin.map(str::to_string),
    });

    Some(inst)
}

fn pick_ephemeral_local_port() -> Result<u16> {
    let listener =
        TcpListener::bind("127.0.0.1:0").context("bind ephemeral loopback port for SSH tunnel")?;
    Ok(listener.local_addr()?.port())
}

fn file_mtime_fingerprint(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

fn attach_auth_header(
    req: reqwest::RequestBuilder,
    token: Option<&str>,
) -> reqwest::RequestBuilder {
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => req.bearer_auth(tok),
        None => req,
    }
}

#[cfg(unix)]
fn local_hostnames() -> Vec<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid writable memory of `buf.len()` bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
    if rc != 0 {
        return Vec::new();
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let Ok(full) = std::str::from_utf8(&buf[..nul]) else {
        return Vec::new();
    };
    let lower = full.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let mut out = vec![lower.clone()];
    if let Some((short, _)) = lower.split_once('.') {
        if !short.is_empty() && short != lower {
            out.push(short.to_string());
        }
    }
    out
}

#[cfg(not(unix))]
fn local_hostnames() -> Vec<String> {
    let mut out = Vec::new();
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(key) {
            let lower = val.trim().to_ascii_lowercase();
            if !lower.is_empty() && !out.contains(&lower) {
                out.push(lower.clone());
                if let Some((short, _)) = lower.split_once('.') {
                    if !short.is_empty() && !out.contains(&short.to_string()) {
                        out.push(short.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Fast pre-connect check rejecting obvious self-targets (`localhost`, loopback
/// IPs, or this machine's own hostname) when running inside `gato serve`.
pub(crate) fn is_probable_self_host(host: &str) -> bool {
    let Ok((_user, bare, _port)) = parse_ssh_destination(host) else {
        return false;
    };
    let norm = bare
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if matches!(norm.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    let locals = local_hostnames();
    if locals.iter().any(|h| h == &norm) {
        return true;
    }
    if let Some((short, _)) = norm.split_once('.') {
        if !short.is_empty() && locals.iter().any(|h| h == short) {
            return true;
        }
    }
    false
}

/// Authoritative self-loop check against a tunneled daemon's `GET /api/about`
/// JSON response body. Returns `true` when `server_instance_id` matches our
/// own `gato serve` process UUID.
pub(crate) fn about_body_matches_self_server_id(body: &str, self_server_id: &str) -> bool {
    if self_server_id.trim().is_empty() {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("server_instance_id")
                .and_then(|id| id.as_str())
                .map(|id| id == self_server_id)
        })
        .unwrap_or(false)
}

enum TunnelReadyError {
    SelfHost,
    Other(String),
}

async fn wait_for_tunnel_http_ready(
    client: &reqwest::Client,
    endpoint: &RemoteDaemonEndpoint,
    tunnel_child: &mut tokio::process::Child,
    self_server_id: Option<&str>,
    cancel: &CancellationToken,
) -> std::result::Result<(), TunnelReadyError> {
    let url = endpoint.api_url("/api/about");
    let deadline = tokio::time::Instant::now() + TUNNEL_READY_TIMEOUT;

    loop {
        if cancel.is_cancelled() {
            return Err(TunnelReadyError::Other("cancelled".to_string()));
        }
        if let Ok(Some(status)) = tunnel_child.try_wait() {
            return Err(TunnelReadyError::Other(format!(
                "SSH tunnel exited prematurely with {status}"
            )));
        }
        let req = attach_auth_header(client.get(&url), endpoint.token.as_deref())
            .header(FEDERATED_REQUEST_HEADER, "1")
            .timeout(TUNNEL_PING_TIMEOUT);
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Some(self_id) = self_server_id {
                    let body = resp.text().await.unwrap_or_default();
                    if about_body_matches_self_server_id(&body, self_id) {
                        return Err(TunnelReadyError::SelfHost);
                    }
                }
                return Ok(());
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::UNAUTHORIZED => {
                return Err(TunnelReadyError::Other(
                    "Remote daemon rejected auth token (HTTP 401)".to_string(),
                ));
            }
            _ => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(TunnelReadyError::Other(format!(
                "Timed out waiting for tunneled remote daemon at {url}"
            )));
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(TunnelReadyError::Other("cancelled".to_string())),
            _ = tokio::time::sleep(Duration::from_millis(120)) => {}
        }
    }
}

async fn verify_endpoint_not_self_host(
    client: &reqwest::Client,
    endpoint: &RemoteDaemonEndpoint,
    self_server_id: Option<&str>,
) -> std::result::Result<(), TunnelReadyError> {
    let Some(self_id) = self_server_id else {
        return Ok(());
    };
    let url = endpoint.api_url("/api/about");
    let req = attach_auth_header(client.get(&url), endpoint.token.as_deref())
        .header(FEDERATED_REQUEST_HEADER, "1")
        .timeout(TUNNEL_PING_TIMEOUT);
    if let Ok(resp) = req.send().await {
        if resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            if about_body_matches_self_server_id(&body, self_id) {
                return Err(TunnelReadyError::SelfHost);
            }
        }
    }
    Ok(())
}

enum ActiveTunnel {
    SshProcess(tokio::process::Child),
    StdioBridge {
        cancel: CancellationToken,
        handle: tokio::task::JoinHandle<Result<()>>,
    },
}

impl Drop for ActiveTunnel {
    fn drop(&mut self) {
        if let Self::StdioBridge { cancel, handle } = self {
            cancel.cancel();
            handle.abort();
        }
    }
}

impl ActiveTunnel {
    async fn wait_exit(&mut self) -> String {
        match self {
            Self::SshProcess(child) => match child.wait().await {
                Ok(status) => format!("SSH tunnel exited ({status})"),
                Err(e) => format!("SSH tunnel wait error: {e}"),
            },
            Self::StdioBridge { handle, .. } => match handle.await {
                Ok(Ok(())) => "stdio bridge closed".to_string(),
                Ok(Err(e)) => format!("stdio bridge error: {e}"),
                Err(e) => format!("stdio bridge task error: {e}"),
            },
        }
    }
}

async fn connect_via_stdio_bridge(
    cfg: &RemoteMachineConfig,
    remote_bin: Option<String>,
    cancel: CancellationToken,
) -> Result<(RemoteDaemonEndpoint, ActiveTunnel)> {
    let spec = if let Some(ref via_cmd) = cfg.via {
        StdioTransportSpec::Via {
            command: via_cmd.clone(),
            remote_bin: remote_bin.clone(),
        }
    } else {
        StdioTransportSpec::Ssh {
            host: cfg.host.clone(),
            port: None,
            remote_bin: remote_bin.clone(),
        }
    };

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<ConnectedBridgeInfo>();
    let bridge_cancel = cancel.child_token();
    let task_cancel = bridge_cancel.clone();
    let handle = tokio::spawn(async move {
        run_stdio_bridge_client(
            spec,
            vec![PortForwardSpec {
                local_port: 0,
                remote_port: None,
            }],
            task_cancel,
            move |info| {
                let _ = ready_tx.send(info);
            },
        )
        .await
    });

    let info = tokio::select! {
        _ = cancel.cancelled() => {
            bridge_cancel.cancel();
            handle.abort();
            bail!("cancelled");
        }
        res = tokio::time::timeout(REMOTE_BOOTSTRAP_TIMEOUT, ready_rx) => {
            match res {
                Ok(Ok(info)) => info,
                Ok(Err(_)) => {
                    bridge_cancel.cancel();
                    let err_detail = match handle.await {
                        Ok(Err(e)) => e.to_string(),
                        _ => "stdio bridge closed before ready".to_string(),
                    };
                    bail!("{err_detail}");
                }
                Err(_) => {
                    bridge_cancel.cancel();
                    handle.abort();
                    bail!("Timed out starting remote stdio bridge");
                }
            }
        }
    };

    let local_port = info
        .bindings
        .first()
        .map(|b| b.local_port)
        .filter(|&p| p > 0)
        .ok_or_else(|| {
            bridge_cancel.cancel();
            handle.abort();
            anyhow!("stdio bridge did not bind a local loopback port")
        })?;

    let endpoint = RemoteDaemonEndpoint {
        base_url: format!("http://127.0.0.1:{local_port}"),
        token: info.token,
        remote_bin,
        via: cfg.via.clone(),
    };
    Ok((
        endpoint,
        ActiveTunnel::StdioBridge {
            cancel: bridge_cancel,
            handle,
        },
    ))
}

enum EstablishError {
    NeedsLogin,
    SelfHost,
    Other(String),
}

async fn establish_machine_tunnel(
    cfg: &RemoteMachineConfig,
    client: &reqwest::Client,
    self_server_id: Option<&str>,
    cancel: &CancellationToken,
) -> std::result::Result<(RemoteDaemonEndpoint, ActiveTunnel), EstablishError> {
    if cfg.via.is_some() {
        let (endpoint, tunnel) =
            connect_via_stdio_bridge(cfg, cfg.remote_bin.clone(), cancel.clone())
                .await
                .map_err(|e| EstablishError::Other(e.to_string()))?;
        if let Err(TunnelReadyError::SelfHost) =
            verify_endpoint_not_self_host(client, &endpoint, self_server_id).await
        {
            drop(tunnel);
            return Err(EstablishError::SelfHost);
        }
        return Ok((endpoint, tunnel));
    }

    let target = RemoteTarget::from_host_and_via(&cfg.host, None, None)
        .map_err(|e| EstablishError::Other(e.to_string()))?;
    let (dest, ssh_port) = target
        .ssh_dest_and_port()
        .map_err(|e| EstablishError::Other(e.to_string()))?;

    let _ = recover_stale_control_master(&dest, ssh_port).await;

    let script = build_remote_daemon_bootstrap_script(cfg.remote_bin.as_deref());
    let (program, args) = build_target_exec_argv(&target, &["/bin/sh", "-s"])
        .map_err(|e| EstablishError::Other(e.to_string()))?;

    let cap = run_tokio_command_bounded(
        &program,
        &args,
        Some(script.as_bytes()),
        REMOTE_BOOTSTRAP_TIMEOUT,
        BOOTSTRAP_STDOUT_CAP,
    )
    .await
    .map_err(|e| EstablishError::Other(e.to_string()))?;

    let stdout = String::from_utf8_lossy(&cap.stdout);
    let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();

    let outcome = parse_bootstrap_output(&stdout);
    let Some(outcome) = outcome else {
        if classify_ssh_auth_failure(&stderr) == SshAuthFailureKind::NeedsLogin {
            return Err(EstablishError::NeedsLogin);
        }
        let msg = if stderr.is_empty() {
            format!("Remote bootstrap failed ({})", cap.status)
        } else {
            stderr
        };
        return Err(EstablishError::Other(msg));
    };

    let (remote_port, token, remote_bin) = match outcome {
        BootstrapOutcome::Daemon {
            port,
            token,
            remote_bin,
            ..
        } => (port, token, remote_bin.or_else(|| cfg.remote_bin.clone())),
        BootstrapOutcome::MissingGato { .. } => {
            return Err(EstablishError::Other(format!(
                "gato is not installed on '{}' — run: gato machine update {}",
                cfg.host, cfg.host
            )));
        }
        BootstrapOutcome::DaemonUnavailable { .. } => {
            return Err(EstablishError::Other(format!(
                "Could not start remote gato serve on '{}'",
                cfg.host
            )));
        }
    };

    // Prefer native OpenSSH local port forwarding (`ssh -N -T -L`), which works
    // with any remote `gato` version. If `sshd` refuses TCP forwarding, fall
    // back transparently to Track 1's framed `GATO_STDIO_V1` stdio bridge.
    let local_port =
        pick_ephemeral_local_port().map_err(|e| EstablishError::Other(e.to_string()))?;
    let tunnel_args = build_ssh_tunnel_args(&dest, ssh_port, local_port, remote_port);
    let mut cmd = tokio::process::Command::new("ssh");
    cmd.args(&tunnel_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| EstablishError::Other(format!("spawn ssh tunnel: {e}")))?;

    let endpoint = RemoteDaemonEndpoint {
        base_url: format!("http://127.0.0.1:{local_port}"),
        token: token.clone(),
        remote_bin: remote_bin.clone(),
        via: None,
    };

    match wait_for_tunnel_http_ready(client, &endpoint, &mut child, self_server_id, cancel).await {
        Ok(()) => Ok((endpoint, ActiveTunnel::SshProcess(child))),
        Err(TunnelReadyError::SelfHost) => {
            let _ = child.kill().await;
            Err(EstablishError::SelfHost)
        }
        Err(TunnelReadyError::Other(tunnel_err)) => {
            let _ = child.kill().await;
            if cancel.is_cancelled() {
                return Err(EstablishError::Other("cancelled".to_string()));
            }
            tracing::debug!(
                target: "tui.remote_machines",
                host = %cfg.host,
                error = %tunnel_err,
                "ssh -L tunnel failed; attempting GATO_STDIO_V1 bridge fallback"
            );
            let (bridge_ep, bridge_tunnel) =
                connect_via_stdio_bridge(cfg, remote_bin, cancel.clone())
                    .await
                    .map_err(|bridge_err| {
                        EstablishError::Other(format!(
                            "SSH tunnel failed ({tunnel_err}); stdio fallback failed ({bridge_err})"
                        ))
                    })?;
            if let Err(TunnelReadyError::SelfHost) =
                verify_endpoint_not_self_host(client, &bridge_ep, self_server_id).await
            {
                drop(bridge_tunnel);
                return Err(EstablishError::SelfHost);
            }
            Ok((bridge_ep, bridge_tunnel))
        }
    }
}

async fn fetch_remote_sessions_raw(
    client: &reqwest::Client,
    endpoint: &RemoteDaemonEndpoint,
) -> Result<String> {
    let url = endpoint.api_url("/api/sessions?local_only=1");
    let resp = attach_auth_header(client.get(&url), endpoint.token.as_deref())
        .header(FEDERATED_REQUEST_HEADER, "1")
        .timeout(SESSION_FETCH_TIMEOUT)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("GET /api/sessions returned HTTP {}", resp.status());
    }
    resp.text().await.context("read /api/sessions body")
}

/// Extract validated raw local-session JSON objects from a remote daemon's
/// `/api/sessions` response (`SessionsEnvelope` or legacy bare array),
/// stripping any nested `remote::*` or unsafe session IDs to guarantee
/// loop-free single-hop federation even against older remote daemons.
pub(crate) fn extract_remote_session_values(body: &str) -> Result<Vec<serde_json::Value>> {
    let parsed: serde_json::Value =
        serde_json::from_str(body).context("parse remote /api/sessions JSON")?;
    let raw_list = if let Some(arr) = parsed.get("sessions").and_then(|v| v.as_array()) {
        arr.clone()
    } else if let Some(arr) = parsed.as_array() {
        arr.clone()
    } else {
        bail!("unexpected remote /api/sessions JSON shape");
    };
    Ok(raw_list
        .into_iter()
        .filter(|item| {
            item.get("id").and_then(|v| v.as_str()).is_some_and(|id| {
                !id.starts_with(REMOTE_SESSION_ID_PREFIX) && is_safe_remote_session_id(id)
            })
        })
        .collect())
}

/// Parse a raw `/api/sessions` JSON body (`SessionsEnvelope` or legacy bare
/// array) into mapped in-memory [`Instance`] records.
pub(crate) fn parse_remote_sessions_payload(
    machine_host: &str,
    machine_label: &str,
    via: Option<&str>,
    remote_bin: Option<&str>,
    body: &str,
) -> Result<Vec<Instance>> {
    let dtos: Vec<RemoteSessionDto> =
        if let Ok(env) = serde_json::from_str::<RemoteSessionsEnvelope>(body) {
            env.sessions
        } else {
            serde_json::from_str::<Vec<RemoteSessionDto>>(body)
                .context("parse remote /api/sessions JSON")?
        };
    Ok(dtos
        .into_iter()
        .filter_map(|dto| {
            map_remote_session_to_instance(machine_host, machine_label, via, remote_bin, dto)
        })
        .collect())
}

async fn execute_remote_action_http(
    client: &reqwest::Client,
    endpoint: &RemoteDaemonEndpoint,
    machine_host: &str,
    action: &RemoteAction,
) -> Result<Option<String>> {
    let check_id = |id: &str| -> Result<()> {
        if !is_safe_remote_session_id(id) {
            bail!("Invalid remote session id '{id}'");
        }
        Ok(())
    };

    let post_empty = |path: String| {
        let url = endpoint.api_url(&path);
        attach_auth_header(client.post(url), endpoint.token.as_deref()).timeout(ACTION_HTTP_TIMEOUT)
    };

    match action {
        RemoteAction::Start { remote_id, .. } => {
            check_id(remote_id)?;
            let resp = post_empty(format!("/api/sessions/{remote_id}/start"))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("start failed (HTTP {})", resp.status());
            }
            Ok(None)
        }
        RemoteAction::Stop { remote_id, .. } => {
            check_id(remote_id)?;
            let resp = post_empty(format!("/api/sessions/{remote_id}/stop"))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("stop failed (HTTP {})", resp.status());
            }
            Ok(None)
        }
        RemoteAction::Restart { remote_id, .. } => {
            check_id(remote_id)?;
            let stop_resp = post_empty(format!("/api/sessions/{remote_id}/stop"))
                .send()
                .await?;
            if !stop_resp.status().is_success() {
                bail!("restart/stop failed (HTTP {})", stop_resp.status());
            }
            let start_resp = post_empty(format!("/api/sessions/{remote_id}/start"))
                .send()
                .await?;
            if !start_resp.status().is_success() {
                bail!("restart/start failed (HTTP {})", start_resp.status());
            }
            Ok(None)
        }
        RemoteAction::Ensure { remote_id, .. } => {
            check_id(remote_id)?;
            let resp = post_empty(format!("/api/sessions/{remote_id}/ensure"))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("ensure failed (HTTP {})", resp.status());
            }
            Ok(None)
        }
        RemoteAction::SendMessage {
            remote_id, message, ..
        } => {
            check_id(remote_id)?;
            let url = endpoint.api_url(&format!("/api/sessions/{remote_id}/send"));
            let resp = attach_auth_header(client.post(url), endpoint.token.as_deref())
                .timeout(ACTION_HTTP_TIMEOUT)
                .json(&serde_json::json!({ "message": message }))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("send failed (HTTP {})", resp.status());
            }
            Ok(None)
        }
        RemoteAction::Trash { remote_id, .. } => {
            check_id(remote_id)?;
            let resp = post_empty(format!("/api/sessions/{remote_id}/trash"))
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("trash failed (HTTP {})", resp.status());
            }
            Ok(None)
        }
        RemoteAction::Delete { remote_id, .. } => {
            check_id(remote_id)?;
            let url = endpoint.api_url(&format!("/api/sessions/{remote_id}"));
            let resp = attach_auth_header(client.delete(url), endpoint.token.as_deref())
                .timeout(ACTION_HTTP_TIMEOUT)
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("delete failed (HTTP {})", resp.status());
            }
            Ok(None)
        }
        RemoteAction::CreateSession { payload, .. } => {
            let url = endpoint.api_url("/api/sessions");
            let resp = attach_auth_header(client.post(url), endpoint.token.as_deref())
                .timeout(ACTION_HTTP_TIMEOUT)
                .json(payload)
                .send()
                .await?;
            if !resp.status().is_success() {
                let status = resp.status();
                let err_body = resp.text().await.unwrap_or_default();
                bail!("create failed (HTTP {status}): {}", err_body.trim());
            }
            let created_id = resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| v.get("id").and_then(|id| id.as_str()).map(str::to_string))
                .filter(|id| is_safe_remote_session_id(id))
                .map(|id| make_remote_session_id(machine_host, &id));
            Ok(created_id)
        }
        RemoteAction::RefreshHost { .. } | RemoteAction::RefreshAll => Ok(None),
    }
}

fn emit_event(
    event_tx: Option<&mpsc::UnboundedSender<RemoteMachineEvent>>,
    ui_wake: &Arc<Notify>,
    event: RemoteMachineEvent,
) {
    if let Some(tx) = event_tx {
        let _ = tx.send(event);
        ui_wake.notify_one();
    }
}

struct MachineWorkerHandle {
    config: RemoteMachineConfig,
    cancel: CancellationToken,
    refresh: Arc<Notify>,
}

/// Manages auto-connected remote machines, SSH tunnels, background session
/// polling, and non-blocking lifecycle RPCs for the Gato TUI and `gato serve`
/// federation.
pub struct RemoteMachineManager {
    action_tx: mpsc::UnboundedSender<RemoteAction>,
    event_rx: Mutex<Option<mpsc::UnboundedReceiver<RemoteMachineEvent>>>,
    endpoints: Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>>,
    configured: Arc<RwLock<Vec<RemoteMachineConfig>>>,
    snapshots: Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>>,
    shutdown: CancellationToken,
    _drop_guard: DropGuard,
}

impl RemoteMachineManager {
    /// Spawn the remote-machine supervisor using the shared `<app_dir>`
    /// (`desktop-state/remote-machines.json`). Must be called inside a Tokio
    /// runtime.
    pub fn spawn(ui_wake: Arc<Notify>) -> Self {
        let app_dir = resolve_shared_app_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::spawn_for_app_dir(app_dir, ui_wake)
    }

    /// Spawn the remote-machine supervisor rooted at a specific `app_dir`
    /// (useful for isolated unit/integration tests).
    pub fn spawn_for_app_dir(app_dir: PathBuf, ui_wake: Arc<Notify>) -> Self {
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let endpoints: Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let configured: Arc<RwLock<Vec<RemoteMachineConfig>>> = Arc::new(RwLock::new(Vec::new()));
        let snapshots: Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let shutdown = CancellationToken::new();
        let _drop_guard = shutdown.clone().drop_guard();

        let sup_endpoints = Arc::clone(&endpoints);
        let sup_configured = Arc::clone(&configured);
        let sup_snapshots = Arc::clone(&snapshots);
        let sup_shutdown = shutdown.clone();
        tokio::spawn(supervisor_loop(
            app_dir,
            action_rx,
            Some(event_tx),
            ui_wake,
            sup_endpoints,
            sup_configured,
            sup_snapshots,
            None,
            sup_shutdown,
        ));

        Self {
            action_tx,
            event_rx: Mutex::new(Some(event_rx)),
            endpoints,
            configured,
            snapshots,
            shutdown,
            _drop_guard,
        }
    }

    /// Spawn a headless remote-machine supervisor for `gato serve` federation:
    /// - Shares the server's `shutdown` token so graceful shutdown terminates
    ///   all SSH tunnels and stdio bridges promptly.
    /// - Omits the TUI `event_rx` queue so headless daemons never accumulate
    ///   unread events in memory.
    /// - Enforces self-loop detection via both pre-connect hostname checks and
    ///   authoritative `GET /api/about` `server_instance_id` verification.
    pub fn spawn_for_server(
        app_dir: PathBuf,
        self_server_id: String,
        shutdown: CancellationToken,
    ) -> Self {
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let ui_wake = Arc::new(Notify::new());
        let endpoints: Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let configured: Arc<RwLock<Vec<RemoteMachineConfig>>> = Arc::new(RwLock::new(Vec::new()));
        let snapshots: Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let child_shutdown = shutdown.child_token();
        let _drop_guard = child_shutdown.clone().drop_guard();

        let sup_endpoints = Arc::clone(&endpoints);
        let sup_configured = Arc::clone(&configured);
        let sup_snapshots = Arc::clone(&snapshots);
        let sup_shutdown = child_shutdown.clone();
        tokio::spawn(supervisor_loop(
            app_dir,
            action_rx,
            None,
            ui_wake,
            sup_endpoints,
            sup_configured,
            sup_snapshots,
            Some(self_server_id),
            sup_shutdown,
        ));

        Self {
            action_tx,
            event_rx: Mutex::new(None),
            endpoints,
            configured,
            snapshots,
            shutdown: child_shutdown,
            _drop_guard,
        }
    }

    /// Construct an in-memory manager pre-seeded with configured hosts,
    /// loopback endpoints, and cached snapshots (no background SSH spawning).
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(
        configured: Vec<RemoteMachineConfig>,
        endpoints: HashMap<String, RemoteDaemonEndpoint>,
        snapshots: HashMap<String, CachedRemoteMachineSnapshot>,
    ) -> Self {
        let (action_tx, _action_rx) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        let _drop_guard = shutdown.clone().drop_guard();
        Self {
            action_tx,
            event_rx: Mutex::new(None),
            endpoints: Arc::new(RwLock::new(endpoints)),
            configured: Arc::new(RwLock::new(configured)),
            snapshots: Arc::new(RwLock::new(snapshots)),
            shutdown,
            _drop_guard,
        }
    }

    /// Non-blocking single-event poll.
    pub fn try_recv_event(&self) -> Option<RemoteMachineEvent> {
        self.event_rx
            .lock()
            .ok()
            .and_then(|mut rx| rx.as_mut()?.try_recv().ok())
    }

    /// Drain all pending [`RemoteMachineEvent`]s without blocking.
    pub fn drain_events(&self) -> Vec<RemoteMachineEvent> {
        let mut out = Vec::new();
        if let Ok(mut guard) = self.event_rx.lock() {
            if let Some(rx) = guard.as_mut() {
                while let Ok(evt) = rx.try_recv() {
                    out.push(evt);
                }
            }
        }
        out
    }

    /// Enqueue a non-blocking [`RemoteAction`] (lifecycle RPC or refresh).
    pub fn dispatch(&self, action: RemoteAction) {
        let _ = self.action_tx.send(action);
    }

    /// Look up the active loopback [`RemoteDaemonEndpoint`] for `host` (matching
    /// exact `host` or case-insensitive `label`). Never blocks on network I/O.
    pub fn endpoint_for(&self, host_or_label: &str) -> Option<RemoteDaemonEndpoint> {
        let trimmed = host_or_label.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(guard) = self.endpoints.read() {
            if let Some(ep) = guard.get(trimmed) {
                return Some(ep.clone());
            }
        }
        let canonical = self.resolve_configured_host(trimmed)?;
        self.endpoints
            .read()
            .ok()
            .and_then(|g| g.get(&canonical).cloned())
    }

    /// Strict allowlist lookup for reverse-proxy routing: returns an active
    /// loopback endpoint ONLY when `host` exactly matches a configured
    /// `auto_connect` machine key in `remote-machines.json`.
    pub fn endpoint_for_exact_host(&self, host: &str) -> Option<RemoteDaemonEndpoint> {
        if !self.is_configured_host(host) {
            return None;
        }
        self.endpoints
            .read()
            .ok()
            .and_then(|g| g.get(host).cloned())
    }

    /// Returns `true` iff `host` is an exact configured `auto_connect` entry
    /// in `remote-machines.json`.
    pub fn is_configured_host(&self, host: &str) -> bool {
        let trimmed = host.trim();
        if trimmed.is_empty() || trimmed != host {
            return false;
        }
        self.configured
            .read()
            .ok()
            .is_some_and(|g| g.iter().any(|m| m.auto_connect && m.host == host))
    }

    /// Resolve the display/group label for a configured `host`.
    pub fn label_for_host(&self, host: &str) -> String {
        self.configured
            .read()
            .ok()
            .and_then(|g| {
                g.iter()
                    .find(|m| m.host == host)
                    .map(|m| default_machine_group_label(&m.host, Some(&m.label)))
            })
            .unwrap_or_else(|| default_machine_group_label(host, None))
    }

    /// Non-blocking snapshot of all cached remote-machine session lists,
    /// ordered deterministically by `(machine_label, machine_host)`.
    pub fn cached_remote_snapshots(&self) -> Vec<CachedRemoteMachineSnapshot> {
        let mut out: Vec<CachedRemoteMachineSnapshot> = self
            .snapshots
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| {
            a.machine_label
                .cmp(&b.machine_label)
                .then_with(|| a.machine_host.cmp(&b.machine_host))
        });
        out
    }

    /// Snapshot of currently loaded `remote-machines.json` entries.
    pub fn configured_machines(&self) -> Vec<RemoteMachineConfig> {
        self.configured
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Resolve a user-entered host or label to its canonical configured
    /// `machine_host` iff that machine currently has an active connected tunnel.
    pub fn resolve_connected_host(&self, query: &str) -> Option<String> {
        let canonical = self.resolve_configured_host(query)?;
        let connected = self
            .endpoints
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(&canonical));
        connected.then_some(canonical)
    }

    fn resolve_configured_host(&self, query: &str) -> Option<String> {
        let trimmed = query.trim();
        let guard = self.configured.read().ok()?;
        guard
            .iter()
            .find(|m| m.host == trimmed)
            .or_else(|| {
                guard.iter().find(|m| {
                    m.label.eq_ignore_ascii_case(trimmed)
                        || default_machine_group_label(&m.host, Some(&m.label))
                            .eq_ignore_ascii_case(trimmed)
                })
            })
            .map(|m| m.host.clone())
    }

    /// Gracefully cancel all machine supervisors and terminate managed tunnels.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }
}

#[allow(clippy::too_many_arguments)]
async fn supervisor_loop(
    app_dir: PathBuf,
    mut action_rx: mpsc::UnboundedReceiver<RemoteAction>,
    event_tx: Option<mpsc::UnboundedSender<RemoteMachineEvent>>,
    ui_wake: Arc<Notify>,
    endpoints: Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>>,
    configured: Arc<RwLock<Vec<RemoteMachineConfig>>>,
    snapshots: Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>>,
    self_server_id: Option<String>,
    shutdown: CancellationToken,
) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .user_agent("gato-tui-remote")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let mut workers: HashMap<String, MachineWorkerHandle> = HashMap::new();
    let config_file = remote_machines_path(&app_dir);
    let mut last_fingerprint: Option<Option<(SystemTime, u64)>> = None;

    reconcile_configured_machines(
        &app_dir,
        &config_file,
        &mut last_fingerprint,
        &mut workers,
        &client,
        event_tx.as_ref(),
        &ui_wake,
        &endpoints,
        &configured,
        &snapshots,
        self_server_id.as_deref(),
        &shutdown,
    );

    let mut watch_tick = tokio::time::interval(CONFIG_WATCH_INTERVAL);
    watch_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    watch_tick.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                for (_, w) in workers.drain() {
                    w.cancel.cancel();
                }
                if let Ok(mut guard) = endpoints.write() {
                    guard.clear();
                }
                if let Ok(mut guard) = snapshots.write() {
                    guard.clear();
                }
                break;
            }
            _ = watch_tick.tick() => {
                reconcile_configured_machines(
                    &app_dir,
                    &config_file,
                    &mut last_fingerprint,
                    &mut workers,
                    &client,
                    event_tx.as_ref(),
                    &ui_wake,
                    &endpoints,
                    &configured,
                    &snapshots,
                    self_server_id.as_deref(),
                    &shutdown,
                );
            }
            Some(action) = action_rx.recv() => {
                handle_dispatched_action(
                    action,
                    &workers,
                    &client,
                    &endpoints,
                    event_tx.as_ref(),
                    &ui_wake,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_configured_machines(
    app_dir: &Path,
    config_file: &Path,
    last_fingerprint: &mut Option<Option<(SystemTime, u64)>>,
    workers: &mut HashMap<String, MachineWorkerHandle>,
    client: &reqwest::Client,
    event_tx: Option<&mpsc::UnboundedSender<RemoteMachineEvent>>,
    ui_wake: &Arc<Notify>,
    endpoints: &Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>>,
    configured: &Arc<RwLock<Vec<RemoteMachineConfig>>>,
    snapshots: &Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>>,
    self_server_id: Option<&str>,
    shutdown: &CancellationToken,
) {
    let fp = file_mtime_fingerprint(config_file);
    if last_fingerprint.as_ref() == Some(&fp) {
        return;
    }
    *last_fingerprint = Some(fp);

    let machines = load_remote_machines(app_dir);
    let filtered_machines: Vec<RemoteMachineConfig> = machines
        .into_iter()
        .filter(|m| {
            if self_server_id.is_some() && m.via.is_none() && is_probable_self_host(&m.host) {
                tracing::warn!(
                    target: "server.remote_proxy",
                    host = %m.host,
                    "skipping remote machine matching local host to prevent self-proxy loop"
                );
                return false;
            }
            true
        })
        .collect();
    if let Ok(mut guard) = configured.write() {
        *guard = filtered_machines.clone();
    }

    let desired: HashMap<String, RemoteMachineConfig> = filtered_machines
        .into_iter()
        .filter(|m| m.auto_connect)
        .map(|m| (m.host.clone(), m))
        .collect();

    let existing_hosts: Vec<String> = workers.keys().cloned().collect();
    for host in existing_hosts {
        let should_stop = match desired.get(&host) {
            None => true,
            Some(next_cfg) => workers.get(&host).is_some_and(|w| w.config != *next_cfg),
        };
        if should_stop {
            if let Some(handle) = workers.remove(&host) {
                handle.cancel.cancel();
            }
            if let Ok(mut guard) = endpoints.write() {
                guard.remove(&host);
            }
            if let Ok(mut guard) = snapshots.write() {
                guard.remove(&host);
            }
            if !desired.contains_key(&host) {
                emit_event(
                    event_tx,
                    ui_wake,
                    RemoteMachineEvent::MachineRemoved { machine_host: host },
                );
            }
        }
    }

    let desired_keys: HashSet<String> = desired.keys().cloned().collect();
    for host in desired_keys {
        if workers.contains_key(&host) {
            continue;
        }
        let Some(cfg) = desired.get(&host).cloned() else {
            continue;
        };
        let cancel = shutdown.child_token();
        let refresh = Arc::new(Notify::new());
        let worker_cfg = cfg.clone();
        let worker_client = client.clone();
        let worker_tx = event_tx.cloned();
        let worker_wake = Arc::clone(ui_wake);
        let worker_endpoints = Arc::clone(endpoints);
        let worker_snapshots = Arc::clone(snapshots);
        let worker_self_id = self_server_id.map(str::to_string);
        let worker_cancel = cancel.clone();
        let worker_refresh = Arc::clone(&refresh);
        tokio::spawn(machine_supervisor_loop(
            worker_cfg,
            worker_client,
            worker_tx,
            worker_wake,
            worker_endpoints,
            worker_snapshots,
            worker_self_id,
            worker_refresh,
            worker_cancel,
        ));
        workers.insert(
            host,
            MachineWorkerHandle {
                config: cfg,
                cancel,
                refresh,
            },
        );
    }
}

fn handle_dispatched_action(
    action: RemoteAction,
    workers: &HashMap<String, MachineWorkerHandle>,
    client: &reqwest::Client,
    endpoints: &Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>>,
    event_tx: Option<&mpsc::UnboundedSender<RemoteMachineEvent>>,
    ui_wake: &Arc<Notify>,
) {
    match action {
        RemoteAction::RefreshAll => {
            for handle in workers.values() {
                handle.refresh.notify_one();
            }
        }
        RemoteAction::RefreshHost { ref host } => {
            if let Some(handle) = workers.get(host) {
                handle.refresh.notify_one();
            }
        }
        other => {
            let Some(host) = other.target_host().map(str::to_string) else {
                return;
            };
            let label = workers
                .get(&host)
                .map(|w| default_machine_group_label(&w.config.host, Some(&w.config.label)))
                .unwrap_or_else(|| default_machine_group_label(&host, None));
            let endpoint = endpoints.read().ok().and_then(|g| g.get(&host).cloned());
            let refresh_notify = workers.get(&host).map(|w| Arc::clone(&w.refresh));
            let action_name = other.label();
            let remote_id = match &other {
                RemoteAction::Start { remote_id, .. }
                | RemoteAction::Stop { remote_id, .. }
                | RemoteAction::Restart { remote_id, .. }
                | RemoteAction::Ensure { remote_id, .. }
                | RemoteAction::SendMessage { remote_id, .. }
                | RemoteAction::Trash { remote_id, .. }
                | RemoteAction::Delete { remote_id, .. } => Some(remote_id.clone()),
                RemoteAction::CreateSession { .. }
                | RemoteAction::RefreshHost { .. }
                | RemoteAction::RefreshAll => None,
            };

            let Some(endpoint) = endpoint else {
                emit_event(
                    event_tx,
                    ui_wake,
                    RemoteMachineEvent::ActionComplete {
                        machine_host: host,
                        machine_label: label,
                        action: action_name,
                        remote_id,
                        result: Err("Remote machine is not currently connected".to_string()),
                    },
                );
                return;
            };

            let client = client.clone();
            let tx = event_tx.cloned();
            let wake = Arc::clone(ui_wake);
            tokio::spawn(async move {
                let res = execute_remote_action_http(&client, &endpoint, &host, &other)
                    .await
                    .map_err(|e| e.to_string());
                emit_event(
                    tx.as_ref(),
                    &wake,
                    RemoteMachineEvent::ActionComplete {
                        machine_host: host,
                        machine_label: label,
                        action: action_name,
                        remote_id,
                        result: res,
                    },
                );
                if let Some(notify) = refresh_notify {
                    notify.notify_one();
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn machine_supervisor_loop(
    cfg: RemoteMachineConfig,
    client: reqwest::Client,
    event_tx: Option<mpsc::UnboundedSender<RemoteMachineEvent>>,
    ui_wake: Arc<Notify>,
    endpoints: Arc<RwLock<HashMap<String, RemoteDaemonEndpoint>>>,
    snapshots: Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>>,
    self_server_id: Option<String>,
    refresh_notify: Arc<Notify>,
    cancel: CancellationToken,
) {
    let label = default_machine_group_label(&cfg.host, Some(&cfg.label));
    let mut backoff_secs: u64 = 5;

    loop {
        if cancel.is_cancelled() {
            break;
        }

        match establish_machine_tunnel(&cfg, &client, self_server_id.as_deref(), &cancel).await {
            Ok((endpoint, mut tunnel)) => {
                backoff_secs = 5;
                if let Ok(mut guard) = endpoints.write() {
                    guard.insert(cfg.host.clone(), endpoint.clone());
                }
                emit_event(
                    event_tx.as_ref(),
                    &ui_wake,
                    RemoteMachineEvent::EndpointUpdated {
                        machine_host: cfg.host.clone(),
                        machine_label: label.clone(),
                        endpoint: Some(endpoint.clone()),
                    },
                );

                let disconnect_reason = run_connected_poll_loop(
                    &cfg,
                    &label,
                    &client,
                    &endpoint,
                    &mut tunnel,
                    event_tx.as_ref(),
                    &ui_wake,
                    &snapshots,
                    &refresh_notify,
                    &cancel,
                )
                .await;

                if let Ok(mut guard) = endpoints.write() {
                    if guard.get(&cfg.host) == Some(&endpoint) {
                        guard.remove(&cfg.host);
                    }
                }
                if let Ok(mut guard) = snapshots.write() {
                    guard.remove(&cfg.host);
                }
                emit_event(
                    event_tx.as_ref(),
                    &ui_wake,
                    RemoteMachineEvent::EndpointUpdated {
                        machine_host: cfg.host.clone(),
                        machine_label: label.clone(),
                        endpoint: None,
                    },
                );

                if cancel.is_cancelled() {
                    break;
                }
                emit_event(
                    event_tx.as_ref(),
                    &ui_wake,
                    RemoteMachineEvent::Disconnected {
                        machine_host: cfg.host.clone(),
                        machine_label: label.clone(),
                        error: disconnect_reason,
                    },
                );
            }
            Err(EstablishError::SelfHost) => {
                tracing::warn!(
                    target: "server.remote_proxy",
                    host = %cfg.host,
                    "detected self-loop via remote /api/about server_instance_id; stopping supervisor for host"
                );
                if let Ok(mut guard) = endpoints.write() {
                    guard.remove(&cfg.host);
                }
                if let Ok(mut guard) = snapshots.write() {
                    guard.remove(&cfg.host);
                }
                // Park until cancelled (e.g. config edit or daemon shutdown)
                // so we never reconnect to ourselves.
                cancel.cancelled().await;
                break;
            }
            Err(EstablishError::NeedsLogin) => {
                if cancel.is_cancelled() {
                    break;
                }
                emit_event(
                    event_tx.as_ref(),
                    &ui_wake,
                    RemoteMachineEvent::NeedsLogin {
                        machine_host: cfg.host.clone(),
                        machine_label: label.clone(),
                    },
                );
                wait_for_mfa_login_or_timeout(&cfg.host, &cancel).await;
                continue;
            }
            Err(EstablishError::Other(err)) => {
                if cancel.is_cancelled() {
                    break;
                }
                emit_event(
                    event_tx.as_ref(),
                    &ui_wake,
                    RemoteMachineEvent::Disconnected {
                        machine_host: cfg.host.clone(),
                        machine_label: label.clone(),
                        error: err,
                    },
                );
            }
        }

        let wait = Duration::from_secs(backoff_secs);
        backoff_secs = (backoff_secs * 2).min(60);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = refresh_notify.notified() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// Passive MFA wait loop: checks local `ControlMaster` liveness every 5s
/// (zero network traffic to `sshd`) for up to 10 minutes so the moment the user
/// completes `gato ssh login <host>`, the machine connects immediately.
async fn wait_for_mfa_login_or_timeout(host: &str, cancel: &CancellationToken) {
    let parsed = parse_ssh_destination(host).ok().map(|(u, h, p)| {
        let dest = match u {
            Some(user) => format!("{user}@{h}"),
            None => h,
        };
        (dest, p)
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(NEEDS_LOGIN_RETRY_SECS);
    loop {
        if cancel.is_cancelled() || tokio::time::Instant::now() >= deadline {
            return;
        }
        if let Some((ref dest, port)) = parsed {
            if check_control_master_alive(dest, port).await {
                return;
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(NEEDS_LOGIN_CONTROL_POLL) => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_connected_poll_loop(
    cfg: &RemoteMachineConfig,
    label: &str,
    client: &reqwest::Client,
    endpoint: &RemoteDaemonEndpoint,
    tunnel: &mut ActiveTunnel,
    event_tx: Option<&mpsc::UnboundedSender<RemoteMachineEvent>>,
    ui_wake: &Arc<Notify>,
    snapshots: &Arc<RwLock<HashMap<String, CachedRemoteMachineSnapshot>>>,
    refresh_notify: &Arc<Notify>,
    cancel: &CancellationToken,
) -> String {
    let mut last_body: Option<String> = None;
    let mut consecutive_failures: u32 = 0;
    let mut interval = tokio::time::interval(SESSION_POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => return "cancelled".to_string(),
            reason = tunnel.wait_exit() => return reason,
            _ = interval.tick() => {}
            _ = refresh_notify.notified() => {}
        }

        match fetch_remote_sessions_raw(client, endpoint).await {
            Ok(body) => {
                consecutive_failures = 0;
                if last_body.as_deref() != Some(body.as_str()) {
                    match extract_remote_session_values(&body) {
                        Ok(raw_sessions) => {
                            if let Ok(mut guard) = snapshots.write() {
                                guard.insert(
                                    cfg.host.clone(),
                                    CachedRemoteMachineSnapshot {
                                        machine_host: cfg.host.clone(),
                                        machine_label: label.to_string(),
                                        sessions: raw_sessions,
                                    },
                                );
                            }
                            if event_tx.is_some() {
                                match parse_remote_sessions_payload(
                                    &cfg.host,
                                    label,
                                    cfg.via.as_deref(),
                                    endpoint.remote_bin.as_deref(),
                                    &body,
                                ) {
                                    Ok(instances) => {
                                        last_body = Some(body);
                                        emit_event(
                                            event_tx,
                                            ui_wake,
                                            RemoteMachineEvent::Snapshot {
                                                machine_host: cfg.host.clone(),
                                                machine_label: label.to_string(),
                                                instances,
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        emit_event(
                                            event_tx,
                                            ui_wake,
                                            RemoteMachineEvent::Error {
                                                machine_host: cfg.host.clone(),
                                                machine_label: label.to_string(),
                                                message: err.to_string(),
                                            },
                                        );
                                    }
                                }
                            } else {
                                last_body = Some(body);
                            }
                        }
                        Err(err) => {
                            emit_event(
                                event_tx,
                                ui_wake,
                                RemoteMachineEvent::Error {
                                    machine_host: cfg.host.clone(),
                                    machine_label: label.to_string(),
                                    message: err.to_string(),
                                },
                            );
                        }
                    }
                }
            }
            Err(err) => {
                consecutive_failures += 1;
                if consecutive_failures >= MAX_CONSECUTIVE_POLL_FAILURES {
                    return err.to_string();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Path as AxumPath;
    use axum::routing::{delete, get, post};
    use axum::{Json, Router};
    use std::sync::Mutex as StdMutex;

    #[test]
    fn parse_bootstrap_output_handles_daemon_missing_cli_only_and_motd() {
        let daemon_out = concat!(
            "Welcome to Ubuntu 24.04\n",
            "GATO_REMOTE_DAEMON\t18442\tsecret-tok\t/home/jixing/.local/bin/gato\tp16\n"
        );
        assert_eq!(
            parse_bootstrap_output(daemon_out),
            Some(BootstrapOutcome::Daemon {
                port: 18442,
                token: Some("secret-tok".to_string()),
                remote_bin: Some("/home/jixing/.local/bin/gato".to_string()),
                hostname: Some("p16".to_string()),
            })
        );

        let missing_out = "GATO_REMOTE_MISSING\tLinux\tx86_64\tp16\n";
        assert_eq!(
            parse_bootstrap_output(missing_out),
            Some(BootstrapOutcome::MissingGato {
                os: "Linux".to_string(),
                arch: "x86_64".to_string(),
                hostname: "p16".to_string(),
            })
        );

        let cli_only = "GATO_REMOTE_CLI_ONLY\t/usr/local/bin/gato\tp16\n";
        assert_eq!(
            parse_bootstrap_output(cli_only),
            Some(BootstrapOutcome::DaemonUnavailable {
                remote_bin: Some("/usr/local/bin/gato".to_string()),
                hostname: Some("p16".to_string()),
            })
        );

        assert_eq!(parse_bootstrap_output("random noise"), None);
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_script_is_valid_posix_sh_and_never_touches_muxd() {
        use std::io::Write as _;
        for bin in [None, Some("/home/jixing/.local/bin/gato")] {
            let script = build_remote_daemon_bootstrap_script(bin);
            assert!(!script.contains("__muxd"));
            assert!(!script.contains("killall"));
            let mut child = std::process::Command::new("/bin/sh")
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
                "bootstrap script failed /bin/sh -n: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn maps_remote_sessions_envelope_into_isolated_instances() {
        let json = r#"{
            "sessions": [
                {
                    "id": "fb44b305731d43a2",
                    "title": "email",
                    "project_path": "/home/jixing/Desktop",
                    "group_path": "",
                    "tool": "antigravity",
                    "status": "Running",
                    "created_at": "2026-12-18T10:18:57Z",
                    "last_accessed_at": "2026-12-22T10:00:00Z",
                    "unread": true,
                    "has_terminal": true,
                    "view": "terminal"
                },
                {
                    "id": "041ab423aeb345fa",
                    "title": "jiaxux.ing",
                    "project_path": "/home/jixing/Code/website/jiaxux.ing",
                    "group_path": "web",
                    "tool": "claude",
                    "status": "Idle",
                    "created_at": "2026-12-18T12:48:23Z",
                    "idle_entered_at": "2026-12-22T09:00:00Z",
                    "view": "structured",
                    "acp_session_id": "acp-42"
                },
                {
                    "id": "../evil",
                    "title": "bad",
                    "project_path": "/",
                    "tool": "claude",
                    "status": "Idle"
                }
            ],
            "workspace_ordering": []
        }"#;

        let instances = parse_remote_sessions_payload(
            "p16",
            "p16",
            None,
            Some("/home/jixing/.local/bin/gato"),
            json,
        )
        .expect("parse envelope");
        assert_eq!(instances.len(), 2, "unsafe remote id must be filtered out");

        let first = &instances[0];
        assert_eq!(first.id, "remote::p16::fb44b305731d43a2");
        assert_eq!(first.title, "email");
        assert_eq!(first.group_path, "p16");
        assert_eq!(first.tool, "antigravity");
        assert_eq!(first.status, Status::Running);
        assert!(first.unread);
        assert!(first.terminal_info.as_ref().is_some_and(|t| t.created));
        assert!(first.is_ssh());
        assert_eq!(first.ssh_host(), Some("p16"));
        assert!(first.is_remote_daemon_session());
        assert_eq!(first.remote_session_id(), Some("fb44b305731d43a2"));
        assert_eq!(first.source_profile, "remote:p16");

        let second = &instances[1];
        assert_eq!(second.id, "remote::p16::041ab423aeb345fa");
        assert_eq!(second.group_path, "p16/web");
        assert_eq!(second.status, Status::Idle);
        assert_eq!(second.view, View::Structured);
        assert_eq!(second.acp_session_id.as_deref(), Some("acp-42"));
    }

    #[test]
    fn build_remote_attach_command_uses_control_master_and_validates_id() {
        let origin = RemoteSessionOrigin {
            machine_host: "jixing@p16:2222".to_string(),
            machine_label: "p16".to_string(),
            remote_id: "fb44b305731d43a2".to_string(),
            via: None,
            remote_bin: Some("/home/jixing/.local/bin/gato".to_string()),
        };

        let (prog, args) = build_remote_attach_command(&origin, false).expect("ssh attach cmd");
        assert_eq!(prog, "ssh");
        assert!(args.contains(&"-t".to_string()));
        assert!(args.contains(&"IPQoS=none".to_string()));
        assert!(args.contains(&"Compression=no".to_string()));
        assert!(args.contains(&"2222".to_string()));
        assert!(args.contains(&"jixing@p16".to_string()));
        let remote_cmd = args.last().expect("remote cmd");
        assert!(remote_cmd.contains("session attach"));
        assert!(remote_cmd.contains("fb44b305731d43a2"));

        let (term_prog, term_args) =
            build_remote_attach_command_with_path(&origin, true, Some("~/Code/gitbook"))
                .expect("terminal attach cmd");
        assert_eq!(term_prog, "ssh");
        let term_cmd = term_args.last().expect("term cmd");
        assert!(term_cmd.contains("Code/gitbook"));
        assert!(term_cmd.contains("SHELL"));

        let via_origin = RemoteSessionOrigin {
            machine_host: "dev-pod".to_string(),
            machine_label: "dev-pod".to_string(),
            remote_id: "abc123".to_string(),
            via: Some("kubectl exec -it pod/dev --".to_string()),
            remote_bin: None,
        };
        let (via_prog, via_args) = build_remote_attach_command(&via_origin, false).expect("via");
        assert_eq!(via_prog, "kubectl");
        assert_eq!(&via_args[..4], &["exec", "-it", "pod/dev", "--"]);

        let bad_origin = RemoteSessionOrigin {
            remote_id: "-oProxyCommand=evil".to_string(),
            ..origin
        };
        assert!(build_remote_attach_command(&bad_origin, false).is_err());
    }

    #[test]
    fn build_ssh_tunnel_args_and_endpoint_urls_are_well_formed() {
        let args = build_ssh_tunnel_args("jixing@p16", Some(2200), 41234, 18080);
        assert!(args.contains(&"-N".to_string()));
        assert!(args.contains(&"-T".to_string()));
        assert!(args.contains(&"ExitOnForwardFailure=yes".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"127.0.0.1:41234:127.0.0.1:18080".to_string()));
        assert!(args.contains(&"2200".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("jixing@p16"));

        let ep = RemoteDaemonEndpoint {
            base_url: "http://127.0.0.1:41234".to_string(),
            token: Some("tok+123".to_string()),
            remote_bin: None,
            via: None,
        };
        assert_eq!(
            ep.api_url("/api/sessions"),
            "http://127.0.0.1:41234/api/sessions"
        );
        assert_eq!(
            ep.ws_url("/sessions/abc/live-ws", &[("observe", "1")]),
            "ws://127.0.0.1:41234/sessions/abc/live-ws?observe=1&token=tok%2B123"
        );
    }

    #[tokio::test]
    async fn http_lifecycle_rpcs_and_session_fetch_against_mock_server() {
        let calls: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let app =
            Router::new()
                .route(
                    "/api/sessions",
                    get(|| async {
                        Json(serde_json::json!({
                            "sessions": [{
                                "id": "s1",
                                "title": "email",
                                "project_path": "/home/jixing/Desktop",
                                "group_path": "",
                                "tool": "antigravity",
                                "status": "Running",
                                "created_at": "2026-12-18T10:18:57Z"
                            }],
                            "workspace_ordering": []
                        }))
                    })
                    .post({
                        let c = Arc::clone(&calls_ref);
                        move |Json(body): Json<serde_json::Value>| async move {
                            c.lock().unwrap().push(format!("create:{}", body["tool"]));
                            Json(serde_json::json!({ "id": "new99" }))
                        }
                    }),
                )
                .route(
                    "/api/sessions/{id}/start",
                    post({
                        let c = Arc::clone(&calls_ref);
                        move |AxumPath(id): AxumPath<String>| async move {
                            c.lock().unwrap().push(format!("start:{id}"));
                            axum::http::StatusCode::OK
                        }
                    }),
                )
                .route(
                    "/api/sessions/{id}/stop",
                    post({
                        let c = Arc::clone(&calls_ref);
                        move |AxumPath(id): AxumPath<String>| async move {
                            c.lock().unwrap().push(format!("stop:{id}"));
                            axum::http::StatusCode::OK
                        }
                    }),
                )
                .route(
                    "/api/sessions/{id}/ensure",
                    post({
                        let c = Arc::clone(&calls_ref);
                        move |AxumPath(id): AxumPath<String>| async move {
                            c.lock().unwrap().push(format!("ensure:{id}"));
                            axum::http::StatusCode::OK
                        }
                    }),
                )
                .route(
                    "/api/sessions/{id}/send",
                    post({
                        let c = Arc::clone(&calls_ref);
                        move |AxumPath(id): AxumPath<String>,
                              Json(body): Json<serde_json::Value>| async move {
                            c.lock()
                                .unwrap()
                                .push(format!("send:{id}:{}", body["message"]));
                            axum::http::StatusCode::OK
                        }
                    }),
                )
                .route(
                    "/api/sessions/{id}/trash",
                    post({
                        let c = Arc::clone(&calls_ref);
                        move |AxumPath(id): AxumPath<String>| async move {
                            c.lock().unwrap().push(format!("trash:{id}"));
                            axum::http::StatusCode::OK
                        }
                    }),
                )
                .route(
                    "/api/sessions/{id}",
                    delete({
                        let c = Arc::clone(&calls_ref);
                        move |AxumPath(id): AxumPath<String>| async move {
                            c.lock().unwrap().push(format!("delete:{id}"));
                            axum::http::StatusCode::OK
                        }
                    }),
                );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let ep = RemoteDaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: Some("secret".to_string()),
            remote_bin: None,
            via: None,
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let body = fetch_remote_sessions_raw(&client, &ep).await.unwrap();
        let parsed = parse_remote_sessions_payload("p16", "p16", None, None, &body).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "remote::p16::s1");

        execute_remote_action_http(
            &client,
            &ep,
            "p16",
            &RemoteAction::Restart {
                host: "p16".into(),
                remote_id: "s1".into(),
            },
        )
        .await
        .unwrap();
        execute_remote_action_http(
            &client,
            &ep,
            "p16",
            &RemoteAction::SendMessage {
                host: "p16".into(),
                remote_id: "s1".into(),
                message: "hello".into(),
            },
        )
        .await
        .unwrap();
        let created = execute_remote_action_http(
            &client,
            &ep,
            "p16",
            &RemoteAction::CreateSession {
                host: "p16".into(),
                payload: RemoteCreateSession {
                    title: Some("demo".into()),
                    path: "~/Code".into(),
                    tool: "antigravity".into(),
                    group: String::new(),
                    yolo_mode: false,
                    extra_args: String::new(),
                    command_override: String::new(),
                    view: None,
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(created.as_deref(), Some("remote::p16::new99"));

        execute_remote_action_http(
            &client,
            &ep,
            "p16",
            &RemoteAction::Trash {
                host: "p16".into(),
                remote_id: "s1".into(),
            },
        )
        .await
        .unwrap();
        execute_remote_action_http(
            &client,
            &ep,
            "p16",
            &RemoteAction::Delete {
                host: "p16".into(),
                remote_id: "s1".into(),
            },
        )
        .await
        .unwrap();

        let recorded = calls.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                "stop:s1",
                "start:s1",
                "send:s1:\"hello\"",
                "create:\"antigravity\"",
                "trash:s1",
                "delete:s1",
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn active_tunnel_drop_cancels_stdio_bridge_and_label_lookup_resolves_derived_label() {
        let bridge_cancel = CancellationToken::new();
        let observed = bridge_cancel.clone();
        let handle = tokio::spawn(async move {
            observed.cancelled().await;
            Ok(())
        });
        let tunnel = ActiveTunnel::StdioBridge {
            cancel: bridge_cancel.clone(),
            handle,
        };
        assert!(!bridge_cancel.is_cancelled());
        drop(tunnel);
        assert!(
            bridge_cancel.is_cancelled(),
            "dropping ActiveTunnel::StdioBridge must cancel its bridge token"
        );

        let dir = tempfile::tempdir().unwrap();
        crate::session::remote_machines::save_remote_machines(
            dir.path(),
            &[RemoteMachineConfig {
                host: "ubuntu@gpu-box.example.com:2222".to_string(),
                label: String::new(),
                auto_connect: false,
                remote_bin: None,
                last_connected_at: None,
                via: None,
            }],
        )
        .unwrap();

        let wake = Arc::new(Notify::new());
        let mgr = RemoteMachineManager::spawn_for_app_dir(dir.path().to_path_buf(), wake);
        for _ in 0..50 {
            if !mgr.configured_machines().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(mgr.configured_machines().len(), 1);
        assert_eq!(
            mgr.resolve_configured_host("gpu-box").as_deref(),
            Some("ubuntu@gpu-box.example.com:2222")
        );
        assert!(mgr.resolve_connected_host("gpu-box").is_none());
        mgr.shutdown();
    }

    #[test]
    fn extract_remote_session_values_strips_nested_remote_and_unsafe_ids() {
        let payload = serde_json::json!({
            "sessions": [
                {"id": "fb44b305731d43a2", "title": "email", "branch": "main"},
                {"id": "remote::workstation::abc123", "title": "looped"},
                {"id": "../etc/passwd", "title": "traversal"},
                {"id": "-flag", "title": "flag"}
            ]
        })
        .to_string();

        let extracted = extract_remote_session_values(&payload).unwrap();
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0]["id"], "fb44b305731d43a2");
        assert_eq!(extracted[0]["branch"], "main");
    }

    #[test]
    fn self_loop_detection_catches_loopback_and_matching_server_instance_id() {
        assert!(is_probable_self_host("localhost"));
        assert!(is_probable_self_host("user@127.0.0.1:2222"));
        assert!(is_probable_self_host("[::1]:22"));
        assert!(!is_probable_self_host("p16-definitely-remote-host.invalid"));

        assert!(about_body_matches_self_server_id(
            r#"{"version":"0.1.0","server_instance_id":"uuid-self-123"}"#,
            "uuid-self-123"
        ));
        assert!(!about_body_matches_self_server_id(
            r#"{"version":"0.1.0","server_instance_id":"uuid-other-456"}"#,
            "uuid-self-123"
        ));
        assert!(!about_body_matches_self_server_id(
            r#"{"version":"0.1.0"}"#,
            "uuid-self-123"
        ));
    }

    #[tokio::test]
    async fn verify_endpoint_not_self_host_detects_matching_about_uuid() {
        let app = Router::new().route(
            "/api/about",
            get(|| async {
                Json(serde_json::json!({
                    "version": "0.1.0",
                    "server_instance_id": "self-uuid-999"
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let ep = RemoteDaemonEndpoint {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            token: None,
            remote_bin: None,
            via: None,
        };
        assert!(matches!(
            verify_endpoint_not_self_host(&client, &ep, Some("self-uuid-999")).await,
            Err(TunnelReadyError::SelfHost)
        ));
        assert!(
            verify_endpoint_not_self_host(&client, &ep, Some("different-uuid"))
                .await
                .is_ok()
        );
        server.abort();
    }
}
