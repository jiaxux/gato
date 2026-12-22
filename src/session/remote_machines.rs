//! Shared remote-machine persistence (`<app_dir>/desktop-state/remote-machines.json`),
//! remote SSH probing (`uname`, `gato --version`, `serve` status, Linux `loginctl linger`),
//! zero-config remote auto-install / live upgrade, and interactive MFA-friendly
//! `ControlMaster` login.
//!
//! 100% schema-compatible with Gato Desktop's `remote-machines.json` so machines
//! added/updated via CLI (`gato machine ...`) and Desktop stay seamlessly in sync.

use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::environment::shell_escape;
use super::ssh::{
    check_control_master_alive, classify_ssh_auth_failure, parse_ssh_destination,
    recover_stale_control_master, validate_ssh_host, verified_ssh_control_path, SshAuthFailureKind,
    REMOTE_LINGER_CHECK_FN, REMOTE_PATH_EXPORT, SSH_CONTROL_PERSIST_SECS,
    SSH_SERVER_ALIVE_COUNT_MAX, SSH_SERVER_ALIVE_INTERVAL,
};

/// Subdirectory inside `<app_dir>` shared with Gato Desktop.
pub const DESKTOP_STATE_DIR: &str = "desktop-state";
/// Persisted remote machine registry filename (identical to Desktop).
pub const REMOTE_MACHINES_FILENAME: &str = "remote-machines.json";
const REMOTE_MACHINES_VERSION: u32 = 1;

const REMOTE_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const REMOTE_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_STDOUT_CAP: usize = 2 * 1024 * 1024;
const DEFAULT_STDERR_CAP: usize = 64 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_true() -> bool {
    true
}

fn default_version() -> u32 {
    REMOTE_MACHINES_VERSION
}

/// Persisted remote machine configuration stored in
/// `<app_dir>/desktop-state/remote-machines.json`.
///
/// Field names and defaults match `desktop/src-tauri/src/models.rs::RemoteMachineConfig`
/// verbatim; `via` is strictly additive (`skip_serializing_if = "Option::is_none"`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMachineConfig {
    pub host: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<String>,
    /// Optional custom stdio transport command (e.g. `"docker exec -i dev"`,
    /// `"kubectl exec -i pod/dev --"`, `"ssh -T -J bastion target"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteMachinesDiskFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    machines: Vec<RemoteMachineConfig>,
}

impl Default for RemoteMachinesDiskFile {
    fn default() -> Self {
        Self {
            version: REMOTE_MACHINES_VERSION,
            machines: Vec::new(),
        }
    }
}

/// Target descriptor for probing, installing, or forwarding on a remote host
/// or custom `--via` transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    pub host: String,
    pub port: Option<u16>,
    pub via: Option<String>,
}

impl RemoteTarget {
    pub fn from_host_and_via(host: &str, port: Option<u16>, via: Option<String>) -> Result<Self> {
        let trimmed = host.trim();
        if trimmed.is_empty() {
            bail!("Remote machine host cannot be empty");
        }
        let clean_via = via.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(ref cmd) = clean_via {
            let tokens = shell_words::split(cmd)
                .map_err(|e| anyhow!("Invalid --via command '{cmd}': {e}"))?;
            if tokens.is_empty() {
                bail!("--via command cannot be empty");
            }
            validate_ssh_host(trimmed)?;
            Ok(Self {
                host: trimmed.to_string(),
                port,
                via: clean_via,
            })
        } else {
            let (_user, _h, parsed_port) = parse_ssh_destination(trimmed)?;
            Ok(Self {
                host: trimmed.to_string(),
                port: port.or(parsed_port),
                via: None,
            })
        }
    }

    /// Resolve SSH `(destination, effective_port)` when this target uses SSH.
    pub fn ssh_dest_and_port(&self) -> Result<(String, Option<u16>)> {
        let (user, host, parsed_port) = parse_ssh_destination(&self.host)?;
        let dest = match user {
            Some(u) => format!("{u}@{host}"),
            None => host,
        };
        Ok((dest, self.port.or(parsed_port)))
    }
}

/// Result of probing a remote machine in a single SSH/`--via` round-trip.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteProbeResult {
    pub host: String,
    pub reachable: bool,
    pub control_master_alive: bool,
    pub needs_login: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_version: Option<String>,
    pub gato_missing: bool,
    pub daemon_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Options controlling remote auto-install / live upgrade.
#[derive(Debug, Clone, Default)]
pub struct RemoteInstallOptions {
    /// Explicit semver version to download from `jiaxux/gato` releases (e.g. `"0.5.0"`).
    pub version: Option<String>,
    /// Force downloading from GitHub releases instead of uploading the local binary
    /// even when local and remote OS/arch match.
    pub from_release: bool,
    /// Do not restart `gato serve` after atomically replacing `~/.local/bin/gato`.
    pub no_restart: bool,
}

/// Summary returned after installing or upgrading `gato` on a remote machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteInstallResult {
    pub host: String,
    pub platform: String,
    pub method: String,
    pub remote_bin: String,
    pub remote_version: String,
    pub serve_restart: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_warning: Option<String>,
}

/// Resolve the shared `<app_dir>` matching both CLI and Gato Desktop
/// (honoring `GATO_APP_DIR` when set).
pub fn resolve_shared_app_dir() -> Result<PathBuf> {
    if let Some(override_dir) = std::env::var_os("GATO_APP_DIR") {
        if !override_dir.is_empty() {
            let p = PathBuf::from(override_dir);
            if !p.exists() {
                fs::create_dir_all(&p)?;
            }
            return Ok(p);
        }
    }
    super::get_app_dir()
}

/// Path to `<app_dir>/desktop-state/remote-machines.json`.
pub fn remote_machines_path(app_dir: &Path) -> PathBuf {
    app_dir
        .join(DESKTOP_STATE_DIR)
        .join(REMOTE_MACHINES_FILENAME)
}

