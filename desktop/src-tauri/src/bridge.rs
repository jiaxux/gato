//! Async HTTP bridge to the local `gato serve` daemon + automatic loopback
//! daemon bootstrapping and token-rotation handling.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use reqwest::{Client, Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, RwLock};

use crate::config_reader;
use crate::env_path;
use crate::models::{
    AcpPromptImage, AgentInfo, BroadcastRecipientResult, CaffeinateStatus, ChatKind, ChatMessage,
    ChatMessagesResponse, ChatPeerSummary, ChatPeersResponse, CreateCheckpointResponse,
    CreateSessionPayload, DeleteSessionOptions, DeliveryOutcome, DiffFileContent,
    DiffFilesResponse, EnqueuePromptResponse, GatoConfigSnapshot, GatoSession, GitCommitResponse,
    GitConflictsResponse, GitCreatePrResponse, GitFailedCheckLogsResponse, GitMergePrResponse,
    GitPrChecksResponse, GitPushResponse, InstructChatPayload, InstructChatResponse,
    NotificationSoundsResponse, OkResponse, PasteImageResponse, ProfileInfo, PromptQueueItem,
    PromptQueueResponse, RestoreCheckpointResponse, SendChatPayload, SendChatResponse,
    SessionDirResponse, SessionFileContentResponse, SessionFilesResponse, SessionOutputResponse,
    SessionUsageResponse, SessionsEnvelope, StagedFileResult, WorkspaceCheckpointsResponse,
    WorkspaceRepoSummary,
};
use crate::mux_native::PaneStatusMeta;
use crate::pty_pool::{CONTAINER_TERMINAL_PREFIX, SESSION_PREFIX, TERMINAL_PREFIX, TOOL_PREFIX};
use crate::remote_machines::{
    format_unix_secs_iso8601, parse_remote_session_id, rewrite_remote_session_api_path,
    ssh_list_remote_dir, ssh_read_remote_file, tag_remote_session_with_group, RemoteMachineManager,
    RemoteTranscriptResult,
};
use crate::uploads;
use crate::workspace_ops::{self, DesktopCaffeinate};

const DEFAULT_DAEMON_PORT: u16 = 8080;
const LOOPBACK_PING_TIMEOUT: Duration = Duration::from_millis(450);
const DAEMON_SPAWN_COOLDOWN: Duration = Duration::from_secs(15);
const DAEMON_READY_TIMEOUT: Duration = Duration::from_millis(3500);
const DAEMON_NONZERO_GRACE_TIMEOUT: Duration = Duration::from_millis(500);
const DAEMON_POLL_INTERVAL: Duration = Duration::from_millis(40);
const DEFAULT_CHAT_MESSAGE_LIMIT: usize = 50;
const MAX_CHAT_MESSAGE_LIMIT: usize = 500;
const CHAT_TAIL_SEQ_SCAN_BYTES: u64 = 8 * 1024;
const CHAT_CLI_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct DaemonEndpoint {
    pub base_url: String,
    pub token: Option<String>,
}

pub struct GatoBridge {
    app_dir: PathBuf,
    client: Client,
    endpoint: RwLock<Option<DaemonEndpoint>>,
    daemon_start_lock: AsyncMutex<()>,
    last_spawn_failure: RwLock<Option<(Instant, String)>>,
    remote_machines: Option<Arc<RemoteMachineManager>>,
    local_prompt_queues: RwLock<HashMap<String, Vec<PromptQueueItem>>>,
    queue_seq: AtomicU64,
}

impl GatoBridge {
    pub fn new(app_dir: PathBuf) -> Self {
        Self::new_inner(app_dir, None)
    }

    pub fn with_remote_machines(
        app_dir: PathBuf,
        remote_machines: Arc<RemoteMachineManager>,
    ) -> Self {
        Self::new_inner(app_dir, Some(remote_machines))
    }

    fn new_inner(app_dir: PathBuf, remote_machines: Option<Arc<RemoteMachineManager>>) -> Self {
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(3))
            .build()
            .expect("reqwest client build");

