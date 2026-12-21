//! Automatic remote SSH machine connection & `gato` session discovery/sync.
//!
//! Enables Gato Desktop (`Gato.app`) to auto-connect to configured remote SSH
//! machines on startup (or on demand), bootstrap or adopt the remote machine's
//! loopback `gato serve` daemon over a managed SSH local port-forward tunnel,
//! and automatically discover & sync every `gato` TUI session running on that
//! machine into the Desktop sidebar — with live Chat, Raw PTY (`gato session
//! attach`), Diff Review, Files, and Lazygit (`Ctrl+G`) seamlessly bridged.
//!
//! Persistence lives strictly under `<app_dir>/desktop-state/remote-machines.json`
//! (ignored by `watcher.rs`, atomic `0600` write).

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::TcpListener;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex as AsyncMutex, RwLock};

use crate::bridge::DaemonEndpoint;
use crate::models::{
    ForwardedPortInfo, GatoSession, RemoteGatoInstallResult, RemoteMachineConfig,
    RemoteMachineStatus, SessionDirEntry, SessionDirResponse, SessionFileContentResponse,
    SessionOutputResponse, SessionsEnvelope, StagedFileResult,
};
use crate::session_snapshots::DESKTOP_STATE_DIR;
use crate::uploads::{
    infer_mime_and_is_image, sanitize_upload_filename, MAX_UPLOAD_FILE_BYTES, UPLOADS_DIR_NAME,
};
use crate::workspace_ops::{
    decode_bounded_file_bytes, validate_session_rel_path, MAX_SESSION_DIR_ENTRIES,
    MAX_SESSION_FILE_BYTES,
};

pub const REMOTE_MACHINES_FILENAME: &str = "remote-machines.json";
pub const REMOTE_SESSION_ID_PREFIX: &str = "remote::";
const REMOTE_MACHINES_VERSION: u32 = 1;
const REMOTE_BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(25);
const REMOTE_CLI_CMD_TIMEOUT: Duration = Duration::from_secs(15);
const TUNNEL_READY_TIMEOUT: Duration = Duration::from_secs(12);
const TUNNEL_PING_TIMEOUT: Duration = Duration::from_millis(1200);
const REMOTE_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const CLI_MODE_POLL_INTERVAL: Duration = Duration::from_secs(10);
const CONTROL_MASTER_EXIT_TIMEOUT: Duration = Duration::from_millis(1500);
const CONTROL_MASTER_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_MASTER_RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_MASTER_CLEANUP_EXIT_TIMEOUT: Duration = Duration::from_millis(500);
const CONTROL_PERSIST_SECS: &str = "600";
const MAX_CONSECUTIVE_DAEMON_FAILURES: u32 = 3;
const INITIAL_RECONNECT_BACKOFF_SECS: u64 = 20;
const MAX_RECONNECT_BACKOFF_SECS: u64 = 300;
const NEEDS_LOGIN_INITIAL_BACKOFF_SECS: u64 = 600;
const NEEDS_LOGIN_MAX_BACKOFF_SECS: u64 = 1800;
const REMOTE_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_REMOTE_INSTALL_BYTES: usize = 256 * 1024 * 1024;
const DEFAULT_RELEASE_BASE: &str = "https://github.com/jiaxux/gato/releases/download";
const DEFAULT_LATEST_RELEASE_BASE: &str = "https://github.com/jiaxux/gato/releases/latest/download";
const DEFAULT_SSH_STDOUT_CAP: usize = 2 * 1024 * 1024;
const TRANSCRIPT_SSH_STDOUT_CAP: usize = 4 * 1024 * 1024;
const SSH_STDERR_CAP: usize = 64 * 1024;
const MAX_INFLIGHT_TRANSCRIPT_LOCKS: usize = 256;

const TRANSCRIPT_SENTINEL_NONE: &str = "GATO_TR_NONE";
const TRANSCRIPT_SENTINEL_UNCHANGED: &str = "GATO_TR_UNCHANGED";
const TRANSCRIPT_SENTINEL_DATA: &str = "GATO_TR_DATA";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Canonical single-line POSIX `PATH` export shared across remote SSH commands,
/// PTY attaches, and remote bootstrap scripts.
pub const REMOTE_PATH_EXPORT: &str = r#"export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$HOME/go/bin:$HOME/.bun/bin:$HOME/.volta/bin:$HOME/.local/share/mise/shims:$HOME/.mise/shims:$HOME/.asdf/shims:$HOME/.npm-global/bin:$HOME/.fnm/aliases/default/bin:$HOME/.local/share/fnm/aliases/default/bin:$HOME/miniforge3/bin:$HOME/mambaforge/bin:$HOME/miniconda3/bin:$HOME/anaconda3/bin:$HOME/.conda/bin:/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:$PATH"; _gato_nv=""; for _d in "$HOME"/.nvm/versions/node/*/bin "$HOME"/.nvm/versions/node/v[0-9][0-9].*/bin; do if [ -d "$_d" ]; then _gato_nv="$_d"; fi; done; if [ -n "$_gato_nv" ]; then PATH="$PATH:$_gato_nv"; fi; _gato_fv=""; for _d in "$HOME"/.local/share/fnm/node-versions/*/installation/bin "$HOME"/.local/share/fnm/node-versions/v[0-9][0-9].*/installation/bin "$HOME"/.fnm/node-versions/*/installation/bin "$HOME"/.fnm/node-versions/v[0-9][0-9].*/installation/bin; do if [ -d "$_d" ]; then _gato_fv="$_d"; fi; done; if [ -n "$_gato_fv" ]; then PATH="$PATH:$_gato_fv"; fi; export PATH; unset _gato_nv _gato_fv _d"#;

pub const REMOTE_TERM_PREAMBLE: &str = r#"infocmp "${TERM:-}" >/dev/null 2>&1 || export TERM=xterm-256color; export COLORTERM="${COLORTERM:-truecolor}""#;

const DIR_SENTINEL_JSON: &str = "GATO_DIR_JSON";
const DIR_SENTINEL_LS: &str = "GATO_DIR_LS";
const FILE_SENTINEL_JSON: &str = "GATO_FILE_JSON";
const FILE_SENTINEL_B64: &str = "GATO_FILE_B64";

const REMOTE_LIST_DIR_PY: &str = r#"
import json, os, sys

req = json.loads(sys.stdin.read() or "{}")
root_raw = (req.get("root") or "").strip()
rel = (req.get("rel") or "").strip().strip("/")
show_hidden = bool(req.get("show_hidden"))
max_entries = int(req.get("max_entries") or 1000)

if not root_raw or "\x00" in root_raw or "\x00" in rel:
    sys.stderr.write("invalid path\n")
    sys.exit(2)

root_real = os.path.realpath(os.path.expanduser(root_raw))
if not os.path.isdir(root_real):
    sys.stderr.write("workspace directory not found\n")
    sys.exit(3)

if rel:
    parts = [p for p in rel.split("/") if p]
    if any(p in (".", "..") for p in parts):
        sys.stderr.write("path traversal rejected\n")
        sys.exit(4)
    target = os.path.join(root_real, *parts)
    norm_rel = "/".join(parts)
else:
    target = root_real
    norm_rel = ""

target_real = os.path.realpath(target)
if target_real != root_real and not target_real.startswith(root_real + os.sep):
    sys.stderr.write("path escapes workspace root\n")
    sys.exit(4)
if not os.path.isdir(target_real):
    sys.stderr.write("not a directory\n")
    sys.exit(5)

entries = []
try:
    with os.scandir(target_real) as it:
        for e in it:
            name = e.name
            if not show_hidden and name.startswith("."):
                continue
            try:
                is_sym = e.is_symlink()
                if is_sym:
                    ep_real = os.path.realpath(e.path)
                    confined = (ep_real == root_real or ep_real.startswith(root_real + os.sep))
                    is_dir = confined and os.path.isdir(ep_real)
                    st = os.stat(ep_real) if confined and os.path.exists(ep_real) else e.stat(follow_symlinks=False)
                else:
                    is_dir = e.is_dir(follow_symlinks=False)
                    st = e.stat(follow_symlinks=False)
                item = {
                    "name": name,
                    "path": (norm_rel + "/" + name) if norm_rel else name,
                    "is_dir": bool(is_dir),
                    "is_symlink": bool(is_sym),
                }
                if not is_dir:
                    item["size"] = int(st.st_size)
                item["modified_ms"] = int(st.st_mtime * 1000)
                entries.append(item)
            except OSError:
                continue
except OSError as exc:
    sys.stderr.write(str(exc) + "\n")
    sys.exit(6)

entries.sort(key=lambda x: (not x["is_dir"], x["name"].lower(), x["name"]))
truncated = len(entries) > max_entries
if truncated:
    entries = entries[:max_entries]

sys.stdout.write("GATO_DIR_JSON\n")
sys.stdout.write(json.dumps({
    "dir": norm_rel,
    "entries": entries,
    "truncated": truncated,
    "is_remote": True,
}))
"#;

const REMOTE_READ_FILE_PY: &str = r#"
import json, os, sys

req = json.loads(sys.stdin.read() or "{}")
root_raw = (req.get("root") or "").strip()
req_path = (req.get("path") or "").strip()
max_bytes = int(req.get("max_bytes") or 524288)

if not root_raw or not req_path or "\x00" in root_raw or "\x00" in req_path:
    sys.stderr.write("invalid path\n")
    sys.exit(2)

root_real = os.path.realpath(os.path.expanduser(root_raw))
if not os.path.isdir(root_real):
    sys.stderr.write("workspace directory not found\n")
    sys.exit(3)

if os.path.isabs(req_path) or req_path == "~" or req_path.startswith("~/"):
    candidate = os.path.expanduser(req_path)
else:
    parts = [p for p in req_path.split("/") if p]
    if any(p in (".", "..") for p in parts):
        sys.stderr.write("path traversal rejected\n")
        sys.exit(4)
    candidate = os.path.join(root_real, *parts)

target_real = os.path.realpath(candidate)
if target_real != root_real and not target_real.startswith(root_real + os.sep):
    sys.stderr.write("path escapes workspace root\n")
    sys.exit(4)
if not os.path.isfile(target_real):
    sys.stderr.write("not a regular file\n")
    sys.exit(5)

with open(target_real, "rb") as f:
    raw = f.read(max_bytes + 1)

truncated = len(raw) > max_bytes
if truncated:
    raw = raw[:max_bytes]

is_binary = b"\x00" in raw[:8192]
content = "" if is_binary else raw.decode("utf-8", errors="replace")

sys.stdout.write("GATO_FILE_JSON\n")
sys.stdout.write(json.dumps({
    "content": content,
    "is_binary": is_binary,
    "truncated": truncated,
}))
"#;

/// Result of running dead-socket preflight on a per-user SSH ControlMaster socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMasterState {
    Alive,
    CleanedStale,
    Absent,
    Unavailable,
}

/// Classification of an SSH connection/authentication stderr message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshAuthFailureKind {
    NeedsLogin,
    HostKeyFailed,
    Other,
}

/// Classify OpenSSH stderr to distinguish interactive MFA/password/passphrase
/// denials (where `BatchMode=yes` must back off slowly and wait for
/// `gato ssh login <host>`) from host-key mismatches or transient network errors.
pub fn classify_ssh_auth_failure(stderr: &str) -> SshAuthFailureKind {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || (lower.contains("offending ") && lower.contains("key in "))
        || lower.contains("are you sure you want to continue connecting")
    {
        return SshAuthFailureKind::HostKeyFailed;
    }

    let has_permission_denied = lower.contains("permission denied");
    let has_interactive_method = lower.contains("keyboard-interactive")
        || lower.contains("authenticated with partial success")
        || lower.contains("challenge-response")
        || lower.contains("interactive authentication")
        || lower.contains("password authentication")
        || lower.contains("enter passphrase")
        || lower.contains("passphrase for key")
        || lower.contains("confirm user presence")
        || lower.contains("verify your security key")
        || lower.contains("sk_sign")
        || lower.contains("fido")
        || lower.contains("duo")
        || lower.contains("two-factor")
        || lower.contains("multi-factor")
        || lower.contains("2fa")
        || lower.contains("mfa")
        || lower.contains("one-time password")
        || lower.contains("verification code")
        || lower.contains("too many authentication failures")
        || lower.contains("no more authentication methods");

    if has_interactive_method {
        return SshAuthFailureKind::NeedsLogin;
    }

    if has_permission_denied
        && (lower.contains("password")
            || lower.contains("gssapi")
            || lower.contains("please try again"))
    {
        return SshAuthFailureKind::NeedsLogin;
    }

    if lower.contains("pam_") && (lower.contains("auth") || lower.contains("denied")) {
        return SshAuthFailureKind::NeedsLogin;
    }

    SshAuthFailureKind::Other
}

/// Build an actionable user warning when systemd linger is confirmed disabled on
/// a Linux remote host (meaning user daemons/sessions may be terminated when SSH exits).
pub fn linger_warning_for_status(linger_status: Option<&str>, host: &str) -> Option<String> {
    match linger_status.map(str::trim) {
        Some("no") => Some(format!(
            "systemd linger is disabled on {host}; remote sessions may stop when SSH disconnects. Run on {host}: sudo loginctl enable-linger $USER"
        )),
        _ => None,
    }
}

/// Resolve a safe, owner-verified `0700` per-user directory for SSH ControlMaster
/// sockets (`/tmp/gato-cm-<euid>`). Returns `None` on non-Unix or if the path is
/// unsafe (e.g. symlink or foreign-owned).
#[cfg(unix)]
pub(crate) fn ssh_control_dir() -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let euid = unsafe { libc::geteuid() };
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
pub(crate) fn ssh_control_dir() -> Option<PathBuf> {
    None
}

/// Resolve a safe, owner-verified `0700` per-user SSH ControlMaster socket
/// template (`/tmp/gato-cm-<euid>/%C`, ~62 bytes total, well under macOS's 104B
/// `sun_path` limit). Returns `None` on non-Unix or if the directory is unsafe,
/// cleanly falling back to `ControlMaster=no`.
pub(crate) fn ssh_control_path() -> Option<String> {
    let dir = ssh_control_dir()?;
    Some(format!("{}/%C", dir.display()))
}

fn control_dir_is_non_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

fn is_confined_socket_in_dir(candidate: &Path, control_dir: &Path) -> bool {
    let prefix = format!("{}/", control_dir.to_string_lossy());
    let candidate_str = candidate.to_string_lossy();
    if !candidate_str.starts_with(&prefix) {
        return false;
    }
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    if candidate.parent() != Some(control_dir) {
        return false;
    }
    candidate
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            !name.is_empty()
                && !name.contains('%')
                && !name.contains('/')
                && !name.contains('\\')
                && !name.chars().any(|c| c.is_control() || c.is_whitespace())
        })
}

/// Extract and strictly confine the expanded `controlpath` emitted by `ssh -G`
/// to direct children of `control_dir` (`/tmp/gato-cm-<euid>/`), blocking `..`,
/// foreign directories, unexpanded `%C`, or `none`.
pub(crate) fn parse_and_confine_control_socket_path(
    ssh_g_stdout: &str,
    control_dir: &Path,
) -> Option<PathBuf> {
    for line in ssh_g_stdout.lines() {
        let trimmed = line.trim();
        let Some((key, val)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        if !key.eq_ignore_ascii_case("controlpath") {
            continue;
        }
        let val = val.trim();
        if val.is_empty() || val.eq_ignore_ascii_case("none") || val.chars().any(|c| c.is_control())
        {
            return None;
        }
        let candidate = PathBuf::from(val);
        if is_confined_socket_in_dir(&candidate, control_dir) {
            return Some(candidate);
        }
        return None;
    }
    None
}

/// Remote native JSONL transcript discovery & tail-streaming probe.
/// Invoked via single-line base64 loader (`build_remote_transcript_probe_command`)
/// so it works cleanly across bash, zsh, sh, fish, and tcsh.
/// Reads JSON request from stdin and emits a sentinel-prefixed header:
/// - `GATO_TR_NONE\t<hook_status>`
/// - `GATO_TR_UNCHANGED\t<fp>\t<path>\t<artifact_dir>\t<hook_status>`
/// - `GATO_TR_DATA\t<format>\t<fp>\t<path>\t<artifact_dir>\t<hook_status>\n<tail_utf8>`
const REMOTE_TRANSCRIPT_PROBE_PY: &str = r#"
import glob, hashlib, json, os, re, stat, sys, time

req = json.loads(sys.stdin.read() or "{}")
remote_id = (req.get("remote_id") or "").strip()
tool = (req.get("tool") or "").strip().lower()
project_path = (req.get("project_path") or "").strip()
acp_sid = (req.get("acp_session_id") or "").strip()
req_artifact = (req.get("artifact_dir") or "").strip()
prev_fp = (req.get("prev_fp_base") or "").strip()
max_bytes = int(req.get("max_bytes") or 2097152)

def safe_id(s):
    return bool(s) and len(s) <= 128 and ".." not in s and re.fullmatch(r"[A-Za-z0-9_-]+", s) is not None

def clean_field(s):
    return re.sub(r"[\t\r\n]+", " ", str(s or "")).strip()

my_uid = os.geteuid() if hasattr(os, "geteuid") else os.getuid()

def owned_dir(p):
    try:
        st = os.lstat(p)
        return stat.S_ISDIR(st.st_mode) and st.st_uid == my_uid
    except OSError:
        return False

def owned_reg(p):
    try:
        st = os.lstat(p)
        if stat.S_ISREG(st.st_mode) and st.st_uid == my_uid:
            return st
    except OSError:
        pass
    return None

home = os.path.expanduser("~")
xdg = os.environ.get("XDG_CONFIG_HOME") or os.path.join(home, ".config")

hook_sid = ""
hook_status = ""
if safe_id(remote_id):
    hbase = os.path.join("/tmp", "aoe-hooks-" + str(my_uid))
    hdir = os.path.join(hbase, remote_id)
    if owned_dir(hbase) and owned_dir(hdir):
        sid_p = os.path.join(hdir, "session_id")
        if owned_reg(sid_p) is not None:
            try:
                with open(sid_p, "r", encoding="utf-8", errors="ignore") as f:
                    v = f.read(256).strip()
                if safe_id(v):
                    hook_sid = v
            except OSError:
                pass
        st_p = os.path.join(hdir, "status")
        st_meta = owned_reg(st_p)
        if st_meta is not None:
            try:
                age = time.time() - st_meta.st_mtime
                with open(st_p, "r", encoding="utf-8", errors="ignore") as f:
                    v = f.read(128).strip().lower()
                if v:
                    line0 = v.splitlines()[0].strip()
                    if line0 in ("running", "thinking", "working", "starting"):
                        if age <= 90:
                            hook_status = line0
                    elif age <= 600:
                        hook_status = line0
            except OSError:
                pass

disk_sid = ""
disk_artifact = ""
app_dirs = [
    os.environ.get("GATO_APP_DIR") or "",
    os.path.join(xdg, "gato"),
    os.path.join(home, ".gato"),
    os.path.join(xdg, "armada"),
    os.path.join(home, ".armada"),
    os.path.join(xdg, "agent-of-empires"),
    os.path.join(home, ".agent-of-empires"),
]
for ad in app_dirs:
    if not ad or not os.path.isdir(ad):
        continue
    for sp in glob.glob(os.path.join(ad, "profiles", "*", "sessions.json")):
        try:
            with open(sp, "r", encoding="utf-8", errors="ignore") as f:
                items = json.load(f)
            if not isinstance(items, list):
                continue
            for it in items:
                if isinstance(it, dict) and it.get("id") == remote_id:
                    for k in ("agent_session_id", "acp_session_id", "claude_session_id"):
                        v = (it.get(k) or "").strip() if isinstance(it.get(k), str) else ""
                        if safe_id(v):
                            disk_sid = v
                            break
                    av = (it.get("artifact_dir") or "").strip() if isinstance(it.get("artifact_dir"), str) else ""
                    if av:
                        disk_artifact = av
                    break
        except Exception:
            pass
        if disk_sid or disk_artifact:
            break
    if disk_sid or disk_artifact:
        break

sids = []
for cand in (hook_sid, disk_sid, acp_sid):
    if safe_id(cand) and cand not in sids:
        sids.append(cand)

def resolve_agy_root(agy_home, sid):
    cur = sid
    for _ in range(3):
        tp = os.path.join(agy_home, "brain", cur, ".system_generated", "logs", "transcript.jsonl")
        if not os.path.isfile(tp):
            break
        try:
            with open(tp, "rb") as f:
                head = f.read(4096).decode("utf-8", errors="ignore")
        except OSError:
            break
        if "sender=" not in head or not ("SYSTEM_MESSAGE" in head or "[Message]" in head or "You have just started" in head):
            break
        m = re.search(r"sender=([A-Za-z0-9_-]+)", head)
        if not m:
            break
        parent = m.group(1)
        if not safe_id(parent) or parent == cur:
            break
        ptp = os.path.join(agy_home, "brain", parent, ".system_generated", "logs", "transcript.jsonl")
        if not os.path.isfile(ptp):
            break
        cur = parent
    return cur

found_fmt = ""
found_path = ""
found_art = ""

if tool == "antigravity" or tool == "agy" or tool.startswith("antigravity-"):
    agy_homes = []
    for ev in ("ANTIGRAVITY_APP_DATA_DIR", "ANTIGRAVITY_GEMINI_DIR"):
        v = (os.environ.get(ev) or "").strip()
        if v and v not in agy_homes:
            agy_homes.append(v)
    for d in (os.path.join(home, ".gemini", "antigravity-cli"), os.path.join(home, ".gemini", "antigravity")):
        if d not in agy_homes:
            agy_homes.append(d)
    for sid in sids:
        for ah in agy_homes:
            root_sid = resolve_agy_root(ah, sid)
            for csid in (root_sid, sid):
                bdir = os.path.join(ah, "brain", csid)
                tp = os.path.join(bdir, ".system_generated", "logs", "transcript.jsonl")
                if os.path.isfile(tp):
                    found_fmt = "antigravity"
                    found_path = tp
                    found_art = bdir
                    break
            if found_path:
                break
        if found_path:
            break
    if not found_path:
        for adir in (disk_artifact, req_artifact):
            if adir:
                tp = os.path.join(adir, ".system_generated", "logs", "transcript.jsonl")
                if os.path.isfile(tp):
                    found_fmt = "antigravity"
                    found_path = tp
                    found_art = adir
                    break
elif tool.startswith("claude"):
    cp = os.path.join(home, ".claude", "projects")
    pdirs = []
    if project_path:
        try:
            rp = os.path.realpath(project_path)
        except OSError:
            rp = project_path
        for p in (project_path, rp):
            enc = re.sub(r"[^A-Za-z0-9-]", "-", p)
            d = os.path.join(cp, enc)
            if d not in pdirs:
                pdirs.append(d)
    for sid in sids:
        fn = sid + ".jsonl"
        for d in pdirs:
            tp = os.path.join(d, fn)
            if os.path.isfile(tp):
                found_fmt = "claude"
                found_path = tp
                break
        if not found_path and os.path.isdir(cp):
            try:
                entries = os.listdir(cp)
            except OSError:
                entries = []
            for entry in entries:
                tp = os.path.join(cp, entry, fn)
                if os.path.isfile(tp):
                    found_fmt = "claude"
                    found_path = tp
                    break
        if found_path:
            break
    if not found_path:
        best = None
        for d in pdirs:
            if not os.path.isdir(d):
                continue
            try:
                fns = os.listdir(d)
            except OSError:
                continue
            for fn in fns:
                if not fn.endswith(".jsonl") or fn.startswith("agent-"):
                    continue
                tp = os.path.join(d, fn)
                try:
                    if os.path.isfile(tp):
                        mt = os.path.getmtime(tp)
                        if best is None or mt > best[0]:
                            best = (mt, tp)
                except OSError:
                    pass
        if best:
            found_fmt = "claude"
            found_path = best[1]
elif tool.startswith("codex"):
    cdir = os.path.join(home, ".codex", "sessions")
    if os.path.isdir(cdir):
        best = None
        for sid in sids:
            for root, _, files in os.walk(cdir):
                for fn in files:
                    if fn.endswith(".jsonl") and sid in fn:
                        tp = os.path.join(root, fn)
                        try:
                            mt = os.path.getmtime(tp)
                            if best is None or mt > best[0]:
                                best = (mt, tp)
                        except OSError:
                            pass
            if best:
                break
        if best:
            found_fmt = "codex"
            found_path = best[1]
elif tool.startswith("gemini"):
    gdir = os.path.join(home, ".gemini", "tmp")
    if os.path.isdir(gdir):
        best = None
        for sid in sids:
            for tp in glob.glob(os.path.join(gdir, "*", "chats", "*" + sid + "*.json")):
                try:
                    if os.path.isfile(tp):
                        mt = os.path.getmtime(tp)
                        if best is None or mt > best[0]:
                            best = (mt, tp)
                except OSError:
                    pass
            if best:
                break
        if best:
            found_fmt = "gemini"
            found_path = best[1]

clean_hook = clean_field(hook_status)
if not found_path:
    sys.stdout.write("GATO_TR_NONE\t" + clean_hook + "\n")
    sys.exit(0)

try:
    st = os.stat(found_path)
except OSError:
    sys.stdout.write("GATO_TR_NONE\t" + clean_hook + "\n")
    sys.exit(0)

ph = hashlib.sha256(found_path.encode("utf-8")).hexdigest()[:16]
fp = "rjsonl:" + ph + ":" + str(st.st_mtime_ns) + ":" + str(st.st_size)
clean_path = clean_field(found_path)
clean_art = clean_field(found_art)

if prev_fp and prev_fp == fp:
    sys.stdout.write("GATO_TR_UNCHANGED\t" + fp + "\t" + clean_path + "\t" + clean_art + "\t" + clean_hook + "\n")
    sys.exit(0)

try:
    with open(found_path, "rb") as f:
        truncated = st.st_size > max_bytes
        if truncated:
            f.seek(st.st_size - max_bytes)
        raw = f.read(max_bytes)
except OSError:
    sys.stdout.write("GATO_TR_NONE\t" + clean_hook + "\n")
    sys.exit(0)

text = raw.decode("utf-8", errors="replace")
if truncated:
    nl = text.find("\n")
    if nl >= 0:
        text = text[nl + 1:]

sys.stdout.write("GATO_TR_DATA\t" + found_fmt + "\t" + fp + "\t" + clean_path + "\t" + clean_art + "\t" + clean_hook + "\n")
sys.stdout.write(text)
"#;

/// Single-round-trip remote shell bootstrap:
/// 1. Exports canonical POSIX `PATH` (including Linuxbrew, mise, fnm, nvm, go, bun, volta, conda/mamba).
/// 2. Checks/enables systemd linger on Linux (`GATO_REMOTE_LINGER\t<yes|enabled|no|na|unknown>`).
/// 3. Finds `gato` (or `aoe`) binary on remote host, emitting `GATO_REMOTE_MISSING\t<uname_s>\t<uname_m>\t<hostname>` if absent.
/// 4. Reuses an already-running loopback `gato serve` daemon across ALL Linux/macOS
///    app dirs (`gato`, `armada`, `agent-of-empires`), or starts one on a real free port.
/// 5. Emits `GATO_REMOTE_DAEMON\t<port>\t<token>\t<bin>\t<hostname>`.
/// 6. Falls back cleanly to `GATO_REMOTE_CLI_ONLY\t<bin>\t<hostname>` + `list --all --json`.
const REMOTE_BOOTSTRAP_SCRIPT: &str = r#"
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$HOME/go/bin:$HOME/.bun/bin:$HOME/.volta/bin:$HOME/.local/share/mise/shims:$HOME/.mise/shims:$HOME/.asdf/shims:$HOME/.npm-global/bin:$HOME/.fnm/aliases/default/bin:$HOME/.local/share/fnm/aliases/default/bin:$HOME/miniforge3/bin:$HOME/mambaforge/bin:$HOME/miniconda3/bin:$HOME/anaconda3/bin:$HOME/.conda/bin:/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:$PATH"; _gato_nv=""; for _d in "$HOME"/.nvm/versions/node/*/bin "$HOME"/.nvm/versions/node/v[0-9][0-9].*/bin; do if [ -d "$_d" ]; then _gato_nv="$_d"; fi; done; if [ -n "$_gato_nv" ]; then PATH="$PATH:$_gato_nv"; fi; _gato_fv=""; for _d in "$HOME"/.local/share/fnm/node-versions/*/installation/bin "$HOME"/.local/share/fnm/node-versions/v[0-9][0-9].*/installation/bin "$HOME"/.fnm/node-versions/*/installation/bin "$HOME"/.fnm/node-versions/v[0-9][0-9].*/installation/bin; do if [ -d "$_d" ]; then _gato_fv="$_d"; fi; done; if [ -n "$_gato_fv" ]; then PATH="$PATH:$_gato_fv"; fi; export PATH; unset _gato_nv _gato_fv _d
HNAME="$(hostname -s 2>/dev/null || hostname 2>/dev/null || echo remote)"
XDG="${XDG_CONFIG_HOME:-$HOME/.config}"

check_linger() {
  if [ "$(uname -s 2>/dev/null || true)" != "Linux" ] || [ ! -d /run/systemd/system ] || ! command -v loginctl >/dev/null 2>&1; then
    printf 'GATO_REMOTE_LINGER\tna\n'
    return 0
  fi
  luser="$(id -un 2>/dev/null || printf '%s' "${USER:-}")"
  if [ -z "$luser" ]; then
    printf 'GATO_REMOTE_LINGER\tunknown\n'
    return 0
  fi
  lstate="$(loginctl show-user "$luser" -p Linger 2>/dev/null | sed -n 's/^Linger=//p' | head -n1 | tr -d '[:space:]' || true)"
  if [ "$lstate" = "yes" ]; then
    printf 'GATO_REMOTE_LINGER\tyes\n'
    return 0
  fi
  if [ "$lstate" = "no" ]; then
    loginctl enable-linger "$luser" >/dev/null 2>&1 || true
    lstate2="$(loginctl show-user "$luser" -p Linger 2>/dev/null | sed -n 's/^Linger=//p' | head -n1 | tr -d '[:space:]' || true)"
    if [ "$lstate2" = "yes" ]; then
      printf 'GATO_REMOTE_LINGER\tenabled\n'
    else
      printf 'GATO_REMOTE_LINGER\tno\n'
    fi
    return 0
  fi
  if [ -f "/var/lib/systemd/linger/$luser" ]; then
    printf 'GATO_REMOTE_LINGER\tyes\n'
  else
    printf 'GATO_REMOTE_LINGER\tunknown\n'
  fi
}

check_linger

BIN="$(command -v gato 2>/dev/null || command -v aoe 2>/dev/null || true)"
if [ -z "$BIN" ]; then
  UNAME_S="$(uname -s 2>/dev/null || echo unknown)"
  UNAME_M="$(uname -m 2>/dev/null || echo unknown)"
  printf 'GATO_REMOTE_MISSING\t%s\t%s\t%s\n' "$UNAME_S" "$UNAME_M" "$HNAME"
  exit 0
fi

extract_token_from_url() {
  printf '%s' "$1" | sed -nE 's|.*[?&]token=([^&#[:space:]]+).*|\1|p'
}

find_daemon() {
  for d in "${GATO_APP_DIR:-}" "$XDG/gato" "$HOME/.gato" "$XDG/armada" "$HOME/.armada" "$XDG/agent-of-empires" "$HOME/.agent-of-empires"; do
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
        elif [ "$port" = "0" ]; then
          # Stop stale daemon bound with invalid `:0` URL from an older client.
          "$BIN" serve --stop >/dev/null 2>&1 || kill "$pid" 2>/dev/null || true
          sleep 0.2
        fi
      fi
    fi
  done
  return 1
}

pick_free_port() {
  if command -v python3 >/dev/null 2>&1; then
    p="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()' 2>/dev/null || true)"
    if [ -n "$p" ] && [ "$p" -gt 0 ] 2>/dev/null; then
      printf '%s' "$p"
      return 0
    fi
  fi
  printf '%s' "18080"
}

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
printf 'GATO_REMOTE_LIST_BEGIN\n'
"$BIN" list --all --json 2>/dev/null || echo '[]'
printf '\nGATO_REMOTE_LIST_END\n'
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteMachinesDiskFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    machines: Vec<RemoteMachineConfig>,
}