/// Derive a clean group/display label for a remote machine (mirrors Desktop's
/// `default_machine_group_label`).
pub fn default_machine_group_label(host: &str, custom_label: Option<&str>) -> String {
    let trimmed_host = host.trim();
    if let Some(lbl) = custom_label.map(str::trim).filter(|s| !s.is_empty()) {
        if lbl != trimmed_host {
            return lbl.to_string();
        }
    }
    let without_user = match trimmed_host.rsplit_once('@') {
        Some((_, rest)) => rest,
        None => trimmed_host,
    };
    let bare_host = if let Some(after_open) = without_user.strip_prefix('[') {
        after_open
            .split_once(']')
            .map(|(h, _)| h)
            .unwrap_or(without_user)
    } else if without_user.matches(':').count() == 1 {
        without_user
            .split_once(':')
            .map(|(h, _)| h)
            .unwrap_or(without_user)
    } else {
        without_user
    };

    let is_ipv4 =
        !bare_host.is_empty() && bare_host.chars().all(|c| c.is_ascii_digit() || c == '.');
    if !is_ipv4 && bare_host.contains('.') {
        if let Some((short, _)) = bare_host.split_once('.') {
            if !short.is_empty() {
                return short.to_string();
            }
        }
    }
    if !bare_host.is_empty() {
        bare_host.to_string()
    } else {
        trimmed_host.to_string()
    }
}