        Self {
            app_dir,
            client,
            endpoint: RwLock::new(None),
            daemon_start_lock: AsyncMutex::new(()),
            last_spawn_failure: RwLock::new(None),
            remote_machines,
            local_prompt_queues: RwLock::new(HashMap::new()),
            queue_seq: AtomicU64::new(1),
        }
    }

    fn maybe_tag_remote_session(&self, requested_id: &str, session: GatoSession) -> GatoSession {
        if let Some((host, _)) = parse_remote_session_id(requested_id) {
            let group_label = self
                .remote_machines
                .as_ref()
                .map(|m| m.group_label_for_host(&host));
            tag_remote_session_with_group(&host, group_label.as_deref(), session)
        } else {
            session
        }
    }

    fn remote_cached_profile(&self, composite_id: &str) -> Option<String> {
        self.remote_machines
            .as_ref()
            .and_then(|m| m.lookup_cached_session(composite_id))
            .map(|s| s.profile)
            .filter(|p| !p.trim().is_empty())
    }

    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }

    /// Locate the installed `gato` binary (`$GATO_BIN`, `~/.local/bin/gato`,
    /// `/opt/homebrew/bin/gato`, `/usr/local/bin/gato`, or `$PATH`).
    pub fn find_gato_binary() -> Option<PathBuf> {
        if let Ok(explicit) = std::env::var("GATO_BIN") {
            let p = PathBuf::from(explicit.trim());
            if env_path::is_executable_file(&p) {
                return Some(p);
            }
        }
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local/bin/gato"));
            candidates.push(home.join(".cargo/bin/gato"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/gato"));
        candidates.push(PathBuf::from("/usr/local/bin/gato"));
        candidates.push(PathBuf::from("/usr/bin/gato"));

        if let Some(found) = candidates
            .into_iter()
            .find(|p| env_path::is_executable_file(p))
        {
            return Some(found);
        }

        env_path::resolve_binary("gato")
    }

    /// Read `<app_dir>/serve.url` + `<app_dir>/serve.pid` + `<app_dir>/serve.token`.
    /// Always prefers the `localhost\thttp://127.0.0.1:...` alternate line so
    /// desktop requests stay on loopback (zero tunnel RTT + passphrase bypass).
    pub fn discover_running_daemon(app_dir: &Path) -> Option<DaemonEndpoint> {
        // Verify PID is alive first if `serve.pid` exists.
        if let Ok(pid_raw) = fs::read_to_string(app_dir.join("serve.pid")) {
            let pid_trimmed = pid_raw.trim();
            if let Ok(pid) = pid_trimmed.parse::<i32>() {
                if !is_pid_alive(pid) {
                    return None;
                }
            }
        } else {
            return None;
        }

        let serve_url_raw = fs::read_to_string(app_dir.join("serve.url")).ok()?;
        let (base_url, url_token) = parse_serve_url_file(&serve_url_raw)?;
        let token = read_serve_token(app_dir).or(url_token);

        Some(DaemonEndpoint { base_url, token })
    }

    async fn discover_running_daemon_async(&self) -> Option<DaemonEndpoint> {
        let dir = self.app_dir.clone();
        tokio::task::spawn_blocking(move || Self::discover_running_daemon(&dir))
            .await
            .ok()
            .flatten()
    }

    async fn read_serve_token_async(&self) -> Option<String> {
        let dir = self.app_dir.clone();
        tokio::task::spawn_blocking(move || read_serve_token(&dir))
            .await
            .ok()
            .flatten()
    }

    /// Return the active daemon endpoint, discovering an existing daemon (from
    /// `serve.pid`/`serve.url` or an already-listening loopback `127.0.0.1:8080`
    /// Gato daemon when PID/URL files are missing) or auto-starting a loopback-only
    /// `gato serve --daemon --host 127.0.0.1 [--port <free>]`.
    /// Serialized by a singleflight lock with failure cooldown so concurrent boot
    /// requests never race-spawn multiple daemons or hang in repeated retry loops.
    pub async fn ensure_daemon(&self) -> Result<DaemonEndpoint> {
        if let Some(existing) = self.endpoint.read().await.clone() {
            if self.ping_endpoint(&existing).await {
                return Ok(existing);
            }
        }

        let _singleflight = self.daemon_start_lock.lock().await;

        // Re-check cache after acquiring singleflight lock.
        if let Some(existing) = self.endpoint.read().await.clone() {
            if self.ping_endpoint(&existing).await {
                return Ok(existing);
            }
        }

        // 1. Try discovering a running daemon from `serve.pid` + `serve.url` first.
        if let Some(discovered) = self.discover_running_daemon_async().await {
            if self.ping_endpoint(&discovered).await {
                *self.endpoint.write().await = Some(discovered.clone());
                *self.last_spawn_failure.write().await = None;
                return Ok(discovered);
            }
        }

        // 2. Fallback loopback adoption: if a live `gato serve` daemon is already
        //    listening on `127.0.0.1:8080` while `serve.pid`/`serve.url` are absent
        //    (e.g. cleaned up by an earlier foreground exit), verify `/api/about`
        //    identity and adopt it in ~5ms instead of spawning a doomed port-8080
        //    daemon that dies with EADDRINUSE and waits for a multi-second timeout!
        let disk_token = self.read_serve_token_async().await;
        let loopback_default = DaemonEndpoint {
            base_url: format!("http://127.0.0.1:{DEFAULT_DAEMON_PORT}"),
            token: disk_token.clone(),
        };
        if self.probe_verified_gato_about(&loopback_default).await {
            tracing::info!(
                url = %loopback_default.base_url,
                "Adopted live loopback `gato serve` daemon (serve.pid/serve.url absent)"
            );
            *self.endpoint.write().await = Some(loopback_default.clone());
            *self.last_spawn_failure.write().await = None;
            return Ok(loopback_default);
        }

        // 3. Respect short spawn cooldown after a recent failure so background polls
        //    never pile up serialized spawn timeouts.
        if let Some((failed_at, ref msg)) = *self.last_spawn_failure.read().await {
            if failed_at.elapsed() < DAEMON_SPAWN_COOLDOWN {
                bail!("{msg}");
            }
        }

        // 4. Auto-spawn loopback daemon using installed `gato`.
        let bin = match tokio::task::spawn_blocking(Self::find_gato_binary)
            .await
            .ok()
            .flatten()
        {
            Some(b) => b,
            None => {
                let msg = "Could not find `gato` binary in ~/.local/bin, Homebrew, or PATH. \
                     Install Gato CLI or set GATO_BIN to connect Gato Desktop."
                    .to_string();
                *self.last_spawn_failure.write().await = Some((Instant::now(), msg.clone()));
                bail!("{msg}");
            }
        };

        // If port 8080 is occupied by a non-Gato process, pick a free loopback port
        // instead of crashing with `Address already in use`.
        let fallback_port = tokio::task::spawn_blocking(pick_fallback_port_if_default_busy)
            .await
            .ok()
            .flatten();
        let target_port = fallback_port.unwrap_or(DEFAULT_DAEMON_PORT);

        tracing::info!(
            bin = %bin.display(),
            port = target_port,
            "Auto-starting local `gato serve --daemon`"
        );
        let spawn_bin = bin.clone();
        let spawn_result = match tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(&spawn_bin);
            cmd.args(["serve", "--daemon", "--host", "127.0.0.1"]);
            if let Some(port) = fallback_port {
                cmd.args(["--port", &port.to_string()]);
            }
            cmd.env("PATH", env_path::enriched_path_os())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
        })
        .await
        {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                let msg = format!("failed to invoke `{}`: {err}", bin.display());
                *self.last_spawn_failure.write().await = Some((Instant::now(), msg.clone()));
                bail!("{msg}");
            }
            Err(err) => {
                let msg = format!("failed to join daemon spawn task: {err}");
                *self.last_spawn_failure.write().await = Some((Instant::now(), msg.clone()));
                bail!("{msg}");
            }
        };

        let spawn_stderr = if !spawn_result.status.success() {
            let stderr = String::from_utf8_lossy(&spawn_result.stderr)
                .trim()
                .to_string();
            tracing::warn!(
                stderr = %stderr,
                port = target_port,
                "gato serve --daemon exited non-zero; checking if daemon is already listening"
            );
            Some(stderr)
        } else {
            None
        };

        let ready_timeout = if spawn_stderr.is_some() {
            DAEMON_NONZERO_GRACE_TIMEOUT
        } else {
            DAEMON_READY_TIMEOUT
        };
        let deadline = Instant::now() + ready_timeout;
        while Instant::now() < deadline {
            if let Some(ep) = self.discover_running_daemon_async().await {
                if self.ping_endpoint(&ep).await {
                    *self.endpoint.write().await = Some(ep.clone());
                    *self.last_spawn_failure.write().await = None;
                    return Ok(ep);
                }
            }
            let fresh_tok = self
                .read_serve_token_async()
                .await
                .or_else(|| disk_token.clone());
            let direct_ep = DaemonEndpoint {
                base_url: format!("http://127.0.0.1:{target_port}"),
                token: fresh_tok,
            };
            if self.probe_verified_gato_about(&direct_ep).await {
                *self.endpoint.write().await = Some(direct_ep.clone());
                *self.last_spawn_failure.write().await = None;
                return Ok(direct_ep);
            }
            tokio::time::sleep(DAEMON_POLL_INTERVAL).await;
        }

        let msg = match spawn_stderr.filter(|s| !s.is_empty()) {
            Some(stderr) => format!(
                "Local `gato serve` daemon failed to start on port {target_port}: {stderr}"
            ),
            None => format!(
                "Timed out waiting for local `gato serve` daemon at {}. Run `gato serve --status` to inspect.",
                self.app_dir.display()
            ),
        };
        *self.last_spawn_failure.write().await = Some((Instant::now(), msg.clone()));
        bail!("{msg}")
    }

    pub async fn cached_daemon_url(&self) -> Option<String> {
        self.endpoint
            .read()
            .await
            .as_ref()
            .map(|e| e.base_url.clone())
    }

    async fn ping_endpoint(&self, ep: &DaemonEndpoint) -> bool {
        let url = format!("{}/api/about", ep.base_url);
        let mut req = self.client.get(&url).timeout(LOOPBACK_PING_TIMEOUT);
        if let Some(ref tok) = ep.token {
            req = req.bearer_auth(tok);
        }
        match req.send().await {
            Ok(resp) => resp.status().is_success() || resp.status() == StatusCode::UNAUTHORIZED,
            Err(_) => false,
        }
    }

    /// Strictly verify that `ep` is a real `gato serve` daemon (not a random local
    /// HTTP server on port 8080) by checking HTTP 200 + Gato `/api/about` JSON shape.
    async fn probe_verified_gato_about(&self, ep: &DaemonEndpoint) -> bool {
        let url = format!("{}/api/about", ep.base_url);
        let mut req = self.client.get(&url).timeout(LOOPBACK_PING_TIMEOUT);
        if let Some(ref tok) = ep.token {
            req = req.bearer_auth(tok);
        }
        let Ok(resp) = req.send().await else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        let Ok(text) = resp.text().await else {
            return false;
        };
        is_gato_about_json(&text)
    }

    async fn send_request<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Response> {
        // Transparently route remote-synced session calls (`/api/sessions/remote::<host>::<id>/...`)
        // through the connected remote machine's SSH-tunneled `gato serve` daemon!
        if let Some((host, remote_path)) = rewrite_remote_session_api_path(path) {
            let mgr = self
                .remote_machines
                .as_ref()
                .ok_or_else(|| anyhow!("Remote machine manager unavailable for host '{host}'"))?;
            let ep = mgr.get_endpoint_for_host(&host).await.ok_or_else(|| {
                anyhow!(
                    "Remote machine '{host}' is not connected via daemon tunnel; reconnect in Remote Machines"
                )
            })?;
            let url = format!("{}{}", ep.base_url, remote_path);
            let mut req = self.client.request(method.clone(), &url);
            if let Some(ref tok) = ep.token {
                req = req.bearer_auth(tok);
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            return req.send().await.with_context(|| {
                format!("Remote HTTP request to '{host}' failed: {method} {remote_path}")
            });
        }

        // Fast path: reuse cached daemon endpoint directly with ZERO extra
        // `GET /api/about` round-trip. Transport errors clear cache and reconnect below.
        let ep = match self.endpoint.read().await.clone() {
            Some(cached) => cached,
            None => self.ensure_daemon().await?,
        };
        let url = format!("{}{}", ep.base_url, path);

        let build_req = |token: Option<&str>| {
            let mut req = self.client.request(method.clone(), &url);
            if let Some(tok) = token {
                req = req.bearer_auth(tok);
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            req
        };

        let first = build_req(ep.token.as_deref()).send().await;
        let resp = match first {
            Ok(r) if r.status() == StatusCode::UNAUTHORIZED => {
                // Re-read rotated `serve.token` from disk (off Tokio worker) and retry once.
                let fresh_token = self.read_serve_token_async().await;
                if let Some(ref tok) = fresh_token {
                    if let Some(ref mut cached) = *self.endpoint.write().await {
                        cached.token = Some(tok.clone());
                    }
                    build_req(Some(tok.as_str()))
                        .send()
                        .await
                        .with_context(|| format!("HTTP retry failed: {method} {path}"))?
                } else {
                    r
                }
            }
            Ok(r) => r,
            Err(e) if should_reconnect_and_retry(&method, &e) => {
                // Daemon may have restarted on a new port/token; clear cache and retry once.
                // Never blindly retry non-idempotent mutations (POST/PATCH/DELETE) after a
                // timeout where the daemon may already have executed the request!
                *self.endpoint.write().await = None;
                let refreshed = self.ensure_daemon().await?;
                let retry_url = format!("{}{}", refreshed.base_url, path);
                let mut req = self.client.request(method.clone(), &retry_url);
                if let Some(ref tok) = refreshed.token {
                    req = req.bearer_auth(tok);
                }
                if let Some(b) = body {
                    req = req.json(b);
                }
                req.send()
                    .await
                    .with_context(|| format!("HTTP reconnect retry failed: {method} {path}"))?
            }
            Err(e) => {
                return Err(e).with_context(|| format!("HTTP request failed: {method} {path}"));
            }
        };

        Ok(resp)
    }

    async fn request_json<T: DeserializeOwned, B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T> {
        self.request_json_checked(method.clone(), path, body)
            .await
            .map_err(|err| err.into_anyhow(&method, path))
    }

    async fn request_json_checked<T: DeserializeOwned, B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> std::result::Result<T, BridgeHttpError> {
        let resp = self
            .send_request(method.clone(), path, body)
            .await
            .map_err(BridgeHttpError::Transport)?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let (error_code, message) = extract_error_code_and_message(&text);
            return Err(BridgeHttpError::Api {
                status,
                error_code,
                message: message.unwrap_or(text),
            });
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse JSON from {method} {path}"))
            .map_err(BridgeHttpError::Transport)
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request_json::<T, ()>(Method::GET, path, None).await
    }

    async fn post_empty_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request_json::<T, ()>(Method::POST, path, None).await
    }

    // ========================================================================
    // Session Operations
    // ========================================================================

    /// Fetch sessions from ONLY the local `gato serve` daemon (zero remote SSH/tunnel fan-out).
    pub async fn list_local_sessions(&self, state: Option<&str>) -> Result<SessionsEnvelope> {
        let normalized_state = state.map(str::trim).filter(|s| !s.is_empty());
        let path = match normalized_state {
            Some(st) => format!("/api/sessions?state={}", url_encode(st)),
            None => "/api/sessions?state=all".to_string(),
        };
        self.get_json(&path).await
    }

    pub async fn list_sessions(&self, state: Option<&str>) -> Result<SessionsEnvelope> {
        let normalized_state = state.map(str::trim).filter(|s| !s.is_empty());
        let mut env: SessionsEnvelope = self.list_local_sessions(normalized_state).await?;
        if let Some(ref mgr) = self.remote_machines {
            let remote_sessions = mgr.fetch_all_connected_sessions().await;
            for sess in remote_sessions {
                let keep = match normalized_state {
                    Some("live") => sess.trashed_at.is_none() && sess.archived_at.is_none(),
                    Some("trashed") => sess.trashed_at.is_some(),
                    _ => true,
                };
                if keep && !env.sessions.iter().any(|s| s.id == sess.id) {
                    env.sessions.push(sess);
                }
            }
        }
        Ok(env)
    }

    pub async fn create_session(&self, payload: &CreateSessionPayload) -> Result<GatoSession> {
        // If the user targets a connected remote machine, create a native `gato`
        // session directly on that remote machine so it appears seamlessly in
        // both remote TUI and local Desktop GUI!
        if let (Some(ref mgr), Some(host)) = (
            &self.remote_machines,
            payload
                .ssh_host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            if let Some(ep) = mgr.get_endpoint_for_host(host).await {
                let mut remote_payload = payload.clone();
                remote_payload.ssh_host = None;
                remote_payload.ssh_remote_tmux = false;
                let url = format!("{}/api/sessions", ep.base_url);
                let mut req = self.client.post(&url).json(&remote_payload);
                if let Some(ref tok) = ep.token {
                    req = req.bearer_auth(tok);
                }
                let resp = req
                    .send()
                    .await
                    .with_context(|| format!("Remote create_session on '{host}' failed"))?;
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    let (_, msg) = extract_error_code_and_message(&text);
                    bail!(
                        "Remote '{host}' POST /api/sessions failed ({status}): {}",
                        msg.unwrap_or(text)
                    );
                }
                let created: GatoSession = serde_json::from_str(&text).with_context(|| {
                    format!("Invalid JSON from remote '{host}' POST /api/sessions")
                })?;
                let group_label = mgr.group_label_for_host(host);
                return Ok(tag_remote_session_with_group(
                    host,
                    Some(&group_label),
                    created,
                ));
            }
        }

        self.request_json(Method::POST, "/api/sessions", Some(payload))
            .await
    }

    async fn create_session_checked(
        &self,
        payload: &CreateSessionPayload,
    ) -> std::result::Result<GatoSession, CreateSessionFailure> {
        let resp = self
            .send_request(Method::POST, "/api/sessions", Some(payload))
            .await
            .map_err(CreateSessionFailure::Transport)?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let (error_code, message) = extract_error_code_and_message(&text);
            return Err(CreateSessionFailure::Api {
                status,
                error_code,
                message: message.unwrap_or(text),
            });
        }
        serde_json::from_str(&text)
            .context("failed to parse JSON from POST /api/sessions")
            .map_err(CreateSessionFailure::Transport)
    }

    pub async fn start_session(&self, id: &str) -> Result<GatoSession> {
        if let (Some(ref mgr), Some((host, remote_id))) =
            (&self.remote_machines, parse_remote_session_id(id))
        {
            if mgr.is_connected_cli_host(&host).await {
                let profile = self.remote_cached_profile(id);
                mgr.cli_session_action(&host, &remote_id, profile.as_deref(), "start")
                    .await?;
                if let Some(mut cached) = mgr.lookup_cached_session(id) {
                    cached.status = "Running".to_string();
                    return Ok(cached);
                }
                return Ok(GatoSession {
                    id: id.to_string(),
                    status: "Running".to_string(),
                    ..Default::default()
                });
            }
        }
        let s = self
            .post_empty_json(&format!("/api/sessions/{}/start", url_encode(id)))
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn stop_session(&self, id: &str) -> Result<GatoSession> {
        if let (Some(ref mgr), Some((host, remote_id))) =
            (&self.remote_machines, parse_remote_session_id(id))
        {
            if mgr.is_connected_cli_host(&host).await {
                let profile = self.remote_cached_profile(id);
                mgr.cli_session_action(&host, &remote_id, profile.as_deref(), "stop")
                    .await?;
                if let Some(mut cached) = mgr.lookup_cached_session(id) {
                    cached.status = "Stopped".to_string();
                    return Ok(cached);
                }
                return Ok(GatoSession {
                    id: id.to_string(),
                    status: "Stopped".to_string(),
                    ..Default::default()
                });
            }
        }
        let s = self
            .post_empty_json(&format!("/api/sessions/{}/stop", url_encode(id)))
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn ensure_session(&self, id: &str) -> Result<serde_json::Value> {
        if let (Some(ref mgr), Some((host, remote_id))) =
            (&self.remote_machines, parse_remote_session_id(id))
        {
            if mgr.is_connected_cli_host(&host).await {
                let profile = self.remote_cached_profile(id);
                let _ = mgr
                    .cli_session_action(&host, &remote_id, profile.as_deref(), "start")
                    .await;
                return Ok(serde_json::json!({ "ok": true, "mode": "cli" }));
            }
        }
        self.post_empty_json(&format!("/api/sessions/{}/ensure", url_encode(id)))
            .await
    }

    pub async fn rename_session(
        &self,
        id: &str,
        title: &str,
        rename_branch: bool,
    ) -> Result<GatoSession> {
        let body = serde_json::json!({
            "title": title,
            "rename_branch": rename_branch,
        });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn delete_session(
        &self,
        id: &str,
        opts: &DeleteSessionOptions,
    ) -> Result<serde_json::Value> {
        self.request_json(
            Method::DELETE,
            &format!("/api/sessions/{}", url_encode(id)),
            Some(opts),
        )
        .await
    }

    pub async fn trash_session(&self, id: &str, kill_pane: bool) -> Result<GatoSession> {
        let body = serde_json::json!({ "kill_pane": kill_pane });
        let s = self
            .request_json(
                Method::POST,
                &format!("/api/sessions/{}/trash", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn restore_session(&self, id: &str) -> Result<GatoSession> {
        let s = self
            .post_empty_json(&format!("/api/sessions/{}/restore", url_encode(id)))
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn archive_session(
        &self,
        id: &str,
        archived: bool,
        kill_pane: bool,
    ) -> Result<GatoSession> {
        let body = serde_json::json!({
            "archived": archived,
            "kill_pane": kill_pane,
        });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}/archive", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn snooze_session(&self, id: &str, minutes: Option<u32>) -> Result<GatoSession> {
        let body = serde_json::json!({ "minutes": minutes });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}/snooze", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn toggle_unread(&self, id: &str, unread: bool) -> Result<GatoSession> {
        let body = serde_json::json!({ "unread": unread });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}/unread", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn pin_session(&self, id: &str, pinned: bool) -> Result<GatoSession> {
        let body = serde_json::json!({ "pinned": pinned });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}/pin", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn set_session_color(&self, id: &str, color: Option<&str>) -> Result<GatoSession> {
        let body = serde_json::json!({ "color": color });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}/color", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn send_session_input(
        &self,
        id: &str,
        message: &str,
        revive: bool,
    ) -> Result<serde_json::Value> {
        if let (Some(ref mgr), Some((host, remote_id))) =
            (&self.remote_machines, parse_remote_session_id(id))
        {
            if mgr.is_connected_cli_host(&host).await {
                let profile = self.remote_cached_profile(id);
                return mgr
                    .cli_send_session_input(&host, &remote_id, profile.as_deref(), message, revive)
                    .await;
            }
        }
        let body = serde_json::json!({
            "message": message,
            "revive": revive,
        });
        self.request_json(
            Method::POST,
            &format!("/api/sessions/{}/send", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn paste_session_image(
        &self,
        id: &str,
        data_base64: &str,
        mime: &str,
    ) -> Result<PasteImageResponse> {
        let (data_url_mime, stripped) = uploads::strip_data_url_base64(data_base64);
        let effective_mime = data_url_mime
            .or_else(|| {
                let m = mime.trim();
                (!m.is_empty()).then_some(m)
            })
            .unwrap_or("image/png");

        let body = serde_json::json!({
            "data": stripped,
            "mime_type": effective_mime,
        });
        let path = format!("/api/sessions/{}/paste-image", url_encode(id));

        // Synced remote sessions: try tunneled daemon `paste-image`, then fall back
        // cleanly to `upload_session_file` (daemon upload-file or SSH/SCP into `.aoe-uploads/`).
        if parse_remote_session_id(id).is_some() {
            if let Ok(resp) = self
                .request_json_checked::<PasteImageResponse, _>(Method::POST, &path, Some(&body))
                .await
            {
                if !resp.path.trim().is_empty() {
                    return Ok(resp);
                }
            }
            let ext = match effective_mime {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/gif" => "gif",
                "image/webp" => "webp",
                "image/svg+xml" => "svg",
                _ => "png",
            };
            let staged = self
                .upload_session_file(id, &format!("paste.{ext}"), Some(effective_mime), stripped)
                .await?;
            return Ok(PasteImageResponse { path: staged.path });
        }

        match self
            .request_json_checked::<PasteImageResponse, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(resp) if !resp.path.trim().is_empty() => Ok(resp),
            Ok(_) => {
                let project_dir = self.resolve_local_session_project_path(id).await?;
                let b64 = data_base64.to_string();
                let mime_owned = effective_mime.to_string();
                tokio::task::spawn_blocking(move || {
                    uploads::stage_paste_image_locally(&project_dir, &b64, &mime_owned)
                })
                .await
                .context("local paste-image task join failed")?
            }
            Err(err) if should_fallback_route_or_offline(&err) => {
                let project_dir = self.resolve_local_session_project_path(id).await?;
                let b64 = data_base64.to_string();
                let mime_owned = effective_mime.to_string();
                tokio::task::spawn_blocking(move || {
                    uploads::stage_paste_image_locally(&project_dir, &b64, &mime_owned)
                })
                .await
                .context("local paste-image fallback task join failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    /// Stage base64-encoded file bytes into `<project_path>/.aoe-uploads/` for local
    /// or synced remote sessions.
    pub async fn upload_session_file(
        &self,
        session_id: &str,
        filename: &str,
        mime: Option<&str>,
        data_base64: &str,
    ) -> Result<StagedFileResult> {
        let (data_url_mime, stripped) = uploads::strip_data_url_base64(data_base64);
        if stripped.is_empty() {
            bail!("Uploaded file data cannot be empty");
        }
        let effective_mime = mime
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(data_url_mime);
        let body = serde_json::json!({
            "filename": filename,
            "mime": effective_mime,
            "data_base64": stripped,
        });
        let path = format!("/api/sessions/{}/upload-file", url_encode(session_id));

        if let Some((host, _remote_id)) = parse_remote_session_id(session_id) {
            let mgr = self
                .remote_machines
                .as_ref()
                .ok_or_else(|| anyhow!("Remote machine manager unavailable for '{host}'"))?;
            if mgr.get_endpoint_for_host(&host).await.is_some() {
                match self
                    .request_json_checked::<StagedFileResult, _>(Method::POST, &path, Some(&body))
                    .await
                {
                    Ok(staged) => return Ok(staged),
                    Err(err) if should_fallback_route_or_offline(&err) => {
                        tracing::debug!(
                            host = %host,
                            "Remote daemon lacks /upload-file route; falling back to SSH/SCP upload"
                        );
                    }
                    Err(err) => return Err(err.into_anyhow(&Method::POST, &path)),
                }
            }
            let bytes = BASE64
                .decode(stripped)
                .context("Invalid base64 file upload payload")?;
            let remote_project = self
                .resolve_remote_session_project_path(session_id)
                .await
                .unwrap_or_else(|| "~".to_string());
            return mgr
                .ssh_upload_file_to_remote(&host, &remote_project, filename, effective_mime, &bytes)
                .await;
        }

        match self
            .request_json_checked::<StagedFileResult, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(staged) => Ok(staged),
            Err(err) if should_fallback_route_or_offline(&err) => {
                let project_dir = self.resolve_local_session_project_path(session_id).await?;
                let bytes = BASE64
                    .decode(stripped)
                    .context("Invalid base64 file upload payload")?;
                let fname = filename.to_string();
                let mime_owned = effective_mime.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    uploads::stage_bytes_locally(
                        &project_dir,
                        &fname,
                        mime_owned.as_deref(),
                        &bytes,
                    )
                })
                .await
                .context("local upload-file fallback task join failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    /// Stage one or more local OS files into a session's `.aoe-uploads/` directory
    /// (fast local copy for local sessions; tunneled HTTP or SCP fallback for remote sessions).
    pub async fn stage_local_files(
        &self,
        session_id: &str,
        paths: &[String],
    ) -> Result<Vec<StagedFileResult>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        if parse_remote_session_id(session_id).is_some() {
            let mut results = Vec::with_capacity(paths.len());
            for raw_path in paths {
                let trimmed = raw_path.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let src = PathBuf::from(trimmed);
                let (name, mime, bytes) =
                    tokio::task::spawn_blocking(move || uploads::read_local_file_for_upload(&src))
                        .await
                        .context("read local file for remote upload failed")??;
                let b64 = BASE64.encode(&bytes);
                let staged = self
                    .upload_session_file(session_id, &name, Some(&mime), &b64)
                    .await?;
                results.push(staged);
            }
            return Ok(results);
        }

        if let Ok(project_dir) = self.resolve_local_session_project_path(session_id).await {
            if project_dir.is_dir() {
                let paths_owned: Vec<String> = paths.to_vec();
                return tokio::task::spawn_blocking(move || -> Result<Vec<StagedFileResult>> {
                    let mut out = Vec::with_capacity(paths_owned.len());
                    for raw in paths_owned {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        out.push(uploads::stage_local_path_to_workspace(
                            &project_dir,
                            Path::new(trimmed),
                        )?);
                    }
                    Ok(out)
                })
                .await
                .context("local stage_local_files task join failed")?;
            }
        }

        // Fallback if session project path wasn't resolved on disk locally: upload via daemon HTTP.
        let mut results = Vec::with_capacity(paths.len());
        for raw_path in paths {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let src = PathBuf::from(trimmed);
            let (name, mime, bytes) =
                tokio::task::spawn_blocking(move || uploads::read_local_file_for_upload(&src))
                    .await
                    .context("read local file for upload failed")??;
            let b64 = BASE64.encode(&bytes);
            results.push(
                self.upload_session_file(session_id, &name, Some(&mime), &b64)
                    .await?,
            );
        }
        Ok(results)
    }

    async fn resolve_local_session_project_path(&self, id: &str) -> Result<PathBuf> {
        let dir = self.app_dir.clone();
        let id_owned = id.to_string();
        if let Some(sess) = tokio::task::spawn_blocking(move || {
            read_sessions_from_disk(&dir)
                .sessions
                .into_iter()
                .find(|s| s.id == id_owned)
        })
        .await
        .ok()
        .flatten()
        {
            if let Some(expanded) = expand_local_tilde_path(&sess.project_path) {
                return Ok(expanded);
            }
        }

        if let Ok(env) = self.list_local_sessions(Some("all")).await {
            if let Some(sess) = env.sessions.into_iter().find(|s| s.id == id) {
                if let Some(expanded) = expand_local_tilde_path(&sess.project_path) {
                    return Ok(expanded);
                }
            }
        }

        bail!("Could not resolve project path for session '{id}'")
    }

    async fn resolve_remote_session_project_path(&self, composite_id: &str) -> Option<String> {
        let mgr = self.remote_machines.as_ref()?;
        if let Some(cached) = mgr.lookup_cached_session(composite_id) {
            if !cached.project_path.trim().is_empty() {
                return Some(cached.project_path);
            }
        }
        let refreshed = mgr.fetch_all_connected_sessions().await;
        refreshed
            .into_iter()
            .find(|s| s.id == composite_id)
            .map(|s| s.project_path)
            .filter(|p| !p.trim().is_empty())
    }

    async fn resolve_session_location(&self, id: &str) -> Result<SessionLocation> {
        if let Some((host, _remote_id)) = parse_remote_session_id(id) {
            let project_path = self
                .resolve_remote_session_project_path(id)
                .await
                .ok_or_else(|| {
                    anyhow!("Could not resolve remote workspace path for session '{id}'")
                })?;
            let has_daemon_tunnel = match self.remote_machines.as_ref() {
                Some(mgr) => mgr.get_endpoint_for_host(&host).await.is_some(),
                None => false,
            };
            return Ok(SessionLocation::RemoteSynced {
                host,
                project_path,
                has_daemon_tunnel,
            });
        }

        let dir = self.app_dir.clone();
        let id_owned = id.to_string();
        let disk_sess = tokio::task::spawn_blocking(move || {
            read_sessions_from_disk(&dir)
                .sessions
                .into_iter()
                .find(|s| s.id == id_owned)
        })
        .await
        .ok()
        .flatten();

        let sess = if let Some(s) = disk_sess {
            Some(s)
        } else if let Ok(env) = self.list_local_sessions(Some("all")).await {
            env.sessions.into_iter().find(|s| s.id == id)
        } else {
            None
        };

        let Some(sess) = sess else {
            bail!("Could not resolve session '{id}'");
        };

        if let Some(ssh_host) = sess
            .ssh_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(SessionLocation::UnmanagedSsh {
                host: ssh_host.to_string(),
                project_path: sess.project_path,
            });
        }

        let expanded = expand_local_tilde_path(&sess.project_path)
            .ok_or_else(|| anyhow!("Session '{id}' has no workspace project_path"))?;
        Ok(SessionLocation::Local {
            project_path: expanded,
        })
    }

    pub async fn list_session_dir(
        &self,
        id: &str,
        rel_path: Option<&str>,
        show_hidden: bool,
    ) -> Result<SessionDirResponse> {
        match self.resolve_session_location(id).await? {
            SessionLocation::Local { project_path } => {
                let rel_owned = rel_path.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::list_local_session_dir(
                        &project_path,
                        rel_owned.as_deref(),
                        show_hidden,
                    )
                })
                .await
                .context("list_local_session_dir task join failed")?
            }
            SessionLocation::RemoteSynced {
                host, project_path, ..
            }
            | SessionLocation::UnmanagedSsh { host, project_path } => {
                ssh_list_remote_dir(&host, &project_path, rel_path, show_hidden).await
            }
        }
    }

    pub async fn list_session_files(&self, id: &str) -> Result<SessionFilesResponse> {
        self.get_json(&format!("/api/sessions/{}/acp/files", url_encode(id)))
            .await
    }

    pub async fn read_session_file(
        &self,
        id: &str,
        rel_path: &str,
    ) -> Result<SessionFileContentResponse> {
        let daemon_url = format!(
            "/api/sessions/{}/file?path={}",
            url_encode(id),
            url_encode(rel_path)
        );

        match self.resolve_session_location(id).await {
            Ok(SessionLocation::Local { project_path }) => {
                match self
                    .get_json::<SessionFileContentResponse>(&daemon_url)
                    .await
                {
                    Ok(resp) => Ok(resp),
                    Err(daemon_err) => {
                        let rel_owned = rel_path.to_string();
                        match tokio::task::spawn_blocking(move || {
                            workspace_ops::read_local_session_file(&project_path, &rel_owned)
                        })
                        .await
                        {
                            Ok(Ok(local_resp)) => Ok(local_resp),
                            Ok(Err(local_err)) => {
                                tracing::debug!(
                                    session_id = %id,
                                    daemon_err = %daemon_err,
                                    local_err = %local_err,
                                    "Both daemon and confined local read_session_file failed"
                                );
                                Err(local_err)
                            }
                            Err(_) => Err(daemon_err),
                        }
                    }
                }
            }
            Ok(SessionLocation::RemoteSynced {
                host,
                project_path,
                has_daemon_tunnel,
            }) => {
                if has_daemon_tunnel {
                    if let Ok(resp) = self
                        .get_json::<SessionFileContentResponse>(&daemon_url)
                        .await
                    {
                        return Ok(resp);
                    }
                }
                ssh_read_remote_file(&host, &project_path, rel_path).await
            }
            Ok(SessionLocation::UnmanagedSsh { host, project_path }) => {
                ssh_read_remote_file(&host, &project_path, rel_path).await
            }
            Err(_) => self.get_json(&daemon_url).await,
        }
    }

    pub async fn set_diff_base(
        &self,
        id: &str,
        base: Option<&str>,
        repo: Option<&str>,
    ) -> Result<GatoSession> {
        let body = serde_json::json!({
            "base_branch": base,
            "repo": repo,
        });
        let s = self
            .request_json(
                Method::PATCH,
                &format!("/api/sessions/{}/diff-base", url_encode(id)),
                Some(&body),
            )
            .await?;
        Ok(self.maybe_tag_remote_session(id, s))
    }

    pub async fn fork_session(
        &self,
        source_id: &str,
        title: Option<String>,
    ) -> Result<GatoSession> {
        if let Some((host, remote_id)) = parse_remote_session_id(source_id) {
            return self
                .fork_remote_session(&host, &remote_id, source_id, title)
                .await;
        }
        // Look up the source session locally without fanning out to remote SSH hosts.
        let envelope = self.list_local_sessions(Some("all")).await?;
        let source = envelope
            .sessions
            .iter()
            .find(|s| s.id == source_id)
            .cloned()
            .ok_or_else(|| anyhow!("Source session '{source_id}' not found"))?;

        let app_dir = self.app_dir.clone();
        let source_for_prep = source.clone();
        let sessions_for_prep = envelope.sessions.clone();
        let requested_title = title;

        let prepared = tokio::task::spawn_blocking(move || {
            let hook_base = default_hook_base_dir();
            prepare_fork_request(
                &source_for_prep,
                &sessions_for_prep,
                requested_title.as_deref(),
                &app_dir,
                hook_base.as_deref(),
            )
        })
        .await
        .context("fork preparation task join failed")??;

        if source.view == "structured" {
            return self.create_session(&prepared.payload).await;
        }

        // Primary path: POST /api/sessions with `view: "terminal"` and `fork_from`
        // so `instance.start()` runs inside the long-lived `gato serve` daemon
        // (keeping Antigravity's `/fork` + `/rename` trigger thread alive for the
        // full 30s+10s window and returning `201 Created` synchronously).
        match self.create_session_checked(&prepared.payload).await {
            Ok(created) => Ok(created),
            Err(CreateSessionFailure::Api {
                status,
                error_code,
                message,
            }) if should_fallback_to_cli_fork(status, error_code.as_deref(), &message) => {
                tracing::warn!(
                    source_id = %source.id,
                    tool = %source.tool,
                    status = %status,
                    error_code = ?error_code,
                    detail = %message,
                    "gato serve rejected terminal fork_from; falling back to hardened `gato add --fork-from`"
                );
                let existing_ids: HashSet<String> =
                    envelope.sessions.iter().map(|s| s.id.clone()).collect();
                self.fork_terminal_session_via_cli(
                    &source,
                    &prepared.project_path,
                    &prepared.fork_title,
                    &existing_ids,
                )
                .await
            }
            Err(CreateSessionFailure::Api { message, .. }) => {
                let trimmed = message.trim();
                if trimmed.is_empty() {
                    bail!("Failed to fork session '{}'", source.title);
                }
                bail!("{trimmed}")
            }
            Err(CreateSessionFailure::Transport(err)) => Err(err),
        }
    }

    async fn fork_terminal_session_via_cli(
        &self,
        source: &GatoSession,
        project_path: &str,
        fork_title: &str,
        existing_ids: &HashSet<String>,
    ) -> Result<GatoSession> {
        let cli_args = build_cli_fork_args(
            &source.profile,
            project_path,
            &source.id,
            fork_title,
            &source.group_path,
            source.yolo_mode,
        );
        let cwd = PathBuf::from(project_path);

        let (success, stdout_str, stderr_str) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let bin = Self::find_gato_binary()
                    .ok_or_else(|| anyhow!("`gato` binary required to fork terminal sessions"))?;
                let mut cmd = Command::new(&bin);
                cmd.args(&cli_args)
                    .env("PATH", env_path::enriched_path_os());
                if cwd.is_dir() {
                    cmd.current_dir(&cwd);
                }
                run_command_with_timeout(&mut cmd, Duration::from_secs(30))
                    .context("failed to run `gato add --fork-from`")
            })
            .await
            .context("fork task join failed")??;

        if !success {
            bail!(
                "{}",
                if !stderr_str.trim().is_empty() {
                    stderr_str.trim()
                } else if !stdout_str.trim().is_empty() {
                    stdout_str.trim()
                } else {
                    "gato add --fork-from exited with an error"
                }
            );
        }

        // Poll local daemon list up to 5s (25 × 200ms) for the newly forked session
        // to appear after `gato serve`'s disk reload (zero remote SSH fan-out).
        for _ in 0..25 {
            if let Ok(updated) = self.list_local_sessions(Some("all")).await {
                if let Some(created) = pick_newly_forked_session(
                    updated.sessions,
                    existing_ids,
                    project_path,
                    &source.tool,
                ) {
                    return Ok(created);
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        let disk = self.fallback_read_sessions_from_disk_async(None).await;
        if let Some(created) =
            pick_newly_forked_session(disk.sessions, existing_ids, project_path, &source.tool)
        {
            return Ok(created);
        }

        bail!("Fork succeeded but new session did not appear in daemon list yet")
    }

    pub async fn open_terminal(&self, id: &str, index: u32) -> Result<serde_json::Value> {
        self.open_terminal_with_size(id, index, None, None).await
    }

    pub async fn open_terminal_with_size(
        &self,
        id: &str,
        index: u32,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<serde_json::Value> {
        let mut params = Vec::new();
        if index > 0 {
            params.push(format!("index={index}"));
        }
        if let (Some(c), Some(r)) = (cols, rows) {
            if c > 0 && r > 0 {
                params.push(format!("cols={c}"));
                params.push(format!("rows={r}"));
            }
        }
        let path = if params.is_empty() {
            format!("/api/sessions/{}/terminal", url_encode(id))
        } else {
            format!(
                "/api/sessions/{}/terminal?{}",
                url_encode(id),
                params.join("&")
            )
        };
        self.post_empty_json(&path).await
    }

    pub async fn close_terminal(&self, id: &str, index: u32) -> Result<serde_json::Value> {
        let path = format!("/api/sessions/{}/terminal?index={index}", url_encode(id));
        self.request_json(Method::DELETE, &path, None::<&()>).await
    }

    pub async fn open_container_terminal(&self, id: &str, index: u32) -> Result<serde_json::Value> {
        self.open_container_terminal_with_size(id, index, None, None)
            .await
    }

    pub async fn open_container_terminal_with_size(
        &self,
        id: &str,
        index: u32,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<serde_json::Value> {
        let mut params = Vec::new();
        if index > 0 {
            params.push(format!("index={index}"));
        }
        if let (Some(c), Some(r)) = (cols, rows) {
            if c > 0 && r > 0 {
                params.push(format!("cols={c}"));
                params.push(format!("rows={r}"));
            }
        }
        let path = if params.is_empty() {
            format!("/api/sessions/{}/container-terminal", url_encode(id))
        } else {
            format!(
                "/api/sessions/{}/container-terminal?{}",
                url_encode(id),
                params.join("&")
            )
        };
        self.post_empty_json(&path).await
    }

    // ========================================================================
    // Diff, Output, Profiles, Agents, Filesystem, Theme
    // ========================================================================

    pub async fn list_profiles(&self) -> Result<Vec<ProfileInfo>> {
        self.get_json("/api/profiles").await
    }

    pub async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        self.get_json("/api/agents").await
    }

    pub async fn list_groups(&self) -> Result<serde_json::Value> {
        self.get_json("/api/groups").await
    }

    pub async fn list_diff_files(&self, id: &str) -> Result<DiffFilesResponse> {
        self.get_json(&format!("/api/sessions/{}/diff/files", url_encode(id)))
            .await
    }

    pub async fn get_diff_file(
        &self,
        id: &str,
        file_path: &str,
        repo: Option<&str>,
    ) -> Result<DiffFileContent> {
        let mut path = format!(
            "/api/sessions/{}/diff/file?path={}",
            url_encode(id),
            url_encode(file_path)
        );
        if let Some(r) = repo.map(str::trim).filter(|s| !s.is_empty()) {
            path.push_str("&repo=");
            path.push_str(&url_encode(r));
        }
        self.get_json(&path).await
    }

    pub async fn get_session_output(
        &self,
        id: &str,
        lines: Option<usize>,
        format: Option<&str>,
    ) -> Result<SessionOutputResponse> {
        let lines = lines.unwrap_or(200).clamp(1, 2000);
        let fmt = format.unwrap_or("text");
        if let (Some(ref mgr), Some((host, remote_id))) =
            (&self.remote_machines, parse_remote_session_id(id))
        {
            if mgr.is_connected_cli_host(&host).await {
                let profile = self.remote_cached_profile(id);
                return mgr
                    .cli_get_session_output(&host, &remote_id, profile.as_deref(), lines, fmt)
                    .await;
            }
        }
        self.get_json(&format!(
            "/api/sessions/{}/output?lines={lines}&format={}",
            url_encode(id),
            url_encode(fmt)
        ))
        .await
    }

    pub async fn browse_filesystem(
        &self,
        path: &str,
        filter: Option<&str>,
    ) -> Result<serde_json::Value> {
        let mut url = format!("/api/filesystem/browse?path={}", url_encode(path));
        if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&filter=");
            url.push_str(&url_encode(f));
        }
        self.get_json(&url).await
    }

    pub async fn list_git_branches(&self, path: &str) -> Result<serde_json::Value> {
        self.get_json(&format!("/api/git/branches?path={}", url_encode(path)))
            .await
    }

    pub async fn persist_theme(&self, name: &str) -> Result<serde_json::Value> {
        let body = serde_json::json!({ "name": name });
        self.request_json(Method::PATCH, "/api/theme", Some(&body))
            .await
    }

    // ========================================================================
    // Agent Chat Bus Operations (with zero-daemon disk / CLI fallbacks)
    // ========================================================================

    pub async fn list_chat_peers(
        &self,
        include_inactive: bool,
        profile: Option<&str>,
    ) -> Result<ChatPeersResponse> {
        let mut path = format!("/api/chat/peers?include_inactive={include_inactive}");
        if let Some(p) = profile.map(str::trim).filter(|s| !s.is_empty()) {
            path.push_str("&profile=");
            path.push_str(&url_encode(p));
        }
        match self.get_json(&path).await {
            Ok(res) => Ok(res),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Daemon list_chat_peers failed; falling back to local disk read"
                );
                let dir = self.app_dir.clone();
                let profile_owned = profile.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    read_chat_peers_from_disk(&dir, include_inactive, profile_owned.as_deref())
                })
                .await
                .context("chat peers disk fallback task join failed")?
            }
        }
    }

    pub async fn list_chat_messages(
        &self,
        peer_id: Option<&str>,
        since_seq: Option<u64>,
        limit: Option<usize>,
        include_broadcasts: Option<bool>,
        profile: Option<&str>,
    ) -> Result<ChatMessagesResponse> {
        let mut params = Vec::new();
        if let Some(p) = peer_id.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("peer_id={}", url_encode(p)));
        }
        if let Some(seq) = since_seq {
            params.push(format!("since_seq={seq}"));
        }
        if let Some(lim) = limit {
            params.push(format!("limit={}", lim.clamp(1, MAX_CHAT_MESSAGE_LIMIT)));
        }
        if let Some(inc) = include_broadcasts {
            params.push(format!("include_broadcasts={inc}"));
        }
        if let Some(prof) = profile.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("profile={}", url_encode(prof)));
        }
        let path = if params.is_empty() {
            "/api/chat/messages".to_string()
        } else {
            format!("/api/chat/messages?{}", params.join("&"))
        };
        match self.get_json(&path).await {
            Ok(res) => Ok(res),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Daemon list_chat_messages failed; falling back to local disk read"
                );
                let dir = self.app_dir.clone();
                let peer_owned = peer_id.map(str::to_string);
                let profile_owned = profile.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    read_chat_messages_from_disk(
                        &dir,
                        peer_owned.as_deref(),
                        since_seq,
                        limit,
                        include_broadcasts,
                        profile_owned.as_deref(),
                    )
                })
                .await
                .context("chat messages disk fallback task join failed")?
            }
        }
    }

    pub async fn send_chat_message(&self, req: &SendChatPayload) -> Result<SendChatResponse> {
        let mut stamped = req.clone();
        if stamped
            .source_tool
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            stamped.source_tool = Some("desktop".to_string());
        }
        match self
            .request_json_checked(Method::POST, "/api/chat/send", Some(&stamped))
            .await
        {
            Ok(res) => Ok(res),
            Err(err) if should_fallback_chat_mutation(&err) => {
                let err_detail = err.into_anyhow(&Method::POST, "/api/chat/send");
                tracing::warn!(
                    error = %err_detail,
                    "Daemon send_chat_message unavailable; falling back to `gato chat` CLI"
                );
                self.send_chat_message_via_cli(&stamped).await
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, "/api/chat/send")),
        }
    }

    pub async fn instruct_chat_agent(
        &self,
        req: &InstructChatPayload,
    ) -> Result<InstructChatResponse> {
        let mut stamped = req.clone();
        if stamped
            .source_tool
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            stamped.source_tool = Some("desktop".to_string());
        }
        match self
            .request_json_checked(Method::POST, "/api/chat/instruct", Some(&stamped))
            .await
        {
            Ok(res) => Ok(res),
            Err(err) if should_fallback_chat_mutation(&err) => {
                let err_detail = err.into_anyhow(&Method::POST, "/api/chat/instruct");
                tracing::warn!(
                    error = %err_detail,
                    "Daemon instruct_chat_agent unavailable; falling back to `gato chat` CLI"
                );
                self.instruct_chat_agent_via_cli(&stamped).await
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, "/api/chat/instruct")),
        }
    }

    async fn send_chat_message_via_cli(&self, req: &SendChatPayload) -> Result<SendChatResponse> {
        let app_dir = self.app_dir.clone();
        let req_owned = req.clone();
        tokio::task::spawn_blocking(move || -> Result<SendChatResponse> {
            let body = req_owned.body.replace("\r\n", "\n").replace('\r', "\n");
            if body.trim().is_empty() {
                bail!("Message cannot be empty");
            }
            let resolved_profile =
                resolve_local_chat_profile(&app_dir, req_owned.profile.as_deref())?;
            let cli_args = build_cli_send_chat_args(&resolved_profile, &req_owned)?;
            let bin = Self::find_gato_binary().ok_or_else(|| {
                anyhow!(
                    "Could not find `gato` binary in ~/.local/bin, Homebrew, or PATH \
                     to send chat message while `gato serve` is unavailable."
                )
            })?;
            let mut cmd = Command::new(&bin);
            cmd.args(&cli_args)
                .env("PATH", env_path::enriched_path_os());
            let (success, stdout_str, stderr_str) = run_command_with_stdin_and_timeout(
                &mut cmd,
                Some(body.as_bytes()),
                CHAT_CLI_TIMEOUT,
            )
            .context("failed to run `gato chat` CLI fallback")?;
            if !success {
                let detail = if !stderr_str.trim().is_empty() {
                    stderr_str.trim()
                } else if !stdout_str.trim().is_empty() {
                    stdout_str.trim()
                } else {
                    "`gato chat` exited with an error"
                };
                bail!("{detail}");
            }
            parse_cli_send_chat_output(&stdout_str, resolved_profile)
        })
        .await
        .context("chat send CLI fallback task join failed")?
    }

    async fn instruct_chat_agent_via_cli(
        &self,
        req: &InstructChatPayload,
    ) -> Result<InstructChatResponse> {
        let app_dir = self.app_dir.clone();
        let req_owned = req.clone();
        tokio::task::spawn_blocking(move || -> Result<InstructChatResponse> {
            let from_ident = req_owned.from.trim();
            if from_ident.is_empty() {
                bail!("Specify a source session (`from`)");
            }
            let to_ident = req_owned.to.trim();
            if to_ident.is_empty() {
                bail!("Specify a target session (`to`)");
            }
            let goal_clean = req_owned.goal.replace("\r\n", "\n").replace('\r', "\n");
            let goal_trimmed = goal_clean.trim();
            if goal_trimmed.is_empty() {
                bail!("Message cannot be empty");
            }

            let resolved_profile =
                resolve_local_chat_profile(&app_dir, req_owned.profile.as_deref())?;
            let (source_arg, target_id, target_title, target_tool) =
                resolve_local_instruct_peers(&app_dir, &resolved_profile, from_ident, to_ident)?;
            let prompt = format_chat_task_prompt_for_target(
                &target_id,
                &target_title,
                &target_tool,
                goal_trimmed,
            );

            let revive = req_owned.revive.unwrap_or(true);
            let mut cli_args = vec![
                "-p".to_string(),
                resolved_profile.clone(),
                "chat".to_string(),
                "send".to_string(),
                "--from".to_string(),
                "human".to_string(),
                "--json".to_string(),
            ];
            if !revive {
                cli_args.push("--no-revive".to_string());
            }
            cli_args.push("--".to_string());
            cli_args.push(source_arg);
            cli_args.push("-".to_string());

            let bin = Self::find_gato_binary().ok_or_else(|| {
                anyhow!(
                    "Could not find `gato` binary in ~/.local/bin, Homebrew, or PATH \
                     to instruct agent chat while `gato serve` is unavailable."
                )
            })?;
            let mut cmd = Command::new(&bin);
            cmd.args(&cli_args)
                .env("PATH", env_path::enriched_path_os());
            let (success, stdout_str, stderr_str) = run_command_with_stdin_and_timeout(
                &mut cmd,
                Some(prompt.as_bytes()),
                CHAT_CLI_TIMEOUT,
            )
            .context("failed to run `gato chat send` CLI fallback for instruct")?;
            if !success {
                let detail = if !stderr_str.trim().is_empty() {
                    stderr_str.trim()
                } else if !stdout_str.trim().is_empty() {
                    stdout_str.trim()
                } else {
                    "`gato chat send` exited with an error"
                };
                bail!("{detail}");
            }
            let parsed = parse_cli_send_chat_output(&stdout_str, resolved_profile)?;
            Ok(InstructChatResponse {
                profile: parsed.profile,
                message: parsed.message,
                delivery: parsed.delivery.unwrap_or_default(),
            })
        })
        .await
        .context("chat instruct CLI fallback task join failed")?
    }

    // ========================================================================
    // Structured ACP Session Operations (Replay, Prompt, Cancel, View Switch)
    // ========================================================================

    pub async fn get_acp_replay_rows(&self, id: &str, limit: usize) -> Result<serde_json::Value> {
        let clamped = limit.clamp(1, 500);
        let path = format!(
            "/api/sessions/{}/acp/replay?view=rows&limit={clamped}",
            url_encode(id)
        );
        self.get_json(&path).await
    }

    pub async fn send_acp_prompt(
        &self,
        id: &str,
        prompt: &str,
        images: Option<&[AcpPromptImage]>,
    ) -> Result<serde_json::Value> {
        if let (Some(ref mgr), Some((host, remote_id))) =
            (&self.remote_machines, parse_remote_session_id(id))
        {
            if mgr.is_connected_cli_host(&host).await {
                let profile = self.remote_cached_profile(id);
                return mgr
                    .cli_send_session_input(&host, &remote_id, profile.as_deref(), prompt, true)
                    .await;
            }
        }
        let attachments: Vec<serde_json::Value> = images
            .unwrap_or(&[])
            .iter()
            .filter_map(build_acp_attachment_payload)
            .collect();

        let body = serde_json::json!({
            "text": prompt,
            "attachments": attachments,
        });
        let path = format!("/api/sessions/{}/acp/prompt", url_encode(id));
        let resp = self.send_request(Method::POST, &path, Some(&body)).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = extract_error_message(&text).unwrap_or(text);
            bail!("POST {path} failed ({status}): {detail}");
        }
        if text.trim().is_empty() {
            return Ok(serde_json::json!({ "ok": true, "status": status.as_u16() }));
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse JSON from POST {path}"))
    }

    pub async fn cancel_acp_turn(&self, id: &str) -> Result<serde_json::Value> {
        let path = format!("/api/sessions/{}/acp/cancel", url_encode(id));
        let resp = self.send_request(Method::POST, &path, None::<&()>).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = extract_error_message(&text).unwrap_or(text);
            bail!("POST {path} failed ({status}): {detail}");
        }
        if text.trim().is_empty() {
            return Ok(serde_json::json!({ "ok": true, "status": status.as_u16() }));
        }
        Ok(serde_json::from_str(&text)
            .unwrap_or_else(|_| serde_json::json!({ "ok": true, "message": text.trim() })))
    }

    pub async fn switch_session_view(&self, id: &str, view: &str) -> Result<serde_json::Value> {
        let action = match view.trim().to_ascii_lowercase().as_str() {
            "structured" | "acp" | "chat" => "enable",
            "terminal" | "pty" => "disable",
            other => {
                bail!("Unsupported session view '{other}' (expected 'structured' or 'terminal')")
            }
        };
        let path = format!("/api/sessions/{}/acp/{action}", url_encode(id));
        let resp = self.send_request(Method::POST, &path, None::<&()>).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = extract_error_message(&text).unwrap_or(text);
            bail!("POST {path} failed ({status}): {detail}");
        }
        if text.trim().is_empty() {
            return Ok(serde_json::json!({
                "session_id": id,
                "view": if action == "enable" { "structured" } else { "terminal" },
            }));
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse JSON from POST {path}"))
    }

    /// Graceful fallback session list directly from `<app_dir>/profiles/*/sessions.json`
    /// if `gato serve` is not reachable yet.
    pub fn fallback_read_sessions_from_disk(&self) -> SessionsEnvelope {
        read_sessions_from_disk(&self.app_dir)
    }

    /// Async wrapper running [`read_sessions_from_disk_with_live_overlay`] off the
    /// Tokio worker thread (optionally overlaying live `muxd` pane liveness).
    pub async fn fallback_read_sessions_from_disk_async(
        &self,
        live_mux_panes: Option<Vec<PaneStatusMeta>>,
    ) -> SessionsEnvelope {
        let dir = self.app_dir.clone();
        tokio::task::spawn_blocking(move || {
            read_sessions_from_disk_with_live_overlay(&dir, live_mux_panes.as_deref())
        })
        .await
        .unwrap_or_default()
    }

    /// Look up a single session's metadata from disk (`<app_dir>/profiles/*/sessions.json`),
    /// used as a fallback by `DirectPty` when launching an agent without daemon/tmux.
    pub fn lookup_session_from_disk(&self, session_id: &str) -> Option<GatoSession> {
        if parse_remote_session_id(session_id).is_some() {
            if let Some(ref mgr) = self.remote_machines {
                return mgr.lookup_cached_session(session_id);
            }
            return None;
        }
        read_sessions_from_disk(&self.app_dir)
            .sessions
            .into_iter()
            .find(|s| s.id == session_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_remote_transcript(
        &self,
        session_id: &str,
        tool: &str,
        project_path: &str,
        acp_session_id: Option<&str>,
        artifact_dir: Option<&str>,
        since_fp_base: Option<&str>,
        max_bytes: u64,
    ) -> Option<RemoteTranscriptResult> {
        let (host, remote_id) = parse_remote_session_id(session_id)?;
        let mgr = self.remote_machines.as_ref()?;
        mgr.fetch_remote_transcript(
            &host,
            &remote_id,
            tool,
            project_path,
            acp_session_id,
            artifact_dir,
            since_fp_base,
            max_bytes,
        )
        .await
    }

    // ========================================================================
    // Remote Session Forking (Daemon Tunnel + SSH CLI Fallback)
    // ========================================================================

    async fn fork_remote_session(
        &self,
        host: &str,
        remote_id: &str,
        composite_id: &str,
        title: Option<String>,
    ) -> Result<GatoSession> {
        let mgr = self
            .remote_machines
            .as_ref()
            .ok_or_else(|| anyhow!("Remote machine manager unavailable for '{host}'"))?;

        let source = match mgr.lookup_cached_session(composite_id) {
            Some(s) => s,
            None => {
                let refreshed = mgr.fetch_all_connected_sessions().await;
                refreshed
                    .into_iter()
                    .find(|s| s.id == composite_id)
                    .ok_or_else(|| {
                        anyhow!("Remote session '{composite_id}' not found on '{host}'")
                    })?
            }
        };

        let fork_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if source.title.trim().is_empty() {
                    format!("{remote_id} (fork)")
                } else {
                    format!("{} (fork)", source.title.trim())
                }
            });

        if let Some(ep) = mgr.get_endpoint_for_host(host).await {
            let payload = CreateSessionPayload {
                title: Some(fork_title.clone()),
                path: source.project_path.clone(),
                tool: source.tool.clone(),
                group: String::new(),
                yolo_mode: source.yolo_mode,
                profile: (!source.profile.trim().is_empty()).then_some(source.profile.clone()),
                view: Some(source.view.clone()),
                fork_from: Some(remote_id.to_string()),
                ..Default::default()
            };
            let url = format!("{}/api/sessions", ep.base_url);
            let mut req = self.client.post(&url).json(&payload);
            if let Some(ref tok) = ep.token {
                req = req.bearer_auth(tok);
            }
            if let Ok(resp) = req.send().await {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    let created: GatoSession = serde_json::from_str(&text).with_context(|| {
                        format!("Invalid JSON from remote '{host}' POST /api/sessions (fork)")
                    })?;
                    let group_label = mgr.group_label_for_host(host);
                    return Ok(tag_remote_session_with_group(
                        host,
                        Some(&group_label),
                        created,
                    ));
                }
                let (error_code, message) = extract_error_code_and_message(&text);
                let detail = message.unwrap_or(text);
                if !should_fallback_to_cli_fork(status, error_code.as_deref(), &detail)
                    && !matches!(
                        status,
                        StatusCode::NOT_FOUND
                            | StatusCode::METHOD_NOT_ALLOWED
                            | StatusCode::NOT_IMPLEMENTED
                    )
                {
                    bail!("Remote '{host}' fork failed ({status}): {}", detail.trim());
                }
            }
        }

        // CLI fallback over SSH (`gato add <path> --fork-from <remote_id>`)
        let existing_ids: HashSet<String> = mgr
            .fetch_all_connected_sessions()
            .await
            .into_iter()
            .filter(|s| s.remote_machine_host.as_deref() == Some(host))
            .map(|s| s.id)
            .collect();

        mgr.cli_fork_session(
            host,
            remote_id,
            (!source.profile.trim().is_empty()).then_some(source.profile.as_str()),
            &source.project_path,
            Some(&fork_title),
            "",
            source.yolo_mode,
        )
        .await?;

        for _ in 0..10 {
            let refreshed = mgr.fetch_all_connected_sessions().await;
            let host_sessions: Vec<GatoSession> = refreshed
                .into_iter()
                .filter(|s| s.remote_machine_host.as_deref() == Some(host))
                .collect();
            if let Some(created) = pick_newly_forked_session(
                host_sessions,
                &existing_ids,
                &source.project_path,
                &source.tool,
            ) {
                return Ok(created);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        bail!("Remote fork succeeded on '{host}', but new session has not appeared yet")
    }

    // ========================================================================
    // Prompt Queue, Usage & Workspace File Checkpoints (#13)
    // ========================================================================

    async fn send_empty_ok_checked<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> std::result::Result<(), BridgeHttpError> {
        let resp = self
            .send_request(method, path, body)
            .await
            .map_err(BridgeHttpError::Transport)?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let (error_code, message) = extract_error_code_and_message(&text);
            return Err(BridgeHttpError::Api {
                status,
                error_code,
                message: message.unwrap_or(text),
            });
        }
        Ok(())
    }

    pub async fn list_prompt_queue(&self, session_id: &str) -> Result<PromptQueueResponse> {
        let path = format!("/api/sessions/{}/queue", url_encode(session_id));
        match self
            .request_json_checked::<serde_json::Value, ()>(Method::GET, &path, None)
            .await
        {
            Ok(val) => {
                let items: Vec<PromptQueueItem> = if let Some(arr) = val.as_array() {
                    serde_json::from_value(serde_json::Value::Array(arr.clone()))
                        .unwrap_or_default()
                } else if let Some(arr) = val.get("items").and_then(|v| v.as_array()) {
                    serde_json::from_value(serde_json::Value::Array(arr.clone()))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                Ok(PromptQueueResponse { items })
            }
            Err(err) if should_fallback_route_or_offline(&err) => {
                let queues = self.local_prompt_queues.read().await;
                let items = queues.get(session_id).cloned().unwrap_or_default();
                Ok(PromptQueueResponse { items })
            }
            Err(err) => Err(err.into_anyhow(&Method::GET, &path)),
        }
    }

    pub async fn enqueue_prompt(
        &self,
        session_id: &str,
        prompt: &str,
    ) -> Result<EnqueuePromptResponse> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            bail!("Queued prompt cannot be empty");
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = self.queue_seq.fetch_add(1, Ordering::Relaxed);
        let minted_id = format!("q-{now_ms}-{seq}");
        let created_at = format_unix_secs_iso8601((now_ms / 1000) as u64);

        let body = serde_json::json!({
            "id": minted_id,
            "text": prompt,
            "created_at": created_at,
        });
        let path = format!("/api/sessions/{}/queue", url_encode(session_id));
        match self
            .request_json_checked::<serde_json::Value, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(val) => {
                let item_val = val.get("item").cloned().unwrap_or(val);
                let item: PromptQueueItem =
                    serde_json::from_value(item_val).unwrap_or_else(|_| PromptQueueItem {
                        id: minted_id,
                        prompt: prompt.to_string(),
                        created_at: Some(created_at),
                    });
                Ok(EnqueuePromptResponse { item })
            }
            Err(err) if should_fallback_route_or_offline(&err) => {
                let item = PromptQueueItem {
                    id: minted_id,
                    prompt: prompt.to_string(),
                    created_at: Some(created_at),
                };
                self.local_prompt_queues
                    .write()
                    .await
                    .entry(session_id.to_string())
                    .or_default()
                    .push(item.clone());
                Ok(EnqueuePromptResponse { item })
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn update_queued_prompt(
        &self,
        session_id: &str,
        item_id: &str,
        prompt: &str,
    ) -> Result<OkResponse> {
        if prompt.trim().is_empty() {
            bail!("Queued prompt cannot be empty");
        }
        let body = serde_json::json!({ "text": prompt });
        let path = format!(
            "/api/sessions/{}/queue/{}",
            url_encode(session_id),
            url_encode(item_id)
        );
        match self
            .send_empty_ok_checked(Method::PATCH, &path, Some(&body))
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err) if should_fallback_route_or_offline(&err) => {
                let mut queues = self.local_prompt_queues.write().await;
                if let Some(items) = queues.get_mut(session_id) {
                    if let Some(row) = items.iter_mut().find(|i| i.id == item_id) {
                        row.prompt = prompt.to_string();
                        return Ok(OkResponse { ok: true });
                    }
                }
                bail!("Queued prompt '{item_id}' not found")
            }
            Err(err) => Err(err.into_anyhow(&Method::PATCH, &path)),
        }
    }

    pub async fn delete_queued_prompt(
        &self,
        session_id: &str,
        item_id: &str,
    ) -> Result<OkResponse> {
        let path = format!(
            "/api/sessions/{}/queue/{}",
            url_encode(session_id),
            url_encode(item_id)
        );
        match self
            .send_empty_ok_checked::<()>(Method::DELETE, &path, None)
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err) if should_fallback_route_or_offline(&err) => {
                let mut queues = self.local_prompt_queues.write().await;
                if let Some(items) = queues.get_mut(session_id) {
                    items.retain(|i| i.id != item_id);
                }
                Ok(OkResponse { ok: true })
            }
            Err(err) => Err(err.into_anyhow(&Method::DELETE, &path)),
        }
    }

    pub async fn merge_send_prompt_queue(&self, session_id: &str) -> Result<OkResponse> {
        let queued = self.list_prompt_queue(session_id).await?;
        let merged = queued
            .items
            .iter()
            .map(|i| i.prompt.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if merged.is_empty() {
            return Ok(OkResponse { ok: true });
        }

        // Clear both daemon queue and local fallback cache before sending.
        let clear_path = format!("/api/sessions/{}/queue", url_encode(session_id));
        let _ = self
            .send_empty_ok_checked::<()>(Method::DELETE, &clear_path, None)
            .await;
        self.local_prompt_queues.write().await.remove(session_id);

        let is_structured = self
            .lookup_session_from_disk(session_id)
            .is_some_and(|s| s.view == "structured");
        if is_structured {
            if self
                .send_acp_prompt(session_id, &merged, None)
                .await
                .is_ok()
            {
                return Ok(OkResponse { ok: true });
            }
        }
        self.send_session_input(session_id, &merged, true).await?;
        Ok(OkResponse { ok: true })
    }

    pub async fn get_session_usage(&self, session_id: &str) -> Result<SessionUsageResponse> {
        let path = format!("/api/sessions/{}/usage", url_encode(session_id));
        match self
            .request_json_checked::<SessionUsageResponse, ()>(Method::GET, &path, None)
            .await
        {
            Ok(usage) => Ok(usage),
            Err(err) if should_fallback_route_or_offline(&err) => {
                Ok(SessionUsageResponse::default())
            }
            Err(err) => Err(err.into_anyhow(&Method::GET, &path)),
        }
    }

    pub async fn list_workspace_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<WorkspaceCheckpointsResponse> {
        let path = format!("/api/sessions/{}/checkpoints", url_encode(session_id));
        match self
            .request_json_checked::<WorkspaceCheckpointsResponse, ()>(Method::GET, &path, None)
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let app_dir = self.app_dir.clone();
                let sid = session_id.to_string();
                tokio::task::spawn_blocking(move || {
                    workspace_ops::list_workspace_checkpoints_local(&app_dir, &sid)
                })
                .await
                .context("list_workspace_checkpoints local fallback failed")
            }
            Err(err) if should_fallback_route_or_offline(&err) => {
                Ok(WorkspaceCheckpointsResponse::default())
            }
            Err(err) => Err(err.into_anyhow(&Method::GET, &path)),
        }
    }

    pub async fn create_workspace_checkpoint(
        &self,
        session_id: &str,
        label: Option<&str>,
    ) -> Result<CreateCheckpointResponse> {
        let body = serde_json::json!({ "label": label });
        let path = format!("/api/sessions/{}/checkpoints", url_encode(session_id));
        match self
            .request_json_checked::<CreateCheckpointResponse, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let app_dir = self.app_dir.clone();
                let sid = session_id.to_string();
                let label_owned = label.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::create_workspace_checkpoint_local(
                        &app_dir,
                        &sid,
                        &repo,
                        label_owned.as_deref(),
                    )
                })
                .await
                .context("create_workspace_checkpoint local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn restore_workspace_checkpoint(
        &self,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<RestoreCheckpointResponse> {
        let path = format!(
            "/api/sessions/{}/checkpoints/{}/restore",
            url_encode(session_id),
            url_encode(checkpoint_id)
        );
        match self
            .request_json_checked::<RestoreCheckpointResponse, ()>(Method::POST, &path, None)
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let app_dir = self.app_dir.clone();
                let sid = session_id.to_string();
                let cid = checkpoint_id.to_string();
                tokio::task::spawn_blocking(move || {
                    workspace_ops::restore_workspace_checkpoint_local(&app_dir, &sid, &repo, &cid)
                })
                .await
                .context("restore_workspace_checkpoint local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    // ========================================================================
    // Git Write & PR / CI Actions (#13 Section A.2 & B)
    // ========================================================================

    pub async fn git_stage(
        &self,
        session_id: &str,
        file_path: Option<&str>,
        hunk_patch: Option<&str>,
        all: bool,
    ) -> Result<OkResponse> {
        let body = serde_json::json!({
            "path": file_path,
            "hunk_patch": hunk_patch,
            "all": all,
        });
        let path = format!("/api/sessions/{}/git/stage", url_encode(session_id));
        match self
            .send_empty_ok_checked(Method::POST, &path, Some(&body))
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let fp = file_path.map(str::to_string);
                let hp = hunk_patch.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_stage_local(&repo, fp.as_deref(), hp.as_deref(), all)
                })
                .await
                .context("git_stage local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn git_unstage(
        &self,
        session_id: &str,
        file_path: Option<&str>,
        hunk_patch: Option<&str>,
        all: bool,
    ) -> Result<OkResponse> {
        let body = serde_json::json!({
            "path": file_path,
            "hunk_patch": hunk_patch,
            "all": all,
        });
        let path = format!("/api/sessions/{}/git/unstage", url_encode(session_id));
        match self
            .send_empty_ok_checked(Method::POST, &path, Some(&body))
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let fp = file_path.map(str::to_string);
                let hp = hunk_patch.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_unstage_local(&repo, fp.as_deref(), hp.as_deref(), all)
                })
                .await
                .context("git_unstage local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn git_discard(
        &self,
        session_id: &str,
        file_path: &str,
        hunk_patch: Option<&str>,
    ) -> Result<OkResponse> {
        let body = serde_json::json!({
            "path": file_path,
            "hunk_patch": hunk_patch,
        });
        let path = format!("/api/sessions/{}/git/discard", url_encode(session_id));
        match self
            .send_empty_ok_checked(Method::POST, &path, Some(&body))
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let fp = file_path.to_string();
                let hp = hunk_patch.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_discard_local(&repo, &fp, hp.as_deref())
                })
                .await
                .context("git_discard local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn git_commit(
        &self,
        session_id: &str,
        message: &str,
        amend: bool,
    ) -> Result<GitCommitResponse> {
        let body = serde_json::json!({
            "message": message,
            "amend": amend,
        });
        let path = format!("/api/sessions/{}/git/commit", url_encode(session_id));
        match self
            .request_json_checked::<GitCommitResponse, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let msg = message.to_string();
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_commit_local(&repo, &msg, amend)
                })
                .await
                .context("git_commit local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn git_push(
        &self,
        session_id: &str,
        force_with_lease: bool,
        set_upstream: bool,
    ) -> Result<GitPushResponse> {
        let body = serde_json::json!({
            "force_with_lease": force_with_lease,
            "set_upstream": set_upstream,
        });
        let path = format!("/api/sessions/{}/git/push", url_encode(session_id));
        match self
            .request_json_checked::<GitPushResponse, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_push_local(&repo, force_with_lease, set_upstream)
                })
                .await
                .context("git_push local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn git_get_conflicts(&self, session_id: &str) -> Result<GitConflictsResponse> {
        let path = format!("/api/sessions/{}/git/conflicts", url_encode(session_id));
        match self
            .request_json_checked::<GitConflictsResponse, ()>(Method::GET, &path, None)
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                tokio::task::spawn_blocking(move || workspace_ops::git_get_conflicts_local(&repo))
                    .await
                    .context("git_get_conflicts local fallback failed")?
            }
            Err(err) if should_fallback_route_or_offline(&err) => {
                Ok(GitConflictsResponse::default())
            }
            Err(err) => Err(err.into_anyhow(&Method::GET, &path)),
        }
    }

    pub async fn git_get_pr_checks(&self, session_id: &str) -> Result<GitPrChecksResponse> {
        let path = format!("/api/sessions/{}/git/pr-checks", url_encode(session_id));
        match self
            .request_json_checked::<GitPrChecksResponse, ()>(Method::GET, &path, None)
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                tokio::task::spawn_blocking(move || workspace_ops::git_get_pr_checks_local(&repo))
                    .await
                    .context("git_get_pr_checks local fallback failed")?
            }
            Err(err) if should_fallback_route_or_offline(&err) => {
                Ok(GitPrChecksResponse::default())
            }
            Err(err) => Err(err.into_anyhow(&Method::GET, &path)),
        }
    }

    pub async fn git_get_failed_check_logs(
        &self,
        session_id: &str,
        run_id: Option<u64>,
    ) -> Result<GitFailedCheckLogsResponse> {
        let mut path = format!(
            "/api/sessions/{}/git/failed-check-logs",
            url_encode(session_id)
        );
        if let Some(id) = run_id {
            path.push_str(&format!("?run_id={id}"));
        }
        match self
            .request_json_checked::<GitFailedCheckLogsResponse, ()>(Method::GET, &path, None)
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_get_failed_check_logs_local(&repo, run_id)
                })
                .await
                .context("git_get_failed_check_logs local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::GET, &path)),
        }
    }

    pub async fn git_create_pr(
        &self,
        session_id: &str,
        title: &str,
        body_text: Option<&str>,
        base: Option<&str>,
        draft: bool,
    ) -> Result<GitCreatePrResponse> {
        let body = serde_json::json!({
            "title": title,
            "body": body_text,
            "base": base,
            "draft": draft,
        });
        let path = format!("/api/sessions/{}/git/pr/create", url_encode(session_id));
        match self
            .request_json_checked::<GitCreatePrResponse, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let title_owned = title.to_string();
                let body_owned = body_text.map(str::to_string);
                let base_owned = base.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_create_pr_local(
                        &repo,
                        &title_owned,
                        body_owned.as_deref(),
                        base_owned.as_deref(),
                        draft,
                    )
                })
                .await
                .context("git_create_pr local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    pub async fn git_merge_pr(
        &self,
        session_id: &str,
        method: Option<&str>,
        delete_branch: bool,
    ) -> Result<GitMergePrResponse> {
        let body = serde_json::json!({
            "method": method,
            "delete_branch": delete_branch,
        });
        let path = format!("/api/sessions/{}/git/pr/merge", url_encode(session_id));
        match self
            .request_json_checked::<GitMergePrResponse, _>(Method::POST, &path, Some(&body))
            .await
        {
            Ok(res) => Ok(res),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let repo = self.resolve_local_session_project_path(session_id).await?;
                let method_owned = method.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    workspace_ops::git_merge_pr_local(&repo, method_owned.as_deref(), delete_branch)
                })
                .await
                .context("git_merge_pr local fallback failed")?
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }

    // ========================================================================
    // Desktop Control Center, Settings, Sounds, Caffeinate, Meta & Hibernate
    // ========================================================================

    pub async fn get_settings_schema(&self) -> Result<serde_json::Value> {
        match self
            .get_json::<serde_json::Value>("/api/settings/schema")
            .await
        {
            Ok(v) => Ok(v),
            Err(err) => {
                tracing::debug!(error = %err, "Daemon /api/settings/schema unavailable; returning empty list");
                Ok(serde_json::json!([]))
            }
        }
    }

    pub async fn update_setting(&self, key: &str, value: serde_json::Value) -> Result<OkResponse> {
        let patch = workspace_ops::build_settings_patch_json(key, value.clone())?;
        match self
            .request_json_checked::<serde_json::Value, _>(
                Method::PATCH,
                "/api/settings",
                Some(&patch),
            )
            .await
        {
            Ok(_) => Ok(OkResponse { ok: true }),
            Err(err) if should_fallback_route_or_offline(&err) => {
                let app_dir = self.app_dir.clone();
                let key_owned = key.to_string();
                tokio::task::spawn_blocking(move || {
                    workspace_ops::update_local_config_toml_setting(&app_dir, &key_owned, &value)
                })
                .await
                .context("local config.toml update failed")??;
                Ok(OkResponse { ok: true })
            }
            Err(err) => Err(err.into_anyhow(&Method::PATCH, "/api/settings")),
        }
    }

    pub async fn list_mcp_servers(&self) -> Result<serde_json::Value> {
        match self.get_json::<serde_json::Value>("/api/mcp/servers").await {
            Ok(v) => Ok(v),
            Err(err) => {
                tracing::debug!(error = %err, "Daemon /api/mcp/servers unavailable");
                Ok(serde_json::json!({
                    "effective": [],
                    "keptOnRemoval": [],
                    "conflicts": [],
                    "offline": true
                }))
            }
        }
    }

    pub async fn list_skills(&self) -> Result<serde_json::Value> {
        match self.get_json::<serde_json::Value>("/api/skills").await {
            Ok(v) => Ok(v),
            Err(err) => {
                tracing::debug!(error = %err, "Daemon /api/skills unavailable");
                Ok(serde_json::json!({
                    "skills": [],
                    "roots": [],
                    "offline": true
                }))
            }
        }
    }

    pub async fn list_plugins(&self) -> Result<serde_json::Value> {
        match self.get_json::<serde_json::Value>("/api/plugins").await {
            Ok(v) => Ok(v),
            Err(err) => {
                tracing::debug!(error = %err, "Daemon /api/plugins unavailable");
                Ok(serde_json::json!({
                    "plugins": [],
                    "load_errors": [],
                    "offline": true
                }))
            }
        }
    }

    pub async fn get_fleet_status(&self) -> Result<serde_json::Value> {
        match self.get_json::<serde_json::Value>("/api/fleet").await {
            Ok(v) => Ok(v),
            Err(err) => {
                tracing::debug!(error = %err, "Daemon /api/fleet unavailable");
                Ok(serde_json::json!({
                    "conflicts": [],
                    "sessions": [],
                    "offline": true
                }))
            }
        }
    }

    pub async fn get_caffeinate_status(
        &self,
        desktop_caffeinate: &DesktopCaffeinate,
    ) -> Result<CaffeinateStatus> {
        let local_active = desktop_caffeinate.is_active();
        if let Ok(about) = self.get_json::<serde_json::Value>("/api/about").await {
            if let Some(si) = about.get("sleep_inhibit") {
                let enabled = si
                    .get("prevent_sleep_enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || local_active;
                let active = si
                    .get("currently_held")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || local_active;
                return Ok(CaffeinateStatus { enabled, active });
            }
        }
        let app_dir = self.app_dir.clone();
        let cfg_enabled =
            tokio::task::spawn_blocking(move || workspace_ops::read_local_prevent_sleep(&app_dir))
                .await
                .unwrap_or(false);
        Ok(CaffeinateStatus {
            enabled: cfg_enabled || local_active,
            active: local_active,
        })
    }

    pub async fn set_caffeinate_enabled(
        &self,
        enabled: bool,
        desktop_caffeinate: &DesktopCaffeinate,
    ) -> Result<CaffeinateStatus> {
        let _ = self
            .update_setting(
                "session.prevent_sleep_when_active",
                serde_json::json!(enabled),
            )
            .await;
        let local_active = desktop_caffeinate.set_enabled(enabled);
        Ok(CaffeinateStatus {
            enabled,
            active: enabled && local_active,
        })
    }

    pub async fn list_notification_sounds(&self) -> Result<NotificationSoundsResponse> {
        let app_dir = self.app_dir.clone();
        let mut local = tokio::task::spawn_blocking(move || {
            workspace_ops::list_notification_sounds_local(&app_dir)
        })
        .await
        .unwrap_or_default();
        if let Ok(daemon_sounds) = self.get_json::<Vec<String>>("/api/sounds").await {
            if !daemon_sounds.is_empty() {
                for s in daemon_sounds {
                    if !local.sounds.contains(&s) {
                        local.sounds.push(s);
                    }
                }
                local.sounds.sort();
                if local.selected.is_empty() {
                    local.selected = local.sounds.first().cloned().unwrap_or_default();
                }
            }
        }
        Ok(local)
    }

    pub async fn set_session_checkpoint_meta(
        &self,
        session_id: &str,
        comment: Option<&str>,
        workspace_status: Option<&str>,
    ) -> Result<OkResponse> {
        let body = serde_json::json!({
            "comment": comment,
            "workspace_status": workspace_status,
        });
        let path = format!("/api/sessions/{}/checkpoint-meta", url_encode(session_id));
        match self
            .send_empty_ok_checked(Method::PATCH, &path, Some(&body))
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err)
                if parse_remote_session_id(session_id).is_none()
                    && should_fallback_route_or_offline(&err) =>
            {
                let app_dir = self.app_dir.clone();
                let sid = session_id.to_string();
                let comment_owned = comment.map(str::to_string);
                let status_owned = workspace_status.map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    update_local_session_checkpoint_meta_on_disk(
                        &app_dir,
                        &sid,
                        comment_owned.as_deref(),
                        status_owned.as_deref(),
                    )
                })
                .await
                .context("local checkpoint-meta fallback failed")??;
                Ok(OkResponse { ok: true })
            }
            Err(err) => Err(err.into_anyhow(&Method::PATCH, &path)),
        }
    }

    pub async fn hibernate_session(&self, session_id: &str) -> Result<OkResponse> {
        let path = format!("/api/sessions/{}/hibernate", url_encode(session_id));
        match self
            .send_empty_ok_checked::<()>(Method::POST, &path, None)
            .await
        {
            Ok(()) => Ok(OkResponse { ok: true }),
            Err(err) if should_fallback_route_or_offline(&err) => {
                // Older daemon or offline fallback: gracefully stop the session while
                // preserving captured agent_session_id for instant resume on next click.
                let _ = self.stop_session(session_id).await;
                Ok(OkResponse { ok: true })
            }
            Err(err) => Err(err.into_anyhow(&Method::POST, &path)),
        }
    }
}