fn default_version() -> u32 {
    REMOTE_MACHINES_VERSION
}

impl Default for RemoteMachinesDiskFile {
    fn default() -> Self {
        Self {
            version: REMOTE_MACHINES_VERSION,
            machines: Vec::new(),
        }
    }
}

/// Build the composite Desktop session ID for a session synced from a remote machine.
pub fn make_remote_session_id(host: &str, remote_id: &str) -> String {
    format!("{REMOTE_SESSION_ID_PREFIX}{host}::{remote_id}")
}

/// Validate that a raw remote session ID cannot perform URL/path traversal,
/// CLI flag injection (leading `-`), or control-character injection.
pub fn is_safe_remote_session_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.starts_with('-')
        && !trimmed.contains("..")
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Parse a composite Desktop session ID (`remote::<host>::<remote_id>`).
/// Uses `rsplit_once("::")` so IPv6 hosts like `[::1]:2222` parse unambiguously.
/// Rejects path-traversal, leading-`-`, whitespace, and control-character IDs.
pub fn parse_remote_session_id(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix(REMOTE_SESSION_ID_PREFIX)?;
    let (host, remote_id) = rest.rsplit_once("::")?;
    let host = host.trim();
    let remote_id = remote_id.trim();
    if host.is_empty()
        || host.chars().any(|c| c.is_control() || c.is_whitespace())
        || !is_safe_remote_session_id(remote_id)
    {
        return None;
    }
    Some((host.to_string(), remote_id.to_string()))
}

fn percent_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push('%');
            let hi = (byte >> 4) & 0x0f;
            let lo = byte & 0x0f;
            out.push(
                char::from_digit(u32::from(hi), 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit(u32::from(lo), 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

fn percent_decode_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Inspect a `GatoBridge` HTTP API path (e.g. `/api/sessions/<encoded_id>/...`).
/// If the session segment encodes a remote session ID, returns `(host, rewritten_path)`
/// with the segment replaced by the raw remote session ID.
pub fn rewrite_remote_session_api_path(path: &str) -> Option<(String, String)> {
    let after_prefix = path.strip_prefix("/api/sessions/")?;
    let seg_end = after_prefix.find(['/', '?']).unwrap_or(after_prefix.len());
    let raw_segment = &after_prefix[..seg_end];
    let tail = &after_prefix[seg_end..];
    if raw_segment.is_empty() {
        return None;
    }

    let decoded = percent_decode_segment(raw_segment)?;
    let (host, remote_id) = parse_remote_session_id(&decoded)?;
    let encoded_remote_id = percent_encode_segment(&remote_id);
    Some((host, format!("/api/sessions/{encoded_remote_id}{tail}")))
}

/// Derive a crisp automatic group/display label for a remote machine.
///
/// - If the user supplied an explicit custom label distinct from the raw `host`,
///   that label wins (e.g. `"Metagross GPU"`).
/// - Otherwise strips `user@` and `:port` and uses the short hostname for FQDNs
///   (e.g. `jixing@metagross.ifi.uzh.ch` -> `"metagross"`, `gpu-box` -> `"gpu-box"`,
///   `10.0.0.42` -> `"10.0.0.42"`).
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

/// Tag a remote `GatoSession` returned by a remote machine so it merges cleanly
/// into Gato Desktop with collision-free composite ID, machine metadata, and an
/// automatic sidebar group matching the remote machine.
pub fn tag_remote_session(host: &str, session: GatoSession) -> GatoSession {
    tag_remote_session_with_group(host, None, session)
}

pub fn tag_remote_session_with_group(
    host: &str,
    group_label: Option<&str>,
    mut session: GatoSession,
) -> GatoSession {
    let raw_id = session
        .remote_session_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            parse_remote_session_id(&session.id)
                .map(|(_, rid)| rid)
                .unwrap_or_else(|| session.id.clone())
        });
    let group_name = default_machine_group_label(host, group_label);
    session.id = make_remote_session_id(host, &raw_id);
    session.ssh_host = Some(host.to_string());
    session.ssh_remote_tmux = false;
    session.remote_machine_host = Some(host.to_string());
    session.remote_session_id = Some(raw_id);
    session.group_path = group_name;
    session
}

/// Validate an SSH destination (`alias`, `user@host`, `user@host:port`, `[::1]:2222`),
/// rejecting leading `-`, whitespace, and control characters to block OpenSSH option injection.
pub fn parse_ssh_destination(raw: &str) -> Result<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("SSH host cannot be empty");
    }
    if trimmed.starts_with('-') {
        bail!("Invalid SSH host '{trimmed}': cannot start with '-'");
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("Invalid SSH host '{trimmed}': contains whitespace or control characters");
    }

    let (user_prefix, host_and_port) = match trimmed.rsplit_once('@') {
        Some((user, rest)) => {
            if user.is_empty() || user.starts_with('-') {
                bail!("Invalid SSH username in '{trimmed}'");
            }
            (Some(user), rest)
        }
        None => (None, trimmed),
    };

    let (host, port) = if let Some(after_open) = host_and_port.strip_prefix('[') {
        let Some((addr, tail)) = after_open.split_once(']') else {
            bail!("Invalid bracketed SSH host '{trimmed}'");
        };
        if addr.is_empty() || addr.starts_with('-') {
            bail!("Invalid SSH host '{trimmed}'");
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(port_str) = tail.strip_prefix(':') {
            let p = port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| anyhow!("Invalid SSH port '{port_str}' in '{trimmed}'"))?;
            Some(p)
        } else {
            bail!("Invalid SSH host suffix '{tail}' in '{trimmed}'");
        };
        (addr, port)
    } else if host_and_port.matches(':').count() == 1 {
        let (h, port_str) = host_and_port.split_once(':').unwrap();
        if h.is_empty() || h.starts_with('-') {
            bail!("Invalid SSH host '{trimmed}'");
        }
        let p = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| anyhow!("Invalid SSH port '{port_str}' in '{trimmed}'"))?;
        (h, Some(p))
    } else {
        if host_and_port.is_empty() || host_and_port.starts_with('-') {
            bail!("Invalid SSH host '{trimmed}'");
        }
        (host_and_port, None)
    };

    let dest = match user_prefix {
        Some(u) => format!("{u}@{host}"),
        None => host.to_string(),
    };
    Ok((dest, port))
}

pub fn shell_quote_posix(raw: &str) -> String {
    shell_quote(raw)
}

fn shell_quote(raw: &str) -> String {
    if raw.is_empty() {
        return "''".to_string();
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build a tilde-safe POSIX `cd` expression that NEVER single-quotes a leading
/// `~` (`~/foo` -> `cd "${HOME}"/'foo'`, `~` -> `cd "${HOME}"`, `/a/b` -> `cd '/a/b'`).
/// Returns `None` if `remote_path` is blank or contains control characters.
pub fn build_remote_cd_expr(remote_path: &str) -> Option<String> {
    let trimmed = remote_path.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    if trimmed == "~" || trimmed == "~/" {
        return Some("cd \"${HOME}\"".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            return Some("cd \"${HOME}\"".to_string());
        }
        return Some(format!("cd \"${{HOME}}\"/{}", shell_quote(rest)));
    }
    Some(format!("cd {}", shell_quote(trimmed)))
}

/// Tilde-safe `cd` that falls back cleanly to `"${HOME}"` if a worktree folder
/// was deleted so interactive shells still open instead of crashing immediately.
pub fn build_remote_cd_fallback(remote_path: &str) -> Option<String> {
    let cd = build_remote_cd_expr(remote_path)?;
    if cd == "cd \"${HOME}\"" {
        Some(cd)
    } else {
        Some(format!("({cd} 2>/dev/null || cd \"${{HOME}}\")"))
    }
}

fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Wrap a single-line POSIX `sh` snippet in `/bin/sh -c <quoted>` so it executes
/// identically even when the remote user's login shell is `fish` or `tcsh`/`csh`.
pub fn wrap_posix_sh(script: &str) -> String {
    format!("/bin/sh -c {}", shell_quote(script))
}

fn clean_remote_bin(remote_bin: Option<&str>) -> &str {
    remote_bin
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
        .unwrap_or("gato")
}

fn clean_remote_profile(profile: Option<&str>) -> Option<&str> {
    profile.map(str::trim).filter(|s| {
        !s.is_empty() && !s.eq_ignore_ascii_case("all") && !s.chars().any(|c| c.is_control())
    })
}

/// Build the single-line, shell-agnostic Python command (safe across `sh`, `bash`,
/// `zsh`, `fish`, and `tcsh` — no newlines, backslashes, `$`, or `!`).
pub fn build_remote_transcript_probe_command() -> String {
    let b64 = BASE64.encode(REMOTE_TRANSCRIPT_PROBE_PY.as_bytes());
    format!("python3 -c 'import base64;exec(base64.b64decode(\"{b64}\"))'")
}

fn build_remote_cli_list_command(remote_bin: Option<&str>) -> String {
    let bin = clean_remote_bin(remote_bin);
    let inner = format!(
        "{REMOTE_PATH_EXPORT}; {} list --all --json 2>/dev/null || echo '[]'",
        shell_quote(bin)
    );
    wrap_posix_sh(&inner)
}

/// Build a POSIX-safe interactive login shell command for remote SSH sessions
/// (used by both synced remote sessions and unmanaged SSH sessions).
pub fn build_remote_shell_command(working_dir: &str) -> String {
    let mut parts: Vec<String> = vec![
        REMOTE_PATH_EXPORT.to_string(),
        REMOTE_TERM_PREAMBLE.to_string(),
    ];
    if let Some(cd) = build_remote_cd_fallback(working_dir) {
        parts.push(cd);
    }
    parts.push("exec \"${SHELL:-/bin/sh}\" -l".to_string());
    wrap_posix_sh(&parts.join("; "))
}

/// Build a POSIX-safe remote Lazygit launcher command with:
/// - tilde-safe `cd` + `git rev-parse --show-toplevel` fallback
/// - crisp `GATO_LG_NOT_INSTALLED` / `GATO_LG_NOT_GIT_REPO` sentinels
/// - base64-written `/tmp/gato-lg-<hash>.yml` theme overlay layered after remote
///   `$LG_CONFIG_FILE` / `~/.config/lazygit/config.yml`, plus auto `delta` pager
///   when `delta` is installed on the remote host!
pub fn build_remote_lazygit_command(
    working_dir: &str,
    theme_yaml_base: Option<&str>,
    is_light: bool,
) -> String {
    let mut parts: Vec<String> = vec![
        REMOTE_PATH_EXPORT.to_string(),
        REMOTE_TERM_PREAMBLE.to_string(),
    ];
    if let Some(cd) = build_remote_cd_expr(working_dir) {
        parts.push(format!(
            "if ! {cd} 2>/dev/null; then printf 'GATO_LG_NOT_GIT_REPO\\r\\n'; exit 2; fi"
        ));
    }
    parts.push(
        "if ! command -v lazygit >/dev/null 2>&1; then printf 'GATO_LG_NOT_INSTALLED\\r\\n'; exit 127; fi"
            .to_string(),
    );
    parts.push(
        "lg_top=$(git rev-parse --show-toplevel 2>/dev/null) || lg_top=\"\"; if [ -z \"$lg_top\" ] || [ \"$(git rev-parse --is-inside-work-tree 2>/dev/null)\" != \"true\" ]; then printf 'GATO_LG_NOT_GIT_REPO\\r\\n'; exit 2; fi; cd \"$lg_top\" 2>/dev/null || true"
            .to_string(),
    );

    if let Some(yaml) = theme_yaml_base.map(str::trim).filter(|s| !s.is_empty()) {
        let yaml_with_nl = format!("{yaml}\n");
        let hash = fnv1a64_hex(yaml_with_nl.as_bytes());
        let short_hash = &hash[..12];
        let b64 = BASE64.encode(yaml_with_nl.as_bytes());
        let delta_flag = if is_light { "--light" } else { "--dark" };
        let overlay_script = format!(
            "lg_dir=\"/tmp/gato-lg-$(id -u)\"; \
lg_ov=\"${{lg_dir}}/gato-lg-{short_hash}.yml\"; \
lg_tmp=\"${{lg_dir}}/gato-lg-{short_hash}.$$.tmp\"; \
lg_ok=0; \
if (umask 077 && mkdir -p \"$lg_dir\" && [ ! -L \"$lg_dir\" ] && [ -d \"$lg_dir\" ] && chmod 700 \"$lg_dir\" && [ ! -L \"$lg_ov\" ] && \
printf '%s' '{b64}' | (base64 -d 2>/dev/null || base64 -D 2>/dev/null || python3 -c 'import base64,sys;sys.stdout.buffer.write(base64.b64decode(sys.stdin.read()))' 2>/dev/null) > \"$lg_tmp\" && \
(if command -v delta >/dev/null 2>&1; then printf '\\ngit:\\n  pagers:\\n    - colorArg: always\\n      pager: delta {delta_flag} --paging=never\\n' >> \"$lg_tmp\"; fi) && \
mv -f \"$lg_tmp\" \"$lg_ov\") 2>/dev/null; then lg_ok=1; else [ ! -L \"$lg_dir\" ] && rm -f \"$lg_tmp\" 2>/dev/null; fi; \
lg_ucf=\"\"; \
if [ -n \"${{LG_CONFIG_FILE:-}}\" ]; then lg_ucf=\"${{LG_CONFIG_FILE}},${{lg_ov}}\"; \
elif [ -f \"${{XDG_CONFIG_HOME:-$HOME/.config}}/lazygit/config.yml\" ]; then lg_ucf=\"${{XDG_CONFIG_HOME:-$HOME/.config}}/lazygit/config.yml,${{lg_ov}}\"; \
elif [ -f \"$HOME/.config/lazygit/config.yml\" ]; then lg_ucf=\"$HOME/.config/lazygit/config.yml,${{lg_ov}}\"; \
else lg_ucf=\"$lg_ov\"; fi; \
if [ \"$lg_ok\" = 1 ] && [ -s \"$lg_ov\" ]; then exec lazygit -ucf \"$lg_ucf\"; else exec lazygit; fi"
        );
        parts.push(overlay_script);
    } else {
        parts.push("exec lazygit".to_string());
    }

    wrap_posix_sh(&parts.join("; "))
}

/// Build the remote shell command executed inside `ssh -t` when attaching to a
/// synced remote `gato` session's Agent PTY, Shell, or Lazygit.
pub fn build_remote_pty_command(
    pane_kind: crate::models::PtyPaneKind,
    remote_bin: Option<&str>,
    remote_session_id: &str,
    working_dir: &str,
    profile: Option<&str>,
) -> String {
    build_remote_pty_command_with_theme(
        pane_kind,
        remote_bin,
        remote_session_id,
        working_dir,
        profile,
        None,
        false,
    )
}

/// Theme-aware variant of [`build_remote_pty_command`] that ships the active
/// Desktop Lazygit theme overlay YAML to remote SSH hosts.
pub fn build_remote_pty_command_with_theme(
    pane_kind: crate::models::PtyPaneKind,
    remote_bin: Option<&str>,
    remote_session_id: &str,
    working_dir: &str,
    profile: Option<&str>,
    lazygit_theme_yaml: Option<&str>,
    lazygit_is_light: bool,
) -> String {
    match pane_kind {
        crate::models::PtyPaneKind::Agent => {
            let bin = clean_remote_bin(remote_bin);
            let mut attach = String::new();
            attach.push_str(&shell_quote(bin));
            if let Some(p) = clean_remote_profile(profile) {
                attach.push_str(" -p ");
                attach.push_str(&shell_quote(p));
            }
            let rid = shell_quote(remote_session_id);
            let inner = format!(
                "{REMOTE_PATH_EXPORT}; {REMOTE_TERM_PREAMBLE}; ({attach} session attach {rid} || ({attach} session start {rid} && exec {attach} session attach {rid}))"
            );
            wrap_posix_sh(&inner)
        }
        crate::models::PtyPaneKind::Lazygit => {
            build_remote_lazygit_command(working_dir, lazygit_theme_yaml, lazygit_is_light)
        }
        crate::models::PtyPaneKind::Terminal | crate::models::PtyPaneKind::ContainerTerminal => {
            build_remote_shell_command(working_dir)
        }
    }
}

/// Build the remote SSH command for listing a confined directory via `python3`
/// (`os.scandir` + `os.path.realpath`), with a clean POSIX `ls -1Ap` + `pwd -P`
/// fallback if `python3` is missing.
pub fn build_remote_list_dir_command(project_path: &str, norm_rel: &str) -> Result<String> {
    let cd_root = build_remote_cd_expr(project_path)
        .ok_or_else(|| anyhow!("Invalid remote project path '{project_path}'"))?;
    let b64 = BASE64.encode(REMOTE_LIST_DIR_PY.as_bytes());
    let cd_sub = if norm_rel.is_empty() {
        String::new()
    } else {
        format!("cd -- {} || exit 5; ", shell_quote(norm_rel))
    };
    let inner = format!(
        "{REMOTE_PATH_EXPORT}; \
if command -v python3 >/dev/null 2>&1; then \
python3 -c 'import base64;exec(base64.b64decode(\"{b64}\"))'; \
else \
{cd_root} || exit 3; \
root_real=$(pwd -P) || exit 3; \
{cd_sub}\
target_real=$(pwd -P) || exit 5; \
case \"$target_real\" in \"$root_real\"|\"$root_real\"/*) ;; *) printf 'path escapes workspace root\\n' >&2; exit 4 ;; esac; \
printf '{DIR_SENTINEL_LS}\\n'; \
ls -1Ap; \
fi"
    );
    Ok(wrap_posix_sh(&inner))
}

/// Parse stdout from [`build_remote_list_dir_command`] (supporting both `python3`
/// JSON output and the POSIX `ls -1Ap` fallback, ignoring any SSH MOTD prefix).
pub fn parse_remote_dir_output(
    stdout: &str,
    norm_rel: &str,
    show_hidden: bool,
) -> Result<SessionDirResponse> {
    if let Some(idx) = stdout.find(&format!("{DIR_SENTINEL_JSON}\n")) {
        let json_str = stdout[idx + DIR_SENTINEL_JSON.len() + 1..].trim();
        let mut resp: SessionDirResponse =
            serde_json::from_str(json_str).context("failed to parse remote directory JSON")?;
        resp.is_remote = true;
        return Ok(resp);
    }

    if let Some(idx) = stdout.find(&format!("{DIR_SENTINEL_LS}\n")) {
        let body = &stdout[idx + DIR_SENTINEL_LS.len() + 1..];
        let mut entries: Vec<SessionDirEntry> = Vec::new();
        for raw_line in body.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() || line == "." || line == ".." || line == "./" || line == "../" {
                continue;
            }
            let is_dir = line.ends_with('/');
            let name = line.strip_suffix('/').unwrap_or(line);
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let path = if norm_rel.is_empty() {
                name.to_string()
            } else {
                format!("{norm_rel}/{name}")
            };
            entries.push(SessionDirEntry {
                name: name.to_string(),
                path,
                is_dir,
                size: None,
                modified_ms: None,
                is_symlink: None,
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        let truncated = entries.len() > MAX_SESSION_DIR_ENTRIES;
        if truncated {
            entries.truncate(MAX_SESSION_DIR_ENTRIES);
        }
        return Ok(SessionDirResponse {
            dir: norm_rel.to_string(),
            entries,
            truncated,
            is_remote: true,
        });
    }

    bail!("Unexpected output while listing remote directory")
}

/// Build the remote SSH command for confined bounded file reads (512 KiB cap +
/// binary detection), using `python3` with a POSIX `head`/`base64` fallback.
pub fn build_remote_read_file_command(project_path: &str, req_path: &str) -> Result<String> {
    let cd_root = build_remote_cd_expr(project_path)
        .ok_or_else(|| anyhow!("Invalid remote project path '{project_path}'"))?;
    let b64 = BASE64.encode(REMOTE_READ_FILE_PY.as_bytes());
    let max_plus_one = MAX_SESSION_FILE_BYTES + 1;

    // For the POSIX fallback (no python3), handle clean relative paths with `pwd -P` confinement.
    let posix_fallback = match validate_session_rel_path(Some(req_path), false) {
        Ok(norm_rel) => {
            let (parent_part, file_name) = match norm_rel.rsplit_once('/') {
                Some((p, f)) => (Some(p), f),
                None => (None, norm_rel.as_str()),
            };
            let cd_parent = match parent_part {
                Some(p) => format!("cd -- {} || exit 5; ", shell_quote(p)),
                None => String::new(),
            };
            let q_file = shell_quote(file_name);
            format!(
                "{cd_root} || exit 3; \
root_real=$(pwd -P) || exit 3; \
{cd_parent}\
parent_real=$(pwd -P) || exit 5; \
case \"$parent_real\" in \"$root_real\"|\"$root_real\"/*) ;; *) printf 'path escapes workspace root\\n' >&2; exit 4 ;; esac; \
if [ -L {q_file} ]; then printf 'symlink read requires python3\\n' >&2; exit 4; fi; \
if [ ! -f {q_file} ]; then printf 'not a regular file\\n' >&2; exit 5; fi; \
printf '{FILE_SENTINEL_B64}\\n'; \
head -c {max_plus_one} -- {q_file} | base64"
            )
        }
        Err(_) => "printf 'python3 required for non-relative remote file reads\\n' >&2; exit 4"
            .to_string(),
    };

    let inner = format!(
        "{REMOTE_PATH_EXPORT}; \
if command -v python3 >/dev/null 2>&1; then \
python3 -c 'import base64;exec(base64.b64decode(\"{b64}\"))'; \
else \
{posix_fallback}; \
fi"
    );
    Ok(wrap_posix_sh(&inner))
}

/// Parse stdout from [`build_remote_read_file_command`].
pub fn parse_remote_file_output(stdout: &str) -> Result<SessionFileContentResponse> {
    if let Some(idx) = stdout.find(&format!("{FILE_SENTINEL_JSON}\n")) {
        let json_str = stdout[idx + FILE_SENTINEL_JSON.len() + 1..].trim();
        let resp: SessionFileContentResponse =
            serde_json::from_str(json_str).context("failed to parse remote file JSON")?;
        return Ok(resp);
    }

    if let Some(idx) = stdout.find(&format!("{FILE_SENTINEL_B64}\n")) {
        let b64_compact: String = stdout[idx + FILE_SENTINEL_B64.len() + 1..]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let raw = BASE64
            .decode(b64_compact.as_bytes())
            .context("failed to decode remote base64 file content")?;
        return Ok(decode_bounded_file_bytes(raw, MAX_SESSION_FILE_BYTES));
    }

    bail!("Unexpected output while reading remote file")
}

/// List a confined directory on a remote SSH host (works for BOTH synced remote
/// machines and unmanaged SSH sessions via multiplexed ControlMaster SSH).
pub async fn ssh_list_remote_dir(
    host: &str,
    project_path: &str,
    rel_path: Option<&str>,
    show_hidden: bool,
) -> Result<SessionDirResponse> {
    let norm_rel = validate_session_rel_path(rel_path, true)?;
    let trimmed_root = project_path.trim();
    if trimmed_root.is_empty() {
        bail!("Remote session has no workspace project_path");
    }
    let (dest, port) = parse_ssh_destination(host)?;
    let remote_cmd = build_remote_list_dir_command(trimmed_root, &norm_rel)?;
    let payload = serde_json::json!({
        "root": trimmed_root,
        "rel": norm_rel,
        "show_hidden": show_hidden,
        "max_entries": MAX_SESSION_DIR_ENTRIES,
    });
    let payload_bytes = serde_json::to_vec(&payload)?;
    let stdout = run_remote_ssh_command(
        &dest,
        port,
        &remote_cmd,
        Some(&payload_bytes),
        REMOTE_CLI_CMD_TIMEOUT,
        DEFAULT_SSH_STDOUT_CAP,
    )
    .await
    .with_context(|| format!("Failed to list remote directory on '{host}'"))?;
    parse_remote_dir_output(&stdout, &norm_rel, show_hidden)
}

/// Read a confined file on a remote SSH host (512 KiB cap + binary detection;
/// works for BOTH synced remote machines and unmanaged SSH sessions).
pub async fn ssh_read_remote_file(
    host: &str,
    project_path: &str,
    req_path: &str,
) -> Result<SessionFileContentResponse> {
    let trimmed_root = project_path.trim();
    let trimmed_path = req_path.trim();
    if trimmed_root.is_empty() {
        bail!("Remote session has no workspace project_path");
    }
    if trimmed_path.is_empty() {
        bail!("File path cannot be empty");
    }
    if trimmed_path.bytes().any(|b| b == 0 || b < 0x20) {
        bail!("Invalid control characters in file path");
    }
    if !trimmed_path.starts_with('/') && trimmed_path != "~" && !trimmed_path.starts_with("~/") {
        // Validate relative path locally up front so `..` never even crosses SSH.
        validate_session_rel_path(Some(trimmed_path), false)?;
    }
    let (dest, port) = parse_ssh_destination(host)?;
    let remote_cmd = build_remote_read_file_command(trimmed_root, trimmed_path)?;
    let payload = serde_json::json!({
        "root": trimmed_root,
        "path": trimmed_path,
        "max_bytes": MAX_SESSION_FILE_BYTES,
    });
    let payload_bytes = serde_json::to_vec(&payload)?;
    let stdout = run_remote_ssh_command(
        &dest,
        port,
        &remote_cmd,
        Some(&payload_bytes),
        REMOTE_CLI_CMD_TIMEOUT,
        DEFAULT_SSH_STDOUT_CAP,
    )
    .await
    .with_context(|| format!("Failed to read remote file on '{host}'"))?;
    parse_remote_file_output(&stdout)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BootstrapOutcome {
    Daemon {
        remote_port: u16,
        token: Option<String>,
        remote_bin: String,
        remote_hostname: String,
        linger_status: Option<String>,
    },
    CliOnly {
        remote_bin: String,
        remote_hostname: String,
        sessions_json: String,
        linger_status: Option<String>,
    },
    Missing {
        uname_s: String,
        uname_m: String,
        remote_hostname: String,
        linger_status: Option<String>,
    },
}

fn parse_bootstrap_output(stdout: &str) -> Result<BootstrapOutcome> {
    let mut linger_status: Option<String> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("GATO_REMOTE_LINGER\t") {
            let val = rest.trim();
            if !val.is_empty() {
                linger_status = Some(val.to_string());
            }
        }
    }

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("GATO_REMOTE_ERR\t") {
            bail!("{}", rest.trim());
        }
        if let Some(rest) = trimmed.strip_prefix("GATO_REMOTE_MISSING\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 3 {
                let uname_s = parts[0].trim().to_string();
                let uname_m = parts[1].trim().to_string();
                let remote_hostname = parts[2].trim().to_string();
                return Ok(BootstrapOutcome::Missing {
                    uname_s,
                    uname_m,
                    remote_hostname,
                    linger_status,
                });
            }
        }
        if let Some(rest) = trimmed.strip_prefix("GATO_REMOTE_DAEMON\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 4 {
                let remote_port = parts[0]
                    .trim()
                    .parse::<u16>()
                    .with_context(|| format!("invalid remote daemon port '{}'", parts[0]))?;
                let token = Some(parts[1].trim().to_string()).filter(|s| !s.is_empty());
                let remote_bin = parts[2].trim().to_string();
                let remote_hostname = parts[3].trim().to_string();
                return Ok(BootstrapOutcome::Daemon {
                    remote_port,
                    token,
                    remote_bin,
                    remote_hostname,
                    linger_status,
                });
            }
        }
        if let Some(rest) = trimmed.strip_prefix("GATO_REMOTE_CLI_ONLY\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 2 {
                let remote_bin = parts[0].trim().to_string();
                let remote_hostname = parts[1].trim().to_string();
                let sessions_json =
                    extract_between(stdout, "GATO_REMOTE_LIST_BEGIN", "GATO_REMOTE_LIST_END")
                        .unwrap_or_else(|| "[]".to_string());
                return Ok(BootstrapOutcome::CliOnly {
                    remote_bin,
                    remote_hostname,
                    sessions_json,
                    linger_status,
                });
            }
        }
    }
    bail!("Unexpected response from remote host while probing gato")
}