/// Load persisted remote machine entries from `<app_dir>/desktop-state/remote-machines.json`.
pub fn load_remote_machines(app_dir: &Path) -> Vec<RemoteMachineConfig> {
    let path = remote_machines_path(app_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<RemoteMachinesDiskFile>(&raw) else {
        return Vec::new();
    };
    parsed
        .machines
        .into_iter()
        .filter(|m| {
            if m.via.as_deref().is_some_and(|v| !v.trim().is_empty()) {
                validate_ssh_host(&m.host).is_ok()
            } else {
                parse_ssh_destination(&m.host).is_ok()
            }
        })
        .collect()
}

/// Atomically persist remote machine entries with `0700` dir and `0600` file
/// permissions (byte-compatible with Gato Desktop).
pub fn save_remote_machines(app_dir: &Path, machines: &[RemoteMachineConfig]) -> Result<()> {
    let dir = app_dir.join(DESKTOP_STATE_DIR);
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(REMOTE_MACHINES_FILENAME);
    let payload = serde_json::to_string_pretty(&RemoteMachinesDiskFile {
        version: REMOTE_MACHINES_VERSION,
        machines: machines.to_vec(),
    })?;

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(
        ".{REMOTE_MACHINES_FILENAME}.{}.{}.tmp",
        std::process::id(),
        seq
    ));

    let write_res: Result<()> = (|| {
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        f.write_all(payload.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, &path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Insert or update a remote machine entry in `<app_dir>/desktop-state/remote-machines.json`.
pub fn upsert_remote_machine(
    app_dir: &Path,
    mut config: RemoteMachineConfig,
) -> Result<Vec<RemoteMachineConfig>> {
    config.host = config.host.trim().to_string();
    config.label = default_machine_group_label(&config.host, Some(&config.label));
    if config.via.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        validate_ssh_host(&config.host)?;
    } else {
        parse_ssh_destination(&config.host)?;
    }
    let mut machines = load_remote_machines(app_dir);
    if let Some(existing) = machines.iter_mut().find(|m| m.host == config.host) {
        *existing = config;
    } else {
        machines.push(config);
    }
    save_remote_machines(app_dir, &machines)?;
    Ok(machines)
}

/// Remove a remote machine entry by host from `<app_dir>/desktop-state/remote-machines.json`.
/// Returns `(removed, remaining_machines)`.
pub fn remove_remote_machine(
    app_dir: &Path,
    host: &str,
) -> Result<(bool, Vec<RemoteMachineConfig>)> {
    let trimmed = host.trim();
    let mut machines = load_remote_machines(app_dir);
    let before = machines.len();
    machines.retain(|m| m.host != trimmed);
    let removed = machines.len() != before;
    if removed {
        save_remote_machines(app_dir, &machines)?;
    }
    Ok((removed, machines))
}

/// Look up a configured remote machine by exact host or label.
pub fn find_remote_machine(app_dir: &Path, query: &str) -> Option<RemoteMachineConfig> {
    let trimmed = query.trim();
    let machines = load_remote_machines(app_dir);
    machines
        .iter()
        .find(|m| m.host == trimmed)
        .or_else(|| {
            machines
                .iter()
                .find(|m| m.label.eq_ignore_ascii_case(trimmed))
        })
        .cloned()
}

pub fn now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs as i64, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

/// Format an actionable warning when systemd linger is disabled on a Linux remote host.
pub fn linger_warning_for(host: &str, status: Option<&str>) -> Option<String> {
    if status == Some("no") {
        Some(format!(
            "systemd linger is disabled on '{host}'; background gato sessions may stop when SSH disconnects. Fix: ssh {host} 'sudo loginctl enable-linger $USER'"
        ))
    } else {
        None
    }
}

/// Build the POSIX single-round-trip remote probe script (executed via `/bin/sh -s`).
pub fn build_remote_probe_script() -> String {
    format!(
        r#"{REMOTE_PATH_EXPORT}
{REMOTE_LINGER_CHECK_FN}
OS="$(uname -s 2>/dev/null || echo unknown)"
ARCH="$(uname -m 2>/dev/null || echo unknown)"
HNAME="$(hostname -s 2>/dev/null || hostname 2>/dev/null || echo remote)"
printf 'GATO_PROBE_SYS\t%s\t%s\t%s\n' "$OS" "$ARCH" "$HNAME"
printf 'GATO_REMOTE_LINGER\t%s\n' "$(gato_check_linger)"
BIN="$(command -v gato 2>/dev/null || command -v aoe 2>/dev/null || true)"
if [ -z "$BIN" ]; then
  printf 'GATO_REMOTE_MISSING\t%s\t%s\t%s\n' "$OS" "$ARCH" "$HNAME"
  exit 0
fi
VER="$("$BIN" --version 2>/dev/null | head -n1 | tr -d '\r' || true)"
printf 'GATO_PROBE_BIN\t%s\t%s\n' "$BIN" "$VER"
XDG="${{XDG_CONFIG_HOME:-$HOME/.config}}"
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
        printf 'GATO_REMOTE_DAEMON\t%s\t%s\t%s\t%s\n' "$port" "$tok" "$BIN" "$HNAME"
        exit 0
      fi
    fi
  fi
done
printf 'GATO_REMOTE_CLI_ONLY\t%s\t%s\n' "$BIN" "$HNAME"
"#
    )
}

/// Parse stdout emitted by [`build_remote_probe_script`], ignoring any MOTD/banner noise.
pub fn parse_remote_probe_output(
    host: &str,
    stdout: &str,
    control_master_alive: bool,
) -> RemoteProbeResult {
    let mut res = RemoteProbeResult {
        host: host.to_string(),
        reachable: true,
        control_master_alive,
        needs_login: false,
        remote_os: None,
        remote_arch: None,
        remote_platform: None,
        remote_hostname: None,
        remote_bin: None,
        remote_version: None,
        gato_missing: false,
        daemon_running: false,
        daemon_port: None,
        linger_status: None,
        linger_warning: None,
        error: None,
    };

    for raw in stdout.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("GATO_PROBE_SYS\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 3 {
                let os = parts[0].trim();
                let arch = parts[1].trim();
                let hname = parts[2].trim();
                if !os.is_empty() {
                    res.remote_os = Some(os.to_string());
                }
                if !arch.is_empty() {
                    res.remote_arch = Some(arch.to_string());
                }
                if !hname.is_empty() {
                    res.remote_hostname = Some(hname.to_string());
                }
                if let Ok(plat) = crate::update::install::uname_sm_to_platform(os, arch) {
                    res.remote_platform = Some(plat.to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("GATO_REMOTE_LINGER\t") {
            let status = rest.trim();
            if !status.is_empty() {
                res.linger_status = Some(status.to_string());
                res.linger_warning = linger_warning_for(host, Some(status));
            }
        } else if let Some(rest) = line.strip_prefix("GATO_REMOTE_MISSING\t") {
            res.gato_missing = true;
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 3 {
                if res.remote_os.is_none() && !parts[0].trim().is_empty() {
                    res.remote_os = Some(parts[0].trim().to_string());
                }
                if res.remote_arch.is_none() && !parts[1].trim().is_empty() {
                    res.remote_arch = Some(parts[1].trim().to_string());
                }
                if res.remote_hostname.is_none() && !parts[2].trim().is_empty() {
                    res.remote_hostname = Some(parts[2].trim().to_string());
                }
                if res.remote_platform.is_none() {
                    if let Ok(plat) =
                        crate::update::install::uname_sm_to_platform(parts[0], parts[1])
                    {
                        res.remote_platform = Some(plat.to_string());
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("GATO_PROBE_BIN\t") {
            let mut parts = rest.splitn(2, '\t');
            if let Some(bin) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
                res.remote_bin = Some(bin.to_string());
            }
            if let Some(ver) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
                res.remote_version = Some(ver.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("GATO_REMOTE_DAEMON\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 4 {
                if let Ok(port) = parts[0].trim().parse::<u16>() {
                    if port > 0 {
                        res.daemon_running = true;
                        res.daemon_port = Some(port);
                    }
                }
                if res.remote_bin.is_none() && !parts[2].trim().is_empty() {
                    res.remote_bin = Some(parts[2].trim().to_string());
                }
                if res.remote_hostname.is_none() && !parts[3].trim().is_empty() {
                    res.remote_hostname = Some(parts[3].trim().to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("GATO_REMOTE_CLI_ONLY\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 2 {
                if res.remote_bin.is_none() && !parts[0].trim().is_empty() {
                    res.remote_bin = Some(parts[0].trim().to_string());
                }
                if res.remote_hostname.is_none() && !parts[1].trim().is_empty() {
                    res.remote_hostname = Some(parts[1].trim().to_string());
                }
            }
        }
    }

    res
}

async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut limited = (&mut reader).take(cap as u64);
    let _ = limited.read_to_end(&mut buf).await;
    let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
    buf
}

pub(crate) struct CommandCapture {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub(crate) async fn run_tokio_command_bounded(
    program: &str,
    args: &[String],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    max_stdout: usize,
) -> Result<CommandCapture> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).kill_on_drop(true);
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn '{program}'"))?;

    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let run_fut = async {
        let write_stdin = async move {
            if let (Some(mut pipe), Some(bytes)) = (stdin_pipe, stdin_bytes) {
                let _ = pipe.write_all(bytes).await;
                let _ = pipe.shutdown().await;
            }
        };
        let read_out = async move {
            match stdout_pipe {
                Some(pipe) => read_bounded(pipe, max_stdout).await,
                None => Vec::new(),
            }
        };
        let read_err = async move {
            match stderr_pipe {
                Some(pipe) => read_bounded(pipe, DEFAULT_STDERR_CAP).await,
                None => Vec::new(),
            }
        };
        let (_, stdout, stderr, status_res) =
            tokio::join!(write_stdin, read_out, read_err, child.wait());
        Ok::<_, std::io::Error>(CommandCapture {
            status: status_res?,
            stdout,
            stderr,
        })
    };

    match tokio::time::timeout(timeout, run_fut).await {
        Ok(Ok(cap)) => Ok(cap),
        Ok(Err(e)) => Err(e).with_context(|| format!("failed waiting for '{program}'")),
        Err(_) => {
            let _ = child.kill().await;
            bail!(
                "Timed out after {}s running '{program}'",
                timeout.as_secs().max(1)
            )
        }
    }
}

/// Build the local program + argv to invoke a remote command on `target`,
/// using either `target.via` (parsed safely via `shell_words::split`) or
/// multiplexed non-interactive OpenSSH with our shared private ControlMaster.
pub fn build_target_exec_argv(
    target: &RemoteTarget,
    remote_shell_argv: &[&str],
) -> Result<(String, Vec<String>)> {
    if let Some(ref via_cmd) = target.via {
        let mut tokens = shell_words::split(via_cmd)
            .map_err(|e| anyhow!("Invalid --via command '{via_cmd}': {e}"))?;
        if tokens.is_empty() {
            bail!("--via command cannot be empty");
        }
        let program = tokens.remove(0);
        for arg in remote_shell_argv {
            tokens.push((*arg).to_string());
        }
        return Ok((program, tokens));
    }

    let (dest, port) = target.ssh_dest_and_port()?;
    let mut args: Vec<String> = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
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
    // OpenSSH concatenates remote command arguments with spaces into one remote
    // shell string, so quote each element safely.
    let joined = remote_shell_argv
        .iter()
        .map(|a| shell_escape(a))
        .collect::<Vec<_>>()
        .join(" ");
    args.push(joined);
    Ok(("ssh".to_string(), args))
}

async fn exec_on_target(
    target: &RemoteTarget,
    remote_argv: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<CommandCapture> {
    if target.via.is_none() {
        if let Ok((dest, port)) = target.ssh_dest_and_port() {
            let _ = recover_stale_control_master(&dest, port).await;
        }
    }
    let (program, args) = build_target_exec_argv(target, remote_argv)?;
    run_tokio_command_bounded(&program, &args, stdin_bytes, timeout, DEFAULT_STDOUT_CAP).await
}

/// Probe a remote machine for reachability, OS/arch, installed `gato` binary,
/// running `gato serve` daemon, ControlMaster liveness, Linux `loginctl linger`,
/// and interactive MFA/`needs_login` requirements.
pub async fn probe_remote_machine(target: &RemoteTarget) -> RemoteProbeResult {
    let cm_alive = if target.via.is_none() {
        match target.ssh_dest_and_port() {
            Ok((dest, port)) => {
                let _ = recover_stale_control_master(&dest, port).await;
                check_control_master_alive(&dest, port).await
            }
            Err(_) => false,
        }
    } else {
        false
    };

    let script = build_remote_probe_script();
    let cap = match exec_on_target(
        target,
        &["/bin/sh", "-s"],
        Some(script.as_bytes()),
        REMOTE_PROBE_TIMEOUT,
    )
    .await
    {
        Ok(cap) => cap,
        Err(err) => {
            return RemoteProbeResult {
                host: target.host.clone(),
                reachable: false,
                control_master_alive: cm_alive,
                needs_login: false,
                remote_os: None,
                remote_arch: None,
                remote_platform: None,
                remote_hostname: None,
                remote_bin: None,
                remote_version: None,
                gato_missing: false,
                daemon_running: false,
                daemon_port: None,
                linger_status: None,
                linger_warning: None,
                error: Some(err.to_string()),
            };
        }
    };

    let stdout = String::from_utf8_lossy(&cap.stdout).to_string();
    let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();

    if !cap.status.success() && !stdout.contains("GATO_PROBE_SYS\t") {
        let auth_kind = classify_ssh_auth_failure(&stderr);
        let needs_login = auth_kind == SshAuthFailureKind::NeedsLogin;
        let error = if needs_login {
            format!(
                "Interactive SSH login/MFA required — run: gato ssh login {}",
                target.host
            )
        } else if stderr.is_empty() {
            format!("Remote probe failed with {}", cap.status)
        } else {
            stderr
        };
        return RemoteProbeResult {
            host: target.host.clone(),
            reachable: false,
            control_master_alive: cm_alive,
            needs_login,
            remote_os: None,
            remote_arch: None,
            remote_platform: None,
            remote_hostname: None,
            remote_bin: None,
            remote_version: None,
            gato_missing: false,
            daemon_running: false,
            daemon_port: None,
            linger_status: None,
            linger_warning: None,
            error: Some(error),
        };
    }

    let cm_after = if target.via.is_none() {
        match target.ssh_dest_and_port() {
            Ok((dest, port)) => check_control_master_alive(&dest, port).await,
            Err(_) => cm_alive,
        }
    } else {
        false
    };
    parse_remote_probe_output(&target.host, &stdout, cm_after)
}

/// Build the single-line POSIX script that atomically installs a raw `gato`
/// binary streamed on stdin into `$HOME/.local/bin/gato` after verifying
/// `--version` starts with `gato `.
///
/// Kept strictly single-line (no raw `\n`/`\r`) because `build_target_exec_argv`
/// passes it through `shell_escape` (which turns raw newlines into literal `\n`
/// sequences) when invoking `/bin/sh -c` over OpenSSH.
pub fn build_stdin_atomic_install_script() -> &'static str {
    concat!(
        "set -e; ",
        "umask 077; ",
        "mkdir -p \"$HOME/.local/bin\"; ",
        "TMP=\"$HOME/.local/bin/.gato.new.$$\"; ",
        "trap 'rm -f \"$TMP\"' EXIT INT TERM; ",
        "cat > \"$TMP\"; ",
        "chmod 0755 \"$TMP\"; ",
        "VER=\"$(\"$TMP\" --version 2>/dev/null | head -n1 | tr -d '\\r' || true)\"; ",
        "case \"$VER\" in ",
        "\"gato \"*) ;; ",
        "*) printf 'GATO_INSTALL_ERR\\tremote binary verification failed (got: %s)\\n' \"$VER\" >&2; exit 1 ;; ",
        "esac; ",
        "mv -f \"$TMP\" \"$HOME/.local/bin/gato\"; ",
        "trap - EXIT INT TERM; ",
        "printf 'GATO_INSTALL_OK\\t%s\\t%s\\n' \"$HOME/.local/bin/gato\" \"$VER\""
    )
}

/// Build the POSIX script that downloads `tarball_url` on the remote host via
/// `curl` or `wget`, extracts `gato` (or `gato-{platform}`), verifies `--version`
/// identifies `gato `, and atomically swaps it into `$HOME/.local/bin/gato`.
pub fn build_remote_download_install_script(tarball_url: &str, platform: &str) -> String {
    let url_q = shell_escape(tarball_url);
    let plat_bin_q = shell_escape(&format!("gato-{platform}"));
    format!(
        r#"set -e
{REMOTE_PATH_EXPORT}
umask 077
mkdir -p "$HOME/.local/bin"
STAGE="$HOME/.local/bin/.gato-stage.$$"
mkdir -p "$STAGE"
trap 'rm -rf "$STAGE"' EXIT INT TERM
TGZ="$STAGE/gato.tar.gz"
if command -v curl >/dev/null 2>&1; then
  curl -fsSL {url_q} -o "$TGZ"
elif command -v wget >/dev/null 2>&1; then
  wget -qO "$TGZ" {url_q}
else
  printf 'GATO_INSTALL_NO_FETCHER\n' >&2
  exit 127
fi
tar xzf "$TGZ" -C "$STAGE"
CAND=""
if [ -f "$STAGE/gato" ]; then
  CAND="$STAGE/gato"
elif [ -f "$STAGE/"{plat_bin_q} ]; then
  CAND="$STAGE/"{plat_bin_q}
fi
if [ -z "$CAND" ]; then
  printf 'GATO_INSTALL_ERR\ttarball did not contain gato binary\n' >&2
  exit 1
fi
chmod 0755 "$CAND"
VER="$("$CAND" --version 2>/dev/null | head -n1 | tr -d '\r' || true)"
case "$VER" in
  "gato "*) ;;
  *) printf 'GATO_INSTALL_ERR\tdownloaded binary rejected (got: %s)\n' "$VER" >&2; exit 1 ;;
esac
mv -f "$CAND" "$HOME/.local/bin/gato"
rm -rf "$STAGE"
trap - EXIT INT TERM
printf 'GATO_INSTALL_OK\t%s\t%s\n' "$HOME/.local/bin/gato" "$VER"
"#
    )
}

/// Build the POSIX script that restarts ONLY `gato serve` (systemd user unit or
/// self-managed daemon) without touching `gato __muxd`, tmux, or running agent panes.
pub fn build_safe_serve_restart_script(remote_bin: &str) -> String {
    let bin_q = shell_escape(remote_bin);
    format!(
        r#"{REMOTE_PATH_EXPORT}
BIN={bin_q}
if command -v systemctl >/dev/null 2>&1 && systemctl --user is-active --quiet gato-serve.service 2>/dev/null; then
  if systemctl --user restart gato-serve.service >/dev/null 2>&1; then
    printf 'GATO_RESTART\tsystemd\n'
  else
    printf 'GATO_RESTART\tsystemd_failed\n'
  fi
  exit 0
fi
if "$BIN" serve --status >/dev/null 2>&1; then
  if "$BIN" serve --restart >/dev/null 2>&1; then
    printf 'GATO_RESTART\tdaemon\n'
  else
    printf 'GATO_RESTART\texternal\n'
  fi
  exit 0
fi
printf 'GATO_RESTART\tnot_running\n'
"#
    )
}

fn parse_install_ok(stdout: &str) -> Option<(String, String)> {
    for raw in stdout.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("GATO_INSTALL_OK\t") {
            let mut parts = rest.splitn(2, '\t');
            let bin = parts.next()?.trim().to_string();
            let ver = parts.next().unwrap_or("").trim().to_string();
            if !bin.is_empty() {
                return Some((bin, ver));
            }
        }
    }
    None
}

fn parse_restart_status(stdout: &str) -> String {
    for raw in stdout.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("GATO_RESTART\t") {
            let v = rest.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    "unknown".to_string()
}

/// Verify that a local binary identifies itself as `gato <version>` before
/// uploading it to a remote machine.
fn local_verified_gato_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let out = std::process::Command::new(&exe)
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.trim().starts_with("gato ").then_some(exe)
}

/// Download a release tarball locally via `reqwest` and extract the `gato`
/// binary bytes in pure Rust (`flate2` + `tar`) for uploading to firewalled remotes.
async fn download_and_extract_release_binary(url: &str, platform: &str) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .user_agent("gato")
        .timeout(Duration::from_secs(180))
        .build()?;
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("downloading {url}"))?;
    if !resp.status().is_success() {
        bail!("release download failed: HTTP {} from {url}", resp.status());
    }
    let tarball_bytes = resp.bytes().await?.to_vec();
    let expected_suffixed = format!("gato-{platform}");

    tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(tarball_bytes));
        let mut archive = tar::Archive::new(gz);
        for entry in archive.entries()? {
            let mut entry = entry?;
            let file_name = entry
                .path()?
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            if file_name == "gato" || file_name == expected_suffixed {
                let mut bin = Vec::new();
                entry.read_to_end(&mut bin)?;
                if bin.is_empty() {
                    bail!("extracted binary '{file_name}' is empty");
                }
                return Ok(bin);
            }
        }
        bail!("release tarball did not contain 'gato' or '{expected_suffixed}'")
    })
    .await
    .context("tarball extraction task panicked")?
}

/// Zero-config remote auto-install and live upgrade for `gato`:
/// 1. Detects remote `uname -sm` -> `linux-amd64 | linux-arm64 | darwin-amd64 | darwin-arm64`.
/// 2. Uploads local matching `gato` binary when OS/arch match (fast, offline-friendly),
///    OR downloads the `jiaxux/gato` release tarball directly on remote (with local
///    download + SSH stdin upload fallback for airgapped/firewalled hosts).
/// 3. Verifies remote `--version` starts with `gato `, atomically swaps `~/.local/bin/gato`.
/// 4. Restarts ONLY `gato serve` (`gato-serve.service` or `gato serve --restart`)
///    without ever dropping `gato __muxd` panes.
pub async fn install_or_upgrade_remote_gato(
    target: &RemoteTarget,
    opts: &RemoteInstallOptions,
) -> Result<RemoteInstallResult> {
    let probe = probe_remote_machine(target).await;
    if !probe.reachable {
        bail!(
            "{}",
            probe
                .error
                .unwrap_or_else(|| format!("Could not reach '{}'", target.host))
        );
    }

    let remote_platform = probe.remote_platform.as_deref().ok_or_else(|| {
        anyhow!(
            "Unsupported remote platform on '{}': os={} arch={}",
            target.host,
            probe.remote_os.as_deref().unwrap_or("unknown"),
            probe.remote_arch.as_deref().unwrap_or("unknown")
        )
    })?;

    let local_platform = crate::update::install::current_platform_string().ok();
    let can_upload_local = !opts.from_release
        && opts.version.is_none()
        && local_platform == Some(remote_platform)
        && local_verified_gato_binary().is_some();

    let (method, remote_bin, remote_version) = if can_upload_local {
        let local_exe = local_verified_gato_binary()
            .ok_or_else(|| anyhow!("local gato binary disappeared during upload"))?;
        let bytes = tokio::fs::read(&local_exe)
            .await
            .with_context(|| format!("reading local binary {}", local_exe.display()))?;
        let cap = exec_on_target(
            target,
            &["/bin/sh", "-c", build_stdin_atomic_install_script()],
            Some(&bytes),
            REMOTE_INSTALL_TIMEOUT,
        )
        .await
        .with_context(|| format!("uploading local gato binary to '{}'", target.host))?;
        let stdout = String::from_utf8_lossy(&cap.stdout);
        let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();
        if !cap.status.success() {
            bail!(
                "remote binary install failed on '{}': {}",
                target.host,
                if stderr.is_empty() {
                    format!("exit {}", cap.status)
                } else {
                    stderr
                }
            );
        }
        let (bin, ver) = parse_install_ok(&stdout)
            .ok_or_else(|| anyhow!("unexpected remote install output on '{}'", target.host))?;
        ("local-upload".to_string(), bin, ver)
    } else {
        let url = match opts.version.as_deref() {
            Some(ver) => crate::update::install::release_tarball_url(ver, remote_platform),
            None => crate::update::install::latest_release_tarball_url(remote_platform),
        };
        let dl_script = build_remote_download_install_script(&url, remote_platform);
        let remote_dl = exec_on_target(
            target,
            &["/bin/sh", "-s"],
            Some(dl_script.as_bytes()),
            REMOTE_INSTALL_TIMEOUT,
        )
        .await;

        let remote_ok = remote_dl.as_ref().ok().and_then(|cap| {
            if cap.status.success() {
                parse_install_ok(&String::from_utf8_lossy(&cap.stdout))
            } else {
                None
            }
        });

        if let Some((bin, ver)) = remote_ok {
            ("remote-release".to_string(), bin, ver)
        } else {
            // Fallback for remotes lacking curl/wget or outbound GitHub access:
            // fetch the release locally and stream the extracted binary over SSH stdin.
            let bytes = download_and_extract_release_binary(&url, remote_platform)
                .await
                .with_context(|| {
                    let remote_err = remote_dl
                        .as_ref()
                        .map(|c| String::from_utf8_lossy(&c.stderr).trim().to_string())
                        .unwrap_or_default();
                    format!(
                        "remote download failed ({remote_err}) and local release fetch failed for {url}"
                    )
                })?;
            let cap = exec_on_target(
                target,
                &["/bin/sh", "-c", build_stdin_atomic_install_script()],
                Some(&bytes),
                REMOTE_INSTALL_TIMEOUT,
            )
            .await
            .with_context(|| format!("streaming release binary to '{}'", target.host))?;
            let stdout = String::from_utf8_lossy(&cap.stdout);
            let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();
            if !cap.status.success() {
                bail!(
                    "remote release install failed on '{}': {}",
                    target.host,
                    if stderr.is_empty() {
                        format!("exit {}", cap.status)
                    } else {
                        stderr
                    }
                );
            }
            let (bin, ver) = parse_install_ok(&stdout)
                .ok_or_else(|| anyhow!("unexpected remote install output on '{}'", target.host))?;
            ("local-fetched-release".to_string(), bin, ver)
        }
    };

    let serve_restart = if opts.no_restart {
        "skipped".to_string()
    } else {
        let restart_script = build_safe_serve_restart_script(&remote_bin);
        match exec_on_target(
            target,
            &["/bin/sh", "-s"],
            Some(restart_script.as_bytes()),
            REMOTE_PROBE_TIMEOUT,
        )
        .await
        {
            Ok(cap) if cap.status.success() => {
                parse_restart_status(&String::from_utf8_lossy(&cap.stdout))
            }
            _ => "failed".to_string(),
        }
    };

    Ok(RemoteInstallResult {
        host: target.host.clone(),
        platform: remote_platform.to_string(),
        method,
        remote_bin,
        remote_version,
        serve_restart,
        linger_status: probe.linger_status,
        linger_warning: probe.linger_warning,
    })
}

/// Build the argv for interactive `gato ssh login <host>` warming our shared
/// private `ControlMaster` socket (`/tmp/gato-cm-<euid>/%C`).
pub fn build_interactive_ssh_login_args(
    dest: &str,
    port: Option<u16>,
    control_path: &str,
    persist_secs: u64,
) -> Vec<String> {
    let mut args = vec![
        "-o".to_string(),
        "ControlMaster=yes".to_string(),
        "-o".to_string(),
        format!("ControlPersist={persist_secs}"),
        "-o".to_string(),
        format!("ControlPath={control_path}"),
        "-o".to_string(),
        format!("ServerAliveInterval={SSH_SERVER_ALIVE_INTERVAL}"),
        "-o".to_string(),
        format!("ServerAliveCountMax={SSH_SERVER_ALIVE_COUNT_MAX}"),
        "-o".to_string(),
        "TCPKeepAlive=no".to_string(),
        "-o".to_string(),
        "ConnectTimeout=15".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
    ];
    if let Some(p) = port {
        args.push("-p".to_string());
        args.push(p.to_string());
    }
    args.push("--".to_string());
    args.push(dest.to_string());
    args.push("true".to_string());
    args
}

/// Interactively authenticate to an SSH host (inheriting stdin/stdout/stderr so
/// passwords, Duo, YubiKey/FIDO2, and ProxyJump prompts work natively) and leave
/// a warm shared `ControlMaster` socket alive for `persist_secs` (default 600s).
pub async fn run_interactive_ssh_login(
    host: &str,
    port_override: Option<u16>,
    persist_secs: u64,
) -> Result<()> {
    let (user, parsed_host, parsed_port) = parse_ssh_destination(host)?;
    let dest = match user {
        Some(u) => format!("{u}@{parsed_host}"),
        None => parsed_host,
    };
    let port = port_override.or(parsed_port);

    let control_path = verified_ssh_control_path().ok_or_else(|| {
        anyhow!("Could not verify private 0700 SSH ControlMaster directory under /tmp")
    })?;

    // Recover any stale/dead socket before starting a fresh interactive login.
    let _ = recover_stale_control_master(&dest, port).await;

    let args = build_interactive_ssh_login_args(&dest, port, &control_path, persist_secs);
    let status = tokio::process::Command::new("ssh")
        .args(&args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .await
        .with_context(|| format!("failed to launch interactive ssh login to '{dest}'"))?;

    if !status.success() {
        bail!("SSH login to '{dest}' failed ({status})");
    }

    if !check_control_master_alive(&dest, port).await {
        bail!(
            "SSH login to '{dest}' succeeded, but ControlMaster socket did not persist (check ~/.ssh/config ControlMaster/ControlPersist overrides)"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn remote_machines_json_round_trips_desktop_schema_and_atomic_perms() {
        let tmp = TempDir::new().unwrap();
        let configs = vec![
            RemoteMachineConfig {
                host: "gpu-box".to_string(),
                label: "GPU Box".to_string(),
                auto_connect: true,
                remote_bin: Some("/home/u/.local/bin/gato".to_string()),
                last_connected_at: Some("2026-12-21T08:00:00Z".to_string()),
                via: None,
            },
            RemoteMachineConfig {
                host: "dev-pod".to_string(),
                label: "dev-pod".to_string(),
                auto_connect: false,
                remote_bin: None,
                last_connected_at: None,
                via: Some("kubectl exec -i pod/dev --".to_string()),
            },
        ];

        save_remote_machines(tmp.path(), &configs).unwrap();
        let path = remote_machines_path(tmp.path());
        assert_eq!(path, tmp.path().join("desktop-state/remote-machines.json"));

        // Verify JSON matches Desktop schema verbatim (no `"via"` key when None).
        let raw = fs::read_to_string(&path).unwrap();
        let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["version"], 1);
        assert!(val["machines"][0].get("via").is_none());
        assert_eq!(val["machines"][1]["via"], "kubectl exec -i pod/dev --");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(tmp.path().join(DESKTOP_STATE_DIR))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let loaded = load_remote_machines(tmp.path());
        assert_eq!(loaded, configs);

        let (removed, remaining) = remove_remote_machine(tmp.path(), "gpu-box").unwrap();
        assert!(removed);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].host, "dev-pod");
    }

    #[test]
    fn loads_legacy_desktop_remote_machines_json_without_via_field() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(DESKTOP_STATE_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(REMOTE_MACHINES_FILENAME),
            r#"{"version":1,"machines":[{"host":"ubuntu@10.0.0.4:2222","label":"Lab","auto_connect":true,"remote_bin":"/usr/local/bin/gato"}]}"#,
        )
        .unwrap();

        let loaded = load_remote_machines(tmp.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].host, "ubuntu@10.0.0.4:2222");
        assert_eq!(loaded[0].via, None);
    }

    #[test]
    fn parses_remote_probe_output_daemon_missing_and_linger_warning() {
        let daemon_out = concat!(
            "Welcome banner\n",
            "GATO_PROBE_SYS\tLinux\tx86_64\tgpu01\n",
            "GATO_REMOTE_LINGER\tno\n",
            "GATO_PROBE_BIN\t/home/u/.local/bin/gato\tgato 0.5.0\n",
            "GATO_REMOTE_DAEMON\t18080\ttok123\t/home/u/.local/bin/gato\tgpu01\n",
        );
        let res = parse_remote_probe_output("gpu-box", daemon_out, true);
        assert!(res.reachable);
        assert!(res.control_master_alive);
        assert_eq!(res.remote_platform.as_deref(), Some("linux-amd64"));
        assert_eq!(res.remote_hostname.as_deref(), Some("gpu01"));
        assert_eq!(res.remote_bin.as_deref(), Some("/home/u/.local/bin/gato"));
        assert_eq!(res.remote_version.as_deref(), Some("gato 0.5.0"));
        assert!(res.daemon_running);
        assert_eq!(res.daemon_port, Some(18080));
        assert!(!res.gato_missing);
        assert_eq!(res.linger_status.as_deref(), Some("no"));
        assert!(res
            .linger_warning
            .as_deref()
            .unwrap()
            .contains("loginctl enable-linger"));

        let missing_out = concat!(
            "GATO_PROBE_SYS\tDarwin\tarm64\tmac-mini\n",
            "GATO_REMOTE_LINGER\tna\n",
            "GATO_REMOTE_MISSING\tDarwin\tarm64\tmac-mini\n",
        );
        let res2 = parse_remote_probe_output("mac-mini", missing_out, false);
        assert!(res2.gato_missing);
        assert_eq!(res2.remote_platform.as_deref(), Some("darwin-arm64"));
        assert_eq!(res2.linger_status.as_deref(), Some("na"));
        assert!(res2.linger_warning.is_none());
    }

    #[test]
    fn interactive_login_args_configure_private_control_master_without_batch_mode() {
        let args =
            build_interactive_ssh_login_args("alice@gpu", Some(2222), "/tmp/gato-cm-1000/%C", 600);
        assert!(args.contains(&"ControlMaster=yes".to_string()));
        assert!(args.contains(&"ControlPersist=600".to_string()));
        assert!(args.contains(&"ControlPath=/tmp/gato-cm-1000/%C".to_string()));
        assert!(args.contains(&"ServerAliveInterval=10".to_string()));
        assert!(args.contains(&"ServerAliveCountMax=3".to_string()));
        assert!(args.contains(&"TCPKeepAlive=no".to_string()));
        assert!(!args.iter().any(|a| a.contains("BatchMode=yes")));
        assert_eq!(args.last().map(String::as_str), Some("true"));
    }

    #[cfg(unix)]
    #[test]
    fn generated_remote_scripts_pass_posix_sh_syntax_check() {
        let probe = build_remote_probe_script();
        let stdin_install = build_stdin_atomic_install_script();
        let dl_install = build_remote_download_install_script(
            "https://github.com/jiaxux/gato/releases/latest/download/gato-linux-amd64.tar.gz",
            "linux-amd64",
        );
        let restart = build_safe_serve_restart_script("/home/u/.local/bin/gato");

        for (name, script) in [
            ("probe", probe.as_str()),
            ("stdin_install", stdin_install),
            ("dl_install", dl_install.as_str()),
            ("restart", restart.as_str()),
        ] {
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
                "{name} script failed /bin/sh -n: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // Safe restart must NEVER kill __muxd or tmux.
        assert!(!restart.contains("__muxd"));
        assert!(!restart.contains("killall"));
        assert!(restart.contains("gato-serve.service"));
        assert!(restart.contains("serve --restart"));
    }

    #[cfg(unix)]
    #[test]
    fn stdin_atomic_install_accepts_gato_and_rejects_non_gato_without_clobbering() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let script = build_stdin_atomic_install_script();

        let run_install = |payload: &[u8]| -> std::process::Output {
            // Exercise the exact SSH remote-shell quoting path used by `exec_on_target`
            // so `shell_escape` cannot mangle newlines or quotes in the install script.
            let ssh_target = RemoteTarget::from_host_and_via("p16", None, None).unwrap();
            let (_prog, ssh_args) =
                build_target_exec_argv(&ssh_target, &["/bin/sh", "-c", script]).unwrap();
            let remote_cmd = ssh_args.last().expect("ssh remote command");
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", remote_cmd])
                .env("HOME", home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn /bin/sh");
            child.stdin.take().unwrap().write_all(payload).unwrap();
            child.wait_with_output().unwrap()
        };

        // 1. Valid `gato` binary installs atomically with 0755.
        let valid_gato = b"#!/bin/sh\necho \"gato 9.9.9\"\n";
        let out = run_install(valid_gato);
        assert!(
            out.status.success(),
            "valid gato install failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (bin, ver) = parse_install_ok(&stdout).expect("GATO_INSTALL_OK");
        assert!(bin.ends_with("/.local/bin/gato"));
        assert_eq!(ver, "gato 9.9.9");
        assert_eq!(fs::read(home.join(".local/bin/gato")).unwrap(), valid_gato);

        // 2. Non-gato binary (e.g. upstream `aoe`) is rejected and leaves existing binary untouched.
        let bad_aoe = b"#!/bin/sh\necho \"aoe 0.4.5\"\n";
        let bad_out = run_install(bad_aoe);
        assert!(
            !bad_out.status.success(),
            "non-gato binary must be rejected"
        );
        assert_eq!(
            fs::read(home.join(".local/bin/gato")).unwrap(),
            valid_gato,
            "existing gato binary must remain untouched on rejected upgrade"
        );
    }

    #[test]
    fn build_target_exec_argv_supports_ssh_and_custom_via_safely() {
        let ssh_t = RemoteTarget::from_host_and_via("ubuntu@gpu:2222", None, None).unwrap();
        let (prog, args) = build_target_exec_argv(&ssh_t, &["/bin/sh", "-s"]).unwrap();
        assert_eq!(prog, "ssh");
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"ServerAliveInterval=10".to_string()));
        assert!(args.contains(&"2222".to_string()));
        assert!(args.contains(&"ubuntu@gpu".to_string()));

        let via_t = RemoteTarget::from_host_and_via(
            "dev-pod",
            None,
            Some("kubectl exec -i pod/dev --".to_string()),
        )
        .unwrap();
        let (prog, args) = build_target_exec_argv(&via_t, &["/bin/sh", "-s"]).unwrap();
        assert_eq!(prog, "kubectl");
        assert_eq!(args, vec!["exec", "-i", "pod/dev", "--", "/bin/sh", "-s"]);
    }
}