/// Build an ACP attachment JSON object supporting `"image"`, `"resource"`, and `"audio"`.
pub(crate) fn build_acp_attachment_payload(img: &AcpPromptImage) -> Option<serde_json::Value> {
    let (data_url_mime, stripped) = uploads::strip_data_url_base64(&img.data_base64);
    if stripped.is_empty() {
        return None;
    }

    let raw_mime = img.mime_type.trim();
    let mime = if !raw_mime.is_empty() {
        raw_mime.to_ascii_lowercase()
    } else if let Some(m) = data_url_mime {
        m.to_ascii_lowercase()
    } else if let Some(ref name) = img.name {
        uploads::infer_mime_and_is_image(name, None, None).0
    } else {
        "image/png".to_string()
    };

    let kind = match img
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("image") => "image",
        Some("audio") => "audio",
        Some("resource") => "resource",
        _ => {
            if mime.starts_with("image/") {
                "image"
            } else if mime.starts_with("audio/") {
                "audio"
            } else {
                "resource"
            }
        }
    };

    Some(serde_json::json!({
        "kind": kind,
        "mime_type": mime,
        "data": stripped,
        "name": img.name,
    }))
}

fn should_fallback_route_or_offline(err: &BridgeHttpError) -> bool {
    match err {
        BridgeHttpError::Transport(inner) => !is_post_send_reqwest_timeout(inner),
        BridgeHttpError::Api {
            status, error_code, ..
        } => {
            matches!(
                *status,
                StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
                    | StatusCode::NOT_IMPLEMENTED
            ) || (error_code.is_none()
                && matches!(
                    *status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                ))
        }
    }
}