fn extract_between(haystack: &str, start_marker: &str, end_marker: &str) -> Option<String> {
    let start = haystack.find(start_marker)? + start_marker.len();
    let tail = &haystack[start..];
    let end = tail.find(end_marker)?;
    Some(tail[..end].trim().to_string())
}

#[derive(Debug, Deserialize)]
struct CliListSessionRow {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    group: String,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    trashed_at: Option<String>,
    #[serde(default)]
    archived_at: Option<String>,
}

fn parse_cli_sessions_json(
    host: &str,
    group_label: Option<&str>,
    raw_json: &str,
) -> Vec<GatoSession> {
    let Ok(rows) = serde_json::from_str::<Vec<CliListSessionRow>>(raw_json) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|r| !r.id.trim().is_empty())
        .map(|r| {
            let status = match r.state.as_str() {
                "live" => "Idle".to_string(),
                "archived" | "trashed" => "Stopped".to_string(),
                _ => "Unknown".to_string(),
            };
            let sess = GatoSession {
                id: r.id,
                title: r.title,
                project_path: r.path,
                group_path: r.group,
                tool: r.tool,
                status,
                created_at: r.created_at,
                profile: if r.profile.is_empty() {
                    "default".to_string()
                } else {
                    r.profile
                },
                trashed_at: r.trashed_at,
                archived_at: r.archived_at,
                view: "terminal".to_string(),
                ..Default::default()
            };
            tag_remote_session_with_group(host, group_label, sess)
        })
        .collect()
}

pub fn build_remote_cli_send_command(
    remote_bin: Option<&str>,
    remote_session_id: &str,
    profile: Option<&str>,
    revive: bool,
) -> String {
    let bin = clean_remote_bin(remote_bin);
    let mut cmd = format!("{REMOTE_PATH_EXPORT}; {}", shell_quote(bin));
    if let Some(p) = clean_remote_profile(profile) {
        cmd.push_str(" -p ");
        cmd.push_str(&shell_quote(p));
    }
    cmd.push_str(" send");
    if !revive {
        cmd.push_str(" --no-revive");
    }
    cmd.push(' ');
    cmd.push_str(&shell_quote(remote_session_id));
    cmd.push_str(" -");
    wrap_posix_sh(&cmd)
}

pub fn build_remote_cli_capture_command(
    remote_bin: Option<&str>,
    remote_session_id: &str,
    profile: Option<&str>,
    lines: usize,
    strip_ansi: bool,
) -> String {
    let bin = clean_remote_bin(remote_bin);
    let mut cmd = format!("{REMOTE_PATH_EXPORT}; {}", shell_quote(bin));
    if let Some(p) = clean_remote_profile(profile) {
        cmd.push_str(" -p ");
        cmd.push_str(&shell_quote(p));
    }
    cmd.push_str(&format!(
        " session capture {} -n {} --json",
        shell_quote(remote_session_id),
        lines.clamp(1, 2000)
    ));
    if strip_ansi {
        cmd.push_str(" --strip-ansi");
    }
    wrap_posix_sh(&cmd)
}

pub fn build_remote_cli_session_action_command(
    remote_bin: Option<&str>,
    remote_session_id: &str,
    profile: Option<&str>,
    action: &str,
) -> Result<String> {
    let safe_action = match action.trim() {
        "start" => "start",
        "stop" => "stop",
        other => bail!("Unsupported remote session action '{other}'"),
    };
    if !is_safe_remote_session_id(remote_session_id) {
        bail!("Invalid remote session ID '{remote_session_id}'");
    }
    let bin = clean_remote_bin(remote_bin);
    let mut cmd = format!("{REMOTE_PATH_EXPORT}; {}", shell_quote(bin));
    if let Some(p) = clean_remote_profile(profile) {
        cmd.push_str(" -p ");
        cmd.push_str(&shell_quote(p));
    }
    cmd.push_str(" session ");
    cmd.push_str(safe_action);
    cmd.push(' ');
    cmd.push_str(&shell_quote(remote_session_id.trim()));
    Ok(wrap_posix_sh(&cmd))
}

fn reserve_ephemeral_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .context("failed to bind ephemeral loopback port for SSH tunnel")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// Format Unix epoch seconds as an RFC-3339 / ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`)
/// using Howard Hinnant's civil calendar algorithm (zero external date crates).
pub fn format_unix_secs_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_iso8601(secs)
}

fn kill_child_sync(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn kill_child_bg(child: Child) {
    drop(tokio::task::spawn_blocking(move || kill_child_sync(child)));
}

/// Kill-on-drop guard ensuring an SSH tunnel `Child` is never leaked on early
/// error return or async future cancellation.
struct TunnelChildGuard(Option<Child>);

impl TunnelChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> Option<&mut Child> {
        self.0.as_mut()
    }

    fn disarm(mut self) -> Child {
        self.0.take().expect("TunnelChildGuard already disarmed")
    }
}

impl Drop for TunnelChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            kill_child_sync(child);
        }
    }
}

struct MachineRuntime {
    config: RemoteMachineConfig,
    status: String,
    mode: String,
    remote_hostname: Option<String>,
    last_synced_at: Option<String>,
    last_cli_poll: Option<Instant>,
    error: Option<String>,
    needs_login: bool,
    linger_status: Option<String>,
    linger_warning: Option<String>,
    endpoint: Option<DaemonEndpoint>,
    tunnel_child: Option<Child>,
    cached_sessions: Vec<GatoSession>,
    /// Monotonic generation bumped on connect/disconnect/teardown to fence off stale completions.
    connect_gen: u64,
    /// Set when the user explicitly clicked Disconnect; prevents the 20s auto-connect loop
    /// from reconnecting until the user reconnects or restarts the app.
    manually_disconnected: bool,
    /// Consecutive HTTP daemon session-poll failures for detecting dead/rotated daemons
    /// behind an otherwise-alive SSH tunnel process.
    consecutive_poll_failures: u32,
    /// Exponential backoff gate for failed background auto-connect attempts.
    next_reconnect_after: Option<Instant>,
    reconnect_backoff_secs: u64,
}

impl MachineRuntime {
    fn from_config(config: RemoteMachineConfig) -> Self {
        Self {
            config,
            status: "disconnected".to_string(),
            mode: "none".to_string(),
            remote_hostname: None,
            last_synced_at: None,
            last_cli_poll: None,
            error: None,
            needs_login: false,
            linger_status: None,
            linger_warning: None,
            endpoint: None,
            tunnel_child: None,
            cached_sessions: Vec::new(),
            connect_gen: 0,
            manually_disconnected: false,
            consecutive_poll_failures: 0,
            next_reconnect_after: None,
            reconnect_backoff_secs: 0,
        }
    }

    fn effective_group_label(&self) -> String {
        default_machine_group_label(&self.config.host, Some(&self.config.label))
    }

    /// Take the tunnel child out of the runtime so it can be killed/reaped outside any lock.
    fn take_tunnel(&mut self) -> Option<Child> {
        self.endpoint = None;
        self.tunnel_child.take()
    }

    fn record_error_backoff(&mut self) {
        let next = if self.reconnect_backoff_secs == 0 {
            INITIAL_RECONNECT_BACKOFF_SECS
        } else {
            (self.reconnect_backoff_secs.saturating_mul(2)).min(MAX_RECONNECT_BACKOFF_SECS)
        };
        self.reconnect_backoff_secs = next;
        self.next_reconnect_after = Some(Instant::now() + Duration::from_secs(next));
    }

    fn record_needs_login_backoff(&mut self) {
        let next = if self.reconnect_backoff_secs < NEEDS_LOGIN_INITIAL_BACKOFF_SECS {
            NEEDS_LOGIN_INITIAL_BACKOFF_SECS
        } else {
            (self.reconnect_backoff_secs.saturating_mul(2)).min(NEEDS_LOGIN_MAX_BACKOFF_SECS)
        };
        self.reconnect_backoff_secs = next;
        self.next_reconnect_after = Some(Instant::now() + Duration::from_secs(next));
    }

    fn reset_error_backoff(&mut self) {
        self.reconnect_backoff_secs = 0;
        self.next_reconnect_after = None;
        self.consecutive_poll_failures = 0;
    }

    fn is_tunnel_process_alive(&mut self) -> bool {
        let Some(ref mut child) = self.tunnel_child else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            _ => {
                self.tunnel_child = None;
                self.endpoint = None;
                false
            }
        }
    }

    fn to_status(&self) -> RemoteMachineStatus {
        RemoteMachineStatus {
            host: self.config.host.clone(),
            label: self.effective_group_label(),
            auto_connect: self.config.auto_connect,
            status: self.status.clone(),
            mode: self.mode.clone(),
            session_count: self.cached_sessions.len(),
            remote_hostname: self.remote_hostname.clone(),
            remote_bin: self.config.remote_bin.clone(),
            last_connected_at: self.config.last_connected_at.clone(),
            last_synced_at: self.last_synced_at.clone(),
            error: self.error.clone(),
            needs_login: self.needs_login,
            linger_status: self.linger_status.clone(),
            linger_warning: self.linger_warning.clone(),
        }
    }
}

impl Drop for MachineRuntime {
    fn drop(&mut self) {
        if let Some(child) = self.take_tunnel() {
            kill_child_sync(child);
        }
    }
}

type TranscriptInflightMap = HashMap<(String, String), Arc<AsyncMutex<()>>>;

struct PortForwardEntry {
    local_port: u16,
    child: Option<Child>,
}

impl PortForwardEntry {
    fn is_alive(&mut self) -> bool {
        let Some(ref mut ch) = self.child else {
            return false;
        };
        match ch.try_wait() {
            Ok(None) => true,
            _ => {
                self.child = None;
                false
            }
        }
    }

    fn take_child(&mut self) -> Option<Child> {
        self.child.take()
    }
}

impl Drop for PortForwardEntry {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            kill_child_sync(child);
        }
    }
}

pub struct RemoteMachineManager {
    app_dir: PathBuf,
    client: Client,
    machines: RwLock<HashMap<String, MachineRuntime>>,
    /// Order of configured machines for deterministic sidebar/modal presentation.
    order: RwLock<Vec<String>>,
    /// Serializes snapshot + atomic write to `remote-machines.json` to prevent out-of-order renames.
    persist_lock: AsyncMutex<()>,
    /// Fast synchronous lookup cache for `lookup_cached_session`.
    sync_cache: Mutex<HashMap<String, GatoSession>>,
    /// Fast synchronous host -> sidebar group label cache.
    group_labels: Mutex<HashMap<String, String>>,
    /// Per-`(host, remote_id)` singleflight locks preventing overlapping SSH transcript probes.
    transcript_inflight: Mutex<TranscriptInflightMap>,
    /// Dynamic SSH local port forwards keyed by `(host, remote_port)` for remote preview tunneling.
    port_forwards: RwLock<HashMap<(String, u16), PortForwardEntry>>,
}

impl RemoteMachineManager {
    pub fn new(app_dir: PathBuf) -> Self {
        let client = Client::builder()
            .no_proxy()
            .timeout(REMOTE_FETCH_TIMEOUT)
            .connect_timeout(Duration::from_secs(2))
            .build()
            .expect("reqwest client build for remote machines");

        let configs = load_remote_machines_config(&app_dir);
        let mut map = HashMap::new();
        let mut order = Vec::new();
        let mut labels = HashMap::new();
        for mut cfg in configs {
            if !map.contains_key(&cfg.host) {
                cfg.label = default_machine_group_label(&cfg.host, Some(&cfg.label));
                labels.insert(cfg.host.clone(), cfg.label.clone());
                order.push(cfg.host.clone());
                map.insert(cfg.host.clone(), MachineRuntime::from_config(cfg));
            }
        }

        Self {
            app_dir,
            client,
            machines: RwLock::new(map),
            order: RwLock::new(order),
            persist_lock: AsyncMutex::new(()),
            sync_cache: Mutex::new(HashMap::new()),
            group_labels: Mutex::new(labels),
            transcript_inflight: Mutex::new(HashMap::new()),
            port_forwards: RwLock::new(HashMap::new()),
        }
    }

    pub fn group_label_for_host(&self, host: &str) -> String {
        if let Ok(labels) = self.group_labels.lock() {
            if let Some(lbl) = labels.get(host) {
                if !lbl.trim().is_empty() {
                    return lbl.clone();
                }
            }
        }
        default_machine_group_label(host, None)
    }

    fn set_group_label_cache(&self, host: &str, label: &str) {
        if let Ok(mut labels) = self.group_labels.lock() {
            labels.insert(host.to_string(), label.to_string());
        }
    }

    fn remove_group_label_cache(&self, host: &str) {
        if let Ok(mut labels) = self.group_labels.lock() {
            labels.remove(host);
        }
    }

    fn clear_transcript_locks_for_host(&self, host: &str) {
        if let Ok(mut locks) = self.transcript_inflight.lock() {
            locks.retain(|(h, _), _| h != host);
        }
    }