enum SessionLocation {
    Local {
        project_path: PathBuf,
    },
    RemoteSynced {
        host: String,
        project_path: String,
        has_daemon_tunnel: bool,
    },
    UnmanagedSsh {
        host: String,
        project_path: String,
    },
}

fn expand_local_tilde_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return dirs::home_dir();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return dirs::home_dir().map(|h| h.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

fn update_local_session_checkpoint_meta_on_disk(
    app_dir: &Path,
    session_id: &str,
    comment: Option<&str>,
    workspace_status: Option<&str>,
) -> Result<()> {
    let profiles_dir = app_dir.join("profiles");
    let entries = fs::read_dir(&profiles_dir).context("Cannot open profiles directory")?;
    for entry in entries.flatten() {
        let sess_path = entry.path().join("sessions.json");
        let Ok(raw) = fs::read_to_string(&sess_path) else {
            continue;
        };
        let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(arr) = val.as_array_mut() else {
            continue;
        };
        let mut updated = false;
        for item in arr.iter_mut() {
            if item.get("id").and_then(|v| v.as_str()) == Some(session_id) {
                if let Some(obj) = item.as_object_mut() {
                    match comment {
                        Some(c) if !c.trim().is_empty() => {
                            obj.insert("comment".to_string(), serde_json::json!(c));
                        }
                        _ => {
                            obj.remove("comment");
                        }
                    }
                    match workspace_status {
                        Some(ws) if !ws.trim().is_empty() => {
                            obj.insert("workspace_status".to_string(), serde_json::json!(ws));
                        }
                        _ => {
                            obj.remove("workspace_status");
                        }
                    }
                    updated = true;
                    break;
                }
            }
        }
        if updated {
            let serialized = serde_json::to_string_pretty(&val)?;
            fs::write(&sess_path, serialized)?;
            return Ok(());
        }
    }
    bail!("Session '{session_id}' not found on disk")
}

/// Strictly check whether a JSON body returned by `GET /api/about` belongs to a
/// real `gato serve` daemon (preventing false adoption of an unrelated service
/// listening on port 8080).
pub(crate) fn is_gato_about_json(body: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.contains_key("auth_mode")
        || obj.contains_key("build_flavor")
        || obj.contains_key("acp_replay_events")
        || obj.contains_key("behind_tunnel")
    {
        return true;
    }
    let has_version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    has_version
        && (obj.contains_key("auth_required")
            || obj.contains_key("profile")
            || obj.contains_key("profiles")
            || obj.contains_key("app"))
}

/// Pure, mockable helper deciding whether to spawn `gato serve --daemon` on its
/// default port (`Ok(None)`) or an alternate free loopback port (`Ok(Some(port))`).
fn pick_daemon_spawn_port_with<FCheck, FAlloc>(
    preferred_port: u16,
    mut is_port_free: FCheck,
    mut alloc_ephemeral: FAlloc,
) -> Option<u16>
where
    FCheck: FnMut(u16) -> bool,
    FAlloc: FnMut() -> Option<u16>,
{
    if is_port_free(preferred_port) {
        return None;
    }
    for _ in 0..8 {
        if let Some(port) = alloc_ephemeral() {
            if port != 0 && port != preferred_port {
                return Some(port);
            }
        }
    }
    None
}

/// Return `None` if `127.0.0.1:8080` is free (so `gato serve` binds the standard
/// default port), or pick an ephemeral free loopback port if another non-Gato
/// process already holds port 8080.
pub(crate) fn pick_daemon_spawn_port() -> Option<u16> {
    pick_daemon_spawn_port_with(
        DEFAULT_DAEMON_PORT,
        |port| TcpListener::bind(("127.0.0.1", port)).is_ok(),
        || {
            TcpListener::bind(("127.0.0.1", 0))
                .ok()
                .and_then(|l| l.local_addr().ok())
                .map(|addr| addr.port())
        },
    )
}

fn pick_fallback_port_if_default_busy() -> Option<u16> {
    pick_daemon_spawn_port()
}

/// Build profile metadata directly from `<app_dir>/profiles/` in `< 0.1 ms`
/// without waiting for HTTP `GET /api/profiles`.
pub fn read_local_profiles(app_dir: &Path, cfg: &GatoConfigSnapshot) -> Vec<ProfileInfo> {
    config_reader::list_local_profiles(app_dir)
        .into_iter()
        .map(|name| ProfileInfo {
            is_default: name == cfg.default_profile,
            name,
            description: None,
        })
        .collect()
}

/// Read `<app_dir>/workspace-ordering.json` (`{"order": [...]}` or `[...]`)
/// so disk-first hydration matches daemon sidebar ordering with zero jump.
pub fn read_workspace_ordering_from_disk(app_dir: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(app_dir.join("workspace-ordering.json")) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let arr = val
        .get("order")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array());
    arr.map(|items| {
        items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    })
    .unwrap_or_default()
}