    fn get_or_create_transcript_lock(&self, host: &str, remote_id: &str) -> Arc<AsyncMutex<()>> {
        let key = (host.to_string(), remote_id.to_string());
        let mut locks = self
            .transcript_inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if locks.len() >= MAX_INFLIGHT_TRANSCRIPT_LOCKS {
            locks.retain(|_, v| Arc::strong_count(v) > 1);
        }
        Arc::clone(
            locks
                .entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    pub async fn list_statuses(&self) -> Vec<RemoteMachineStatus> {
        let order = self.order.read().await.clone();
        let map = self.machines.read().await;
        order
            .iter()
            .filter_map(|h| map.get(h).map(MachineRuntime::to_status))
            .collect()
    }

    pub async fn is_host_registered(&self, host: &str) -> bool {
        self.machines.read().await.contains_key(host.trim())
    }

    pub async fn is_host_connected(&self, host: &str) -> bool {
        let map = self.machines.read().await;
        let Some(rt) = map.get(host.trim()) else {
            return false;
        };
        rt.status == "connected"
            && (rt.mode == "cli" || (rt.mode == "daemon" && rt.endpoint.is_some()))
    }

    pub async fn is_connected_cli_host(&self, host: &str) -> bool {
        let map = self.machines.read().await;
        map.get(host.trim())
            .is_some_and(|rt| rt.status == "connected" && rt.mode == "cli")
    }

    pub async fn get_endpoint_for_host(&self, host: &str) -> Option<DaemonEndpoint> {
        let mut map = self.machines.write().await;
        let rt = map.get_mut(host)?;
        if rt.status != "connected" || rt.mode != "daemon" {
            return None;
        }
        if !rt.is_tunnel_process_alive() {
            rt.connect_gen = rt.connect_gen.wrapping_add(1);
            rt.status = "error".to_string();
            rt.mode = "none".to_string();
            rt.error = Some("SSH tunnel closed; will reconnect".to_string());
            rt.cached_sessions.clear();
            self.update_sync_cache_for_host(host, &[]);
            return None;
        }
        rt.endpoint.clone()
    }

    pub async fn get_remote_bin_for_host(&self, host: &str) -> Option<String> {
        let map = self.machines.read().await;
        map.get(host).and_then(|rt| rt.config.remote_bin.clone())
    }

    pub fn lookup_cached_session(&self, composite_id: &str) -> Option<GatoSession> {
        self.sync_cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(composite_id).cloned())
    }

    fn update_sync_cache_for_host(&self, host: &str, sessions: &[GatoSession]) {
        if let Ok(mut cache) = self.sync_cache.lock() {
            cache.retain(|_, s| s.remote_machine_host.as_deref() != Some(host));
            for s in sessions {
                cache.insert(s.id.clone(), s.clone());
            }
        }
    }

    async fn persist_configs(&self) {
        let _guard = self.persist_lock.lock().await;
        let order = self.order.read().await.clone();
        let configs: Vec<RemoteMachineConfig> = {
            let map = self.machines.read().await;
            order
                .iter()
                .filter_map(|h| map.get(h).map(|rt| rt.config.clone()))
                .collect()
        };
        let app_dir = self.app_dir.clone();
        let _ =
            tokio::task::spawn_blocking(move || save_remote_machines_config(&app_dir, &configs))
                .await;
    }

    /// Connect to a remote SSH machine, bootstrap/adopt its `gato serve` daemon
    /// over a managed local SSH tunnel, and immediately sync all its sessions.
    pub async fn connect_machine(
        &self,
        raw_host: &str,
        label: Option<String>,
        auto_connect: Option<bool>,
    ) -> Result<RemoteMachineStatus> {
        let host = raw_host.trim().to_string();
        let (dest, port) = parse_ssh_destination(&host)?;

        // Register or update machine entry, bump generation, and mark as `connecting`.
        let (effective_label, my_gen, old_tunnel) = {
            let mut map = self.machines.write().await;
            let mut order = self.order.write().await;
            let resolved_new_label = default_machine_group_label(&host, label.as_deref());
            let entry = map.entry(host.clone()).or_insert_with(|| {
                order.push(host.clone());
                MachineRuntime::from_config(RemoteMachineConfig {
                    host: host.clone(),
                    label: resolved_new_label.clone(),
                    auto_connect: auto_connect.unwrap_or(true),
                    remote_bin: None,
                    last_connected_at: None,
                    via: None,
                })
            });
            if let Some(lbl) = label.filter(|s| !s.trim().is_empty()) {
                entry.config.label = default_machine_group_label(&host, Some(&lbl));
            } else {
                entry.config.label = entry.effective_group_label();
            }
            if let Some(ac) = auto_connect {
                entry.config.auto_connect = ac;
            }
            entry.connect_gen = entry.connect_gen.wrapping_add(1);
            let gen = entry.connect_gen;
            entry.manually_disconnected = false;
            entry.consecutive_poll_failures = 0;
            entry.next_reconnect_after = None;
            let old = entry.take_tunnel();
            entry.status = "connecting".to_string();
            entry.needs_login = false;
            entry.error = None;
            (entry.effective_group_label(), gen, old)
        };
        if let Some(old) = old_tunnel {
            kill_child_bg(old);
        }
        self.set_group_label_cache(&host, &effective_label);
        self.persist_configs().await;

        // 1. Run single-shot SSH bootstrap to discover/start remote `gato`.
        let bootstrap_res = run_remote_bootstrap(&dest, port).await;
        let outcome = match bootstrap_res {
            Ok(out) => out,
            Err(err) => {
                let msg = err.to_string();
                let auth_kind = classify_ssh_auth_failure(&msg);
                let status = {
                    let mut map = self.machines.write().await;
                    if let Some(rt) = map.get_mut(&host) {
                        if rt.connect_gen == my_gen {
                            rt.mode = "none".to_string();
                            if auth_kind == SshAuthFailureKind::NeedsLogin {
                                rt.status = "needs_login".to_string();
                                rt.needs_login = true;
                                rt.error = Some(format!(
                                    "Interactive SSH login required — run `gato ssh login {host}` in your terminal"
                                ));
                                rt.record_needs_login_backoff();
                            } else {
                                rt.status = "error".to_string();
                                rt.needs_login = false;
                                rt.error = Some(msg.clone());
                                rt.record_error_backoff();
                            }
                        }
                        rt.to_status()
                    } else {
                        bail!("{msg}");
                    }
                };
                return Ok(status);
            }
        };

        // 2. Establish SSH tunnel (daemon mode) or fall back cleanly to SSH CLI mode.
        match outcome {
            BootstrapOutcome::Daemon {
                remote_port,
                token,
                remote_bin,
                remote_hostname,
                linger_status,
            } => {
                let linger_warning = linger_warning_for_status(linger_status.as_deref(), &host);
                let local_port = reserve_ephemeral_loopback_port()?;
                let tunnel_res = spawn_and_verify_ssh_tunnel(
                    &self.client,
                    &dest,
                    port,
                    local_port,
                    remote_port,
                    token.as_deref(),
                )
                .await;
                match tunnel_res {
                    Ok(tunnel_guard) => {
                        let endpoint = DaemonEndpoint {
                            base_url: format!("http://127.0.0.1:{local_port}"),
                            token,
                        };
                        let sessions = fetch_remote_daemon_sessions(
                            &self.client,
                            &host,
                            Some(&effective_label),
                            &endpoint,
                        )
                        .await
                        .unwrap_or_default();
                        let now = now_iso8601();
                        let (status, displaced_tunnel, stale_tunnel) = {
                            let mut map = self.machines.write().await;
                            match map.get_mut(&host) {
                                Some(rt) if rt.connect_gen == my_gen => {
                                    let prev = rt.take_tunnel();
                                    rt.config.remote_bin = Some(remote_bin);
                                    rt.config.last_connected_at = Some(now.clone());
                                    rt.remote_hostname = Some(remote_hostname);
                                    rt.last_synced_at = Some(now);
                                    rt.status = "connected".to_string();
                                    rt.mode = "daemon".to_string();
                                    rt.needs_login = false;
                                    rt.linger_status = linger_status;
                                    rt.linger_warning = linger_warning;
                                    rt.error = None;
                                    rt.reset_error_backoff();
                                    rt.endpoint = Some(endpoint);
                                    rt.tunnel_child = Some(tunnel_guard.disarm());
                                    rt.cached_sessions = sessions.clone();
                                    self.update_sync_cache_for_host(&host, &sessions);
                                    (Ok(rt.to_status()), prev, None)
                                }
                                Some(rt) => (Ok(rt.to_status()), None, Some(tunnel_guard.disarm())),
                                None => (
                                    Err(anyhow!("machine '{host}' removed during connect")),
                                    None,
                                    Some(tunnel_guard.disarm()),
                                ),
                            }
                        };
                        if let Some(c) = displaced_tunnel {
                            kill_child_bg(c);
                        }
                        if let Some(c) = stale_tunnel {
                            kill_child_bg(c);
                            return status;
                        }
                        self.persist_configs().await;
                        status
                    }
                    Err(tunnel_err) => {
                        // If TCP forwarding is disallowed or timed out on the SSH server,
                        // degrade smoothly to SSH CLI mode so sessions & chat still work!
                        tracing::warn!(
                            host = %host,
                            error = %tunnel_err,
                            "SSH tunnel verification failed; falling back to SSH CLI sync mode"
                        );
                        let list_cmd = build_remote_cli_list_command(Some(&remote_bin));
                        let sessions_json = run_remote_ssh_command(
                            &dest,
                            port,
                            &list_cmd,
                            None,
                            REMOTE_CLI_CMD_TIMEOUT,
                            DEFAULT_SSH_STDOUT_CAP,
                        )
                        .await
                        .unwrap_or_else(|_| "[]".to_string());
                        let sessions =
                            parse_cli_sessions_json(&host, Some(&effective_label), &sessions_json);
                        let now = now_iso8601();
                        let (status, displaced_tunnel, updated) = {
                            let mut map = self.machines.write().await;
                            match map.get_mut(&host) {
                                Some(rt) if rt.connect_gen == my_gen => {
                                    let prev = rt.take_tunnel();
                                    rt.config.remote_bin = Some(remote_bin);
                                    rt.config.last_connected_at = Some(now.clone());
                                    rt.remote_hostname = Some(remote_hostname);
                                    rt.last_synced_at = Some(now);
                                    rt.last_cli_poll = Some(Instant::now());
                                    rt.status = "connected".to_string();
                                    rt.mode = "cli".to_string();
                                    rt.needs_login = false;
                                    rt.linger_status = linger_status;
                                    rt.linger_warning = linger_warning;
                                    rt.error = None;
                                    rt.reset_error_backoff();
                                    rt.cached_sessions = sessions.clone();
                                    self.update_sync_cache_for_host(&host, &sessions);
                                    (Ok(rt.to_status()), prev, true)
                                }
                                Some(rt) => (Ok(rt.to_status()), None, false),
                                None => (
                                    Err(anyhow!("machine '{host}' removed during connect")),
                                    None,
                                    false,
                                ),
                            }
                        };
                        if let Some(c) = displaced_tunnel {
                            kill_child_bg(c);
                        }
                        if updated {
                            self.persist_configs().await;
                        }
                        status
                    }
                }
            }
            BootstrapOutcome::CliOnly {
                remote_bin,
                remote_hostname,
                sessions_json,
                linger_status,
            } => {
                let linger_warning = linger_warning_for_status(linger_status.as_deref(), &host);
                let sessions =
                    parse_cli_sessions_json(&host, Some(&effective_label), &sessions_json);
                let now = now_iso8601();
                let (status, displaced_tunnel, updated) = {
                    let mut map = self.machines.write().await;
                    match map.get_mut(&host) {
                        Some(rt) if rt.connect_gen == my_gen => {
                            let prev = rt.take_tunnel();
                            rt.config.remote_bin = Some(remote_bin);
                            rt.config.last_connected_at = Some(now.clone());
                            rt.remote_hostname = Some(remote_hostname);
                            rt.last_synced_at = Some(now);
                            rt.last_cli_poll = Some(Instant::now());
                            rt.status = "connected".to_string();
                            rt.mode = "cli".to_string();
                            rt.needs_login = false;
                            rt.linger_status = linger_status;
                            rt.linger_warning = linger_warning;
                            rt.error = None;
                            rt.reset_error_backoff();
                            rt.cached_sessions = sessions.clone();
                            self.update_sync_cache_for_host(&host, &sessions);
                            (Ok(rt.to_status()), prev, true)
                        }
                        Some(rt) => (Ok(rt.to_status()), None, false),
                        None => (
                            Err(anyhow!("machine '{host}' removed during connect")),
                            None,
                            false,
                        ),
                    }
                };
                if let Some(c) = displaced_tunnel {
                    kill_child_bg(c);
                }
                if updated {
                    self.persist_configs().await;
                }
                status
            }
            BootstrapOutcome::Missing {
                uname_s,
                uname_m,
                remote_hostname,
                linger_status,
            } => {
                let linger_warning = linger_warning_for_status(linger_status.as_deref(), &host);
                let msg = format!(
                    "gato CLI not found on remote machine ({uname_s}/{uname_m}); install gato on {host} to sync sessions"
                );
                let status = {
                    let mut map = self.machines.write().await;
                    if let Some(rt) = map.get_mut(&host) {
                        if rt.connect_gen == my_gen {
                            rt.remote_hostname = Some(remote_hostname);
                            rt.linger_status = linger_status;
                            rt.linger_warning = linger_warning;
                            rt.status = "error".to_string();
                            rt.mode = "none".to_string();
                            rt.needs_login = false;
                            rt.error = Some(msg.clone());
                            rt.record_error_backoff();
                        }
                        rt.to_status()
                    } else {
                        bail!("{msg}");
                    }
                };
                Ok(status)
            }
        }
    }

    pub async fn disconnect_machine(&self, raw_host: &str) -> Result<RemoteMachineStatus> {
        let host = raw_host.trim();
        let (status, old_tunnel) = {
            let mut map = self.machines.write().await;
            let rt = map
                .get_mut(host)
                .ok_or_else(|| anyhow!("Unknown remote machine '{host}'"))?;
            rt.connect_gen = rt.connect_gen.wrapping_add(1);
            rt.manually_disconnected = true;
            rt.reset_error_backoff();
            let old = rt.take_tunnel();
            rt.status = "disconnected".to_string();
            rt.mode = "none".to_string();
            rt.needs_login = false;
            rt.linger_status = None;
            rt.linger_warning = None;
            rt.error = None;
            rt.cached_sessions.clear();
            self.update_sync_cache_for_host(host, &[]);
            (rt.to_status(), old)
        };
        self.clear_transcript_locks_for_host(host);
        self.teardown_port_forwards_for_host(host).await;
        if let Some(c) = old_tunnel {
            let _ = tokio::task::spawn_blocking(move || kill_child_sync(c)).await;
        }
        if let Ok((dest, port)) = parse_ssh_destination(host) {
            close_ssh_control_master(&dest, port).await;
        }
        Ok(status)
    }

    pub async fn remove_machine(&self, raw_host: &str) -> Vec<RemoteMachineStatus> {
        let host = raw_host.trim();
        let old_tunnel = {
            let mut map = self.machines.write().await;
            let mut order = self.order.write().await;
            let old = map.remove(host).and_then(|mut rt| rt.take_tunnel());
            order.retain(|h| h != host);
            self.update_sync_cache_for_host(host, &[]);
            self.remove_group_label_cache(host);
            old
        };
        self.clear_transcript_locks_for_host(host);
        self.teardown_port_forwards_for_host(host).await;
        if let Some(c) = old_tunnel {
            let _ = tokio::task::spawn_blocking(move || kill_child_sync(c)).await;
        }
        if let Ok((dest, port)) = parse_ssh_destination(host) {
            close_ssh_control_master(&dest, port).await;
        }
        self.persist_configs().await;
        self.list_statuses().await
    }

    pub async fn set_auto_connect(
        &self,
        raw_host: &str,
        auto_connect: bool,
    ) -> Result<RemoteMachineStatus> {
        let host = raw_host.trim();
        let status = {
            let mut map = self.machines.write().await;
            let rt = map
                .get_mut(host)
                .ok_or_else(|| anyhow!("Unknown remote machine '{host}'"))?;
            rt.config.auto_connect = auto_connect;
            if auto_connect {
                rt.reset_error_backoff();
            }
            rt.to_status()
        };
        self.persist_configs().await;
        Ok(status)
    }

    /// Refresh live sessions from every currently connected machine in parallel.
    pub async fn fetch_all_connected_sessions(&self) -> Vec<GatoSession> {
        enum PollTarget {
            Daemon {
                host: String,
                connect_gen: u64,
                group_label: String,
                endpoint: DaemonEndpoint,
                fallback: Vec<GatoSession>,
            },
            CliRefresh {
                host: String,
                connect_gen: u64,
                group_label: String,
                remote_bin: Option<String>,
                fallback: Vec<GatoSession>,
            },
            Cached {
                host: String,
                connect_gen: u64,
                sessions: Vec<GatoSession>,
            },
        }

        enum PollOutcome {
            Fresh(Vec<GatoSession>),
            Cached(Vec<GatoSession>),
            Failed {
                unauthorized: bool,
                err_msg: String,
                fallback: Vec<GatoSession>,
            },
        }

        let targets: Vec<PollTarget> = {
            let order = self.order.read().await.clone();
            let mut map = self.machines.write().await;
            let now_inst = Instant::now();
            let mut out = Vec::new();
            for h in order {
                if let Some(rt) = map.get_mut(&h) {
                    if rt.status != "connected" {
                        continue;
                    }
                    let group_label = rt.effective_group_label();
                    let connect_gen = rt.connect_gen;
                    if rt.mode == "daemon" {
                        if rt.is_tunnel_process_alive() {
                            if let Some(ep) = rt.endpoint.clone() {
                                out.push(PollTarget::Daemon {
                                    host: h,
                                    connect_gen,
                                    group_label,
                                    endpoint: ep,
                                    fallback: rt.cached_sessions.clone(),
                                });
                            }
                        } else {
                            rt.connect_gen = rt.connect_gen.wrapping_add(1);
                            rt.status = "error".to_string();
                            rt.mode = "none".to_string();
                            rt.error = Some("SSH tunnel closed; will reconnect".to_string());
                            rt.cached_sessions.clear();
                            self.update_sync_cache_for_host(&h, &[]);
                        }
                    } else if rt.mode == "cli" {
                        let due = rt
                            .last_cli_poll
                            .map(|t| now_inst.duration_since(t) >= CLI_MODE_POLL_INTERVAL)
                            .unwrap_or(true);
                        if due {
                            rt.last_cli_poll = Some(now_inst);
                            out.push(PollTarget::CliRefresh {
                                host: h,
                                connect_gen,
                                group_label,
                                remote_bin: rt.config.remote_bin.clone(),
                                fallback: rt.cached_sessions.clone(),
                            });
                        } else {
                            out.push(PollTarget::Cached {
                                host: h,
                                connect_gen,
                                sessions: rt.cached_sessions.clone(),
                            });
                        }
                    }
                }
            }
            out
        };

        if targets.is_empty() {
            return Vec::new();
        }

        let mut handles = Vec::with_capacity(targets.len());
        for target in targets {
            let client = self.client.clone();
            handles.push(tokio::spawn(async move {
                match target {
                    PollTarget::Daemon {
                        host,
                        connect_gen,
                        group_label,
                        endpoint,
                        fallback,
                    } => {
                        match fetch_remote_daemon_sessions(
                            &client,
                            &host,
                            Some(&group_label),
                            &endpoint,
                        )
                        .await
                        {
                            Ok(list) => (host, connect_gen, PollOutcome::Fresh(list)),
                            Err(DaemonFetchError::Unauthorized) => (
                                host,
                                connect_gen,
                                PollOutcome::Failed {
                                    unauthorized: true,
                                    err_msg: "HTTP 401 Unauthorized".to_string(),
                                    fallback,
                                },
                            ),
                            Err(DaemonFetchError::Other(err)) => (
                                host,
                                connect_gen,
                                PollOutcome::Failed {
                                    unauthorized: false,
                                    err_msg: err.to_string(),
                                    fallback,
                                },
                            ),
                        }
                    }
                    PollTarget::CliRefresh {
                        host,
                        connect_gen,
                        group_label,
                        remote_bin,
                        fallback,
                    } => match parse_ssh_destination(&host) {
                        Ok((dest, port)) => {
                            let cmd = build_remote_cli_list_command(remote_bin.as_deref());
                            match run_remote_ssh_command(
                                &dest,
                                port,
                                &cmd,
                                None,
                                REMOTE_CLI_CMD_TIMEOUT,
                                DEFAULT_SSH_STDOUT_CAP,
                            )
                            .await
                            {
                                Ok(raw) => (
                                    host.clone(),
                                    connect_gen,
                                    PollOutcome::Fresh(parse_cli_sessions_json(
                                        &host,
                                        Some(&group_label),
                                        &raw,
                                    )),
                                ),
                                Err(err) => (
                                    host,
                                    connect_gen,
                                    PollOutcome::Failed {
                                        unauthorized: false,
                                        err_msg: err.to_string(),
                                        fallback,
                                    },
                                ),
                            }
                        }
                        Err(err) => (
                            host,
                            connect_gen,
                            PollOutcome::Failed {
                                unauthorized: false,
                                err_msg: err.to_string(),
                                fallback,
                            },
                        ),
                    },
                    PollTarget::Cached {
                        host,
                        connect_gen,
                        sessions,
                    } => (host, connect_gen, PollOutcome::Cached(sessions)),
                }
            }));
        }

        let mut all_sessions = Vec::new();
        let now = now_iso8601();
        for handle in handles {
            let Ok((host, poll_gen, outcome)) = handle.await else {
                continue;
            };
            match outcome {
                PollOutcome::Fresh(list) => {
                    let accepted = {
                        let mut map = self.machines.write().await;
                        match map.get_mut(&host) {
                            Some(rt) if rt.connect_gen == poll_gen && rt.status == "connected" => {
                                rt.consecutive_poll_failures = 0;
                                rt.cached_sessions = list.clone();
                                rt.last_synced_at = Some(now.clone());
                                rt.error = None;
                                self.update_sync_cache_for_host(&host, &list);
                                true
                            }
                            _ => false,
                        }
                    };
                    if accepted {
                        all_sessions.extend(list);
                    }
                }
                PollOutcome::Cached(sessions) => {
                    let still_valid = {
                        let map = self.machines.read().await;
                        map.get(&host).is_some_and(|rt| {
                            rt.connect_gen == poll_gen && rt.status == "connected"
                        })
                    };
                    if still_valid {
                        all_sessions.extend(sessions);
                    }
                }
                PollOutcome::Failed {
                    unauthorized,
                    err_msg,
                    fallback,
                } => {
                    let (dead_tunnel, keep_fallback) = {
                        let mut map = self.machines.write().await;
                        match map.get_mut(&host) {
                            Some(rt) if rt.connect_gen == poll_gen && rt.status == "connected" => {
                                rt.consecutive_poll_failures =
                                    rt.consecutive_poll_failures.saturating_add(1);
                                if rt.mode == "daemon"
                                    && (unauthorized
                                        || rt.consecutive_poll_failures
                                            >= MAX_CONSECUTIVE_DAEMON_FAILURES)
                                {
                                    let dead = rt.take_tunnel();
                                    rt.connect_gen = rt.connect_gen.wrapping_add(1);
                                    rt.status = "error".to_string();
                                    rt.mode = "none".to_string();
                                    rt.error = Some(if unauthorized {
                                        "Remote daemon auth token rotated; will reconnect"
                                            .to_string()
                                    } else {
                                        format!(
                                            "Remote daemon unreachable ({err_msg}); will reconnect"
                                        )
                                    });
                                    rt.cached_sessions.clear();
                                    self.update_sync_cache_for_host(&host, &[]);
                                    (dead, false)
                                } else if rt.mode == "cli"
                                    && classify_ssh_auth_failure(&err_msg)
                                        == SshAuthFailureKind::NeedsLogin
                                {
                                    rt.connect_gen = rt.connect_gen.wrapping_add(1);
                                    rt.status = "needs_login".to_string();
                                    rt.mode = "none".to_string();
                                    rt.needs_login = true;
                                    rt.error = Some(format!(
                                        "Interactive SSH login required — run `gato ssh login {host}` in your terminal"
                                    ));
                                    rt.record_needs_login_backoff();
                                    rt.cached_sessions.clear();
                                    self.update_sync_cache_for_host(&host, &[]);
                                    (None, false)
                                } else {
                                    (None, true)
                                }
                            }
                            _ => (None, false),
                        }
                    };
                    if let Some(dead) = dead_tunnel {
                        tracing::warn!(
                            host = %host,
                            unauthorized,
                            error = %err_msg,
                            "Marking dead remote daemon tunnel for automatic reconnect"
                        );
                        kill_child_bg(dead);
                    }
                    if keep_fallback {
                        tracing::debug!(
                            host = %host,
                            error = %err_msg,
                            "Remote machine session poll failed; using cached snapshot"
                        );
                        all_sessions.extend(fallback);
                    }
                }
            }
        }
        all_sessions
    }

    /// SSH CLI fallback: send a chat/prompt message directly via remote `gato send <id> -`
    /// (stdin-piped so quotes, newlines, and markdown are preserved verbatim).
    pub async fn cli_send_session_input(
        &self,
        host: &str,
        remote_id: &str,
        profile: Option<&str>,
        message: &str,
        revive: bool,
    ) -> Result<serde_json::Value> {
        let (dest, port) = parse_ssh_destination(host)?;
        let remote_bin = self.get_remote_bin_for_host(host).await;
        let remote_cmd =
            build_remote_cli_send_command(remote_bin.as_deref(), remote_id, profile, revive);
        run_remote_ssh_command(
            &dest,
            port,
            &remote_cmd,
            Some(message.as_bytes()),
            REMOTE_CLI_CMD_TIMEOUT,
            DEFAULT_SSH_STDOUT_CAP,
        )
        .await
        .with_context(|| format!("Failed to send message via SSH CLI to '{host}'"))?;
        Ok(serde_json::json!({ "ok": true, "mode": "cli" }))
    }

    /// SSH CLI fallback: capture live session pane output via `gato session capture`.
    pub async fn cli_get_session_output(
        &self,
        host: &str,
        remote_id: &str,
        profile: Option<&str>,
        lines: usize,
        format: &str,
    ) -> Result<SessionOutputResponse> {
        let (dest, port) = parse_ssh_destination(host)?;
        let remote_bin = self.get_remote_bin_for_host(host).await;
        let strip_ansi = !format.eq_ignore_ascii_case("ansi");
        let remote_cmd = build_remote_cli_capture_command(
            remote_bin.as_deref(),
            remote_id,
            profile,
            lines,
            strip_ansi,
        );
        let stdout = run_remote_ssh_command(
            &dest,
            port,
            &remote_cmd,
            None,
            REMOTE_CLI_CMD_TIMEOUT,
            DEFAULT_SSH_STDOUT_CAP,
        )
        .await
        .with_context(|| format!("Failed to capture output via SSH CLI on '{host}'"))?;

        #[derive(Deserialize)]
        struct CaptureJson {
            #[serde(default)]
            content: String,
            #[serde(default)]
            lines: usize,
        }

        if let Ok(parsed) = serde_json::from_str::<CaptureJson>(stdout.trim()) {
            let line_count = if parsed.lines > 0 {
                parsed.lines
            } else {
                parsed.content.lines().count()
            };
            return Ok(SessionOutputResponse {
                lines: line_count,
                format: format.to_string(),
                content: parsed.content,
            });
        }

        let line_count = stdout.lines().count();
        Ok(SessionOutputResponse {
            lines: line_count,
            format: format.to_string(),
            content: stdout,
        })
    }

    /// SSH CLI fallback: run `gato session start|stop <id>` over SSH.
    pub async fn cli_session_action(
        &self,
        host: &str,
        remote_id: &str,
        profile: Option<&str>,
        action: &str,
    ) -> Result<()> {
        let (dest, port) = parse_ssh_destination(host)?;
        let remote_bin = self.get_remote_bin_for_host(host).await;
        let remote_cmd = build_remote_cli_session_action_command(
            remote_bin.as_deref(),
            remote_id,
            profile,
            action,
        )?;
        run_remote_ssh_command(
            &dest,
            port,
            &remote_cmd,
            None,
            REMOTE_CLI_CMD_TIMEOUT,
            DEFAULT_SSH_STDOUT_CAP,
        )
        .await
        .with_context(|| format!("Failed to run 'gato session {action}' on '{host}'"))?;
        Ok(())
    }

    /// Fetch the native agent JSONL transcript tail from a connected remote machine
    /// over multiplexed SSH with per-session singleflight deduplication and
    /// zero-byte unchanged short-circuit.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_remote_transcript(
        &self,
        host: &str,
        remote_id: &str,
        tool: &str,
        project_path: &str,
        acp_session_id: Option<&str>,
        artifact_dir: Option<&str>,
        since_fp_base: Option<&str>,
        max_bytes: u64,
    ) -> Option<RemoteTranscriptResult> {
        if !self.is_host_connected(host).await {
            return None;
        }
        let (dest, port) = parse_ssh_destination(host).ok()?;

        // Prevent overlapping SSH probes for the same `(host, remote_id)`:
        // - If a poll with a prior fingerprint arrives while one is in flight,
        //   short-circuit as `InFlight` (no extra SSH, no fallback flicker).
        // - First loads without a prior fingerprint serialize cleanly behind the active probe.
        let lock = self.get_or_create_transcript_lock(host, remote_id);
        let _inflight_guard = if since_fp_base.is_some() {
            match lock.try_lock_owned() {
                Ok(guard) => guard,
                Err(_) => return Some(RemoteTranscriptResult::InFlight),
            }
        } else {
            lock.lock_owned().await
        };

        if !self.is_host_connected(host).await {
            return None;
        }

        let payload = serde_json::json!({
            "remote_id": remote_id,
            "tool": tool,
            "project_path": project_path,
            "acp_session_id": acp_session_id.unwrap_or(""),
            "artifact_dir": artifact_dir.unwrap_or(""),
            "prev_fp_base": since_fp_base.unwrap_or(""),
            "max_bytes": max_bytes,
        });
        let payload_bytes = serde_json::to_vec(&payload).ok()?;
        let remote_cmd = build_remote_transcript_probe_command();
        let stdout_cap = (max_bytes as usize)
            .saturating_add(64 * 1024)
            .min(TRANSCRIPT_SSH_STDOUT_CAP);
        let stdout = run_remote_ssh_command(
            &dest,
            port,
            &remote_cmd,
            Some(&payload_bytes),
            REMOTE_CLI_CMD_TIMEOUT,
            stdout_cap,
        )
        .await
        .ok()?;
        parse_remote_transcript_response(&stdout)
    }

    /// Auto-connect all configured machines with `auto_connect: true` that are
    /// currently disconnected (and not manually disconnected) or in error state
    /// (respecting per-host backoff unless `ignore_backoff` is true).
    /// Returns `true` only when at least one machine's connection status/mode transitioned.
    pub async fn auto_connect_enabled_machines(self: &Arc<Self>) -> bool {
        self.auto_connect_enabled_machines_with_options(false).await
    }

    pub async fn auto_connect_enabled_machines_with_options(
        self: &Arc<Self>,
        ignore_backoff: bool,
    ) -> bool {
        let now = Instant::now();
        type AutoConnectCandidate = (String, String, String);
        let (mut candidates, passive_login_candidates): (
            Vec<AutoConnectCandidate>,
            Vec<AutoConnectCandidate>,
        ) = {
            let order = self.order.read().await.clone();
            let mut map = self.machines.write().await;
            let mut to_connect = Vec::new();
            let mut passive_check = Vec::new();
            for h in order {
                if let Some(rt) = map.get_mut(&h) {
                    if !rt.config.auto_connect || rt.manually_disconnected {
                        continue;
                    }
                    let alive = rt.status == "connected"
                        && (rt.mode == "cli" || rt.is_tunnel_process_alive());
                    if alive || rt.status == "connecting" {
                        continue;
                    }
                    if !ignore_backoff && rt.next_reconnect_after.is_some_and(|due| now < due) {
                        if rt.needs_login || rt.status == "needs_login" {
                            passive_check.push((h, rt.status.clone(), rt.mode.clone()));
                        }
                        continue;
                    }
                    to_connect.push((h, rt.status.clone(), rt.mode.clone()));
                }
            }
            (to_connect, passive_check)
        };

        // Passively check local ControlMaster sockets (0 network traffic) for
        // `needs_login` machines inside their slow backoff window so Desktop
        // reconnects immediately once the user runs `gato ssh login <host>`.
        if !passive_login_candidates.is_empty() {
            let mut probe_handles = Vec::with_capacity(passive_login_candidates.len());
            for (host, prev_status, prev_mode) in passive_login_candidates {
                probe_handles.push(tokio::spawn(async move {
                    let alive = match parse_ssh_destination(&host) {
                        Ok((dest, port)) => is_control_master_alive(&dest, port).await,
                        Err(_) => false,
                    };
                    (alive, host, prev_status, prev_mode)
                }));
            }
            for handle in probe_handles {
                if let Ok((true, host, prev_status, prev_mode)) = handle.await {
                    candidates.push((host, prev_status, prev_mode));
                }
            }
        }

        if candidates.is_empty() {
            return false;
        }

        // Connect candidates concurrently so one unreachable host never head-of-line blocks others.
        let mut handles = Vec::with_capacity(candidates.len());
        for (host, prev_status, prev_mode) in candidates {
            let mgr = Arc::clone(self);
            handles.push(tokio::spawn(async move {
                match mgr.connect_machine(&host, None, None).await {
                    Ok(st) => st.status != prev_status || st.mode != prev_mode,
                    Err(_) => false,
                }
            }));
        }

        let mut any_changed = false;
        for handle in handles {
            if let Ok(true) = handle.await {
                any_changed = true;
            }
        }
        any_changed
    }

    /// Install or upgrade the `gato` CLI binary on a remote SSH host (via same-arch
    /// local upload or `jiaxux/gato` release tarball), safely restarting only
    /// `gato serve` (never `gato __muxd`), and refresh the machine connection.
    pub async fn install_remote_gato(
        &self,
        raw_host: &str,
        from_release: bool,
    ) -> Result<RemoteGatoInstallResult> {
        let host = raw_host.trim();
        let _ = parse_ssh_destination(host)?;
        let mut res = install_or_upgrade_remote_gato(host, from_release).await?;

        let is_registered = {
            let mut map = self.machines.write().await;
            if let Some(rt) = map.get_mut(host) {
                rt.config.remote_bin = Some(res.remote_bin.clone());
                rt.reset_error_backoff();
                true
            } else {
                false
            }
        };
        if is_registered {
            self.persist_configs().await;
            if let Ok(st) = self.connect_machine(host, None, None).await {
                res.status = Some(st);
            }
        }
        Ok(res)
    }

    /// Synchronously terminate and reap all SSH tunnel children and close active
    /// SSH ControlMaster sockets on app exit.
    pub fn disconnect_all_sync(&self) {
        let mut tunnels = Vec::new();
        let mut hosts = Vec::new();

        let drain_map = |map: &mut HashMap<String, MachineRuntime>,
                         tunnels: &mut Vec<Child>,
                         hosts: &mut Vec<String>| {
            for (host, rt) in map.iter_mut() {
                rt.connect_gen = rt.connect_gen.wrapping_add(1);
                if let Some(child) = rt.take_tunnel() {
                    tunnels.push(child);
                }
                hosts.push(host.clone());
            }
        };

        let deadline = Instant::now() + Duration::from_millis(500);
        let mut drained = false;
        loop {
            if let Ok(mut map) = self.machines.try_write() {
                drain_map(&mut map, &mut tunnels, &mut hosts);
                drained = true;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !drained && tokio::runtime::Handle::try_current().is_err() {
            let mut map = self.machines.blocking_write();
            drain_map(&mut map, &mut tunnels, &mut hosts);
        }

        if let Ok(mut pf) = self.port_forwards.try_write() {
            for (_, mut entry) in pf.drain() {
                if let Some(child) = entry.take_child() {
                    tunnels.push(child);
                }
            }
        } else if tokio::runtime::Handle::try_current().is_err() {
            let mut pf = self.port_forwards.blocking_write();
            for (_, mut entry) in pf.drain() {
                if let Some(child) = entry.take_child() {
                    tunnels.push(child);
                }
            }
        }

        for child in tunnels {
            kill_child_sync(child);
        }
        for host in hosts {
            if let Ok((dest, port)) = parse_ssh_destination(&host) {
                close_ssh_control_master_sync(&dest, port);
            }
        }
    }

    async fn teardown_port_forwards_for_host(&self, host: &str) {
        let mut children = Vec::new();
        {
            let mut pf = self.port_forwards.write().await;
            let keys: Vec<(String, u16)> = pf.keys().filter(|(h, _)| h == host).cloned().collect();
            for key in keys {
                if let Some(mut entry) = pf.remove(&key) {
                    if let Some(ch) = entry.take_child() {
                        children.push(ch);
                    }
                }
            }
        }
        for ch in children {
            kill_child_bg(ch);
        }
    }

    /// Dynamically forward `127.0.0.1:<local_port> -> 127.0.0.1:<remote_port>` over SSH
    /// for a remote machine, reusing an existing live tunnel if `(host, remote_port)` is
    /// already forwarded.
    pub async fn forward_remote_port(
        &self,
        raw_host: &str,
        remote_port: u16,
    ) -> Result<ForwardedPortInfo> {
        if remote_port == 0 {
            bail!("remote_port must be between 1 and 65535");
        }
        let host = raw_host.trim().to_string();
        let (dest, ssh_port) = parse_ssh_destination(&host)?;
        let key = (host.clone(), remote_port);

        // Fast path: reuse existing live port-forward tunnel.
        {
            let mut pf = self.port_forwards.write().await;
            if let Some(entry) = pf.get_mut(&key) {
                if entry.is_alive() {
                    let local_port = entry.local_port;
                    return Ok(ForwardedPortInfo {
                        local_port,
                        url: format!("http://127.0.0.1:{local_port}"),
                    });
                }
                pf.remove(&key);
            }
        }

        let local_port = reserve_ephemeral_loopback_port()?;
        let guard =
            spawn_and_verify_tcp_port_forward(&dest, ssh_port, local_port, remote_port).await?;

        let (chosen_port, extra_child) = {
            let mut pf = self.port_forwards.write().await;
            if let Some(existing) = pf.get_mut(&key) {
                if existing.is_alive() {
                    (existing.local_port, Some(guard.disarm()))
                } else {
                    pf.insert(
                        key,
                        PortForwardEntry {
                            local_port,
                            child: Some(guard.disarm()),
                        },
                    );
                    (local_port, None)
                }
            } else {
                pf.insert(
                    key,
                    PortForwardEntry {
                        local_port,
                        child: Some(guard.disarm()),
                    },
                );
                (local_port, None)
            }
        };
        if let Some(extra) = extra_child {
            kill_child_bg(extra);
        }

        Ok(ForwardedPortInfo {
            local_port: chosen_port,
            url: format!("http://127.0.0.1:{chosen_port}"),
        })
    }

    /// Fallback upload for synced remote sessions when the remote daemon doesn't
    /// expose `POST /api/sessions/{id}/upload-file` (or when connected in CLI mode).
    ///
    /// Creates `<remote_project_path>/.aoe-uploads/` + updates `.git/info/exclude`,
    /// transfers bytes via `scp` (falling back to `ssh` stdin stream if `scp` fails),
    /// and returns a `StagedFileResult` referencing the remote path.
    pub async fn ssh_upload_file_to_remote(
        &self,
        raw_host: &str,
        remote_project_path: &str,
        filename: &str,
        mime_hint: Option<&str>,
        bytes: &[u8],
    ) -> Result<StagedFileResult> {
        if bytes.is_empty() {
            bail!("Cannot upload an empty file");
        }
        if bytes.len() as u64 > MAX_UPLOAD_FILE_BYTES {
            bail!(
                "File '{}' exceeds the {} MiB upload limit",
                filename,
                MAX_UPLOAD_FILE_BYTES / (1024 * 1024)
            );
        }

        let host = raw_host.trim();
        let (dest, ssh_port) = parse_ssh_destination(host)?;
        let sanitized = sanitize_upload_filename(filename);
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let final_name = format!("{ts_ms}-{seq}-{sanitized}");
        let relative_path = format!("{UPLOADS_DIR_NAME}/{final_name}");

        let prep_cmd = build_remote_prepare_uploads_command(remote_project_path);
        let prep_out = run_remote_ssh_command(
            &dest,
            ssh_port,
            &prep_cmd,
            None,
            REMOTE_CLI_CMD_TIMEOUT,
            64 * 1024,
        )
        .await
        .with_context(|| format!("Failed to prepare remote uploads dir on '{host}'"))?;

        let remote_uploads_dir = parse_remote_upload_dir_output(&prep_out).ok_or_else(|| {
            anyhow!("Could not resolve remote .aoe-uploads directory on '{host}'")
        })?;
        let remote_dest_path = format!("{remote_uploads_dir}/{final_name}");

        // Prefer `scp` (reusing SSH ControlMaster socket when available) with a clean
        // `ssh` stdin fallback if `scp` is unavailable or rejects the destination syntax.
        let scp_res = scp_bytes_to_remote(&dest, ssh_port, &remote_dest_path, bytes).await;
        if let Err(scp_err) = scp_res {
            tracing::debug!(
                host = %host,
                error = %scp_err,
                "scp upload fallback failed; streaming bytes over ssh stdin"
            );
            let write_cmd = wrap_posix_sh(&format!("cat > {}", shell_quote(&remote_dest_path)));
            run_remote_ssh_command(
                &dest,
                ssh_port,
                &write_cmd,
                Some(bytes),
                Duration::from_secs(60),
                4096,
            )
            .await
            .with_context(|| format!("Failed to upload '{sanitized}' to '{host}' via SSH"))?;
        }

        let head = &bytes[..bytes.len().min(32)];
        let (mime, is_image) = infer_mime_and_is_image(&sanitized, mime_hint, Some(head));

        Ok(StagedFileResult {
            path: remote_dest_path,
            relative_path,
            name: sanitized,
            size: bytes.len() as u64,
            mime,
            is_image,
        })
    }

    /// SSH CLI fallback: run `gato add --fork-from <id>` on a remote host.
    #[allow(clippy::too_many_arguments)]
    pub async fn cli_fork_session(
        &self,
        raw_host: &str,
        remote_id: &str,
        profile: Option<&str>,
        project_path: &str,
        title: Option<&str>,
        group: &str,
        yolo: bool,
    ) -> Result<()> {
        if !is_safe_remote_session_id(remote_id) {
            bail!("Invalid remote session ID '{remote_id}'");
        }
        let host = raw_host.trim();
        let (dest, ssh_port) = parse_ssh_destination(host)?;
        let remote_bin = self.get_remote_bin_for_host(host).await;
        let bin = clean_remote_bin(remote_bin.as_deref());
        let mut cmd = format!("{REMOTE_PATH_EXPORT}; {}", shell_quote(bin));
        if let Some(p) = clean_remote_profile(profile) {
            cmd.push_str(" -p ");
            cmd.push_str(&shell_quote(p));
        }
        cmd.push_str(" add ");
        let trimmed_path = project_path.trim();
        cmd.push_str(&shell_quote(if trimmed_path.is_empty() {
            "."
        } else {
            trimmed_path
        }));
        cmd.push_str(" --fork-from ");
        cmd.push_str(&shell_quote(remote_id));
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.push_str(" -t ");
            cmd.push_str(&shell_quote(t));
        }
        if !group.trim().is_empty() {
            cmd.push_str(" -g ");
            cmd.push_str(&shell_quote(group.trim()));
        }
        if yolo {
            cmd.push_str(" --yolo");
        }
        let wrapped = wrap_posix_sh(&cmd);
        run_remote_ssh_command(
            &dest,
            ssh_port,
            &wrapped,
            None,
            Duration::from_secs(30),
            DEFAULT_SSH_STDOUT_CAP,
        )
        .await
        .with_context(|| format!("Failed to fork remote session '{remote_id}' on '{host}'"))?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTranscriptResult {
    /// Another transcript probe for the same `(host, remote_id)` is already in flight.
    InFlight,
    None {
        hook_status: Option<String>,
    },
    Unchanged {
        fingerprint: String,
        transcript_path: String,
        artifact_dir: Option<String>,
        hook_status: Option<String>,
    },
    Data {
        format: String,
        fingerprint: String,
        transcript_path: String,
        artifact_dir: Option<String>,
        hook_status: Option<String>,
        raw_text: String,
    },
}

/// Parse stdout emitted by `REMOTE_TRANSCRIPT_PROBE_PY`, scanning across lines
/// for the `GATO_TR_*` sentinel so leading `.bashrc`/`.zshenv`/MOTD banners are ignored.
pub fn parse_remote_transcript_response(stdout: &str) -> Option<RemoteTranscriptResult> {
    let mut offset = 0usize;
    while offset <= stdout.len() {
        let slice = &stdout[offset..];
        let (line_raw, next_offset, rest) = match slice.find('\n') {
            Some(rel_nl) => {
                let line = &slice[..rel_nl];
                let after = offset + rel_nl + 1;
                (line, after, &stdout[after..])
            }
            None => (slice, stdout.len() + 1, ""),
        };
        let header = line_raw.trim_end_matches('\r');
        let mut parts = header.split('\t');
        if let Some(tag) = parts.next().map(str::trim) {
            match tag {
                TRANSCRIPT_SENTINEL_NONE => {
                    let hook = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    return Some(RemoteTranscriptResult::None { hook_status: hook });
                }
                TRANSCRIPT_SENTINEL_UNCHANGED => {
                    let fp = parts.next()?.trim().to_string();
                    let path = parts.next().unwrap_or("").trim().to_string();
                    let art = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let hook = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    return Some(RemoteTranscriptResult::Unchanged {
                        fingerprint: fp,
                        transcript_path: path,
                        artifact_dir: art,
                        hook_status: hook,
                    });
                }
                TRANSCRIPT_SENTINEL_DATA => {
                    let format = parts.next()?.trim().to_string();
                    let fp = parts.next()?.trim().to_string();
                    let path = parts.next().unwrap_or("").trim().to_string();
                    let art = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let hook = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    return Some(RemoteTranscriptResult::Data {
                        format,
                        fingerprint: fp,
                        transcript_path: path,
                        artifact_dir: art,
                        hook_status: hook,
                        raw_text: rest.to_string(),
                    });
                }
                _ => {}
            }
        }
        offset = next_offset;
    }
    None
}

async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut limited = (&mut reader).take(cap as u64);
    let _ = limited.read_to_end(&mut buf).await;
    // Drain excess bytes to sink so the child never stalls on a full pipe while
    // keeping memory strictly capped at `cap` (bounded in time by timeout).
    let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
    buf
}

struct CommandCapture {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Leak-free async command runner using `tokio::process::Command::kill_on_drop(true)`,
/// concurrent stdin writing (zero >64 KiB pipe deadlock), bounded stdout/stderr
/// capture, and explicit `kill().await` + reaping on timeout.
async fn run_tokio_command_bounded(
    program: &str,
    args: &[String],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    max_stdout: usize,
) -> Result<CommandCapture> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    cmd.kill_on_drop(true);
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
                Some(pipe) => read_bounded(pipe, SSH_STDERR_CAP).await,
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
                "Timed out after {}ms running '{program}'",
                timeout.as_millis()
            )
        }
    }
}

fn append_unified_ssh_keepalive_and_control_options(
    args: &mut Vec<String>,
    control_path: Option<&str>,
) {
    args.extend([
        "-o".into(),
        "ServerAliveInterval=10".into(),
        "-o".into(),
        "ServerAliveCountMax=3".into(),
        "-o".into(),
        "TCPKeepAlive=no".into(),
    ]);
    if let Some(cp) = control_path {
        args.extend([
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            format!("ControlPath={cp}"),
            "-o".into(),
            format!("ControlPersist={CONTROL_PERSIST_SECS}"),
        ]);
    } else {
        args.extend([
            "-o".into(),
            "ControlMaster=no".into(),
            "-o".into(),
            "ControlPath=none".into(),
        ]);
    }
}

fn build_remote_ssh_command_args(
    dest: &str,
    port: Option<u16>,
    remote_cmd: &str,
    control_path: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    append_unified_ssh_keepalive_and_control_options(&mut args, control_path);
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(dest.to_string());
    args.push(remote_cmd.to_string());
    args
}

fn build_remote_bootstrap_args(
    dest: &str,
    port: Option<u16>,
    control_path: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    append_unified_ssh_keepalive_and_control_options(&mut args, control_path);
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    // Pipe POSIX bootstrap script on stdin to `/bin/sh -s` so the remote login
    // shell (`fish`, `tcsh`, `zsh`, `bash`, `sh`) never has to parse POSIX syntax.
    args.push("--".into());
    args.push(dest.to_string());
    args.push("/bin/sh -s".into());
    args
}

fn build_ssh_tunnel_args(
    dest: &str,
    ssh_port: Option<u16>,
    local_port: u16,
    remote_port: u16,
    control_path: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-N".into(),
        "-T".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    append_unified_ssh_keepalive_and_control_options(&mut args, control_path);
    if let Some(p) = ssh_port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("-L".into());
    args.push(format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"));
    args.push("--".into());
    args.push(dest.to_string());
    args
}

fn build_scp_args(
    dest: &str,
    ssh_port: Option<u16>,
    local_src: &Path,
    remote_dest_path: &str,
    control_path: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-q".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    append_unified_ssh_keepalive_and_control_options(&mut args, control_path);
    if let Some(p) = ssh_port {
        args.push("-P".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(local_src.to_string_lossy().into_owned());
    args.push(format!("{dest}:{}", shell_quote(remote_dest_path)));
    args
}

fn build_control_resolve_args(cp: &str, dest: &str, port: Option<u16>) -> Vec<String> {
    let mut args: Vec<String> = vec!["-G".into(), "-o".into(), format!("ControlPath={cp}")];
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(dest.to_string());
    args
}

fn build_control_check_args(cp: &str, dest: &str, port: Option<u16>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-O".into(),
        "check".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        format!("ControlPath={cp}"),
    ];
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(dest.to_string());
    args
}

fn build_control_exit_args(cp: &str, dest: &str, port: Option<u16>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-O".into(),
        "exit".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        format!("ControlPath={cp}"),
    ];
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(dest.to_string());
    args
}

fn run_command_sync_bounded(
    program: &str,
    args: &[String],
    timeout: Duration,
    capture_stdout: bool,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    use std::io::Read as _;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let reader = child.stdout.take().map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(256 * 1024).read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                kill_child_sync(child);
                drop(reader);
                return None;
            }
        }
    };
    let stdout = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    Some((status, stdout))
}

fn safe_unlink_confined_socket(socket_path: &Path, control_dir: &Path) {
    if !is_confined_socket_in_dir(socket_path, control_dir) {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(socket_path) else {
        return;
    };
    if meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return;
    }
    let _ = fs::remove_file(socket_path);
}

/// Passive, zero-network-traffic check for whether an active SSH ControlMaster
/// socket already exists for `(dest, port)` under `/tmp/gato-cm-<euid>/`.
pub async fn is_control_master_alive(dest: &str, port: Option<u16>) -> bool {
    let Some(dir) = ssh_control_dir() else {
        return false;
    };
    if !control_dir_is_non_empty(&dir) {
        return false;
    }
    let cp = format!("{}/%C", dir.display());
    let resolve_args = build_control_resolve_args(&cp, dest, port);
    let Ok(resolve_cap) = run_tokio_command_bounded(
        "ssh",
        &resolve_args,
        None,
        CONTROL_MASTER_RESOLVE_TIMEOUT,
        256 * 1024,
    )
    .await
    else {
        return false;
    };
    if !resolve_cap.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&resolve_cap.stdout);
    let Some(socket_path) = parse_and_confine_control_socket_path(&stdout, &dir) else {
        return false;
    };
    let Ok(meta) = fs::symlink_metadata(&socket_path) else {
        return false;
    };
    if meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    let check_args = build_control_check_args(&cp, dest, port);
    run_tokio_command_bounded("ssh", &check_args, None, CONTROL_MASTER_CHECK_TIMEOUT, 4096)
        .await
        .is_ok_and(|cap| cap.status.success())
}

/// Dead-socket preflight before dialing SSH:
/// 1. Fast-paths to `Absent` with zero subprocesses if `/tmp/gato-cm-<euid>` is empty.
/// 2. Resolves exact socket path via `ssh -G` and confines it to `/tmp/gato-cm-<euid>/`.
/// 3. Checks liveness via `ssh -O check` (2s timeout).
/// 4. If dead or timed out, runs `ssh -O exit` (500ms) + confined `fs::remove_file`.
pub async fn recover_stale_control_master(dest: &str, port: Option<u16>) -> ControlMasterState {
    let Some(dir) = ssh_control_dir() else {
        return ControlMasterState::Unavailable;
    };
    if !control_dir_is_non_empty(&dir) {
        return ControlMasterState::Absent;
    }
    let cp = format!("{}/%C", dir.display());
    let resolve_args = build_control_resolve_args(&cp, dest, port);
    let Ok(resolve_cap) = run_tokio_command_bounded(
        "ssh",
        &resolve_args,
        None,
        CONTROL_MASTER_RESOLVE_TIMEOUT,
        256 * 1024,
    )
    .await
    else {
        return ControlMasterState::Absent;
    };
    if !resolve_cap.status.success() {
        return ControlMasterState::Absent;
    }
    let stdout = String::from_utf8_lossy(&resolve_cap.stdout);
    let Some(socket_path) = parse_and_confine_control_socket_path(&stdout, &dir) else {
        return ControlMasterState::Absent;
    };
    let Ok(meta) = fs::symlink_metadata(&socket_path) else {
        return ControlMasterState::Absent;
    };
    if meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return ControlMasterState::Absent;
    }

    let check_args = build_control_check_args(&cp, dest, port);
    if run_tokio_command_bounded("ssh", &check_args, None, CONTROL_MASTER_CHECK_TIMEOUT, 4096)
        .await
        .is_ok_and(|cap| cap.status.success())
    {
        return ControlMasterState::Alive;
    }

    let exit_args = build_control_exit_args(&cp, dest, port);
    let _ = run_tokio_command_bounded(
        "ssh",
        &exit_args,
        None,
        CONTROL_MASTER_CLEANUP_EXIT_TIMEOUT,
        4096,
    )
    .await;
    safe_unlink_confined_socket(&socket_path, &dir);
    ControlMasterState::CleanedStale
}