/// Read live agent status (`Running` / `Waiting` / `Idle`) from the hook
/// sidecar `/tmp/aoe-hooks-<euid>/<instance_id>/status`, validating path safety
/// and Unix ownership identically to `read_hook_sidecar_session_id`.
fn read_hook_status_sidecar(hook_base_dir: &Path, instance_id: &str) -> Option<&'static str> {
    if !is_safe_instance_id(instance_id) {
        return None;
    }
    let base_meta = fs::symlink_metadata(hook_base_dir).ok()?;
    if !base_meta.file_type().is_dir() {
        return None;
    }
    let inst_dir = hook_base_dir.join(instance_id);
    let dir_meta = fs::symlink_metadata(&inst_dir).ok()?;
    if !dir_meta.file_type().is_dir() {
        return None;
    }
    let file_path = inst_dir.join("status");
    let file_meta = fs::symlink_metadata(&file_path).ok()?;
    if !file_meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let my_uid = unsafe { libc::geteuid() };
        if base_meta.uid() != my_uid || dir_meta.uid() != my_uid || file_meta.uid() != my_uid {
            return None;
        }
    }
    let mut file = fs::File::open(&file_path).ok()?;
    let mut buf = Vec::with_capacity(32);
    file.by_ref().take(64).read_to_end(&mut buf).ok()?;
    let raw = std::str::from_utf8(&buf).ok()?.trim();
    match raw.to_ascii_lowercase().as_str() {
        "running" => Some("Running"),
        "waiting" => Some("Waiting"),
        "idle" => Some("Idle"),
        _ => None,
    }
}

/// Look up the persisted `agent_session_id` (falling back to `acp_session_id`)
/// for a session directly from `<app_dir>/profiles/*/sessions.json`.
pub fn lookup_agent_session_id_from_disk(app_dir: &Path, session_id: &str) -> Option<String> {
    for profile in config_reader::list_local_profiles(app_dir) {
        let path = app_dir
            .join("profiles")
            .join(&profile)
            .join("sessions.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) else {
            continue;
        };
        for item in items {
            if item.get("id").and_then(|v| v.as_str()) != Some(session_id) {
                continue;
            }
            for key in ["agent_session_id", "acp_session_id"] {
                if let Some(sid) = item
                    .get(key)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(sid.to_string());
                }
            }
            return None;
        }
    }
    None
}

/// Index live non-dead `muxd` panes by their 8-char session ID suffix (`_<id8>`)
/// in O(P) so overlaying liveness across N sessions is O(N) with zero nested loops.
fn index_live_mux_panes(panes: &[PaneStatusMeta]) -> (HashMap<String, bool>, HashSet<String>) {
    let mut live_agent_by_id8: HashMap<String, bool> = HashMap::with_capacity(panes.len());
    let mut live_term_by_id8: HashSet<String> = HashSet::new();

    for pane in panes {
        if pane.dead {
            continue;
        }
        let Some((_, suffix)) = pane.name.rsplit_once('_') else {
            continue;
        };
        if suffix.is_empty() {
            continue;
        }
        if pane.name.starts_with(TERMINAL_PREFIX)
            || pane.name.starts_with(CONTAINER_TERMINAL_PREFIX)
        {
            live_term_by_id8.insert(suffix.to_string());
        } else if pane.name.starts_with(SESSION_PREFIX) && !pane.name.starts_with(TOOL_PREFIX) {
            live_agent_by_id8.insert(suffix.to_string(), true);
        }
    }
    (live_agent_by_id8, live_term_by_id8)
}

pub fn read_sessions_from_disk(app_dir: &Path) -> SessionsEnvelope {
    read_sessions_from_disk_with_overlay_and_hooks(app_dir, None, None)
}

/// Read all profiles' `sessions.json` + `workspace-ordering.json` directly from
/// disk (~0.3 ms) and overlay live `gato __muxd` pane liveness + agent hook
/// status sidecars (`/tmp/aoe-hooks-<euid>`) so first-frame cold start renders
/// accurate statuses, branches, worktrees, and ordering with zero HTTP wait!
pub fn read_sessions_from_disk_with_live_overlay(
    app_dir: &Path,
    live_mux_panes: Option<&[PaneStatusMeta]>,
) -> SessionsEnvelope {
    let hook_base = default_hook_base_dir();
    read_sessions_from_disk_with_overlay_and_hooks(app_dir, live_mux_panes, hook_base.as_deref())
}