/// Synchronous dead-socket preflight used before spawning SSH PTYs on blocking threads.
pub fn recover_stale_control_master_sync(dest: &str, port: Option<u16>) -> ControlMasterState {
    let Some(dir) = ssh_control_dir() else {
        return ControlMasterState::Unavailable;
    };
    if !control_dir_is_non_empty(&dir) {
        return ControlMasterState::Absent;
    }
    let cp = format!("{}/%C", dir.display());
    let resolve_args = build_control_resolve_args(&cp, dest, port);
    let Some((status, stdout_bytes)) =
        run_command_sync_bounded("ssh", &resolve_args, CONTROL_MASTER_RESOLVE_TIMEOUT, true)
    else {
        return ControlMasterState::Absent;
    };
    if !status.success() {
        return ControlMasterState::Absent;
    }
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let Some(socket_path) = parse_and_confine_control_socket_path(&stdout, &dir) else {
        return ControlMasterState::Absent;
    };
    let Ok(meta) = fs::symlink_metadata(&socket_path) else {
        return ControlMasterState::Absent;
    };
    if meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return ControlMasterState::Absent;
    }

    let check_args = build_control_check_args(&cp, dest, port);
    if run_command_sync_bounded("ssh", &check_args, CONTROL_MASTER_CHECK_TIMEOUT, false)
        .is_some_and(|(st, _)| st.success())
    {
        return ControlMasterState::Alive;
    }

    let exit_args = build_control_exit_args(&cp, dest, port);
    let _ = run_command_sync_bounded(
        "ssh",
        &exit_args,
        CONTROL_MASTER_CLEANUP_EXIT_TIMEOUT,
        false,
    );
    safe_unlink_confined_socket(&socket_path, &dir);
    ControlMasterState::CleanedStale
}

async fn run_remote_ssh_command(
    dest: &str,
    port: Option<u16>,
    remote_cmd: &str,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    max_stdout: usize,
) -> Result<String> {
    let _ = recover_stale_control_master(dest, port).await;
    let cp = ssh_control_path();
    let args = build_remote_ssh_command_args(dest, port, remote_cmd, cp.as_deref());

    let cap = run_tokio_command_bounded("ssh", &args, stdin_bytes, timeout, max_stdout)
        .await
        .with_context(|| format!("remote ssh command on '{dest}' failed"))?;
    let stdout = String::from_utf8_lossy(&cap.stdout).to_string();
    let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();
    if !cap.status.success() {
        bail!(
            "remote command on '{dest}' failed: {}",
            if stderr.is_empty() {
                format!("exit status {}", cap.status)
            } else {
                stderr
            }
        );
    }
    Ok(stdout)
}

async fn run_remote_bootstrap(dest: &str, port: Option<u16>) -> Result<BootstrapOutcome> {
    let _ = recover_stale_control_master(dest, port).await;
    let cp = ssh_control_path();
    let args = build_remote_bootstrap_args(dest, port, cp.as_deref());

    let cap = run_tokio_command_bounded(
        "ssh",
        &args,
        Some(REMOTE_BOOTSTRAP_SCRIPT.as_bytes()),
        REMOTE_BOOTSTRAP_TIMEOUT,
        DEFAULT_SSH_STDOUT_CAP,
    )
    .await
    .with_context(|| format!("Timed out or failed connecting to '{dest}' via SSH"))?;

    let stdout = String::from_utf8_lossy(&cap.stdout).to_string();
    let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();
    if !cap.status.success() && stdout.trim().is_empty() {
        bail!(
            "SSH connection to '{dest}' failed: {}",
            if stderr.is_empty() {
                format!("exit status {}", cap.status)
            } else {
                stderr
            }
        );
    }
    parse_bootstrap_output(&stdout).with_context(|| {
        if stderr.is_empty() {
            format!("remote bootstrap on '{dest}' failed")
        } else {
            format!("remote bootstrap on '{dest}' failed: {stderr}")
        }
    })
}

async fn close_ssh_control_master(dest: &str, port: Option<u16>) {
    let Some(cp) = ssh_control_path() else {
        return;
    };
    let args = build_control_exit_args(&cp, dest, port);
    let _ = run_tokio_command_bounded("ssh", &args, None, CONTROL_MASTER_EXIT_TIMEOUT, 4096).await;
}

fn close_ssh_control_master_sync(dest: &str, port: Option<u16>) {
    let Some(cp) = ssh_control_path() else {
        return;
    };
    let args = build_control_exit_args(&cp, dest, port);
    let _ = run_command_sync_bounded("ssh", &args, CONTROL_MASTER_CLEANUP_EXIT_TIMEOUT, false);
}

async fn spawn_and_verify_ssh_tunnel(
    client: &Client,
    dest: &str,
    ssh_port: Option<u16>,
    local_port: u16,
    remote_port: u16,
    token: Option<&str>,
) -> Result<TunnelChildGuard> {
    let _ = recover_stale_control_master(dest, ssh_port).await;
    let cp = ssh_control_path();
    let args = build_ssh_tunnel_args(dest, ssh_port, local_port, remote_port, cp.as_deref());
    let mut cmd = Command::new("ssh");
    cmd.args(&args);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());

    let child = cmd
        .spawn()
        .with_context(|| format!("failed to start SSH port-forward tunnel to '{dest}'"))?;
    let mut guard = TunnelChildGuard::new(child);

    let ping_url = format!("http://127.0.0.1:{local_port}/api/about");
    let deadline = Instant::now() + TUNNEL_READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(ch) = guard.child_mut() {
            if let Ok(Some(exit)) = ch.try_wait() {
                bail!("SSH tunnel to '{dest}' exited unexpectedly ({exit})");
            }
        }
        let mut req = client.get(&ping_url).timeout(TUNNEL_PING_TIMEOUT);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                return Ok(guard);
            }
            if resp.status() == StatusCode::UNAUTHORIZED {
                // Tunnel reached the daemon, but token was rejected; guard drops & kills child.
                bail!("Remote daemon on '{dest}' rejected auth token (HTTP 401)");
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    bail!("Timed out waiting for SSH tunnel to '{dest}' (127.0.0.1:{local_port} -> :{remote_port})")
}

async fn spawn_and_verify_tcp_port_forward(
    dest: &str,
    ssh_port: Option<u16>,
    local_port: u16,
    remote_port: u16,
) -> Result<TunnelChildGuard> {
    let _ = recover_stale_control_master(dest, ssh_port).await;
    let cp = ssh_control_path();
    let args = build_ssh_tunnel_args(dest, ssh_port, local_port, remote_port, cp.as_deref());
    let mut cmd = Command::new("ssh");
    cmd.args(&args);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());

    let child = cmd.spawn().with_context(|| {
        format!("failed to start SSH port forward to '{dest}' (remote port {remote_port})")
    })?;
    let mut guard = TunnelChildGuard::new(child);

    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Some(ch) = guard.child_mut() {
            if let Ok(Some(exit)) = ch.try_wait() {
                bail!("SSH port forward to '{dest}:{remote_port}' exited unexpectedly ({exit})");
            }
        }
        if let Ok(stream) = tokio::time::timeout(
            Duration::from_millis(250),
            tokio::net::TcpStream::connect(("127.0.0.1", local_port)),
        )
        .await
        {
            if stream.is_ok() {
                return Ok(guard);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    bail!(
        "Timed out waiting for SSH port forward to '{dest}' (127.0.0.1:{local_port} -> 127.0.0.1:{remote_port})"
    )
}

fn build_remote_prepare_uploads_command(project_path: &str) -> String {
    let trimmed = project_path.trim();
    let dir_expr = if trimmed.is_empty() || trimmed == "~" {
        "\"$HOME\"".to_string()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("\"$HOME/\"{}", shell_quote(rest))
    } else {
        shell_quote(trimmed)
    };
    let script = format!(
        "PROJ={dir_expr}; \
         if [ ! -d \"$PROJ\" ]; then PROJ=\"$HOME\"; fi; \
         PROJ=\"$(cd \"$PROJ\" && pwd -P)\"; \
         UP=\"$PROJ/{UPLOADS_DIR_NAME}\"; \
         mkdir -p \"$UP\"; \
         if [ -d \"$PROJ/.git\" ]; then \
           mkdir -p \"$PROJ/.git/info\"; \
           grep -qxF '{UPLOADS_DIR_NAME}/' \"$PROJ/.git/info/exclude\" 2>/dev/null || printf '%s\\n' '{UPLOADS_DIR_NAME}/' >> \"$PROJ/.git/info/exclude\"; \
         elif [ -f \"$PROJ/.git\" ]; then \
           GD=\"$(sed -n 's/^gitdir:[[:space:]]*//p' \"$PROJ/.git\" | head -n1)\"; \
           if [ -n \"$GD\" ]; then \
             case \"$GD\" in /*) ;; *) GD=\"$PROJ/$GD\" ;; esac; \
             if [ -f \"$GD/commondir\" ]; then \
               CD=\"$(cat \"$GD/commondir\")\"; \
               case \"$CD\" in /*) GD=\"$CD\" ;; *) GD=\"$GD/$CD\" ;; esac; \
             fi; \
             if [ -d \"$GD\" ]; then \
               mkdir -p \"$GD/info\"; \
               grep -qxF '{UPLOADS_DIR_NAME}/' \"$GD/info/exclude\" 2>/dev/null || printf '%s\\n' '{UPLOADS_DIR_NAME}/' >> \"$GD/info/exclude\"; \
             fi; \
           fi; \
         fi; \
         printf 'GATO_UPLOAD_DIR\\t%s\\n' \"$UP\""
    );
    wrap_posix_sh(&script)
}

fn parse_remote_upload_dir_output(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("GATO_UPLOAD_DIR\t") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

async fn scp_bytes_to_remote(
    dest: &str,
    ssh_port: Option<u16>,
    remote_dest_path: &str,
    bytes: &[u8],
) -> Result<()> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = std::env::temp_dir().join(format!("gato-scp-{}-{seq}.tmp", std::process::id()));
    let tmp_path_write = tmp_path.clone();
    let bytes_owned = bytes.to_vec();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path_write)?;
        f.write_all(&bytes_owned)?;
        Ok(())
    })
    .await
    .context("scp temp file task failed")??;

    struct RemoveOnDrop(PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = RemoveOnDrop(tmp_path.clone());

    let _ = recover_stale_control_master(dest, ssh_port).await;
    let cp = ssh_control_path();
    let args = build_scp_args(dest, ssh_port, &tmp_path, remote_dest_path, cp.as_deref());

    let cap = run_tokio_command_bounded("scp", &args, None, Duration::from_secs(60), 4096).await?;
    if !cap.status.success() {
        let stderr = String::from_utf8_lossy(&cap.stderr).trim().to_string();
        bail!(
            "scp failed: {}",
            if stderr.is_empty() {
                format!("exit {}", cap.status)
            } else {
                stderr
            }
        );
    }
    Ok(())
}

/// Map `uname -s` / `uname -m` (or Rust `std::env::consts::{OS, ARCH}`) to the
/// `jiaxux/gato` release platform asset identifier.
pub fn uname_sm_to_platform(uname_s: &str, uname_m: &str) -> Result<&'static str> {
    let os_norm = match uname_s.trim().to_ascii_lowercase().as_str() {
        "linux" => "linux",
        "darwin" | "macos" => "darwin",
        other => bail!("unsupported remote OS '{other}'"),
    };
    let arch_norm = match uname_m.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        other => bail!("unsupported remote architecture '{other}'"),
    };
    Ok(match (os_norm, arch_norm) {
        ("linux", "amd64") => "linux-amd64",
        ("linux", "arm64") => "linux-arm64",
        ("darwin", "amd64") => "darwin-amd64",
        ("darwin", "arm64") => "darwin-arm64",
        _ => unreachable!(),
    })
}

pub fn current_platform_string() -> Result<&'static str> {
    uname_sm_to_platform(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn release_tarball_url(version: &str, platform: &str) -> String {
    let base = std::env::var("AOE_UPDATE_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_BASE.to_string());
    let clean_ver = version.trim().trim_start_matches('v');
    format!("{base}/v{clean_ver}/gato-{platform}.tar.gz")
}

pub fn latest_release_tarball_url(platform: &str) -> String {
    if let Ok(raw_base) = std::env::var("AOE_UPDATE_BASE_URL") {
        let base = raw_base.trim().trim_end_matches('/');
        if !base.is_empty() {
            if let Some(prefix) = base.strip_suffix("/releases/download") {
                return format!("{prefix}/releases/latest/download/gato-{platform}.tar.gz");
            }
            return format!("{base}/gato-{platform}.tar.gz");
        }
    }
    format!("{DEFAULT_LATEST_RELEASE_BASE}/gato-{platform}.tar.gz")
}

/// Verify that a candidate binary's `--version` output identifies it as `gato`.
pub fn verify_gato_version_output(stdout: &str) -> Option<String> {
    let line = stdout.lines().next()?.trim();
    if line.starts_with("gato ") {
        Some(line.to_string())
    } else {
        None
    }
}

fn find_verified_local_gato_binary() -> Option<PathBuf> {
    let candidate = crate::env_path::resolve_binary("gato")?;
    let (status, stdout) = run_command_sync_bounded(
        &candidate.to_string_lossy(),
        &["--version".to_string()],
        Duration::from_secs(2),
        true,
    )?;
    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&stdout);
    verify_gato_version_output(&text)?;
    Some(candidate)
}

/// Shared single-line POSIX finalize + safe `gato serve` restart block executed
/// after staging candidate binary at `"$CAND"` inside `$HOME/.local/bin/.gato-stage.*`.
/// Verifies `--version` starts with `gato `, atomically swaps into
/// `$HOME/.local/bin/gato`, and restarts ONLY `gato serve` (NEVER `gato __muxd`).
const REMOTE_INSTALL_FINALIZE_SH: &str = r#"chmod 0755 "$CAND" || exit 1; VER="$("$CAND" --version 2>/dev/null | head -n1 | tr -d '\r' || true)"; case "$VER" in "gato "*) ;; *) printf 'GATO_INSTALL_ERR\tcandidate binary failed --version check (got: %s)\n' "$VER" >&2; exit 1 ;; esac; TARGET="$HOME/.local/bin/gato"; mv -f "$CAND" "$TARGET" || exit 1; RESTARTED=0; if command -v systemctl >/dev/null 2>&1 && systemctl --user is-active --quiet gato-serve.service 2>/dev/null; then if systemctl --user restart gato-serve.service >/dev/null 2>&1; then RESTARTED=1; fi; else XDG="${XDG_CONFIG_HOME:-$HOME/.config}"; for d in "${GATO_APP_DIR:-}" "$XDG/gato" "$HOME/.gato" "$XDG/armada" "$HOME/.armada" "$XDG/agent-of-empires" "$HOME/.agent-of-empires"; do [ -n "$d" ] || continue; if [ -f "$d/serve.pid" ]; then pid="$(tr -d '[:space:]' < "$d/serve.pid" 2>/dev/null || true)"; if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then if "$TARGET" serve --restart >/dev/null 2>&1 </dev/null; then RESTARTED=1; fi; break; fi; fi; done; fi; printf 'GATO_INSTALL_OK\t%s\t%s\t%s\n' "$TARGET" "$VER" "$RESTARTED""#;

pub fn build_remote_install_binary_command() -> String {
    let script = format!(
        "{REMOTE_PATH_EXPORT}; \
mkdir -p \"$HOME/.local/bin\" || exit 1; \
STAGE=\"$(mktemp -d \"$HOME/.local/bin/.gato-stage.XXXXXX\" 2>/dev/null || {{ d=\"$HOME/.local/bin/.gato-stage.$$\"; mkdir -p \"$d\" && printf '%s' \"$d\"; }})\" || exit 1; \
trap 'rm -rf \"$STAGE\"' EXIT HUP INT TERM; \
CAND=\"$STAGE/gato\"; \
(umask 077 && cat > \"$CAND\") || exit 1; \
{REMOTE_INSTALL_FINALIZE_SH}"
    );
    wrap_posix_sh(&script)
}

pub fn build_remote_install_release_command(url: &str, platform: &str) -> String {
    let q_url = shell_quote(url);
    let q_plat = shell_quote(platform);
    let script = format!(
        "{REMOTE_PATH_EXPORT}; \
mkdir -p \"$HOME/.local/bin\" || exit 1; \
STAGE=\"$(mktemp -d \"$HOME/.local/bin/.gato-stage.XXXXXX\" 2>/dev/null || {{ d=\"$HOME/.local/bin/.gato-stage.$$\"; mkdir -p \"$d\" && printf '%s' \"$d\"; }})\" || exit 1; \
trap 'rm -rf \"$STAGE\"' EXIT HUP INT TERM; \
TB=\"$STAGE/gato.tar.gz\"; \
if command -v curl >/dev/null 2>&1; then curl -fsSL -o \"$TB\" {q_url} || {{ printf 'GATO_INSTALL_DOWNLOAD_ERR\\tcurl download failed\\n' >&2; exit 22; }}; \
elif command -v wget >/dev/null 2>&1; then wget -qO \"$TB\" {q_url} || {{ printf 'GATO_INSTALL_DOWNLOAD_ERR\\twget download failed\\n' >&2; exit 22; }}; \
else printf 'GATO_INSTALL_DOWNLOAD_ERR\\tneither curl nor wget available on remote host\\n' >&2; exit 22; fi; \
tar xzf \"$TB\" -C \"$STAGE\" || {{ printf 'GATO_INSTALL_ERR\\ttar extraction failed\\n' >&2; exit 1; }}; \
PLAT={q_plat}; \
if [ -f \"$STAGE/gato\" ]; then CAND=\"$STAGE/gato\"; \
elif [ -f \"$STAGE/gato-$PLAT\" ]; then CAND=\"$STAGE/gato-$PLAT\"; \
else printf 'GATO_INSTALL_ERR\\textracted release tarball did not contain gato binary\\n' >&2; exit 1; fi; \
{REMOTE_INSTALL_FINALIZE_SH}"
    );
    wrap_posix_sh(&script)
}

pub fn build_remote_install_tarball_stdin_command(platform: &str) -> String {
    let q_plat = shell_quote(platform);
    let script = format!(
        "{REMOTE_PATH_EXPORT}; \
mkdir -p \"$HOME/.local/bin\" || exit 1; \
STAGE=\"$(mktemp -d \"$HOME/.local/bin/.gato-stage.XXXXXX\" 2>/dev/null || {{ d=\"$HOME/.local/bin/.gato-stage.$$\"; mkdir -p \"$d\" && printf '%s' \"$d\"; }})\" || exit 1; \
trap 'rm -rf \"$STAGE\"' EXIT HUP INT TERM; \
TB=\"$STAGE/gato.tar.gz\"; \
(umask 077 && cat > \"$TB\") || exit 1; \
tar xzf \"$TB\" -C \"$STAGE\" || {{ printf 'GATO_INSTALL_ERR\\ttar extraction failed\\n' >&2; exit 1; }}; \
PLAT={q_plat}; \
if [ -f \"$STAGE/gato\" ]; then CAND=\"$STAGE/gato\"; \
elif [ -f \"$STAGE/gato-$PLAT\" ]; then CAND=\"$STAGE/gato-$PLAT\"; \
else printf 'GATO_INSTALL_ERR\\textracted release tarball did not contain gato binary\\n' >&2; exit 1; fi; \
{REMOTE_INSTALL_FINALIZE_SH}"
    );
    wrap_posix_sh(&script)
}

fn parse_remote_uname_output(stdout: &str) -> Result<(String, String)> {
    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("GATO_UNAME\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 2 {
                return Ok((parts[0].trim().to_string(), parts[1].trim().to_string()));
            }
        }
    }
    bail!("Failed to determine remote OS/architecture via uname")
}

fn parse_remote_install_output(
    stdout: &str,
    host: &str,
    platform: &str,
    source: &str,
) -> Result<RemoteGatoInstallResult> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("GATO_INSTALL_ERR\t") {
            bail!("{}", rest.trim());
        }
        if let Some(rest) = trimmed.strip_prefix("GATO_INSTALL_DOWNLOAD_ERR\t") {
            bail!("{}", rest.trim());
        }
        if let Some(rest) = trimmed.strip_prefix("GATO_INSTALL_OK\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 3 {
                let remote_bin = parts[0].trim().to_string();
                let version = parts[1].trim().to_string();
                let serve_restarted = parts[2].trim() == "1";
                if !version.starts_with("gato ") {
                    bail!("Remote installer reported unexpected version '{version}'");
                }
                return Ok(RemoteGatoInstallResult {
                    host: host.to_string(),
                    remote_bin,
                    platform: platform.to_string(),
                    version,
                    source: source.to_string(),
                    serve_restarted,
                    status: None,
                });
            }
        }
    }
    bail!("Unexpected response from remote gato installer")
}

async fn download_release_tarball_bytes(url: &str) -> Result<Vec<u8>> {
    let client = Client::builder()
        .user_agent("gato")
        .timeout(REMOTE_INSTALL_TIMEOUT)
        .build()
        .context("failed to build HTTP client for release download")?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to download release tarball from '{url}'"))?;
    if !resp.status().is_success() {
        bail!(
            "failed to download release tarball from '{url}': HTTP {}",
            resp.status()
        );
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_REMOTE_INSTALL_BYTES as u64 {
            bail!(
                "release tarball exceeds {} MiB limit",
                MAX_REMOTE_INSTALL_BYTES / (1024 * 1024)
            );
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .with_context(|| format!("error reading release tarball from '{url}'"))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_REMOTE_INSTALL_BYTES {
            bail!(
                "release tarball exceeds {} MiB limit",
                MAX_REMOTE_INSTALL_BYTES / (1024 * 1024)
            );
        }
        buf.extend_from_slice(&chunk);
    }
    if buf.is_empty() {
        bail!("downloaded release tarball from '{url}' was empty");
    }
    Ok(buf)
}

/// Install or upgrade `gato` on a remote SSH host into `~/.local/bin/gato`.
///
/// - When `!from_release` and the remote OS/architecture matches the local host
///   with a verified local `gato` binary (`--version` starts with `"gato "`),
///   streams the local binary directly over SSH stdin.
/// - Otherwise downloads the matching `jiaxux/gato` release tarball directly on
///   the remote host via `curl`/`wget` (falling back to local download + SSH
///   stdin upload for firewalled remotes).
/// - Validates `--version` starts with `"gato "`, performs an atomic same-FS
///   `mv -f` into `~/.local/bin/gato`, and safely restarts ONLY `gato serve`
///   without touching `gato __muxd` or tmux panes.
pub async fn install_or_upgrade_remote_gato(
    raw_host: &str,
    from_release: bool,
) -> Result<RemoteGatoInstallResult> {
    let host = raw_host.trim();
    let (dest, ssh_port) = parse_ssh_destination(host)?;
    let _ = recover_stale_control_master(&dest, ssh_port).await;

    let uname_cmd = wrap_posix_sh(
        "printf 'GATO_UNAME\\t%s\\t%s\\n' \"$(uname -s 2>/dev/null || echo unknown)\" \"$(uname -m 2>/dev/null || echo unknown)\"",
    );
    let uname_out = run_remote_ssh_command(
        &dest,
        ssh_port,
        &uname_cmd,
        None,
        REMOTE_CLI_CMD_TIMEOUT,
        64 * 1024,
    )
    .await
    .with_context(|| format!("Failed to probe OS/architecture on '{host}'"))?;
    let (uname_s, uname_m) = parse_remote_uname_output(&uname_out)?;
    let remote_platform = uname_sm_to_platform(&uname_s, &uname_m)?;

    // Path A: Same-architecture local binary upload when available & not forced from release.
    if !from_release && current_platform_string().ok() == Some(remote_platform) {
        if let Some(local_bin) = tokio::task::spawn_blocking(find_verified_local_gato_binary)
            .await
            .ok()
            .flatten()
        {
            let bytes = tokio::fs::read(&local_bin).await.with_context(|| {
                format!(
                    "failed to read local gato binary at '{}'",
                    local_bin.display()
                )
            })?;
            if !bytes.is_empty() && bytes.len() <= MAX_REMOTE_INSTALL_BYTES {
                let install_cmd = build_remote_install_binary_command();
                let out = run_remote_ssh_command(
                    &dest,
                    ssh_port,
                    &install_cmd,
                    Some(&bytes),
                    REMOTE_INSTALL_TIMEOUT,
                    64 * 1024,
                )
                .await
                .with_context(|| format!("Failed to upload local gato binary to '{host}'"))?;
                return parse_remote_install_output(&out, host, remote_platform, "local_upload");
            }
        }
    }

    // Path B1: Direct remote download of `jiaxux/gato` release tarball.
    let url = latest_release_tarball_url(remote_platform);
    let remote_dl_cmd = build_remote_install_release_command(&url, remote_platform);
    match run_remote_ssh_command(
        &dest,
        ssh_port,
        &remote_dl_cmd,
        None,
        REMOTE_INSTALL_TIMEOUT,
        64 * 1024,
    )
    .await
    {
        Ok(out) => parse_remote_install_output(&out, host, remote_platform, "remote_release"),
        Err(remote_err) => {
            let err_str = remote_err.to_string();
            if matches!(
                classify_ssh_auth_failure(&err_str),
                SshAuthFailureKind::NeedsLogin | SshAuthFailureKind::HostKeyFailed
            ) {
                return Err(remote_err);
            }
            // Path B2: Firewalled remote fallback — download locally via reqwest and pipe over SSH stdin.
            tracing::warn!(
                host = %host,
                platform = remote_platform,
                error = %remote_err,
                "Remote release download failed; falling back to local download + SSH stdin upload"
            );
            let tarball_bytes = download_release_tarball_bytes(&url).await?;
            let stdin_cmd = build_remote_install_tarball_stdin_command(remote_platform);
            let out = run_remote_ssh_command(
                &dest,
                ssh_port,
                &stdin_cmd,
                Some(&tarball_bytes),
                REMOTE_INSTALL_TIMEOUT,
                64 * 1024,
            )
            .await
            .with_context(|| format!("Failed to install gato tarball on '{host}' via SSH"))?;
            parse_remote_install_output(&out, host, remote_platform, "local_release_upload")
        }
    }
}

enum DaemonFetchError {
    Unauthorized,
    Other(anyhow::Error),
}

async fn fetch_remote_daemon_sessions(
    client: &Client,
    host: &str,
    group_label: Option<&str>,
    ep: &DaemonEndpoint,
) -> std::result::Result<Vec<GatoSession>, DaemonFetchError> {
    let url = format!("{}/api/sessions?profile=all&state=all", ep.base_url);
    let mut req = client.get(&url).timeout(REMOTE_FETCH_TIMEOUT);
    if let Some(ref tok) = ep.token {
        req = req.bearer_auth(tok);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("failed to fetch sessions from remote '{host}'"))
        .map_err(DaemonFetchError::Other)?;
    if resp.status() == StatusCode::UNAUTHORIZED {
        return Err(DaemonFetchError::Unauthorized);
    }
    if !resp.status().is_success() {
        return Err(DaemonFetchError::Other(anyhow!(
            "remote '{host}' returned HTTP {}",
            resp.status()
        )));
    }
    let text = resp.text().await.unwrap_or_default();
    let envelope: SessionsEnvelope = serde_json::from_str(&text)
        .with_context(|| format!("invalid sessions JSON from '{host}'"))
        .map_err(DaemonFetchError::Other)?;
    Ok(envelope
        .sessions
        .into_iter()
        .map(|s| tag_remote_session_with_group(host, group_label, s))
        .collect())
}

pub fn remote_machines_path(app_dir: &Path) -> PathBuf {
    app_dir
        .join(DESKTOP_STATE_DIR)
        .join(REMOTE_MACHINES_FILENAME)
}

pub fn load_remote_machines_config(app_dir: &Path) -> Vec<RemoteMachineConfig> {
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
        .filter(|m| parse_ssh_destination(&m.host).is_ok())
        .collect()
}

pub fn save_remote_machines_config(app_dir: &Path, machines: &[RemoteMachineConfig]) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PtyPaneKind;
    use tempfile::TempDir;

    #[test]
    fn composite_remote_session_id_round_trips_including_ipv6_hosts() {
        let id = make_remote_session_id("gpu-box", "abc12345");
        assert_eq!(id, "remote::gpu-box::abc12345");
        assert_eq!(
            parse_remote_session_id(&id),
            Some(("gpu-box".to_string(), "abc12345".to_string()))
        );

        let ipv6 = make_remote_session_id("ubuntu@[::1]:2222", "deadbeef");
        assert_eq!(
            parse_remote_session_id(&ipv6),
            Some(("ubuntu@[::1]:2222".to_string(), "deadbeef".to_string()))
        );

        assert_eq!(parse_remote_session_id("plain-local-id"), None);
        assert_eq!(parse_remote_session_id("remote::missing-id::"), None);
        assert_eq!(parse_remote_session_id("remote::::abc"), None);
        // Reject path traversal, leading `-`, slashes, whitespace, and control chars.
        assert_eq!(parse_remote_session_id("remote::gpu-box::.."), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::."), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::../secret"), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::a/b"), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::a\\b"), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::-rf"), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::a b"), None);
        assert_eq!(parse_remote_session_id("remote::gpu-box::a\nb"), None);
        assert_eq!(parse_remote_session_id("remote::bad host::abc"), None);
    }

    #[test]
    fn rewrites_percent_encoded_and_raw_remote_api_paths() {
        let encoded = format!(
            "/api/sessions/{}/output?lines=200",
            percent_encode_segment("remote::gpu-box::sess-42")
        );
        assert_eq!(
            rewrite_remote_session_api_path(&encoded),
            Some((
                "gpu-box".to_string(),
                "/api/sessions/sess-42/output?lines=200".to_string()
            ))
        );

        assert_eq!(
            rewrite_remote_session_api_path("/api/sessions/remote::gpu-box::sess-42/send"),
            Some((
                "gpu-box".to_string(),
                "/api/sessions/sess-42/send".to_string()
            ))
        );

        assert_eq!(
            rewrite_remote_session_api_path("/api/sessions/local-123/send"),
            None
        );
        assert_eq!(rewrite_remote_session_api_path("/api/about"), None);
        // Block URL segment traversal out of `/api/sessions/`.
        assert_eq!(
            rewrite_remote_session_api_path("/api/sessions/remote::gpu-box::../output"),
            None
        );
        let enc_dotdot = format!(
            "/api/sessions/{}/output",
            percent_encode_segment("remote::gpu-box::..")
        );
        assert_eq!(rewrite_remote_session_api_path(&enc_dotdot), None);
    }

    #[test]
    fn parses_daemon_and_cli_bootstrap_outputs_and_errors() {
        let daemon_out = "welcome banner\nGATO_REMOTE_LINGER\tyes\nGATO_REMOTE_DAEMON\t41234\tsecret-tok\t/home/u/.local/bin/gato\tgpu01\n";
        assert_eq!(
            parse_bootstrap_output(daemon_out).unwrap(),
            BootstrapOutcome::Daemon {
                remote_port: 41234,
                token: Some("secret-tok".to_string()),
                remote_bin: "/home/u/.local/bin/gato".to_string(),
                remote_hostname: "gpu01".to_string(),
                linger_status: Some("yes".to_string()),
            }
        );

        let cli_out = "GATO_REMOTE_LINGER\tno\nGATO_REMOTE_CLI_ONLY\t/usr/local/bin/gato\tbox2\nGATO_REMOTE_LIST_BEGIN\n[{\"id\":\"s1\",\"title\":\"train\",\"path\":\"/repo\",\"tool\":\"claude\",\"profile\":\"main\",\"state\":\"live\",\"created_at\":\"2026-12-01T00:00:00Z\"}]\nGATO_REMOTE_LIST_END\n";
        let cli = parse_bootstrap_output(cli_out).unwrap();
        match cli {
            BootstrapOutcome::CliOnly {
                remote_bin,
                remote_hostname,
                sessions_json,
                linger_status,
            } => {
                assert_eq!(remote_bin, "/usr/local/bin/gato");
                assert_eq!(remote_hostname, "box2");
                assert_eq!(linger_status.as_deref(), Some("no"));
                let parsed = parse_cli_sessions_json("box2", None, &sessions_json);
                assert_eq!(parsed.len(), 1);
                assert_eq!(parsed[0].id, "remote::box2::s1");
                assert_eq!(parsed[0].ssh_host.as_deref(), Some("box2"));
                assert_eq!(parsed[0].remote_machine_host.as_deref(), Some("box2"));
                assert_eq!(parsed[0].remote_session_id.as_deref(), Some("s1"));
                assert_eq!(parsed[0].group_path, "box2");
                assert_eq!(parsed[0].status, "Idle");
            }
            _ => panic!("expected CliOnly"),
        }

        let missing_out =
            "GATO_REMOTE_LINGER\tenabled\nGATO_REMOTE_MISSING\tLinux\tx86_64\tgpu09\n";
        assert_eq!(
            parse_bootstrap_output(missing_out).unwrap(),
            BootstrapOutcome::Missing {
                uname_s: "Linux".to_string(),
                uname_m: "x86_64".to_string(),
                remote_hostname: "gpu09".to_string(),
                linger_status: Some("enabled".to_string()),
            }
        );

        let err_out = "GATO_REMOTE_ERR\tgato CLI not found on remote machine PATH\n";
        assert!(parse_bootstrap_output(err_out)
            .unwrap_err()
            .to_string()
            .contains("gato CLI not found"));
    }

    #[test]
    fn builds_safe_remote_pty_commands_for_agent_shell_and_lazygit() {
        let agent = build_remote_pty_command(
            PtyPaneKind::Agent,
            Some("/home/j/.local/bin/gato"),
            "sess-1",
            "/home/j/repo",
            Some("work"),
        );
        assert!(agent.starts_with("/bin/sh -c "));
        assert!(!agent.contains('\n'));
        assert!(agent.contains("/home/j/.local/bin/gato"));
        assert!(agent.contains("session attach"));
        assert!(agent.contains("session start"));
        assert!(agent.contains("sess-1"));

        let lg = build_remote_pty_command(
            PtyPaneKind::Lazygit,
            None,
            "sess-1",
            "/home/j/my repo",
            None,
        );
        assert!(lg.starts_with("/bin/sh -c "));
        assert!(lg.contains("/home/j/my repo"));
        assert!(lg.contains("exec lazygit"));

        let sh =
            build_remote_pty_command(PtyPaneKind::Terminal, None, "sess-1", "/home/j/repo", None);
        assert!(sh.starts_with("/bin/sh -c "));
        assert!(sh.contains("/home/j/repo"));
        assert!(sh.contains("${SHELL:-/bin/sh}"));
    }

    #[test]
    fn persists_and_loads_remote_machines_config_atomically() {
        let tmp = TempDir::new().unwrap();
        let configs = vec![
            RemoteMachineConfig {
                host: "gpu-box".to_string(),
                label: "GPU Box".to_string(),
                auto_connect: true,
                remote_bin: Some("/home/u/.local/bin/gato".to_string()),
                last_connected_at: Some("2026-12-06T12:00:00Z".to_string()),
                via: None,
            },
            RemoteMachineConfig {
                host: "ubuntu@10.0.0.8:2222".to_string(),
                label: "Cluster".to_string(),
                auto_connect: false,
                remote_bin: None,
                last_connected_at: None,
                via: Some("gcloud compute ssh gpu-box --".to_string()),
            },
        ];
        save_remote_machines_config(tmp.path(), &configs).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(tmp.path().join(DESKTOP_STATE_DIR))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(remote_machines_path(tmp.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
        let loaded = load_remote_machines_config(tmp.path());
        assert_eq!(loaded, configs);
    }

    #[test]
    fn ssh_destination_validation_blocks_option_injection() {
        assert!(parse_ssh_destination("-oProxyCommand=id").is_err());
        assert!(parse_ssh_destination("host with space").is_err());
        assert!(parse_ssh_destination("user@-bad").is_err());
        assert_eq!(
            parse_ssh_destination("ubuntu@gpu-box:2222").unwrap(),
            ("ubuntu@gpu-box".to_string(), Some(2222))
        );
    }

    #[test]
    fn derives_clean_automatic_machine_group_labels() {
        assert_eq!(
            default_machine_group_label("jixing@metagross.ifi.uzh.ch", None),
            "metagross"
        );
        assert_eq!(
            default_machine_group_label(
                "jixing@metagross.ifi.uzh.ch",
                Some("jixing@metagross.ifi.uzh.ch")
            ),
            "metagross"
        );
        assert_eq!(
            default_machine_group_label("jixing@metagross.ifi.uzh.ch", Some("UZH GPU")),
            "UZH GPU"
        );
        assert_eq!(default_machine_group_label("gpu-box", None), "gpu-box");
        assert_eq!(
            default_machine_group_label("ubuntu@10.0.0.42:2222", None),
            "10.0.0.42"
        );
        assert_eq!(
            default_machine_group_label("ubuntu@[::1]:2222", None),
            "::1"
        );
    }

    #[test]
    fn builds_safe_remote_cli_chat_capture_and_action_commands() {
        let send_cmd = build_remote_cli_send_command(
            Some("/home/j/.local/bin/gato"),
            "sess-9",
            Some("main"),
            true,
        );
        assert!(send_cmd.starts_with("/bin/sh -c "));
        assert!(send_cmd.contains("/home/j/.local/bin/gato"));
        assert!(send_cmd.contains(" -p "));
        assert!(send_cmd.contains("send"));
        assert!(send_cmd.contains("sess-9"));
        assert!(!send_cmd.contains("--no-revive"));

        let send_no_revive = build_remote_cli_send_command(None, "sess-9", None, false);
        assert!(send_no_revive.starts_with("/bin/sh -c "));
        assert!(send_no_revive.contains("--no-revive"));

        let cap = build_remote_cli_capture_command(None, "sess-9", Some("work"), 150, true);
        assert!(cap.starts_with("/bin/sh -c "));
        assert!(cap.contains("session capture"));
        assert!(cap.contains("-n 150 --json --strip-ansi"));

        let act = build_remote_cli_session_action_command(None, "sess-9", None, "start").unwrap();
        assert!(act.starts_with("/bin/sh -c "));
        assert!(act.contains("session start"));
        assert!(build_remote_cli_session_action_command(None, "sess-9", None, "stop").is_ok());

        // Action allowlist & session ID validation block injection.
        assert!(
            build_remote_cli_session_action_command(None, "sess-9", None, "start; rm -rf /")
                .is_err()
        );
        assert!(build_remote_cli_session_action_command(None, "sess-9", None, "delete").is_err());
        assert!(build_remote_cli_session_action_command(None, "-flag", None, "start").is_err());
        assert!(build_remote_cli_session_action_command(None, "..", None, "start").is_err());
    }

    #[test]
    fn formats_real_iso8601_utc_timestamps() {
        assert_eq!(format_unix_secs_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_iso8601(1_709_251_199),
            "2024-02-29T23:59:59Z"
        );
        assert_eq!(
            format_unix_secs_iso8601(1_796_558_400),
            "2026-12-06T12:00:00Z"
        );
        let now = now_iso8601();
        assert_eq!(now.len(), 20);
        assert!(now.ends_with('Z'));
        assert_eq!(&now[10..11], "T");
    }

    #[test]
    fn parses_sentinel_transcript_responses_ignoring_bashrc_noise() {
        let noisy_data = "Welcome to GPU Cluster!\nLoading module cuda/12.4...\nGATO_TR_DATA\tantigravity\trjsonl:abc:1:20\t/home/u/t.jsonl\t/home/u/brain\trunning\n{\"line\":1}\n{\"line\":2}\n";
        assert_eq!(
            parse_remote_transcript_response(noisy_data),
            Some(RemoteTranscriptResult::Data {
                format: "antigravity".to_string(),
                fingerprint: "rjsonl:abc:1:20".to_string(),
                transcript_path: "/home/u/t.jsonl".to_string(),
                artifact_dir: Some("/home/u/brain".to_string()),
                hook_status: Some("running".to_string()),
                raw_text: "{\"line\":1}\n{\"line\":2}\n".to_string(),
            })
        );

        let noisy_unchanged =
            "MOTD line\nGATO_TR_UNCHANGED\trjsonl:abc:1:20\t/home/u/t.jsonl\t\tidle\n";
        assert_eq!(
            parse_remote_transcript_response(noisy_unchanged),
            Some(RemoteTranscriptResult::Unchanged {
                fingerprint: "rjsonl:abc:1:20".to_string(),
                transcript_path: "/home/u/t.jsonl".to_string(),
                artifact_dir: None,
                hook_status: Some("idle".to_string()),
            })
        );

        let noisy_none = "banner\nGATO_TR_NONE\twaiting\n";
        assert_eq!(
            parse_remote_transcript_response(noisy_none),
            Some(RemoteTranscriptResult::None {
                hook_status: Some("waiting".to_string()),
            })
        );

        assert_eq!(
            parse_remote_transcript_response("just random output\n"),
            None
        );
    }

    #[test]
    fn bootstrap_script_searches_linux_xdg_dirs_and_never_uses_port_zero() {
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("$XDG/agent-of-empires"));
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("$XDG/armada"));
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("$XDG/gato"));
        assert!(!REMOTE_BOOTSTRAP_SCRIPT.contains("--port 0"));
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("extract_token_from_url"));
    }

    #[test]
    fn single_line_remote_transcript_probe_executes_cleanly_in_posix_and_tcsh() {
        let probe_cmd = build_remote_transcript_probe_command();
        assert!(!probe_cmd.contains('\n'));
        assert!(!probe_cmd.contains('$'));
        assert!(!probe_cmd.contains('!'));
        assert!(!probe_cmd.contains('\\'));

        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let agy_brain = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join("conv-abc-123");
        let logs = agy_brain.join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let sample_line = r#"{"type":"USER_INPUT","content":"hello remote"}"#;
        fs::write(logs.join("transcript.jsonl"), format!("{sample_line}\n")).unwrap();

        let sess_dir = home
            .join(".config")
            .join("agent-of-empires")
            .join("profiles")
            .join("default");
        fs::create_dir_all(&sess_dir).unwrap();
        fs::write(
            sess_dir.join("sessions.json"),
            r#"[{"id":"sess-rem-1","agent_session_id":"conv-abc-123"}]"#,
        )
        .unwrap();

        // Run the single-line base64 probe through `/bin/sh -c` (and `tcsh -c` if installed).
        let run_probe_via = |shell: &str, prev_fp: &str| -> RemoteTranscriptResult {
            let req = serde_json::json!({
                "remote_id": "sess-rem-1",
                "tool": "antigravity",
                "project_path": "/tmp/repo",
                "acp_session_id": "",
                "artifact_dir": "",
                "prev_fp_base": prev_fp,
                "max_bytes": 1024 * 1024,
            });
            let mut child = Command::new(shell)
                .arg("-c")
                .arg(&probe_cmd)
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env_remove("GATO_APP_DIR")
                .env_remove("ANTIGRAVITY_APP_DATA_DIR")
                .env_remove("ANTIGRAVITY_GEMINI_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("spawn {shell}: {e}"));
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&serde_json::to_vec(&req).unwrap())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "python probe via {shell} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            parse_remote_transcript_response(&stdout)
                .unwrap_or_else(|| panic!("unexpected probe output via {shell}: {stdout}"))
        };

        let first = run_probe_via("/bin/sh", "");
        let fp = match first {
            RemoteTranscriptResult::Data {
                format,
                fingerprint,
                artifact_dir,
                raw_text,
                ..
            } => {
                assert_eq!(format, "antigravity");
                assert!(fingerprint.starts_with("rjsonl:"));
                assert!(artifact_dir.unwrap_or_default().ends_with("conv-abc-123"));
                assert!(raw_text.contains("hello remote"));
                fingerprint
            }
            other => panic!("expected Data, got {other:?}"),
        };

        // Second call with matching fingerprint must short-circuit with zero body bytes!
        let second = run_probe_via("/bin/sh", &fp);
        match second {
            RemoteTranscriptResult::Unchanged { fingerprint, .. } => {
                assert_eq!(fingerprint, fp);
            }
            other => panic!("expected Unchanged, got {other:?}"),
        }

        // Verify non-POSIX `tcsh` executes the single-line base64 probe cleanly too.
        if Path::new("/bin/tcsh").exists() {
            let tcsh_res = run_probe_via("/bin/tcsh", &fp);
            assert!(matches!(tcsh_res, RemoteTranscriptResult::Unchanged { .. }));
        }
    }

    #[tokio::test]
    async fn manual_disconnect_prevents_auto_reconnect_and_fences_connect_gen() {
        let tmp = TempDir::new().unwrap();
        let cfg = RemoteMachineConfig {
            host: "gpu-box".to_string(),
            label: "GPU Box".to_string(),
            auto_connect: true,
            remote_bin: None,
            last_connected_at: None,
            via: None,
        };
        save_remote_machines_config(tmp.path(), &[cfg]).unwrap();
        let mgr = Arc::new(RemoteMachineManager::new(tmp.path().to_path_buf()));

        assert!(mgr.is_host_registered("gpu-box").await);
        assert!(!mgr.is_host_registered("unconfigured-host").await);
        assert!(!mgr.is_host_connected("gpu-box").await);
        assert!(!mgr.is_connected_cli_host("gpu-box").await);

        // Simulate connected CLI state and verify disconnect bumps `connect_gen`
        // and sets `manually_disconnected`, preventing auto-connect from undoing it.
        let gen_before = {
            let mut map = mgr.machines.write().await;
            let rt = map.get_mut("gpu-box").unwrap();
            rt.status = "connected".to_string();
            rt.mode = "cli".to_string();
            rt.connect_gen
        };
        assert!(mgr.is_host_connected("gpu-box").await);
        assert!(mgr.is_connected_cli_host("gpu-box").await);

        let st = mgr.disconnect_machine("gpu-box").await.unwrap();
        assert_eq!(st.status, "disconnected");
        assert!(!mgr.is_host_connected("gpu-box").await);
        assert!(!mgr.is_connected_cli_host("gpu-box").await);

        {
            let map = mgr.machines.read().await;
            let rt = map.get("gpu-box").unwrap();
            assert!(rt.manually_disconnected);
            assert_eq!(rt.connect_gen, gen_before + 1);
        }

        // Background auto-connect must skip manually disconnected machines.
        assert!(!mgr.auto_connect_enabled_machines().await);
        assert_eq!(mgr.list_statuses().await[0].status, "disconnected");

        // Removing clears registration and group_labels cache.
        mgr.remove_machine("gpu-box").await;
        assert!(!mgr.is_host_registered("gpu-box").await);
        assert!(mgr.group_labels.lock().unwrap().get("gpu-box").is_none());
    }

    #[tokio::test]
    async fn bounded_tokio_runner_kills_on_timeout_and_streams_large_stdin() {
        // 1. Timeout kills hanging child promptly without leaking.
        let started = Instant::now();
        let timeout_res = run_tokio_command_bounded(
            "/bin/sh",
            &["-c".into(), "sleep 30".into()],
            None,
            Duration::from_millis(120),
            4096,
        )
        .await;
        assert!(timeout_res.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));

        // 2. Large >64 KiB stdin never deadlocks and stdout cap strictly bounds memory.
        let big_stdin = vec![b'x'; 128 * 1024];
        let cap = run_tokio_command_bounded(
            "/bin/cat",
            &[],
            Some(&big_stdin),
            Duration::from_secs(5),
            16 * 1024,
        )
        .await
        .expect("cat with 128 KiB stdin");
        assert!(cap.status.success());
        assert_eq!(cap.stdout.len(), 16 * 1024);
    }

    #[tokio::test]
    async fn transcript_probe_guards_disconnected_hosts_and_singleflight_inflight() {
        let tmp = TempDir::new().unwrap();
        let cfg = RemoteMachineConfig {
            host: "gpu-box".to_string(),
            label: "GPU Box".to_string(),
            auto_connect: true,
            remote_bin: None,
            last_connected_at: None,
            via: None,
        };
        save_remote_machines_config(tmp.path(), &[cfg]).unwrap();
        let mgr = RemoteMachineManager::new(tmp.path().to_path_buf());

        // Disconnected and unregistered hosts never spawn SSH.
        assert!(mgr
            .fetch_remote_transcript(
                "gpu-box", "sess-1", "claude", "/repo", None, None, None, 65536
            )
            .await
            .is_none());
        assert!(mgr
            .fetch_remote_transcript(
                "unknown-host",
                "sess-1",
                "claude",
                "/repo",
                None,
                None,
                None,
                65536
            )
            .await
            .is_none());

        // When connected and a probe lock is already held, a subsequent poll with
        // `since_fp_base` short-circuits immediately as `InFlight` without spawning SSH.
        {
            let mut map = mgr.machines.write().await;
            let rt = map.get_mut("gpu-box").unwrap();
            rt.status = "connected".to_string();
            rt.mode = "cli".to_string();
        }
        let lock = mgr.get_or_create_transcript_lock("gpu-box", "sess-1");
        let _held = lock.lock_owned().await;
        let res = mgr
            .fetch_remote_transcript(
                "gpu-box",
                "sess-1",
                "claude",
                "/repo",
                None,
                None,
                Some("rjsonl:prev:1:10"),
                65536,
            )
            .await;
        assert_eq!(res, Some(RemoteTranscriptResult::InFlight));
    }

    #[cfg(unix)]
    #[test]
    fn control_path_uses_owner_verified_0700_dir_under_macos_sun_path_limit() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let cp = ssh_control_path().expect("unix control path");
        assert!(cp.ends_with("/%C"));
        // `%C` expands to 40 hex chars; total path must stay well under macOS 104B limit.
        let expanded_len = cp.len() - 2 + 40;
        assert!(expanded_len < 104, "expanded path too long: {expanded_len}");
        let dir = Path::new(&cp).parent().unwrap();
        let meta = fs::symlink_metadata(dir).unwrap();
        assert!(meta.file_type().is_dir());
        assert_eq!(meta.uid(), unsafe { libc::geteuid() });
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    }

    #[tokio::test]
    async fn forward_remote_port_rejects_invalid_inputs_and_reuses_live_tunnel() {
        let tmp = TempDir::new().unwrap();
        let mgr = RemoteMachineManager::new(tmp.path().to_path_buf());

        assert!(mgr.forward_remote_port("gpu-box", 0).await.is_err());
        assert!(mgr
            .forward_remote_port("-oProxyCommand=bad", 3000)
            .await
            .is_err());
        assert!(mgr.forward_remote_port("   ", 3000).await.is_err());

        // Seed a live dummy child process and verify reuse returns exact local_port & url.
        #[cfg(unix)]
        {
            let child = Command::new("/bin/sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sleep");
            {
                let mut pf = mgr.port_forwards.write().await;
                pf.insert(
                    ("gpu-box".to_string(), 5173),
                    PortForwardEntry {
                        local_port: 49152,
                        child: Some(child),
                    },
                );
            }
            let info = mgr
                .forward_remote_port("gpu-box", 5173)
                .await
                .expect("should reuse existing tunnel");
            assert_eq!(info.local_port, 49152);
            assert_eq!(info.url, "http://127.0.0.1:49152");

            // Teardown cleans up the dummy process cleanly.
            mgr.teardown_port_forwards_for_host("gpu-box").await;
            assert!(mgr.port_forwards.read().await.is_empty());
        }
    }

    #[test]
    fn parses_remote_upload_dir_sentinel_ignoring_motd() {
        let out = "Welcome to Ubuntu\nGATO_UPLOAD_DIR\t/home/dev/repo/.aoe-uploads\n";
        assert_eq!(
            parse_remote_upload_dir_output(out).as_deref(),
            Some("/home/dev/repo/.aoe-uploads")
        );
        assert!(parse_remote_upload_dir_output("no sentinel").is_none());
    }

    #[test]
    fn tilde_safe_remote_cd_never_single_quotes_leading_tilde() {
        assert_eq!(build_remote_cd_expr("~").as_deref(), Some("cd \"${HOME}\""));
        assert_eq!(
            build_remote_cd_expr("~/").as_deref(),
            Some("cd \"${HOME}\"")
        );
        assert_eq!(
            build_remote_cd_expr("~/Code/my repo").as_deref(),
            Some("cd \"${HOME}\"/'Code/my repo'")
        );
        assert_eq!(
            build_remote_cd_expr("~/foo'bar").as_deref(),
            Some("cd \"${HOME}\"/'foo'\"'\"'bar'")
        );
        assert_eq!(
            build_remote_cd_expr("/srv/app").as_deref(),
            Some("cd '/srv/app'")
        );
        assert!(build_remote_cd_expr("   ").is_none());
        assert!(build_remote_cd_expr("~/bad\nline").is_none());

        // Remote shell and lazygit commands use tilde-safe cd, COLORTERM, go/bin, and sentinels.
        let sh = build_remote_shell_command("~/Code/gato");
        assert!(sh.contains("cd \"${HOME}\"/'\"'\"'Code/gato'\"'\"'"));
        assert!(!sh.contains("'~/Code/gato'"));
        assert!(sh.contains("COLORTERM"));
        assert!(sh.contains("$HOME/go/bin"));

        let lg =
            build_remote_lazygit_command("~/Code/gato", Some("gui:\n  border: rounded"), false);
        assert!(lg.contains("GATO_LG_NOT_INSTALLED"));
        assert!(lg.contains("GATO_LG_NOT_GIT_REPO"));
        assert!(lg.contains("git rev-parse --show-toplevel"));
        assert!(lg.contains("/tmp/gato-lg-$(id -u)"));
        assert!(lg.contains("[ ! -L \"$lg_dir\" ]"));
        assert!(lg.contains("chmod 700 \"$lg_dir\""));
        assert!(lg.contains("lg_ok=1"));
        assert!(lg.contains("if [ \"$lg_ok\" = 1 ] && [ -s \"$lg_ov\" ]; then exec lazygit -ucf"));
        assert!(lg.contains("delta --dark --paging=never"));
        assert!(!lg.contains("'~/Code/gato'"));

        #[cfg(unix)]
        {
            let mut sh_check = Command::new("/bin/sh")
                .arg("-n")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn /bin/sh -n");
            sh_check
                .stdin
                .take()
                .unwrap()
                .write_all(lg.as_bytes())
                .unwrap();
            let syntax = sh_check.wait_with_output().unwrap();
            assert!(
                syntax.status.success(),
                "remote lazygit wrapper failed /bin/sh -n: {}",
                String::from_utf8_lossy(&syntax.stderr)
            );
        }
    }

    #[test]
    fn parses_remote_dir_json_and_posix_ls_fallback_and_remote_file_outputs() {
        let json_out = "MOTD banner\nGATO_DIR_JSON\n{\"dir\":\"src\",\"entries\":[{\"name\":\"app\",\"path\":\"src/app\",\"is_dir\":true,\"is_symlink\":false},{\"name\":\"main.rs\",\"path\":\"src/main.rs\",\"is_dir\":false,\"size\":42,\"modified_ms\":1700000000000,\"is_symlink\":false}],\"truncated\":false,\"is_remote\":true}\n";
        let parsed_json = parse_remote_dir_output(json_out, "src", false).unwrap();
        assert_eq!(parsed_json.dir, "src");
        assert!(parsed_json.is_remote);
        assert_eq!(parsed_json.entries.len(), 2);
        assert!(parsed_json.entries[0].is_dir);
        assert_eq!(parsed_json.entries[1].size, Some(42));

        let ls_out = "Banner\nGATO_DIR_LS\n.git/\n.env\nzebra.txt\nalpha/\nBeta/\na.rs\n";
        let parsed_ls = parse_remote_dir_output(ls_out, "pkg", false).unwrap();
        let names: Vec<&str> = parsed_ls.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Beta", "a.rs", "zebra.txt"]);
        assert!(parsed_ls.entries[0].is_dir);
        assert_eq!(parsed_ls.entries[0].path, "pkg/alpha");
        assert!(!parsed_ls.entries[2].is_dir);
        assert_eq!(parsed_ls.entries[2].path, "pkg/a.rs");

        let parsed_ls_hidden = parse_remote_dir_output(ls_out, "", true).unwrap();
        let hnames: Vec<&str> = parsed_ls_hidden
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert!(hnames.contains(&".git"));
        assert!(hnames.contains(&".env"));

        let file_json =
            "GATO_FILE_JSON\n{\"content\":\"hello\",\"is_binary\":false,\"truncated\":false}";
        let f1 = parse_remote_file_output(file_json).unwrap();
        assert_eq!(f1.content, "hello");
        assert!(!f1.is_binary);

        let b64_text = BASE64.encode(b"remote text\n");
        let f2 = parse_remote_file_output(&format!("GATO_FILE_B64\n{b64_text}\n")).unwrap();
        assert_eq!(f2.content, "remote text\n");
        assert!(!f2.is_binary);
        assert!(!f2.truncated);

        let b64_bin = BASE64.encode(b"\x00PNG\x01\x02");
        let f3 = parse_remote_file_output(&format!("GATO_FILE_B64\n{b64_bin}\n")).unwrap();
        assert!(f3.is_binary);
        assert!(f3.content.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn remote_list_dir_and_read_file_scripts_execute_cleanly_and_enforce_confinement() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("workspace");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(ws.join(".hidden"), "secret\n").unwrap();
        fs::write(outside.join("leak.txt"), "nope\n").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escape")).unwrap();

        let run_script = |script: &str, stdin_payload: &[u8]| -> std::process::Output {
            let mut child = Command::new("/bin/sh")
                .args(["-c", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn /bin/sh");
            if let Some(mut sin) = child.stdin.take() {
                sin.write_all(stdin_payload).unwrap();
            }
            child.wait_with_output().unwrap()
        };

        // 1. List root with python3/POSIX script
        let list_cmd = build_remote_list_dir_command(ws.to_str().unwrap(), "").unwrap();
        let payload = serde_json::to_vec(&serde_json::json!({
            "root": ws.to_str().unwrap(),
            "rel": "",
            "show_hidden": false,
            "max_entries": 1000,
        }))
        .unwrap();
        let out = run_script(&list_cmd, &payload);
        assert!(
            out.status.success(),
            "list script failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed = parse_remote_dir_output(&String::from_utf8_lossy(&out.stdout), "", false)
            .expect("parse live remote dir output");
        assert!(parsed.is_remote);
        assert!(parsed.entries.iter().any(|e| e.name == "src" && e.is_dir));
        assert!(!parsed.entries.iter().any(|e| e.name == ".hidden"));
        // Escaping symlink must NOT be flagged as a directory
        if let Some(esc) = parsed.entries.iter().find(|e| e.name == "escape") {
            assert!(!esc.is_dir);
        }

        // 2. Traversal via symlink escape MUST fail with non-zero exit
        let esc_cmd = build_remote_list_dir_command(ws.to_str().unwrap(), "escape").unwrap();
        let esc_payload = serde_json::to_vec(&serde_json::json!({
            "root": ws.to_str().unwrap(),
            "rel": "escape",
            "show_hidden": false,
            "max_entries": 1000,
        }))
        .unwrap();
        let esc_out = run_script(&esc_cmd, &esc_payload);
        assert!(
            !esc_out.status.success(),
            "symlink escape must be rejected by remote list script"
        );

        // 3. Read confined file succeeds; reading outside file via symlink fails
        let read_cmd = build_remote_read_file_command(ws.to_str().unwrap(), "src/lib.rs").unwrap();
        let read_payload = serde_json::to_vec(&serde_json::json!({
            "root": ws.to_str().unwrap(),
            "path": "src/lib.rs",
            "max_bytes": MAX_SESSION_FILE_BYTES,
        }))
        .unwrap();
        let read_out = run_script(&read_cmd, &read_payload);
        assert!(
            read_out.status.success(),
            "read script failed: stderr={}",
            String::from_utf8_lossy(&read_out.stderr)
        );
        let file_res =
            parse_remote_file_output(&String::from_utf8_lossy(&read_out.stdout)).unwrap();
        assert_eq!(file_res.content, "pub fn ok() {}\n");
        assert!(!file_res.is_binary);
        assert!(!file_res.truncated);

        let leak_cmd =
            build_remote_read_file_command(ws.to_str().unwrap(), "escape/leak.txt").unwrap();
        let leak_payload = serde_json::to_vec(&serde_json::json!({
            "root": ws.to_str().unwrap(),
            "path": "escape/leak.txt",
            "max_bytes": MAX_SESSION_FILE_BYTES,
        }))
        .unwrap();
        let leak_out = run_script(&leak_cmd, &leak_payload);
        assert!(
            !leak_out.status.success(),
            "symlink file escape must be rejected by remote read script"
        );
    }

    #[test]
    fn canonical_remote_path_export_and_bootstrap_cover_all_managers_and_sentinels() {
        assert!(!REMOTE_PATH_EXPORT.contains('\n'));
        for expected in [
            "$HOME/.local/bin",
            "$HOME/.cargo/bin",
            "$HOME/go/bin",
            "$HOME/.bun/bin",
            "$HOME/.volta/bin",
            "$HOME/.local/share/mise/shims",
            "$HOME/.mise/shims",
            "$HOME/.asdf/shims",
            "$HOME/.npm-global/bin",
            "$HOME/.fnm/aliases/default/bin",
            "$HOME/.local/share/fnm/aliases/default/bin",
            "$HOME/miniforge3/bin",
            "$HOME/mambaforge/bin",
            "$HOME/miniconda3/bin",
            "$HOME/anaconda3/bin",
            "$HOME/.conda/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/home/linuxbrew/.linuxbrew/sbin",
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            ".nvm/versions/node",
            "fnm/node-versions",
        ] {
            assert!(
                REMOTE_PATH_EXPORT.contains(expected),
                "REMOTE_PATH_EXPORT missing {expected}"
            );
        }

        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains(REMOTE_PATH_EXPORT));
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("GATO_REMOTE_LINGER"));
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("GATO_REMOTE_MISSING"));
        assert!(REMOTE_BOOTSTRAP_SCRIPT.contains("loginctl"));

        #[cfg(unix)]
        {
            let tmp = TempDir::new().unwrap();
            let home = tmp.path();
            fs::create_dir_all(home.join(".nvm/versions/node/v9.11.2/bin")).unwrap();
            fs::create_dir_all(home.join(".nvm/versions/node/v22.14.0/bin")).unwrap();
            fs::create_dir_all(
                home.join(".local/share/fnm/node-versions/v20.11.0/installation/bin"),
            )
            .unwrap();

            // Must pass strict POSIX `sh -eu` with no unbound variables or non-zero glob loops.
            let out = Command::new("/bin/sh")
                .args([
                    "-eu",
                    "-c",
                    &format!("{REMOTE_PATH_EXPORT}; printf '%s' \"$PATH\""),
                ])
                .env("HOME", home)
                .env("PATH", "/usr/bin:/bin")
                .output()
                .expect("run REMOTE_PATH_EXPORT under /bin/sh -eu");
            assert!(
                out.status.success(),
                "REMOTE_PATH_EXPORT failed under /bin/sh -eu: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let resolved_path = String::from_utf8_lossy(&out.stdout);
            assert!(resolved_path.contains("/home/linuxbrew/.linuxbrew/bin"));
            assert!(resolved_path.contains("/home/linuxbrew/.linuxbrew/sbin"));
            assert!(resolved_path.contains(".nvm/versions/node/v22.14.0/bin"));
            assert!(!resolved_path.contains(".nvm/versions/node/v9.11.2/bin"));
            assert!(resolved_path.contains("fnm/node-versions/v20.11.0/installation/bin"));

            // Bootstrap script itself must pass `/bin/sh -n`.
            let mut sh_check = Command::new("/bin/sh")
                .arg("-n")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn /bin/sh -n");
            sh_check
                .stdin
                .take()
                .unwrap()
                .write_all(REMOTE_BOOTSTRAP_SCRIPT.as_bytes())
                .unwrap();
            let boot_syntax = sh_check.wait_with_output().unwrap();
            assert!(
                boot_syntax.status.success(),
                "REMOTE_BOOTSTRAP_SCRIPT failed /bin/sh -n: {}",
                String::from_utf8_lossy(&boot_syntax.stderr)
            );
        }
    }

    #[test]
    fn unified_ssh_and_scp_arg_builders_enforce_control_master_and_keepalives() {
        let cp = Some("/tmp/gato-cm-1000/%C");
        let cmd_args = build_remote_ssh_command_args("gpu-box", Some(2222), "echo ok", cp);
        let boot_args = build_remote_bootstrap_args("gpu-box", Some(2222), cp);
        let tunnel_args = build_ssh_tunnel_args("gpu-box", Some(2222), 18000, 18080, cp);
        let scp_args = build_scp_args("gpu-box", Some(2222), Path::new("/tmp/a.bin"), "/tmp/b", cp);

        for (label, args) in [
            ("ssh_cmd", &cmd_args),
            ("bootstrap", &boot_args),
            ("tunnel", &tunnel_args),
            ("scp", &scp_args),
        ] {
            for required in [
                "BatchMode=yes",
                "ServerAliveInterval=10",
                "ServerAliveCountMax=3",
                "TCPKeepAlive=no",
                "ControlMaster=auto",
                "ControlPath=/tmp/gato-cm-1000/%C",
                "ControlPersist=600",
            ] {
                assert!(
                    args.iter().any(|a| a == required),
                    "{label} missing unified option {required}: {args:?}"
                );
            }
        }

        // Fallback when ControlPath is unavailable must cleanly disable ControlMaster.
        let fallback_boot = build_remote_bootstrap_args("gpu-box", None, None);
        assert!(fallback_boot.iter().any(|a| a == "ControlMaster=no"));
        assert!(fallback_boot.iter().any(|a| a == "ControlPath=none"));
        assert!(fallback_boot.iter().any(|a| a == "ServerAliveInterval=10"));
        assert!(fallback_boot.iter().any(|a| a == "ServerAliveCountMax=3"));
        assert!(fallback_boot.iter().any(|a| a == "TCPKeepAlive=no"));
    }

    #[test]
    fn control_socket_confinement_accepts_only_direct_children_under_control_dir() {
        let dir = Path::new("/tmp/gato-cm-1001");
        let valid_out = "host gpu-box\ncontrolpath /tmp/gato-cm-1001/45362766664c78e83c01bf947227cea549470e92\nport 22\n";
        assert_eq!(
            parse_and_confine_control_socket_path(valid_out, dir),
            Some(PathBuf::from(
                "/tmp/gato-cm-1001/45362766664c78e83c01bf947227cea549470e92"
            ))
        );

        // Reject traversal, foreign directories, none, unexpanded `%C`, nested subdirs.
        assert_eq!(
            parse_and_confine_control_socket_path("controlpath none\n", dir),
            None
        );
        assert_eq!(
            parse_and_confine_control_socket_path(
                "controlpath /tmp/gato-cm-1001/../etc/passwd\n",
                dir
            ),
            None
        );
        assert_eq!(
            parse_and_confine_control_socket_path("controlpath /tmp/gato-cm-1001/sub/sock\n", dir),
            None
        );
        assert_eq!(
            parse_and_confine_control_socket_path("controlpath /tmp/other-dir/abc\n", dir),
            None
        );
        assert_eq!(
            parse_and_confine_control_socket_path("controlpath /tmp/gato-cm-1001/%C\n", dir),
            None
        );
    }

    #[test]
    fn classifies_mfa_password_host_key_and_other_ssh_failures() {
        assert_eq!(
            classify_ssh_auth_failure("Permission denied (publickey,keyboard-interactive)."),
            SshAuthFailureKind::NeedsLogin
        );
        assert_eq!(
            classify_ssh_auth_failure(
                "Authenticated with partial success.\nPermission denied (keyboard-interactive)."
            ),
            SshAuthFailureKind::NeedsLogin
        );
        assert_eq!(
            classify_ssh_auth_failure("Permission denied (publickey,password)."),
            SshAuthFailureKind::NeedsLogin
        );
        assert_eq!(
            classify_ssh_auth_failure("Enter passphrase for key '/Users/dev/.ssh/id_ed25519':"),
            SshAuthFailureKind::NeedsLogin
        );
        assert_eq!(
            classify_ssh_auth_failure("Confirm user presence for key ED25519-SK"),
            SshAuthFailureKind::NeedsLogin
        );
        assert_eq!(
            classify_ssh_auth_failure("Received disconnect: Too many authentication failures"),
            SshAuthFailureKind::NeedsLogin
        );
        assert_eq!(
            classify_ssh_auth_failure("Host key verification failed."),
            SshAuthFailureKind::HostKeyFailed
        );
        assert_eq!(
            classify_ssh_auth_failure("REMOTE HOST IDENTIFICATION HAS CHANGED!"),
            SshAuthFailureKind::HostKeyFailed
        );
        assert_eq!(
            classify_ssh_auth_failure("ssh: connect to host 10.0.0.1 port 22: Connection refused"),
            SshAuthFailureKind::Other
        );
        assert_eq!(
            classify_ssh_auth_failure("Permission denied (publickey)."),
            SshAuthFailureKind::Other
        );
    }

    #[test]
    fn linger_warning_and_needs_login_slow_backoff_behave_correctly() {
        assert!(linger_warning_for_status(Some("no"), "gpu-box")
            .unwrap()
            .contains("loginctl enable-linger"));
        assert_eq!(linger_warning_for_status(Some("yes"), "gpu-box"), None);
        assert_eq!(linger_warning_for_status(Some("enabled"), "gpu-box"), None);
        assert_eq!(linger_warning_for_status(Some("na"), "gpu-box"), None);
        assert_eq!(linger_warning_for_status(Some("unknown"), "gpu-box"), None);
        assert_eq!(linger_warning_for_status(None, "gpu-box"), None);

        let mut rt = MachineRuntime::from_config(RemoteMachineConfig {
            host: "mfa-host".to_string(),
            label: "MFA".to_string(),
            auto_connect: true,
            remote_bin: None,
            last_connected_at: None,
            via: None,
        });
        rt.record_needs_login_backoff();
        assert_eq!(rt.reconnect_backoff_secs, 600);
        rt.record_needs_login_backoff();
        assert_eq!(rt.reconnect_backoff_secs, 1200);
        rt.record_needs_login_backoff();
        assert_eq!(rt.reconnect_backoff_secs, 1800);
        rt.record_needs_login_backoff();
        assert_eq!(rt.reconnect_backoff_secs, 1800);
    }

    #[tokio::test]
    async fn auto_connect_respects_needs_login_slow_backoff_when_no_control_master_exists() {
        let tmp = TempDir::new().unwrap();
        let cfg = RemoteMachineConfig {
            host: "127.0.0.1:1".to_string(),
            label: "MFA Box".to_string(),
            auto_connect: true,
            remote_bin: None,
            last_connected_at: None,
            via: None,
        };
        save_remote_machines_config(tmp.path(), &[cfg]).unwrap();
        let mgr = Arc::new(RemoteMachineManager::new(tmp.path().to_path_buf()));

        {
            let mut map = mgr.machines.write().await;
            let rt = map.get_mut("127.0.0.1:1").unwrap();
            rt.status = "needs_login".to_string();
            rt.needs_login = true;
            rt.mode = "none".to_string();
            rt.error = Some("Interactive SSH login required".to_string());
            rt.record_needs_login_backoff();
        }

        // With no live ControlMaster socket, background auto-connect must passively check
        // locally (zero network dials) and leave the machine untouched in `needs_login`.
        let changed = mgr.auto_connect_enabled_machines().await;
        assert!(!changed);
        let statuses = mgr.list_statuses().await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].status, "needs_login");
        assert!(statuses[0].needs_login);
    }

    #[test]
    fn remote_install_helpers_validate_platforms_versions_and_scripts() {
        assert_eq!(
            uname_sm_to_platform("Linux", "x86_64").unwrap(),
            "linux-amd64"
        );
        assert_eq!(
            uname_sm_to_platform("Linux", "aarch64").unwrap(),
            "linux-arm64"
        );
        assert_eq!(
            uname_sm_to_platform("Darwin", "x86_64").unwrap(),
            "darwin-amd64"
        );
        assert_eq!(
            uname_sm_to_platform("Darwin", "arm64").unwrap(),
            "darwin-arm64"
        );
        assert!(uname_sm_to_platform("FreeBSD", "x86_64").is_err());
        assert!(uname_sm_to_platform("Linux", "riscv64").is_err());

        assert_eq!(
            verify_gato_version_output("gato 0.5.1\n"),
            Some("gato 0.5.1".to_string())
        );
        assert_eq!(verify_gato_version_output("aoe 0.5.1\n"), None);
        assert_eq!(verify_gato_version_output(""), None);

        let parsed_ok = parse_remote_install_output(
            "MOTD\nGATO_INSTALL_OK\t/home/u/.local/bin/gato\tgato 0.5.2\t1\n",
            "gpu-box",
            "linux-amd64",
            "local_upload",
        )
        .unwrap();
        assert_eq!(parsed_ok.remote_bin, "/home/u/.local/bin/gato");
        assert_eq!(parsed_ok.version, "gato 0.5.2");
        assert!(parsed_ok.serve_restarted);
        assert_eq!(parsed_ok.source, "local_upload");

        assert!(parse_remote_install_output(
            "GATO_INSTALL_OK\t/home/u/.local/bin/gato\taoe 0.5.2\t0\n",
            "gpu-box",
            "linux-amd64",
            "local_upload",
        )
        .is_err());
        assert!(parse_remote_install_output(
            "GATO_INSTALL_ERR\tcandidate binary failed --version check\n",
            "gpu-box",
            "linux-amd64",
            "local_upload",
        )
        .is_err());

        let bin_cmd = build_remote_install_binary_command();
        let rel_cmd = build_remote_install_release_command(
            "https://github.com/jiaxux/gato/releases/latest/download/gato-linux-amd64.tar.gz",
            "linux-amd64",
        );
        let stdin_tb_cmd = build_remote_install_tarball_stdin_command("linux-amd64");

        for cmd in [&bin_cmd, &rel_cmd, &stdin_tb_cmd] {
            assert!(cmd.starts_with("/bin/sh -c "));
            assert!(!cmd.contains('\n'));
            assert!(cmd.contains("mv -f"));
            assert!(cmd.contains("serve --restart"));
            assert!(cmd.contains("gato-serve.service"));
            assert!(!cmd.contains("__muxd"));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            for cmd in [&bin_cmd, &rel_cmd, &stdin_tb_cmd] {
                let mut sh_check = Command::new("/bin/sh")
                    .arg("-n")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn /bin/sh -n");
                sh_check
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(cmd.as_bytes())
                    .unwrap();
                let syntax = sh_check.wait_with_output().unwrap();
                assert!(
                    syntax.status.success(),
                    "install script failed /bin/sh -n: {}",
                    String::from_utf8_lossy(&syntax.stderr)
                );
            }

            // Execute binary-stdin install end-to-end against a temp HOME:
            // 1. Non-gato binary must be rejected and NOT placed at ~/.local/bin/gato.
            let tmp = TempDir::new().unwrap();
            let bad_bin = b"#!/bin/sh\necho 'aoe 0.1.0'\n";
            let mut bad_child = Command::new("/bin/sh")
                .args(["-c", &bin_cmd])
                .env("HOME", tmp.path())
                .env("XDG_CONFIG_HOME", tmp.path().join(".config"))
                .env_remove("GATO_APP_DIR")
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .env_remove("XDG_RUNTIME_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            bad_child.stdin.take().unwrap().write_all(bad_bin).unwrap();
            let bad_out = bad_child.wait_with_output().unwrap();
            assert!(!bad_out.status.success());
            assert!(!tmp.path().join(".local/bin/gato").exists());

            // 2. Valid `gato ` binary must be installed atomically with 0755 perms.
            let good_bin = b"#!/bin/sh\necho 'gato 0.9.9'\n";
            let mut good_child = Command::new("/bin/sh")
                .args(["-c", &bin_cmd])
                .env("HOME", tmp.path())
                .env("XDG_CONFIG_HOME", tmp.path().join(".config"))
                .env_remove("GATO_APP_DIR")
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .env_remove("XDG_RUNTIME_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            good_child
                .stdin
                .take()
                .unwrap()
                .write_all(good_bin)
                .unwrap();
            let good_out = good_child.wait_with_output().unwrap();
            assert!(
                good_out.status.success(),
                "good binary install failed: stderr={}",
                String::from_utf8_lossy(&good_out.stderr)
            );
            let installed = tmp.path().join(".local/bin/gato");
            assert!(installed.is_file());
            assert_eq!(
                fs::metadata(&installed).unwrap().permissions().mode() & 0o777,
                0o755
            );
            let parsed = parse_remote_install_output(
                &String::from_utf8_lossy(&good_out.stdout),
                "gpu-box",
                "linux-amd64",
                "local_upload",
            )
            .unwrap();
            assert_eq!(parsed.version, "gato 0.9.9");
            assert!(!parsed.serve_restarted);
        }
    }
}