pub(crate) fn read_sessions_from_disk_with_overlay_and_hooks(
    app_dir: &Path,
    live_mux_panes: Option<&[PaneStatusMeta]>,
    hook_base_dir: Option<&Path>,
) -> SessionsEnvelope {
    let (live_agent_by_id8, live_term_by_id8) =
        live_mux_panes.map(index_live_mux_panes).unwrap_or_default();

    let mut sessions = Vec::new();
    for profile in config_reader::list_local_profiles(app_dir) {
        let path = app_dir
            .join("profiles")
            .join(&profile)
            .join("sessions.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) else {
            continue;
        };
        for item in items {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if id.is_empty() {
                continue;
            }
            let id8: String = id.chars().take(8).collect();
            let raw_status = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let mut status = to_pascal_status(raw_status).to_string();
            let ssh_host = item
                .get("ssh_info")
                .and_then(|s| s.get("host"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let ssh_remote_tmux = item
                .get("ssh_info")
                .and_then(|s| s.get("remote_tmux"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let worktree_info = item.get("worktree_info");
            let workspace_info = item.get("workspace_info");
            let branch = worktree_info
                .and_then(|w| w.get("branch"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    workspace_info
                        .and_then(|w| w.get("branch"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                });
            let main_repo_path = worktree_info
                .and_then(|w| w.get("main_repo_path"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    workspace_info
                        .and_then(|w| w.get("main_repo_path"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                });
            let base_branch = worktree_info
                .and_then(|w| w.get("base_branch"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let base_branch_override = item
                .get("base_branch_override")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let has_managed_worktree = worktree_info
                .and_then(|w| w.get("managed_by_aoe"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let workspace_repos: Vec<WorkspaceRepoSummary> = workspace_info
                .and_then(|w| w.get("repos"))
                .and_then(|r| r.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| {
                            Some(WorkspaceRepoSummary {
                                name: r.get("name")?.as_str()?.to_string(),
                                source_path: r
                                    .get("source_path")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                                branch: r
                                    .get("branch")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let has_cleanable_worktree = has_managed_worktree || !workspace_repos.is_empty();
            let is_sandboxed = item
                .get("sandbox_info")
                .and_then(|s| s.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let scratch = item
                .get("scratch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let last_error = item
                .get("last_error")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let dormant = item
                .get("dormant")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let tool = item
                .get("tool")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let agent_session_id = item
                .get("agent_session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let swarm_active = crate::antigravity_swarm::is_antigravity_swarm_active_for_session(
                &id,
                &tool,
                ssh_host.as_deref(),
                agent_session_id,
            );

            // Overlay live `muxd` pane liveness & fresh agent hook status when available.
            let has_live_mux_agent = live_agent_by_id8.contains_key(&id8);
            let has_terminal = live_term_by_id8.contains(&id8);
            if has_live_mux_agent {
                if let Some(hook_status) =
                    hook_base_dir.and_then(|base| read_hook_status_sidecar(base, &id))
                {
                    status = hook_status.to_string();
                } else if matches!(status.as_str(), "Stopped" | "Unknown") {
                    status = "Idle".to_string();
                }
            }

            sessions.push(GatoSession {
                id,
                title: item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                project_path: item
                    .get("project_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                group_path: item
                    .get("group_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                tool,
                status,
                dormant,
                yolo_mode: item
                    .get("yolo_mode")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                created_at: item
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                last_accessed_at: item
                    .get("last_accessed_at")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                idle_entered_at: item
                    .get("idle_entered_at")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                last_error,
                branch,
                main_repo_path,
                base_branch,
                base_branch_override,
                is_sandboxed,
                ssh_host,
                ssh_remote_tmux,
                scratch,
                favorited: item.get("favorited_at").is_some_and(|v| !v.is_null()),
                archived_at: item
                    .get("archived_at")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                snoozed_until: item
                    .get("snoozed_until")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                trashed_at: item
                    .get("trashed_at")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                pinned_at: item
                    .get("pinned_at")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                unread: item
                    .get("unread")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                color: item
                    .get("color")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                has_managed_worktree,
                has_cleanable_worktree,
                has_terminal,
                workspace_repos,
                view: item
                    .get("view")
                    .and_then(|v| v.as_str())
                    .unwrap_or("terminal")
                    .to_string(),
                acp_session_id: item
                    .get("acp_session_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                swarm_active,
                profile: profile.clone(),
                ..Default::default()
            });
        }
    }
    let workspace_ordering = read_workspace_ordering_from_disk(app_dir);
    SessionsEnvelope {
        sessions,
        workspace_ordering,
    }
}

pub type SharedBridge = Arc<GatoBridge>;

fn should_reconnect_and_retry(method: &Method, err: &reqwest::Error) -> bool {
    if err.is_connect() {
        return true;
    }
    *method == Method::GET && !err.is_decode()
}

/// Run a child command with `.stdin(Stdio::null())`, bounded stdout/stderr
/// draining (256 KiB each), and a hard timeout so hung CLI calls never leak a
/// Tokio blocking worker thread.
fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<(bool, String, String)> {
    run_command_with_stdin_and_timeout(cmd, None, timeout)
}

/// Run a child command with optional piped stdin (written on a dedicated thread
/// so large payloads never deadlock against stdout/stderr buffers), bounded
/// stdout/stderr draining (256 KiB each), and a hard timeout.
fn run_command_with_stdin_and_timeout(
    cmd: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<(bool, String, String)> {
    const MAX_CAPTURE_BYTES: u64 = 256 * 1024;
    let mut child = cmd
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn child process")?;

    let stdin_writer =
        if let (Some(bytes), Some(mut stdin_pipe)) = (stdin_bytes, child.stdin.take()) {
            let owned = bytes.to_vec();
            Some(std::thread::spawn(move || {
                use std::io::Write as _;
                let _ = stdin_pipe.write_all(&owned);
                let _ = stdin_pipe.flush();
                drop(stdin_pipe);
            }))
        } else {
            None
        };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stdout_pipe {
            let _ = p.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stderr_pipe {
            let _ = p.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    drop(stdin_writer);
                    drop(out_reader);
                    drop(err_reader);
                    bail!("command timed out after {}s", timeout.as_secs());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(stdin_writer);
                drop(out_reader);
                drop(err_reader);
                return Err(e).context("failed while waiting for child process");
            }
        }
    };

    if let Some(writer) = stdin_writer {
        let _ = writer.join();
    }
    let out_bytes = out_reader.join().unwrap_or_default();
    let err_bytes = err_reader.join().unwrap_or_default();
    Ok((
        status.success(),
        String::from_utf8_lossy(&out_bytes).into_owned(),
        String::from_utf8_lossy(&err_bytes).into_owned(),
    ))
}

// ============================================================================
// Agent Chat Bus Local Disk & CLI Fallbacks
// ============================================================================

enum BridgeHttpError {
    Api {
        status: StatusCode,
        error_code: Option<String>,
        message: String,
    },
    Transport(anyhow::Error),
}

impl BridgeHttpError {
    fn into_anyhow(self, method: &Method, path: &str) -> anyhow::Error {
        match self {
            Self::Api {
                status, message, ..
            } => anyhow!("{method} {path} failed ({status}): {message}"),
            Self::Transport(err) => err,
        }
    }
}

fn is_post_send_reqwest_timeout(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|re| re.is_timeout() && !re.is_connect())
    })
}

/// Decide whether a failed mutating chat HTTP request (`POST /api/chat/send` or
/// `POST /api/chat/instruct`) can safely fall back to the local `gato chat` CLI.
///
/// Falls back when the daemon is unreachable / failed to start, when a reverse
/// proxy / unhealthy daemon returned 502/503/504, or when an older daemon does
/// not implement the route (bare 404/405 with no structured Gato error code).
/// Never falls back on structured API validation errors (400/403/404/409) or
/// after a post-send read timeout where the daemon may have already persisted
/// the message.
fn should_fallback_chat_mutation(err: &BridgeHttpError) -> bool {
    match err {
        BridgeHttpError::Transport(inner) => !is_post_send_reqwest_timeout(inner),
        BridgeHttpError::Api {
            status, error_code, ..
        } => {
            matches!(
                *status,
                StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            ) || (error_code.is_none()
                && matches!(
                    *status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                ))
        }
    }
}

fn validate_local_profile_name(profile: &str) -> Result<&str> {
    let trimmed = profile.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        bail!("Invalid profile name '{profile}'");
    }
    Ok(trimmed)
}

fn resolve_local_chat_profile(app_dir: &Path, requested: Option<&str>) -> Result<String> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(validate_local_profile_name(raw)?.to_string());
    }
    let snap = config_reader::load_config_snapshot(app_dir);
    let default_profile = snap.default_profile.trim();
    if !default_profile.is_empty() {
        return Ok(default_profile.to_string());
    }
    Ok(config_reader::list_local_profiles(app_dir)
        .into_iter()
        .next()
        .unwrap_or_else(|| "main".to_string()))
}

#[derive(Deserialize)]
struct ChatSeqOnly {
    seq: u64,
}

fn read_latest_chat_seq_from_dir(profile_dir: &Path) -> Result<u64> {
    let path = profile_dir.join("chat.jsonl");
    let mut file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let file_len = file
        .metadata()
        .with_context(|| format!("stat {}", path.display()))?
        .len();
    if file_len == 0 {
        return Ok(0);
    }

    let window_len = file_len.min(CHAT_TAIL_SEQ_SCAN_BYTES) as usize;
    let window_start = file_len - window_len as u64;
    file.seek(SeekFrom::Start(window_start))
        .with_context(|| format!("seeking {}", path.display()))?;
    let mut buf = vec![0u8; window_len];
    file.read_exact(&mut buf)
        .with_context(|| format!("reading tail of {}", path.display()))?;

    let mut trimmed_end = buf.len();
    while trimmed_end > 0 && buf[trimmed_end - 1].is_ascii_whitespace() {
        trimmed_end -= 1;
    }
    if trimmed_end > 0 {
        let trimmed = &buf[..trimmed_end];
        let candidate = match trimmed.iter().rposition(|&b| b == b'\n') {
            Some(pos) => Some(&trimmed[pos + 1..]),
            None if window_start == 0 => Some(trimmed),
            None => None,
        };
        if let Some(line) = candidate {
            let mut start = 0;
            while start < line.len() && line[start].is_ascii_whitespace() {
                start += 1;
            }
            if let Ok(parsed) = serde_json::from_slice::<ChatSeqOnly>(&line[start..]) {
                return Ok(parsed.seq);
            }
        }
    }

    drop(file);
    let all = read_chat_jsonl_from_dir(profile_dir)?;
    Ok(all.last().map_or(0, |m| m.seq))
}

fn read_chat_jsonl_from_dir(profile_dir: &Path) -> Result<Vec<ChatMessage>> {
    let path = profile_dir.join("chat.jsonl");
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<ChatMessage>(trimmed) {
            Ok(msg) => out.push(msg),
            Err(err) => {
                tracing::warn!(error = %err, "skipping malformed line in local chat.jsonl fallback");
            }
        }
    }
    Ok(out)
}

fn read_chat_cursors_from_dir(profile_dir: &Path) -> HashMap<String, u64> {
    let path = profile_dir.join("chat_cursors.json");
    let Ok(content) = fs::read_to_string(&path) else {
        return HashMap::new();
    };
    if content.trim().is_empty() {
        return HashMap::new();
    }
    serde_json::from_str::<HashMap<String, u64>>(&content).unwrap_or_default()
}

/// Mirror `src/session/chat.rs::compute_unread_counts` in O(peers + msgs).
fn compute_peer_unread_counts(
    peers: &[(&str, Option<&str>, u64)],
    messages: &[ChatMessage],
) -> Vec<usize> {
    if peers.is_empty() || messages.is_empty() {
        return vec![0; peers.len()];
    }

    let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(peers.len());
    let mut peer_groups_lower: Vec<Option<String>> = Vec::with_capacity(peers.len());
    let mut min_cursor = u64::MAX;

    for (idx, &(id, group, cursor)) in peers.iter().enumerate() {
        id_to_idx.insert(id, idx);
        peer_groups_lower.push(group.filter(|g| !g.is_empty()).map(str::to_ascii_lowercase));
        min_cursor = min_cursor.min(cursor);
    }

    let mut unreads = vec![0usize; peers.len()];
    let mut global_bc_seqs: Vec<u64> = Vec::new();
    let mut self_global_bc = vec![0usize; peers.len()];
    let mut group_bc_seqs: HashMap<String, Vec<u64>> = HashMap::new();
    let mut self_group_bc = vec![0usize; peers.len()];

    for m in messages.iter().rev() {
        if m.seq <= min_cursor {
            break;
        }
        match m.to_id.as_deref() {
            Some(to) => {
                if m.from_id != to {
                    if let Some(&idx) = id_to_idx.get(to) {
                        if m.seq > peers[idx].2 {
                            unreads[idx] += 1;
                        }
                    }
                }
            }
            None => match m.to_group.as_deref().filter(|g| !g.is_empty()) {
                Some(group) => {
                    let g_lower = group.to_ascii_lowercase();
                    if let Some(&sender_idx) = id_to_idx.get(m.from_id.as_str()) {
                        if m.seq > peers[sender_idx].2
                            && peer_groups_lower[sender_idx].as_deref() == Some(g_lower.as_str())
                        {
                            self_group_bc[sender_idx] += 1;
                        }
                    }
                    group_bc_seqs.entry(g_lower).or_default().push(m.seq);
                }
                None => {
                    if let Some(&sender_idx) = id_to_idx.get(m.from_id.as_str()) {
                        if m.seq > peers[sender_idx].2 {
                            self_global_bc[sender_idx] += 1;
                        }
                    }
                    global_bc_seqs.push(m.seq);
                }
            },
        }
    }

    global_bc_seqs.reverse();
    if global_bc_seqs.windows(2).any(|w| w[0] > w[1]) {
        global_bc_seqs.sort_unstable();
    }
    for seqs in group_bc_seqs.values_mut() {
        seqs.reverse();
        if seqs.windows(2).any(|w| w[0] > w[1]) {
            seqs.sort_unstable();
        }
    }

    for (idx, &(_, _, cursor)) in peers.iter().enumerate() {
        if !global_bc_seqs.is_empty() {
            let after = global_bc_seqs.len() - global_bc_seqs.partition_point(|&s| s <= cursor);
            unreads[idx] += after.saturating_sub(self_global_bc[idx]);
        }
        if let Some(ref g_lower) = peer_groups_lower[idx] {
            if let Some(seqs) = group_bc_seqs.get(g_lower) {
                let after = seqs.len() - seqs.partition_point(|&s| s <= cursor);
                unreads[idx] += after.saturating_sub(self_group_bc[idx]);
            }
        }
    }

    unreads
}

fn chat_peer_state_rank(state: &str) -> u8 {
    match state {
        "live" => 0,
        "archived" => 1,
        _ => 2,
    }
}

/// Zero-daemon fallback for `GET /api/chat/peers` reading `<app_dir>/profiles/<profile>/`
/// (`sessions.json`, `chat_cursors.json`, and `chat.jsonl`) directly from disk.
pub fn read_chat_peers_from_disk(
    app_dir: &Path,
    include_inactive: bool,
    profile: Option<&str>,
) -> Result<ChatPeersResponse> {
    let resolved_profile = resolve_local_chat_profile(app_dir, profile)?;
    let profile_dir = app_dir.join("profiles").join(&resolved_profile);

    let sessions_path = profile_dir.join("sessions.json");
    let raw_sessions = match fs::read_to_string(&sessions_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ChatPeersResponse {
                profile: resolved_profile,
                peers: Vec::new(),
            });
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", sessions_path.display())),
    };
    let items: Vec<serde_json::Value> = serde_json::from_str(&raw_sessions).unwrap_or_default();

    struct DiskPeerRow {
        id: String,
        title: String,
        tool: String,
        status: String,
        state: &'static str,
        group: String,
        path: String,
        is_structured: bool,
    }

    let mut visible: Vec<DiskPeerRow> = Vec::new();
    for item in items {
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let is_trashed = item
            .get("trashed_at")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if is_trashed {
            continue;
        }
        let is_archived = item
            .get("archived_at")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if !include_inactive && is_archived {
            continue;
        }

        let state = if is_archived { "archived" } else { "live" };
        let status = item
            .get("status")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let is_structured = item
            .get("view")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("structured"));

        visible.push(DiskPeerRow {
            id,
            title: item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            tool: item
                .get("tool")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            status,
            state,
            group: item
                .get("group_path")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            path: item
                .get("project_path")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            is_structured,
        });
    }

    let messages = read_chat_jsonl_from_dir(&profile_dir)?;
    let cursors = read_chat_cursors_from_dir(&profile_dir);
    let peer_keys: Vec<(&str, Option<&str>, u64)> = visible
        .iter()
        .map(|row| {
            let cursor = cursors.get(&row.id).copied().unwrap_or(0);
            let group_opt = (!row.group.is_empty()).then_some(row.group.as_str());
            (row.id.as_str(), group_opt, cursor)
        })
        .collect();
    let unread_counts = compute_peer_unread_counts(&peer_keys, &messages);

    let mut peers: Vec<ChatPeerSummary> = visible
        .into_iter()
        .zip(unread_counts)
        .map(|(row, unread)| ChatPeerSummary {
            id: row.id,
            title: row.title,
            tool: row.tool,
            status: row.status,
            state: row.state.to_string(),
            group: row.group,
            path: row.path,
            is_self: false,
            is_structured: row.is_structured,
            unread,
        })
        .collect();

    peers.sort_by(|a, b| {
        chat_peer_state_rank(&a.state)
            .cmp(&chat_peer_state_rank(&b.state))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(ChatPeersResponse {
        profile: resolved_profile,
        peers,
    })
}

/// Zero-daemon fallback for `GET /api/chat/messages` reading
/// `<app_dir>/profiles/<profile>/chat.jsonl` directly from disk.
pub fn read_chat_messages_from_disk(
    app_dir: &Path,
    peer_id: Option<&str>,
    since_seq: Option<u64>,
    limit: Option<usize>,
    include_broadcasts: Option<bool>,
    profile: Option<&str>,
) -> Result<ChatMessagesResponse> {
    let resolved_profile = resolve_local_chat_profile(app_dir, profile)?;
    let profile_dir = app_dir.join("profiles").join(&resolved_profile);

    let tail_latest = read_latest_chat_seq_from_dir(&profile_dir)?;
    if tail_latest == 0 || since_seq.is_some_and(|since| since >= tail_latest) {
        return Ok(ChatMessagesResponse {
            profile: resolved_profile,
            messages: Vec::new(),
            latest_seq: tail_latest,
        });
    }

    let all = read_chat_jsonl_from_dir(&profile_dir)?;
    let latest_seq = all
        .iter()
        .map(|m| m.seq)
        .max()
        .unwrap_or(tail_latest)
        .max(tail_latest);

    let peer_clean = peer_id.map(str::trim).filter(|s| !s.is_empty());
    let inc_broadcasts = include_broadcasts.unwrap_or(true);
    let eff_limit = limit
        .unwrap_or(DEFAULT_CHAT_MESSAGE_LIMIT)
        .clamp(1, MAX_CHAT_MESSAGE_LIMIT);

    let mut filtered: Vec<ChatMessage> = all
        .into_iter()
        .filter(|m| {
            if let Some(since) = since_seq {
                if m.seq <= since {
                    return false;
                }
            }
            match peer_clean {
                Some(peer) => {
                    m.from_id == peer
                        || m.to_id.as_deref() == Some(peer)
                        || (inc_broadcasts && m.to_id.is_none())
                }
                None => true,
            }
        })
        .collect();

    if filtered.len() > eff_limit {
        let start = filtered.len() - eff_limit;
        filtered.drain(..start);
    }

    Ok(ChatMessagesResponse {
        profile: resolved_profile,
        messages: filtered,
        latest_seq,
    })
}

/// Build `gato [-p <profile>] chat <reply|ask|send|broadcast> ...` CLI arguments
/// mirroring `src/server/api/chat.rs::send_chat_message` for zero-daemon fallback.
fn build_cli_send_chat_args(profile: &str, req: &SendChatPayload) -> Result<Vec<String>> {
    let to_clean = req.to.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let group_from_to = to_clean
        .and_then(|t| t.strip_prefix("@group:"))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let group_clean = req
        .group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(group_from_to);
    let tool_clean = req.tool.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let is_broadcast = req.kind == Some(ChatKind::Broadcast)
        || to_clean.is_some_and(|t| {
            t.eq_ignore_ascii_case("@all")
                || t.eq_ignore_ascii_case("all")
                || t.starts_with("@group:")
        })
        || (to_clean.is_none() && req.reply_to.is_none());

    let mut args = Vec::with_capacity(14);
    if !profile.trim().is_empty() {
        args.push("-p".to_string());
        args.push(profile.trim().to_string());
    }
    args.push("chat".to_string());

    if let Some(parent_seq) = req.reply_to.filter(|_| !is_broadcast) {
        args.push("reply".to_string());
        args.push("--from".to_string());
        args.push("human".to_string());
        if !req.deliver {
            args.push("--no-deliver".to_string());
        }
        if !req.revive {
            args.push("--no-revive".to_string());
        }
        args.push("--json".to_string());
        args.push("--".to_string());
        args.push(parent_seq.to_string());
        args.push("-".to_string());
        return Ok(args);
    }

    if is_broadcast {
        args.push("broadcast".to_string());
        args.push("--from".to_string());
        args.push("human".to_string());
        if let Some(g) = group_clean {
            args.push("--group".to_string());
            args.push(g.to_string());
        }
        if let Some(t) = tool_clean {
            args.push("--tool".to_string());
            args.push(t.to_string());
        }
        if !req.deliver {
            args.push("--no-deliver".to_string());
        }
        args.push("--json".to_string());
        args.push("--".to_string());
        args.push("-".to_string());
        return Ok(args);
    }

    let Some(target) = to_clean else {
        bail!("Specify a target peer (`to`), `reply_to`, or use `kind: \"broadcast\"`");
    };

    if req.kind == Some(ChatKind::Ask) && req.deliver {
        args.push("ask".to_string());
        args.push("--from".to_string());
        args.push("human".to_string());
        args.push("--no-wait".to_string());
        if !req.revive {
            args.push("--no-revive".to_string());
        }
        args.push("--json".to_string());
        args.push("--".to_string());
        args.push(target.to_string());
        args.push("-".to_string());
    } else {
        args.push("send".to_string());
        args.push("--from".to_string());
        args.push("human".to_string());
        if !req.deliver {
            args.push("--no-deliver".to_string());
        }
        if !req.revive {
            args.push("--no-revive".to_string());
        }
        args.push("--json".to_string());
        args.push("--".to_string());
        args.push(target.to_string());
        args.push("-".to_string());
    }

    Ok(args)
}

/// Parse `--json` stdout emitted by `gato chat send`, `gato chat reply`,
/// `gato chat ask --no-wait`, or `gato chat broadcast` into [`SendChatResponse`].
fn parse_cli_send_chat_output(stdout: &str, profile: String) -> Result<SendChatResponse> {
    let trimmed = stdout.trim();
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .with_context(|| format!("failed to parse JSON from `gato chat`: {trimmed}"))?;

    // `gato chat ask --no-wait --json` wraps `{ message, delivery }` under `"sent"`.
    if let Some(sent) = val.get("sent") {
        let message: ChatMessage =
            serde_json::from_value(sent.get("message").cloned().ok_or_else(|| {
                anyhow!("missing `sent.message` in `gato chat ask --json` output")
            })?)
            .context("invalid `sent.message` in `gato chat ask --json` output")?;
        let delivery: Option<DeliveryOutcome> = sent
            .get("delivery")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .context("invalid `sent.delivery` in `gato chat ask --json` output")?;
        return Ok(SendChatResponse {
            profile,
            message,
            delivery,
            recipients: None,
        });
    }

    let message: ChatMessage = serde_json::from_value(
        val.get("message")
            .cloned()
            .ok_or_else(|| anyhow!("missing `message` in `gato chat --json` output"))?,
    )
    .context("invalid `message` in `gato chat --json` output")?;

    let delivery: Option<DeliveryOutcome> = val
        .get("delivery")
        .filter(|v| !v.is_null())
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .context("invalid `delivery` in `gato chat --json` output")?;

    let recipients: Option<Vec<BroadcastRecipientResult>> = val
        .get("recipients")
        .filter(|v| !v.is_null())
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .context("invalid `recipients` in `gato chat --json` output")?;

    Ok(SendChatResponse {
        profile,
        message,
        delivery,
        recipients,
    })
}

fn chat_short_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

fn shell_quote_posix(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'+')
        })
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Format the exact `[gato chat task — talk to "<target>" (<tool>)]` prompt
/// matching `src/session/chat.rs::format_chat_task_prompt`.
fn format_chat_task_prompt_for_target(
    target_id: &str,
    target_title: &str,
    target_tool: &str,
    goal: &str,
) -> String {
    let trimmed_title = target_title.trim();
    let target_label = if trimmed_title.is_empty() {
        chat_short_id(target_id)
    } else {
        trimmed_title
    };
    let peer_arg = if trimmed_title.is_empty() {
        shell_quote_posix(target_id)
    } else {
        shell_quote_posix(trimmed_title)
    };
    let goal_clean = goal.replace("\r\n", "\n").replace('\r', "\n");
    let goal_trimmed = goal_clean.trim();
    format!(
        "[gato chat task — talk to \"{target_label}\" ({target_tool})]\n{goal_trimmed}\nRun `gato chat ask {peer_arg} \"<your question>\"` to ask \"{target_label}\" directly (or `gato chat send` / `gato chat history`), then summarize what you learn for the user."
    )
}

struct LocalPeerMeta {
    id: String,
    title: String,
    tool: String,
    is_archived: bool,
    is_trashed: bool,
}

fn resolve_local_peer_in_list<'a>(
    ident: &str,
    peers: &'a [LocalPeerMeta],
) -> Result<&'a LocalPeerMeta> {
    let needle = ident
        .trim()
        .strip_prefix('@')
        .unwrap_or(ident.trim())
        .trim();
    if needle.is_empty() {
        bail!("Peer identifier cannot be empty");
    }
    if let Some(p) = peers.iter().find(|p| p.id == needle) {
        if p.is_trashed {
            bail!(
                "Session '{}' ({}) is in the trash; restore it before chatting",
                p.title,
                chat_short_id(&p.id)
            );
        }
        return Ok(p);
    }

    let live: Vec<&LocalPeerMeta> = peers
        .iter()
        .filter(|p| !p.is_trashed && !p.is_archived)
        .collect();
    let archived: Vec<&LocalPeerMeta> = peers
        .iter()
        .filter(|p| !p.is_trashed && p.is_archived)
        .collect();

    let needle_lower = needle.to_lowercase();
    let match_sets: [Vec<&LocalPeerMeta>; 7] = [
        live.iter()
            .copied()
            .filter(|p| p.id.starts_with(needle))
            .collect(),
        archived
            .iter()
            .copied()
            .filter(|p| p.id.starts_with(needle))
            .collect(),
        live.iter().copied().filter(|p| p.title == needle).collect(),
        live.iter()
            .copied()
            .filter(|p| p.title.to_lowercase() == needle_lower)
            .collect(),
        live.iter()
            .copied()
            .filter(|p| p.title.to_lowercase().starts_with(&needle_lower))
            .collect(),
        live.iter()
            .copied()
            .filter(|p| p.title.to_lowercase().contains(&needle_lower))
            .collect(),
        archived
            .iter()
            .copied()
            .filter(|p| p.title.to_lowercase() == needle_lower)
            .collect(),
    ];

    for matches in match_sets {
        match matches.len() {
            0 => continue,
            1 => return Ok(matches[0]),
            n => bail!("Ambiguous peer '{ident}' matches {n} sessions"),
        }
    }

    bail!("Peer '{ident}' not found")
}

fn resolve_local_instruct_peers(
    app_dir: &Path,
    profile: &str,
    from_ident: &str,
    to_ident: &str,
) -> Result<(String, String, String, String)> {
    let sessions_path = app_dir.join("profiles").join(profile).join("sessions.json");
    let Ok(raw) = fs::read_to_string(&sessions_path) else {
        if from_ident == to_ident {
            bail!(
                "Cannot ask '{from_ident}' to chat with itself; choose a different target session"
            );
        }
        return Ok((
            from_ident.to_string(),
            to_ident.to_string(),
            to_ident.to_string(),
            "agent".to_string(),
        ));
    };
    let items: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap_or_default();
    let peers: Vec<LocalPeerMeta> = items
        .into_iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.trim().to_string();
            if id.is_empty() {
                return None;
            }
            Some(LocalPeerMeta {
                id,
                title: item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                tool: item
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("agent")
                    .to_string(),
                is_archived: item
                    .get("archived_at")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty()),
                is_trashed: item
                    .get("trashed_at")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty()),
            })
        })
        .collect();

    let source = resolve_local_peer_in_list(from_ident, &peers)?;
    let target = resolve_local_peer_in_list(to_ident, &peers)?;
    if source.id == target.id {
        bail!(
            "Cannot ask '{}' to chat with itself; choose a different target session",
            source.title
        );
    }
    Ok((
        source.id.clone(),
        target.id.clone(),
        target.title.clone(),
        target.tool.clone(),
    ))
}

fn to_pascal_status(s: &str) -> &'static str {
    match s.to_ascii_lowercase().as_str() {
        "running" => "Running",
        "waiting" => "Waiting",
        "idle" => "Idle",
        "stopped" => "Stopped",
        "error" => "Error",
        "starting" => "Starting",
        "creating" => "Creating",
        "deleting" => "Deleting",
        _ => "Unknown",
    }
}

fn read_serve_token(app_dir: &Path) -> Option<String> {
    fs::read_to_string(app_dir.join("serve.token"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Parse `<app_dir>/serve.url`.
/// Format when running in tunnel mode:
///   line 1: `https://<tunnel>/?token=<tok>`
///   line 2: `localhost\thttp://127.0.0.1:8080/?token=<tok>`
/// Format when running locally:
///   line 1: `http://127.0.0.1:8080/?token=<tok>` (or without `?token=`)
pub fn parse_serve_url_file(content: &str) -> Option<(String, Option<String>)> {
    let mut primary: Option<&str> = None;
    let mut loopback: Option<&str> = None;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((label, url)) = line.split_once('\t') {
            if label.eq_ignore_ascii_case("localhost") || url.contains("127.0.0.1") {
                loopback = Some(url.trim());
            }
        } else if primary.is_none() {
            primary = Some(line);
        }
    }

    let chosen = loopback.or(primary)?;
    let (base, query) = match chosen.split_once('?') {
        Some((b, q)) => (b.trim_end_matches('/'), Some(q)),
        None => (chosen.trim_end_matches('/'), None),
    };
    if base.is_empty() {
        return None;
    }
    let token = query.and_then(|q| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix("token="))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    });
    Some((base.to_string(), token))
}

#[cfg(unix)]
fn is_pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // `kill(pid, 0)` returns 0 if process exists and is signalable, or -1 with EPERM if owned by another user.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    err.raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_pid_alive(_pid: i32) -> bool {
    true
}

enum CreateSessionFailure {
    Api {
        status: StatusCode,
        error_code: Option<String>,
        message: String,
    },
    Transport(anyhow::Error),
}

enum DiskResumeIntent {
    Default,
    Use(String),
    Cleared,
    Fork,
}

struct DiskForkRecord {
    agent_session_id: Option<String>,
    resume_intent: DiskResumeIntent,
    retroactive_capture_excludes: HashSet<String>,
}

/// Terminal agents whose CLI supports session forking (`src/agents.rs`).
pub(crate) fn is_forkable_terminal_tool(tool: &str) -> bool {
    matches!(
        tool.trim().to_ascii_lowercase().as_str(),
        "claude" | "codex" | "opencode" | "antigravity"
    )
}

/// Expand leading `~` or `~/...` so `POST /api/sessions` and CLI `gato add`
/// receive a concrete local path even for legacy `~` entries in `sessions.json`.
fn normalize_fork_project_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.to_string_lossy().into_owned();
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    trimmed.to_string()
}

fn normalize_path_for_dedupe(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else {
        trimmed
    }
}

/// Strip a trailing ` (fork)` or ` (fork N)` suffix so forking an already-forked
/// session produces `"name (fork 2)"` instead of `"name (fork) (fork)"`.
fn strip_trailing_fork_suffix(title: &str) -> &str {
    let trimmed = title.trim();
    if let Some(prefix) = trimmed.strip_suffix(" (fork)") {
        let base = prefix.trim();
        if !base.is_empty() {
            return base;
        }
    }
    if let Some(without_paren) = trimmed.strip_suffix(')') {
        if let Some((prefix, num_str)) = without_paren.rsplit_once(" (fork ") {
            if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                let base = prefix.trim();
                if !base.is_empty() {
                    return base;
                }
            }
        }
    }
    trimmed
}

/// Compute a deduplicated default title `"<title> (fork)"`, `"<title> (fork 2)"`, ...
/// against existing non-trashed sessions in the same project directory.
fn compute_default_fork_title(
    source_title: &str,
    project_path: &str,
    sessions: &[GatoSession],
) -> String {
    let base = strip_trailing_fork_suffix(source_title);
    let base = if base.is_empty() { "session" } else { base };
    let target_dir = normalize_path_for_dedupe(project_path);

    let taken: HashSet<String> = sessions
        .iter()
        .filter(|s| s.trashed_at.is_none())
        .filter(|s| {
            let norm = normalize_fork_project_path(&s.project_path);
            normalize_path_for_dedupe(&norm) == target_dir
        })
        .map(|s| s.title.trim().to_ascii_lowercase())
        .collect();

    let first = format!("{base} (fork)");
    if !taken.contains(&first.to_ascii_lowercase()) {
        return first;
    }
    for n in 2..=999 {
        let candidate = format!("{base} (fork {n})");
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{base} (fork {})", std::process::id())
}

/// Matches `src/session/capture.rs::is_valid_session_id`.
fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Strict 36-char hyphenated UUID check matching `Uuid::parse_str` in
/// `src/hooks/status_file.rs::read_hook_session_id`.
fn is_valid_uuid(id: &str) -> bool {
    let b = id.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (idx, &ch) in b.iter().enumerate() {
        match idx {
            8 | 13 | 18 | 23 => {
                if ch != b'-' {
                    return false;
                }
            }
            _ => {
                if !ch.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

fn is_safe_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(unix)]
fn default_hook_base_dir() -> Option<PathBuf> {
    let euid = unsafe { libc::geteuid() };
    Some(PathBuf::from(format!("/tmp/aoe-hooks-{euid}")))
}

#[cfg(not(unix))]
fn default_hook_base_dir() -> Option<PathBuf> {
    None
}

/// Read `<hook_base_dir>/<instance_id>/session_id` safely (rejecting symlinks,
/// unsafe IDs, foreign-owned paths on Unix, and non-UUID contents).
fn read_hook_sidecar_session_id(hook_base_dir: &Path, instance_id: &str) -> Option<String> {
    if !is_safe_instance_id(instance_id) {
        return None;
    }
    let base_meta = fs::symlink_metadata(hook_base_dir).ok()?;
    if !base_meta.file_type().is_dir() {
        return None;
    }
    let inst_dir = hook_base_dir.join(instance_id);
    let dir_meta = fs::symlink_metadata(&inst_dir).ok()?;
    if !dir_meta.file_type().is_dir() {
        return None;
    }

    let file_path = inst_dir.join("session_id");
    let file_meta = fs::symlink_metadata(&file_path).ok()?;
    if !file_meta.file_type().is_file() {
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let my_uid = unsafe { libc::geteuid() };
        if base_meta.uid() != my_uid || dir_meta.uid() != my_uid || file_meta.uid() != my_uid {
            return None;
        }
    }

    let mut file = fs::File::open(&file_path).ok()?;
    let mut buf = Vec::with_capacity(64);
    file.by_ref().take(256).read_to_end(&mut buf).ok()?;
    let trimmed = std::str::from_utf8(&buf).ok()?.trim();
    if is_valid_uuid(trimmed) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn parse_disk_resume_intent(value: Option<&serde_json::Value>) -> DiskResumeIntent {
    match value {
        None | Some(serde_json::Value::Null) => DiskResumeIntent::Default,
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "Cleared" => DiskResumeIntent::Cleared,
            _ => DiskResumeIntent::Default,
        },
        Some(serde_json::Value::Object(map)) => {
            if map.contains_key("Fork") {
                DiskResumeIntent::Fork
            } else if let Some(sid) = map
                .get("Use")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                DiskResumeIntent::Use(sid.to_string())
            } else {
                DiskResumeIntent::Default
            }
        }
        _ => DiskResumeIntent::Default,
    }
}

fn read_disk_fork_record(
    app_dir: &Path,
    source_profile: &str,
    source_id: &str,
) -> Option<DiskForkRecord> {
    let mut profiles_to_check: Vec<String> = Vec::new();
    let trimmed_profile = source_profile.trim();
    if !trimmed_profile.is_empty() {
        profiles_to_check.push(trimmed_profile.to_string());
    }
    for prof in config_reader::list_local_profiles(app_dir) {
        if !profiles_to_check.contains(&prof) {
            profiles_to_check.push(prof);
        }
    }

    for profile in profiles_to_check {
        let path = app_dir
            .join("profiles")
            .join(&profile)
            .join("sessions.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) else {
            continue;
        };
        for item in items {
            if item.get("id").and_then(|v| v.as_str()) != Some(source_id) {
                continue;
            }
            let agent_session_id = item
                .get("agent_session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let resume_intent = parse_disk_resume_intent(item.get("resume_intent"));
            let retroactive_capture_excludes = item
                .get("retroactive_capture_excludes")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim))
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            return Some(DiskForkRecord {
                agent_session_id,
                resume_intent,
                retroactive_capture_excludes,
            });
        }
    }
    None
}

/// Resolve the parent conversation ID to fork from, mirroring
/// `src/session/instance.rs::Instance::fork_parent_session_id()` and
/// `src/cli/add.rs` fork validation.
fn resolve_terminal_fork_parent_id(
    app_dir: &Path,
    hook_base_dir: Option<&Path>,
    source_id: &str,
    source_title: &str,
    source_tool: &str,
    source_profile: &str,
) -> Result<String> {
    if !is_forkable_terminal_tool(source_tool) {
        bail!(
            "Agent '{}' does not support forking. Forkable agents: claude, codex, opencode, antigravity.",
            source_tool
        );
    }

    let disk = read_disk_fork_record(app_dir, source_profile, source_id);
    let (persisted_sid, intent, excludes) = match disk {
        Some(rec) => (
            rec.agent_session_id,
            rec.resume_intent,
            rec.retroactive_capture_excludes,
        ),
        None => (None, DiskResumeIntent::Default, HashSet::new()),
    };

    if matches!(intent, DiskResumeIntent::Fork) {
        bail!(
            "Cannot fork from session '{}': its own fork has not launched yet. Start it once, then fork from the child conversation.",
            source_title
        );
    }

    let tool_lower = source_tool.trim().to_ascii_lowercase();
    if matches!(tool_lower.as_str(), "claude" | "antigravity")
        && matches!(intent, DiskResumeIntent::Default)
    {
        if let Some(base) = hook_base_dir {
            if let Some(fresh) = read_hook_sidecar_session_id(base, source_id) {
                if !excludes.contains(&fresh) {
                    return Ok(fresh);
                }
            }
        }
    }

    if let Some(sid) = persisted_sid.filter(|s| is_valid_session_id(s)) {
        return Ok(sid);
    }
    if let DiskResumeIntent::Use(sid) = intent {
        if is_valid_session_id(&sid) {
            return Ok(sid);
        }
    }

    bail!(
        "Nothing to fork: session '{}' has no captured agent session yet. Start a conversation in it first.",
        source_title
    )
}

struct PreparedForkRequest {
    payload: CreateSessionPayload,
    project_path: String,
    fork_title: String,
}

/// Validate eligibility, resolve the parent conversation ID (from live hook
/// sidecar + `sessions.json` for terminal sessions, or `acp_session_id` for
/// structured sessions), and build the exact `POST /api/sessions` payload.
fn prepare_fork_request(
    source: &GatoSession,
    all_sessions: &[GatoSession],
    requested_title: Option<&str>,
    app_dir: &Path,
    hook_base_dir: Option<&Path>,
) -> Result<PreparedForkRequest> {
    if source.trashed_at.is_some() {
        bail!(
            "Cannot fork trashed session '{}'. Restore it first.",
            source.title
        );
    }
    if source.ssh_host.is_some() {
        bail!(
            "Cannot fork Remote SSH session '{}'. Forking is only supported for local sessions.",
            source.title
        );
    }

    let project_path = normalize_fork_project_path(&source.project_path);
    if project_path.is_empty() {
        bail!("Source session '{}' has no project path.", source.title);
    }

    let fork_title = match requested_title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => explicit.to_string(),
        None => compute_default_fork_title(&source.title, &project_path, all_sessions),
    };
    let profile_opt = (!source.profile.trim().is_empty()).then(|| source.profile.clone());

    if source.view == "structured" {
        if !source.acp_can_fork {
            bail!(
                "Structured session '{}' (agent '{}') does not support ACP forking.",
                source.title,
                source.tool
            );
        }
        let acp_sid = source
            .acp_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "Nothing to fork: session '{}' has no captured ACP session yet. Start a conversation in it first.",
                    source.title
                )
            })?;

        return Ok(PreparedForkRequest {
            payload: CreateSessionPayload {
                title: Some(fork_title.clone()),
                path: project_path.clone(),
                tool: source.tool.clone(),
                group: source.group_path.clone(),
                yolo_mode: source.yolo_mode,
                profile: profile_opt,
                view: Some("structured".to_string()),
                fork_from: Some(acp_sid.to_string()),
                ..Default::default()
            },
            project_path,
            fork_title,
        });
    }

    let parent_agent_session_id = resolve_terminal_fork_parent_id(
        app_dir,
        hook_base_dir,
        &source.id,
        &source.title,
        &source.tool,
        &source.profile,
    )?;

    Ok(PreparedForkRequest {
        payload: CreateSessionPayload {
            title: Some(fork_title.clone()),
            path: project_path.clone(),
            tool: source.tool.clone(),
            group: source.group_path.clone(),
            yolo_mode: source.yolo_mode,
            profile: profile_opt,
            view: Some("terminal".to_string()),
            fork_from: Some(parent_agent_session_id),
            ..Default::default()
        },
        project_path,
        fork_title,
    })
}

/// True ONLY when an older `gato serve` daemon rejected our terminal `fork_from`
/// request as unsupported/unrecognized (never for `hooks_need_trust`, auth,
/// duplicate session, or server errors).
fn should_fallback_to_cli_fork(
    status: StatusCode,
    error_code: Option<&str>,
    message: &str,
) -> bool {
    if !matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::NOT_IMPLEMENTED
    ) {
        return false;
    }
    if matches!(error_code, Some("fork_unsupported" | "fork_invalid")) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("fork_from")
        || lower.contains("unknown field")
        || lower.contains("cannot be forked")
}

fn build_cli_fork_args(
    profile: &str,
    project_path: &str,
    source_id: &str,
    fork_title: &str,
    group_path: &str,
    yolo_mode: bool,
) -> Vec<String> {
    let mut args = Vec::with_capacity(12);
    if !profile.trim().is_empty() {
        args.push("-p".to_string());
        args.push(profile.trim().to_string());
    }
    args.push("add".to_string());
    if !project_path.trim().is_empty() {
        args.push(project_path.trim().to_string());
    }
    args.push(format!("--fork-from={source_id}"));
    args.push("--launch".to_string());
    if !fork_title.trim().is_empty() {
        args.push(format!("--title={}", fork_title.trim()));
    }
    if !group_path.trim().is_empty() {
        args.push("-g".to_string());
        args.push(group_path.trim().to_string());
    }
    if yolo_mode {
        args.push("-y".to_string());
    }
    args
}

/// Prefer a newly created session whose `project_path` and `tool` match the
/// fork source, falling back to any session ID absent before the CLI ran.
fn pick_newly_forked_session(
    sessions: Vec<GatoSession>,
    existing_ids: &HashSet<String>,
    project_path: &str,
    tool: &str,
) -> Option<GatoSession> {
    let target_dir = normalize_path_for_dedupe(project_path);
    let mut fallback: Option<GatoSession> = None;
    for session in sessions {
        if existing_ids.contains(&session.id) {
            continue;
        }
        let norm = normalize_fork_project_path(&session.project_path);
        if normalize_path_for_dedupe(&norm) == target_dir && session.tool.eq_ignore_ascii_case(tool)
        {
            return Some(session);
        }
        if fallback.is_none() {
            fallback = Some(session);
        }
    }
    fallback
}

fn extract_error_code_and_message(body: &str) -> (Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return (None, None);
    };
    let code = v.get("error").and_then(|e| e.as_str()).map(str::to_string);
    let msg = v
        .get("message")
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .or_else(|| code.clone());
    (code, msg)
}

fn extract_error_message(body: &str) -> Option<String> {
    extract_error_code_and_message(body).1
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_agent_session_id_prefers_agent_id_then_acp_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prof_dir = dir.path().join("profiles").join("default");
        fs::create_dir_all(&prof_dir).expect("mkdir");
        fs::write(
            prof_dir.join("sessions.json"),
            serde_json::json!([
                { "id": "s-1", "agent_session_id": "claude-uuid-1", "acp_session_id": "acp-1" },
                { "id": "s-2", "acp_session_id": "acp-only-2" },
                { "id": "s-3" }
            ])
            .to_string(),
        )
        .expect("write sessions.json");

        assert_eq!(
            lookup_agent_session_id_from_disk(dir.path(), "s-1").as_deref(),
            Some("claude-uuid-1")
        );
        assert_eq!(
            lookup_agent_session_id_from_disk(dir.path(), "s-2").as_deref(),
            Some("acp-only-2")
        );
        assert!(lookup_agent_session_id_from_disk(dir.path(), "s-3").is_none());
        assert!(lookup_agent_session_id_from_disk(dir.path(), "missing").is_none());
    }

    #[test]
    fn prefers_loopback_alternate_in_serve_url_file() {
        let content = "\
https://random-tunnel.trycloudflare.com/?token=secret123
localhost\thttp://127.0.0.1:8080/?token=secret123
";
        let (base, tok) = parse_serve_url_file(content).expect("parse tunnel serve.url");
        assert_eq!(base, "http://127.0.0.1:8080");
        assert_eq!(tok.as_deref(), Some("secret123"));

        let local_only = "http://127.0.0.1:9090/\n";
        let (base2, tok2) = parse_serve_url_file(local_only).expect("parse local serve.url");
        assert_eq!(base2, "http://127.0.0.1:9090");
        assert!(tok2.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn command_timeout_runner_captures_output_and_kills_hanging_process() {
        let mut ok_cmd = Command::new("/bin/sh");
        ok_cmd.args(["-c", "printf hello; printf err >&2"]);
        let (ok, out, err) =
            run_command_with_timeout(&mut ok_cmd, Duration::from_secs(2)).expect("run ok cmd");
        assert!(ok);
        assert_eq!(out, "hello");
        assert_eq!(err, "err");

        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 5"]);
        let started = Instant::now();
        assert!(run_command_with_timeout(&mut slow, Duration::from_millis(120)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn terminal_fork_eligibility_matches_gato_agents() {
        for tool in [
            "claude",
            "codex",
            "opencode",
            "antigravity",
            "Claude",
            " ANTIGRAVITY ",
        ] {
            assert!(is_forkable_terminal_tool(tool), "expected forkable: {tool}");
        }
        for tool in ["gemini", "cursor", "shell", "aider", "kimi", ""] {
            assert!(
                !is_forkable_terminal_tool(tool),
                "expected non-forkable: {tool}"
            );
        }
    }

    #[test]
    fn default_fork_title_deduplicates_within_same_project() {
        let make = |title: &str, path: &str, trashed: bool| GatoSession {
            title: title.to_string(),
            project_path: path.to_string(),
            trashed_at: trashed.then(|| "2026-11-29T12:00:00Z".to_string()),
            ..Default::default()
        };

        let sessions = vec![
            make("aoe-app", "/Users/dev/gato", false),
            make("aoe-app (fork)", "/Users/dev/other-repo", false),
            make("aoe-app (fork)", "/Users/dev/gato", true), // trashed ignored
        ];
        assert_eq!(
            compute_default_fork_title("aoe-app", "/Users/dev/gato/", &sessions),
            "aoe-app (fork)"
        );

        let with_taken = vec![
            make("aoe-app", "/Users/dev/gato", false),
            make("aoe-app (fork)", "/Users/dev/gato", false),
            make("AOE-APP (FORK 2)", "/Users/dev/gato", false),
        ];
        assert_eq!(
            compute_default_fork_title("aoe-app", "/Users/dev/gato", &with_taken),
            "aoe-app (fork 3)"
        );
        // Forking an already-forked session strips trailing `(fork)` cleanly.
        assert_eq!(
            compute_default_fork_title("aoe-app (fork)", "/Users/dev/gato", &with_taken),
            "aoe-app (fork 3)"
        );
    }

    #[test]
    fn resolve_terminal_fork_parent_prefers_live_hook_sidecar_and_respects_excludes_and_intent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app_dir = tmp.path().join("app");
        let hook_base = tmp.path().join("hooks");
        let profile_dir = app_dir.join("profiles/main");
        fs::create_dir_all(&profile_dir).unwrap();

        let live_uuid = "11111111-2222-3333-4444-555555555555";
        let persisted_uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let excluded_uuid = "99999999-8888-7777-6666-555555555555";

        let sessions_json = serde_json::json!([
            {
                "id": "sess-agy",
                "title": "aoe-app",
                "tool": "antigravity",
                "agent_session_id": persisted_uuid
            },
            {
                "id": "sess-excluded",
                "title": "excluded",
                "tool": "claude",
                "agent_session_id": persisted_uuid,
                "retroactive_capture_excludes": [excluded_uuid]
            },
            {
                "id": "sess-unlaunched-fork",
                "title": "child-fork",
                "tool": "antigravity",
                "agent_session_id": persisted_uuid,
                "resume_intent": { "Fork": { "from": live_uuid } }
            },
            {
                "id": "sess-cleared",
                "title": "cleared",
                "tool": "claude",
                "agent_session_id": null,
                "resume_intent": "Cleared"
            },
            {
                "id": "sess-codex",
                "title": "codex-run",
                "tool": "codex",
                "agent_session_id": persisted_uuid
            },
            {
                "id": "sess-empty",
                "title": "no-chat",
                "tool": "antigravity",
                "agent_session_id": null
            }
        ]);
        fs::write(
            profile_dir.join("sessions.json"),
            serde_json::to_string_pretty(&sessions_json).unwrap(),
        )
        .unwrap();

        // Write live sidecars for sess-agy, sess-excluded, sess-cleared, and sess-codex.
        for (sid, content) in [
            ("sess-agy", live_uuid),
            ("sess-excluded", excluded_uuid),
            ("sess-cleared", live_uuid),
            ("sess-codex", live_uuid),
        ] {
            let dir = hook_base.join(sid);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("session_id"), format!("{content}\n")).unwrap();
        }

        // Antigravity with Default intent prefers live hook sidecar over stale persisted id.
        let resolved = resolve_terminal_fork_parent_id(
            &app_dir,
            Some(&hook_base),
            "sess-agy",
            "aoe-app",
            "antigravity",
            "main",
        )
        .unwrap();
        assert_eq!(resolved, live_uuid);

        // Excluded live sidecar falls back to persisted agent_session_id.
        let resolved_exc = resolve_terminal_fork_parent_id(
            &app_dir,
            Some(&hook_base),
            "sess-excluded",
            "excluded",
            "claude",
            "main",
        )
        .unwrap();
        assert_eq!(resolved_exc, persisted_uuid);

        // Unlaunched child fork must be refused with clear message.
        let fork_err = resolve_terminal_fork_parent_id(
            &app_dir,
            Some(&hook_base),
            "sess-unlaunched-fork",
            "child-fork",
            "antigravity",
            "main",
        )
        .unwrap_err()
        .to_string();
        assert!(
            fork_err.contains("its own fork has not launched yet"),
            "{fork_err}"
        );

        // Cleared session skips stale sidecar and fails with NoParentSession message.
        let cleared_err = resolve_terminal_fork_parent_id(
            &app_dir,
            Some(&hook_base),
            "sess-cleared",
            "cleared",
            "claude",
            "main",
        )
        .unwrap_err()
        .to_string();
        assert!(
            cleared_err.contains("no captured agent session yet"),
            "{cleared_err}"
        );

        // Codex ignores Claude/Antigravity hook sidecar and uses persisted agent_session_id.
        let codex_id = resolve_terminal_fork_parent_id(
            &app_dir,
            Some(&hook_base),
            "sess-codex",
            "codex-run",
            "codex",
            "main",
        )
        .unwrap();
        assert_eq!(codex_id, persisted_uuid);

        // Session with no persisted or hook id returns actionable error.
        let empty_err = resolve_terminal_fork_parent_id(
            &app_dir,
            Some(&hook_base),
            "sess-empty",
            "no-chat",
            "antigravity",
            "main",
        )
        .unwrap_err()
        .to_string();
        assert!(
            empty_err.contains("no captured agent session yet"),
            "{empty_err}"
        );

        // Non-UUID sidecar content and path-traversal instance IDs are rejected safely.
        let bad_dir = hook_base.join("sess-bad");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::write(bad_dir.join("session_id"), "not-a-uuid").unwrap();
        assert!(read_hook_sidecar_session_id(&hook_base, "sess-bad").is_none());
        assert!(read_hook_sidecar_session_id(&hook_base, "../sess-agy").is_none());
    }

    #[test]
    fn cli_fork_args_preserve_project_path_profile_group_yolo_and_title() {
        let args = build_cli_fork_args(
            "main",
            "/Users/dev/gato",
            "814ea3c4816d4cff",
            "aoe-app (fork)",
            "infra",
            true,
        );
        assert_eq!(
            args,
            vec![
                "-p",
                "main",
                "add",
                "/Users/dev/gato",
                "--fork-from=814ea3c4816d4cff",
                "--launch",
                "--title=aoe-app (fork)",
                "-g",
                "infra",
                "-y",
            ]
        );
    }

    #[test]
    fn fallback_predicate_only_triggers_on_daemon_fork_rejection() {
        assert!(should_fallback_to_cli_fork(
            StatusCode::BAD_REQUEST,
            Some("fork_unsupported"),
            "This agent or session cannot be forked"
        ));
        assert!(should_fallback_to_cli_fork(
            StatusCode::UNPROCESSABLE_ENTITY,
            None,
            "unknown field `fork_from`"
        ));
        assert!(!should_fallback_to_cli_fork(
            StatusCode::FORBIDDEN,
            Some("hooks_need_trust"),
            "Repository hooks require trust"
        ));
        assert!(!should_fallback_to_cli_fork(
            StatusCode::BAD_REQUEST,
            Some("create_failed"),
            "Worktree already exists"
        ));
        assert!(!should_fallback_to_cli_fork(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some("fork_unsupported"),
            "internal error"
        ));
    }

    #[test]
    fn prepare_fork_request_builds_terminal_and_structured_payloads_and_guards_ineligible() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app_dir = tmp.path().to_path_buf();
        let hook_base = tmp.path().join("hooks");
        let profile_dir = app_dir.join("profiles/main");
        fs::create_dir_all(&profile_dir).unwrap();
        fs::create_dir_all(&hook_base).unwrap();

        let parent_sid = "6a147603-afd7-4833-9f59-ecd4ead91c71";
        fs::write(
            profile_dir.join("sessions.json"),
            serde_json::to_string(&serde_json::json!([
                {
                    "id": "sess-term",
                    "title": "aoe-app",
                    "tool": "antigravity",
                    "agent_session_id": parent_sid
                }
            ]))
            .unwrap(),
        )
        .unwrap();

        let term_session = GatoSession {
            id: "sess-term".into(),
            title: "aoe-app".into(),
            project_path: "/Users/dev/gato".into(),
            group_path: "core".into(),
            tool: "antigravity".into(),
            yolo_mode: true,
            profile: "main".into(),
            view: "terminal".into(),
            ..Default::default()
        };
        let acp_session = GatoSession {
            id: "sess-acp".into(),
            title: "claude-chat".into(),
            project_path: "/Users/dev/gato".into(),
            tool: "claude".into(),
            profile: "main".into(),
            view: "structured".into(),
            acp_can_fork: true,
            acp_session_id: Some("acp-parent-99".into()),
            ..Default::default()
        };
        let acp_no_fork = GatoSession {
            id: "sess-acp-nofork".into(),
            title: "readonly-acp".into(),
            project_path: "/Users/dev/gato".into(),
            tool: "codex".into(),
            profile: "main".into(),
            view: "structured".into(),
            acp_can_fork: false,
            acp_session_id: Some("acp-parent-100".into()),
            ..Default::default()
        };
        let ssh_session = GatoSession {
            id: "sess-ssh".into(),
            title: "remote-box".into(),
            project_path: "/srv/app".into(),
            tool: "claude".into(),
            profile: "main".into(),
            view: "terminal".into(),
            ssh_host: Some("prod-vm".into()),
            ..Default::default()
        };
        let trashed_session = GatoSession {
            id: "sess-trashed".into(),
            title: "deleted-run".into(),
            project_path: "/Users/dev/gato".into(),
            tool: "claude".into(),
            profile: "main".into(),
            view: "terminal".into(),
            trashed_at: Some("2026-11-29T12:00:00Z".into()),
            ..Default::default()
        };
        let gemini_session = GatoSession {
            id: "sess-gem".into(),
            title: "gemini-run".into(),
            project_path: "/Users/dev/gato".into(),
            tool: "gemini".into(),
            profile: "main".into(),
            view: "terminal".into(),
            ..Default::default()
        };
        let all = vec![
            term_session.clone(),
            acp_session.clone(),
            acp_no_fork.clone(),
            ssh_session.clone(),
            trashed_session.clone(),
            gemini_session.clone(),
        ];

        // 1. Terminal fork builds view="terminal", fork_from=parent_sid, project_path, group, yolo_mode, deduped title.
        let prep_term =
            prepare_fork_request(&term_session, &all, None, &app_dir, Some(&hook_base)).unwrap();
        assert_eq!(prep_term.payload.view.as_deref(), Some("terminal"));
        assert_eq!(prep_term.payload.fork_from.as_deref(), Some(parent_sid));
        assert_eq!(prep_term.payload.path, "/Users/dev/gato");
        assert_eq!(prep_term.payload.group, "core");
        assert!(prep_term.payload.yolo_mode);
        assert_eq!(prep_term.payload.profile.as_deref(), Some("main"));
        assert_eq!(prep_term.payload.title.as_deref(), Some("aoe-app (fork)"));

        // 2. Structured fork builds view="structured" and fork_from=acp_session_id.
        let prep_acp =
            prepare_fork_request(&acp_session, &all, None, &app_dir, Some(&hook_base)).unwrap();
        assert_eq!(prep_acp.payload.view.as_deref(), Some("structured"));
        assert_eq!(prep_acp.payload.fork_from.as_deref(), Some("acp-parent-99"));
        assert_eq!(
            prep_acp.payload.title.as_deref(),
            Some("claude-chat (fork)")
        );

        // 3. Ineligible sessions fail fast with clear human-readable errors.
        let acp_err = prepare_fork_request(&acp_no_fork, &all, None, &app_dir, None)
            .err()
            .expect("must reject non-forkable ACP")
            .to_string();
        assert!(
            acp_err.contains("does not support ACP forking"),
            "{acp_err}"
        );

        let ssh_err = prepare_fork_request(&ssh_session, &all, None, &app_dir, None)
            .err()
            .expect("must reject SSH")
            .to_string();
        assert!(ssh_err.contains("Remote SSH"), "{ssh_err}");

        let trash_err = prepare_fork_request(&trashed_session, &all, None, &app_dir, None)
            .err()
            .expect("must reject trashed")
            .to_string();
        assert!(trash_err.contains("trashed session"), "{trash_err}");

        let gem_err = prepare_fork_request(&gemini_session, &all, None, &app_dir, None)
            .err()
            .expect("must reject gemini")
            .to_string();
        assert!(gem_err.contains("does not support forking"), "{gem_err}");
    }

    #[test]
    fn verifies_gato_about_json_and_rejects_unrelated_port_8080_services() {
        assert!(is_gato_about_json(
            r#"{"auth_mode":"token","build_flavor":"release","acp_replay_events":true}"#
        ));
        assert!(is_gato_about_json(r#"{"behind_tunnel":false}"#));
        assert!(!is_gato_about_json("<html><body>Not Gato</body></html>"));
        assert!(!is_gato_about_json(r#"{"status":"ok","service":"other"}"#));
        assert!(!is_gato_about_json("[]"));
    }

    #[test]
    fn fast_disk_hydration_reads_ordering_metadata_and_overlays_live_mux_and_hooks() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app_dir = tmp.path().join("app");
        let hook_base = tmp.path().join("hooks");
        let prof_dir = app_dir.join("profiles/main");
        fs::create_dir_all(&prof_dir).unwrap();
        fs::create_dir_all(hook_base.join("aaaa1111bbbb2222")).unwrap();
        fs::write(hook_base.join("aaaa1111bbbb2222/status"), "running\n").unwrap();

        fs::write(
            app_dir.join("workspace-ordering.json"),
            serde_json::json!({ "order": ["/repo/a::main", "/repo/b::__session__::cccc3333"] })
                .to_string(),
        )
        .unwrap();

        fs::write(
            prof_dir.join("sessions.json"),
            serde_json::json!([
                {
                    "id": "aaaa1111bbbb2222",
                    "title": "live-agent",
                    "project_path": "/repo/a",
                    "tool": "claude",
                    "status": "stopped",
                    "worktree_info": {
                        "branch": "feat/fast",
                        "main_repo_path": "/repo/main-a",
                        "base_branch": "main",
                        "managed_by_aoe": true
                    }
                },
                {
                    "id": "cccc3333dddd4444",
                    "title": "dead-pane",
                    "project_path": "/repo/b",
                    "tool": "codex",
                    "status": "stopped",
                    "scratch": true
                },
                {
                    "id": "eeee5555ffff6666",
                    "title": "live-no-hook",
                    "project_path": "/repo/c",
                    "tool": "shell",
                    "status": "stopped"
                }
            ])
            .to_string(),
        )
        .unwrap();

        let mux_panes = vec![
            PaneStatusMeta {
                name: "aoe_live-agent_aaaa1111".into(),
                dead: false,
                exit_code: None,
            },
            PaneStatusMeta {
                name: "aoe_term_live-agent_aaaa1111".into(),
                dead: false,
                exit_code: None,
            },
            PaneStatusMeta {
                name: "aoe_dead-pane_cccc3333".into(),
                dead: true,
                exit_code: Some(0),
            },
            PaneStatusMeta {
                name: "aoe_live-no-hook_eeee5555".into(),
                dead: false,
                exit_code: None,
            },
        ];

        let env = read_sessions_from_disk_with_overlay_and_hooks(
            &app_dir,
            Some(&mux_panes),
            Some(&hook_base),
        );
        assert_eq!(
            env.workspace_ordering,
            vec!["/repo/a::main", "/repo/b::__session__::cccc3333"]
        );
        assert_eq!(env.sessions.len(), 3);

        let s1 = env
            .sessions
            .iter()
            .find(|s| s.id == "aaaa1111bbbb2222")
            .unwrap();
        assert_eq!(s1.status, "Running");
        assert!(s1.has_terminal);
        assert!(s1.has_managed_worktree);
        assert!(s1.has_cleanable_worktree);
        assert_eq!(s1.branch.as_deref(), Some("feat/fast"));
        assert_eq!(s1.main_repo_path.as_deref(), Some("/repo/main-a"));
        assert_eq!(s1.base_branch.as_deref(), Some("main"));

        let s2 = env
            .sessions
            .iter()
            .find(|s| s.id == "cccc3333dddd4444")
            .unwrap();
        assert_eq!(s2.status, "Stopped");
        assert!(s2.scratch);
        assert!(!s2.has_terminal);

        let s3 = env
            .sessions
            .iter()
            .find(|s| s.id == "eeee5555ffff6666")
            .unwrap();
        assert_eq!(s3.status, "Idle");

        let cfg = GatoConfigSnapshot {
            default_profile: "main".into(),
            ..Default::default()
        };
        let profs = read_local_profiles(&app_dir, &cfg);
        assert_eq!(profs.len(), 1);
        assert_eq!(profs[0].name, "main");
        assert!(profs[0].is_default);
    }

    #[test]
    fn read_chat_peers_from_disk_filters_buckets_and_computes_unread_counts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app_dir = tmp.path();
        let prof_dir = app_dir.join("profiles/main");
        fs::create_dir_all(&prof_dir).unwrap();

        fs::write(
            prof_dir.join("sessions.json"),
            serde_json::json!([
                {
                    "id": "peer-b",
                    "title": "Beta",
                    "tool": "codex",
                    "status": "idle",
                    "group_path": "backend",
                    "project_path": "/repo/beta",
                    "view": "structured"
                },
                {
                    "id": "peer-a",
                    "title": "Alpha",
                    "tool": "claude",
                    "status": "Running",
                    "group_path": "frontend",
                    "project_path": "/repo/alpha",
                    "view": "terminal"
                },
                {
                    "id": "peer-arch",
                    "title": "Archived-One",
                    "tool": "gemini",
                    "status": "stopped",
                    "group_path": "backend",
                    "project_path": "/repo/arch",
                    "archived_at": "2026-11-28T10:00:00Z"
                },
                {
                    "id": "peer-trash",
                    "title": "Trashed-One",
                    "tool": "claude",
                    "status": "stopped",
                    "group_path": "backend",
                    "project_path": "/repo/trash",
                    "archived_at": "2026-11-28T10:00:00Z",
                    "trashed_at": "2026-11-29T10:00:00Z"
                }
            ])
            .to_string(),
        )
        .unwrap();

        fs::write(
            prof_dir.join("chat_cursors.json"),
            serde_json::json!({
                "peer-a": 2,
                "peer-b": 1
            })
            .to_string(),
        )
        .unwrap();

        let lines = [
            // #1: direct human -> peer-a (read by peer-a since cursor=2)
            serde_json::json!({
                "seq": 1, "ts": "2026-11-29T10:00:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "web",
                "to_id": "peer-a", "to_title": "Alpha", "kind": "message",
                "body": "old msg", "delivered": true
            })
            .to_string(),
            // #2: direct human -> peer-b (unread by peer-b since cursor=1)
            serde_json::json!({
                "seq": 2, "ts": "2026-11-29T10:01:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "web",
                "to_id": "peer-b", "to_title": "Beta", "kind": "ask",
                "body": "check build", "delivered": true
            })
            .to_string(),
            "not valid json line".to_string(),
            // #3: global broadcast from peer-a (unread for peer-b & peer-arch, NOT self peer-a)
            serde_json::json!({
                "seq": 3, "ts": "2026-11-29T10:02:00Z",
                "from_id": "peer-a", "from_title": "Alpha", "from_tool": "claude",
                "to_title": "@all", "kind": "broadcast",
                "body": "deploying", "delivered": true
            })
            .to_string(),
            // #4: group broadcast to Backend (case-insensitive: unread for peer-b & peer-arch, NOT peer-a)
            serde_json::json!({
                "seq": 4, "ts": "2026-11-29T10:03:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "cli",
                "to_group": "Backend", "to_title": "@group:Backend", "kind": "broadcast",
                "body": "api freeze", "delivered": true
            })
            .to_string(),
            // #5: direct peer-b -> peer-a (unread for peer-a)
            serde_json::json!({
                "seq": 5, "ts": "2026-11-29T10:04:00Z",
                "from_id": "peer-b", "from_title": "Beta", "from_tool": "codex",
                "to_id": "peer-a", "to_title": "Alpha", "kind": "reply", "reply_to": 3,
                "body": "ack", "delivered": true
            })
            .to_string(),
        ];
        fs::write(prof_dir.join("chat.jsonl"), lines.join("\n") + "\n").unwrap();

        // Active-only excludes archived and trashed.
        let active = read_chat_peers_from_disk(app_dir, false, Some("main")).unwrap();
        assert_eq!(active.profile, "main");
        assert_eq!(active.peers.len(), 2);
        assert_eq!(active.peers[0].id, "peer-a");
        assert_eq!(active.peers[0].status, "running");
        assert_eq!(active.peers[0].state, "live");
        assert!(!active.peers[0].is_structured);
        assert_eq!(active.peers[0].unread, 1); // #5 only (#1 <= cursor 2, #3 self, #4 other group)

        assert_eq!(active.peers[1].id, "peer-b");
        assert_eq!(active.peers[1].status, "idle");
        assert!(active.peers[1].is_structured);
        assert_eq!(active.peers[1].unread, 3); // #2 + #3 + #4

        // `include_inactive = true` appends archived after live, still omitting trashed.
        let with_inactive = read_chat_peers_from_disk(app_dir, true, Some("main")).unwrap();
        assert_eq!(with_inactive.peers.len(), 3);
        assert_eq!(with_inactive.peers[2].id, "peer-arch");
        assert_eq!(with_inactive.peers[2].state, "archived");
        assert_eq!(with_inactive.peers[2].unread, 2); // #3 + #4 (cursor 0)
        assert!(with_inactive.peers.iter().all(|p| p.id != "peer-trash"));

        // Missing profile directory yields empty peers cleanly; traversal profile fails.
        let empty = read_chat_peers_from_disk(app_dir, false, Some("missing")).unwrap();
        assert!(empty.peers.is_empty());
        assert!(read_chat_peers_from_disk(app_dir, false, Some("../evil")).is_err());
    }

    #[test]
    fn read_chat_messages_from_disk_filters_peer_broadcasts_since_seq_and_limit() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app_dir = tmp.path();
        let prof_dir = app_dir.join("profiles/main");
        fs::create_dir_all(&prof_dir).unwrap();

        let lines = [
            serde_json::json!({
                "seq": 1, "ts": "2026-11-29T10:00:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "web",
                "to_id": "peer-a", "to_title": "Alpha", "kind": "message",
                "body": "m1", "delivered": true
            })
            .to_string(),
            serde_json::json!({
                "seq": 2, "ts": "2026-11-29T10:01:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "web",
                "to_title": "@all", "kind": "broadcast",
                "body": "bc2", "delivered": true
            })
            .to_string(),
            "{bad json".to_string(),
            serde_json::json!({
                "seq": 3, "ts": "2026-11-29T10:02:00Z",
                "from_id": "peer-a", "from_title": "Alpha", "from_tool": "claude",
                "to_id": "human", "to_title": "user", "kind": "reply", "reply_to": 1,
                "body": "m3", "delivered": true
            })
            .to_string(),
            serde_json::json!({
                "seq": 4, "ts": "2026-11-29T10:03:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "web",
                "to_id": "peer-b", "to_title": "Beta", "kind": "ask",
                "body": "m4", "delivered": true
            })
            .to_string(),
        ];
        fs::write(prof_dir.join("chat.jsonl"), lines.join("\n") + "\n").unwrap();

        // Peer filter with broadcasts included: #1, #2, #3, while latest_seq is 4!
        let a_with_bc = read_chat_messages_from_disk(
            app_dir,
            Some("peer-a"),
            None,
            Some(50),
            Some(true),
            Some("main"),
        )
        .unwrap();
        assert_eq!(a_with_bc.profile, "main");
        assert_eq!(a_with_bc.latest_seq, 4);
        let seqs: Vec<u64> = a_with_bc.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);

        // Peer filter excluding broadcasts: #1 and #3 only.
        let a_no_bc = read_chat_messages_from_disk(
            app_dir,
            Some("peer-a"),
            None,
            Some(50),
            Some(false),
            Some("main"),
        )
        .unwrap();
        let seqs_no_bc: Vec<u64> = a_no_bc.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs_no_bc, vec![1, 3]);
        assert_eq!(a_no_bc.latest_seq, 4);

        // `since_seq` filters strictly greater than `since_seq`.
        let delta =
            read_chat_messages_from_disk(app_dir, None, Some(2), Some(50), None, Some("main"))
                .unwrap();
        let delta_seqs: Vec<u64> = delta.messages.iter().map(|m| m.seq).collect();
        assert_eq!(delta_seqs, vec![3, 4]);
        assert_eq!(delta.latest_seq, 4);

        // `since_seq >= latest_seq` hits tail fast-path cleanly.
        let empty_delta =
            read_chat_messages_from_disk(app_dir, None, Some(4), Some(50), None, Some("main"))
                .unwrap();
        assert!(empty_delta.messages.is_empty());
        assert_eq!(empty_delta.latest_seq, 4);

        // Tail limit retains the most recent N matching messages in ascending order.
        let limited =
            read_chat_messages_from_disk(app_dir, None, None, Some(2), None, Some("main")).unwrap();
        let lim_seqs: Vec<u64> = limited.messages.iter().map(|m| m.seq).collect();
        assert_eq!(lim_seqs, vec![3, 4]);
    }

    #[test]
    fn pick_daemon_spawn_port_respects_free_and_occupied_ports() {
        // Default port free -> returns None without invoking ephemeral allocator.
        let mut alloc_calls = 0usize;
        let chosen_free = pick_daemon_spawn_port_with(
            DEFAULT_DAEMON_PORT,
            |port| port == DEFAULT_DAEMON_PORT,
            || {
                alloc_calls += 1;
                Some(51234)
            },
        );
        assert_eq!(chosen_free, None);
        assert_eq!(alloc_calls, 0);

        // Default port occupied -> allocates a free non-8080, non-zero port.
        let mut seq = [0u16, DEFAULT_DAEMON_PORT, 49152].into_iter();
        let chosen_alt = pick_daemon_spawn_port_with(DEFAULT_DAEMON_PORT, |_| false, || seq.next());
        assert_eq!(chosen_alt, Some(49152));

        // Allocator unavailable (e.g. sandboxed) -> degrades cleanly to None.
        let chosen_none = pick_daemon_spawn_port_with(DEFAULT_DAEMON_PORT, |_| false, || None);
        assert_eq!(chosen_none, None);

        // About payload check accepts version + Gato markers and rejects bare version.
        assert!(is_gato_about_json(
            r#"{"version":"1.15.0","profile":"main"}"#
        ));
        assert!(is_gato_about_json(
            r#"{"version":"1.15.0","profiles":["main"]}"#
        ));
        assert!(!is_gato_about_json(r#"{"version":"1.0.0"}"#));
    }

    #[test]
    fn cli_send_chat_args_and_json_output_parsing_cover_all_modes() {
        // 1. Reply
        let reply_req = SendChatPayload {
            to: Some("peer-a".into()),
            body: "looks good".into(),
            kind: Some(ChatKind::Reply),
            reply_to: Some(7),
            group: None,
            tool: None,
            deliver: false,
            revive: false,
            profile: Some("main".into()),
            source_tool: None,
        };
        assert_eq!(
            build_cli_send_chat_args("main", &reply_req).unwrap(),
            vec![
                "-p",
                "main",
                "chat",
                "reply",
                "--from",
                "human",
                "--no-deliver",
                "--no-revive",
                "--json",
                "--",
                "7",
                "-"
            ]
        );

        // 2. Direct ask (deliver = true) uses `ask --no-wait`
        let ask_req = SendChatPayload {
            to: Some("peer-a".into()),
            body: "status?".into(),
            kind: Some(ChatKind::Ask),
            reply_to: None,
            group: None,
            tool: None,
            deliver: true,
            revive: true,
            profile: None,
            source_tool: Some("desktop".into()),
        };
        assert_eq!(
            build_cli_send_chat_args("main", &ask_req).unwrap(),
            vec![
                "-p",
                "main",
                "chat",
                "ask",
                "--from",
                "human",
                "--no-wait",
                "--json",
                "--",
                "peer-a",
                "-"
            ]
        );

        // 3. Direct message
        let send_req = SendChatPayload {
            to: Some("peer-a".into()),
            body: "hi".into(),
            kind: Some(ChatKind::Message),
            reply_to: None,
            group: None,
            tool: None,
            deliver: true,
            revive: false,
            profile: None,
            source_tool: None,
        };
        assert_eq!(
            build_cli_send_chat_args("main", &send_req).unwrap(),
            vec![
                "-p",
                "main",
                "chat",
                "send",
                "--from",
                "human",
                "--no-revive",
                "--json",
                "--",
                "peer-a",
                "-"
            ]
        );

        // 4. Broadcast via `@group:backend` + `--tool claude`
        let bc_req = SendChatPayload {
            to: Some("@group:backend".into()),
            body: "freeze".into(),
            kind: None,
            reply_to: None,
            group: None,
            tool: Some("claude".into()),
            deliver: false,
            revive: true,
            profile: None,
            source_tool: None,
        };
        assert_eq!(
            build_cli_send_chat_args("main", &bc_req).unwrap(),
            vec![
                "-p",
                "main",
                "chat",
                "broadcast",
                "--from",
                "human",
                "--group",
                "backend",
                "--tool",
                "claude",
                "--no-deliver",
                "--json",
                "--",
                "-"
            ]
        );

        // 5. Parse `gato chat ask --no-wait --json` nested `sent` payload
        let ask_stdout = serde_json::json!({
            "seq": 11,
            "sent": {
                "message": {
                    "seq": 11, "ts": "2026-11-29T10:00:00Z",
                    "from_id": "human", "from_title": "user", "from_tool": "cli",
                    "to_id": "peer-a", "to_title": "Alpha", "kind": "ask",
                    "body": "status?", "delivered": true
                },
                "delivery": { "delivered": true, "woke_waiter": false }
            },
            "reply": null,
            "timed_out": false
        })
        .to_string();
        let parsed_ask = parse_cli_send_chat_output(&ask_stdout, "main".into()).unwrap();
        assert_eq!(parsed_ask.profile, "main");
        assert_eq!(parsed_ask.message.seq, 11);
        assert_eq!(parsed_ask.message.kind, ChatKind::Ask);
        assert!(parsed_ask.delivery.unwrap().delivered);
        assert!(parsed_ask.recipients.is_none());

        // 6. Parse `gato chat broadcast --json` payload
        let bc_stdout = serde_json::json!({
            "seq": 12,
            "message": {
                "seq": 12, "ts": "2026-11-29T10:01:00Z",
                "from_id": "human", "from_title": "user", "from_tool": "cli",
                "to_title": "@all", "kind": "broadcast",
                "body": "freeze", "delivered": true
            },
            "recipients": [
                { "id": "peer-a", "title": "Alpha", "delivered": true }
            ]
        })
        .to_string();
        let parsed_bc = parse_cli_send_chat_output(&bc_stdout, "main".into()).unwrap();
        assert_eq!(parsed_bc.message.seq, 12);
        assert_eq!(parsed_bc.recipients.unwrap().len(), 1);
        assert!(parsed_bc.delivery.is_none());

        // 7. Mutation fallback predicate: transport/502/bare-404 fall back; API validation errors do not.
        assert!(should_fallback_chat_mutation(&BridgeHttpError::Transport(
            anyhow!("daemon unavailable")
        )));
        assert!(should_fallback_chat_mutation(&BridgeHttpError::Api {
            status: StatusCode::NOT_FOUND,
            error_code: None,
            message: String::new(),
        }));
        assert!(!should_fallback_chat_mutation(&BridgeHttpError::Api {
            status: StatusCode::NOT_FOUND,
            error_code: Some("peer_not_found".into()),
            message: "Peer not found".into(),
        }));
        assert!(!should_fallback_chat_mutation(&BridgeHttpError::Api {
            status: StatusCode::FORBIDDEN,
            error_code: Some("read_only".into()),
            message: "Read only".into(),
        }));
    }

    #[test]
    fn instruct_chat_task_prompt_and_local_peer_resolution() {
        let prompt = format_chat_task_prompt_for_target(
            "peer-beta-1234",
            "Backend API",
            "codex",
            "ask how auth works\r\n",
        );
        assert_eq!(
            prompt,
            "[gato chat task — talk to \"Backend API\" (codex)]\nask how auth works\nRun `gato chat ask 'Backend API' \"<your question>\"` to ask \"Backend API\" directly (or `gato chat send` / `gato chat history`), then summarize what you learn for the user."
        );

        let tmp = tempfile::TempDir::new().unwrap();
        let prof_dir = tmp.path().join("profiles/main");
        fs::create_dir_all(&prof_dir).unwrap();
        fs::write(
            prof_dir.join("sessions.json"),
            serde_json::json!([
                { "id": "aaa111", "title": "Alpha", "tool": "claude" },
                { "id": "bbb222", "title": "Backend API", "tool": "codex" },
                { "id": "ccc333", "title": "Deleted", "tool": "claude", "trashed_at": "2026-11-29T00:00:00Z" }
            ])
            .to_string(),
        )
        .unwrap();

        let (src, tid, ttitle, ttool) =
            resolve_local_instruct_peers(tmp.path(), "main", "Alpha", "bbb222").unwrap();
        assert_eq!(src, "aaa111");
        assert_eq!(tid, "bbb222");
        assert_eq!(ttitle, "Backend API");
        assert_eq!(ttool, "codex");

        // Self-chat and trashed peer must fail cleanly.
        assert!(resolve_local_instruct_peers(tmp.path(), "main", "aaa111", "Alpha").is_err());
        assert!(resolve_local_instruct_peers(tmp.path(), "main", "aaa111", "ccc333").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn command_runner_pipes_stdin_cleanly() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "cat"]);
        let (ok, out, err) = run_command_with_stdin_and_timeout(
            &mut cmd,
            Some(b"line1\nline2"),
            Duration::from_secs(2),
        )
        .expect("run cat with stdin");
        assert!(ok);
        assert_eq!(out, "line1\nline2");
        assert!(err.is_empty());
    }

    #[test]
    fn acp_attachment_payload_supports_image_resource_and_audio_kinds() {
        let img = AcpPromptImage {
            data_base64: "data:image/png;base64,iVBORw0KGgo=".into(),
            mime_type: "image/png".into(),
            name: Some("screen.png".into()),
            kind: None,
        };
        let v = build_acp_attachment_payload(&img).expect("image payload");
        assert_eq!(v["kind"], "image");
        assert_eq!(v["mime_type"], "image/png");
        assert_eq!(v["data"], "iVBORw0KGgo=");
        assert_eq!(v["name"], "screen.png");

        let pdf = AcpPromptImage {
            data_base64: "JVBERi0xLjc=".into(),
            mime_type: "application/pdf".into(),
            name: Some("spec.pdf".into()),
            kind: None,
        };
        let pv = build_acp_attachment_payload(&pdf).expect("resource payload");
        assert_eq!(pv["kind"], "resource");
        assert_eq!(pv["mime_type"], "application/pdf");

        let explicit_res = AcpPromptImage {
            data_base64: "aGVsbG8=".into(),
            mime_type: "text/plain".into(),
            name: Some("notes.txt".into()),
            kind: Some("resource".into()),
        };
        let ev = build_acp_attachment_payload(&explicit_res).expect("explicit resource");
        assert_eq!(ev["kind"], "resource");

        let audio = AcpPromptImage {
            data_base64: "UklGRg==".into(),
            mime_type: "audio/wav".into(),
            name: Some("clip.wav".into()),
            kind: None,
        };
        assert_eq!(
            build_acp_attachment_payload(&audio).unwrap()["kind"],
            "audio"
        );

        let empty = AcpPromptImage {
            data_base64: "   ".into(),
            mime_type: "image/png".into(),
            name: None,
            kind: None,
        };
        assert!(build_acp_attachment_payload(&empty).is_none());
    }

    #[test]
    fn route_or_offline_fallback_handles_501_and_bare_404_only() {
        assert!(should_fallback_route_or_offline(&BridgeHttpError::Api {
            status: StatusCode::NOT_IMPLEMENTED,
            error_code: None,
            message: String::new(),
        }));
        assert!(should_fallback_route_or_offline(&BridgeHttpError::Api {
            status: StatusCode::NOT_FOUND,
            error_code: None,
            message: String::new(),
        }));
        assert!(!should_fallback_route_or_offline(&BridgeHttpError::Api {
            status: StatusCode::CONFLICT,
            error_code: Some("capabilities_unknown".into()),
            message: "Conflict".into(),
        }));
        assert!(!should_fallback_route_or_offline(&BridgeHttpError::Api {
            status: StatusCode::BAD_REQUEST,
            error_code: Some("invalid_patch".into()),
            message: "Bad hunk".into(),
        }));
    }
}
