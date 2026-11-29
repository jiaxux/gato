//! Async HTTP bridge to the local `gato serve` daemon + automatic loopback
//! daemon bootstrapping and token-rotation handling.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Client, Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::sync::{Mutex as AsyncMutex, RwLock};

use crate::config_reader;
use crate::models::{
    AgentInfo, ChatMessagesResponse, ChatPeersResponse, CreateSessionPayload, DeleteSessionOptions,
    DiffFileContent, DiffFilesResponse, GatoSession, InstructChatPayload, InstructChatResponse,
    ProfileInfo, SendChatPayload, SendChatResponse, SessionFileContentResponse,
    SessionFilesResponse, SessionOutputResponse, SessionsEnvelope,
};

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
}

impl GatoBridge {
    pub fn new(app_dir: PathBuf) -> Self {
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
        }
    }

    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }

    /// Locate the installed `gato` binary (`$GATO_BIN`, `~/.local/bin/gato`,
    /// `/opt/homebrew/bin/gato`, `/usr/local/bin/gato`, or `$PATH`).
    pub fn find_gato_binary() -> Option<PathBuf> {
        if let Ok(explicit) = std::env::var("GATO_BIN") {
            let p = PathBuf::from(explicit.trim());
            if p.is_file() {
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

        if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(found);
        }

        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join("gato");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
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

    /// Return the active daemon endpoint, discovering an existing daemon or
    /// auto-starting a loopback-only `gato serve --daemon --host 127.0.0.1`.
    /// Serialized by a singleflight lock so concurrent boot requests never
    /// race-spawn multiple daemons.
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

        // Try discovering a running daemon from disk files first.
        if let Some(discovered) = self.discover_running_daemon_async().await {
            if self.ping_endpoint(&discovered).await {
                *self.endpoint.write().await = Some(discovered.clone());
                return Ok(discovered);
            }
        }

        // Auto-spawn loopback daemon using installed `gato`.
        let bin = tokio::task::spawn_blocking(Self::find_gato_binary)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| {
                anyhow!(
                    "Could not find `gato` binary in ~/.local/bin, Homebrew, or PATH. \
                     Install Gato CLI or set GATO_BIN to connect Gato Desktop."
                )
            })?;

        tracing::info!(bin = %bin.display(), "Auto-starting local `gato serve --daemon`");
        let spawn_bin = bin.clone();
        let spawn_result = tokio::task::spawn_blocking(move || {
            Command::new(&spawn_bin)
                .args(["serve", "--daemon", "--host", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
        })
        .await
        .context("failed to join daemon spawn task")?
        .with_context(|| format!("failed to invoke `{}`", bin.display()))?;

        if !spawn_result.status.success() {
            let stderr = String::from_utf8_lossy(&spawn_result.stderr);
            tracing::warn!(stderr = %stderr.trim(), "gato serve --daemon exited non-zero; checking if daemon is already listening");
        }

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if let Some(ep) = self.discover_running_daemon_async().await {
                if self.ping_endpoint(&ep).await {
                    *self.endpoint.write().await = Some(ep.clone());
                    return Ok(ep);
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        bail!(
            "Timed out waiting for local `gato serve` daemon at {}. Run `gato serve --status` to inspect.",
            self.app_dir.display()
        )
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
        let mut req = self.client.get(&url).timeout(Duration::from_millis(1200));
        if let Some(ref tok) = ep.token {
            req = req.bearer_auth(tok);
        }
        match req.send().await {
            Ok(resp) => resp.status().is_success() || resp.status() == StatusCode::UNAUTHORIZED,
            Err(_) => false,
        }
    }

    async fn send_request<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Response> {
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
        let resp = self.send_request(method.clone(), path, body).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = extract_error_message(&text).unwrap_or(text);
            bail!("{method} {path} failed ({status}): {detail}");
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse JSON from {method} {path}"))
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

    pub async fn list_sessions(&self, state: Option<&str>) -> Result<SessionsEnvelope> {
        let path = match state.map(str::trim).filter(|s| !s.is_empty()) {
            Some(st) => format!("/api/sessions?state={}", url_encode(st)),
            None => "/api/sessions?state=all".to_string(),
        };
        self.get_json(&path).await
    }

    pub async fn create_session(&self, payload: &CreateSessionPayload) -> Result<GatoSession> {
        self.request_json(Method::POST, "/api/sessions", Some(payload))
            .await
    }

    pub async fn start_session(&self, id: &str) -> Result<GatoSession> {
        self.post_empty_json(&format!("/api/sessions/{}/start", url_encode(id)))
            .await
    }

    pub async fn stop_session(&self, id: &str) -> Result<GatoSession> {
        self.post_empty_json(&format!("/api/sessions/{}/stop", url_encode(id)))
            .await
    }

    pub async fn ensure_session(&self, id: &str) -> Result<serde_json::Value> {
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
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}", url_encode(id)),
            Some(&body),
        )
        .await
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
        self.request_json(
            Method::POST,
            &format!("/api/sessions/{}/trash", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn restore_session(&self, id: &str) -> Result<GatoSession> {
        self.post_empty_json(&format!("/api/sessions/{}/restore", url_encode(id)))
            .await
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
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}/archive", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn snooze_session(&self, id: &str, minutes: Option<u32>) -> Result<GatoSession> {
        let body = serde_json::json!({ "minutes": minutes });
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}/snooze", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn toggle_unread(&self, id: &str, unread: bool) -> Result<GatoSession> {
        let body = serde_json::json!({ "unread": unread });
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}/unread", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn pin_session(&self, id: &str, pinned: bool) -> Result<GatoSession> {
        let body = serde_json::json!({ "pinned": pinned });
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}/pin", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn set_session_color(&self, id: &str, color: Option<&str>) -> Result<GatoSession> {
        let body = serde_json::json!({ "color": color });
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}/color", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn send_session_input(
        &self,
        id: &str,
        message: &str,
        revive: bool,
    ) -> Result<serde_json::Value> {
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
    ) -> Result<serde_json::Value> {
        let body = serde_json::json!({
            "data": data_base64,
            "mime_type": mime,
        });
        self.request_json(
            Method::POST,
            &format!("/api/sessions/{}/paste-image", url_encode(id)),
            Some(&body),
        )
        .await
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
        self.get_json(&format!(
            "/api/sessions/{}/file?path={}",
            url_encode(id),
            url_encode(rel_path)
        ))
        .await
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
        self.request_json(
            Method::PATCH,
            &format!("/api/sessions/{}/diff-base", url_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn fork_session(
        &self,
        source_id: &str,
        title: Option<String>,
    ) -> Result<GatoSession> {
        // Look up the source session to determine structured vs terminal fork.
        let envelope = self.list_sessions(Some("all")).await?;
        let source = envelope
            .sessions
            .iter()
            .find(|s| s.id == source_id)
            .ok_or_else(|| anyhow!("Source session '{source_id}' not found"))?;

        if source.view == "structured" {
            if let Some(ref acp_sid) = source.acp_session_id {
                let payload = CreateSessionPayload {
                    title,
                    path: source.project_path.clone(),
                    tool: source.tool.clone(),
                    group: source.group_path.clone(),
                    yolo_mode: source.yolo_mode,
                    profile: if source.profile.is_empty() {
                        None
                    } else {
                        Some(source.profile.clone())
                    },
                    view: Some("structured".to_string()),
                    fork_from: Some(acp_sid.clone()),
                    ..Default::default()
                };
                return self.create_session(&payload).await;
            }
        }

        // Terminal sessions fork via `gato add --fork-from <source_id> --launch`
        // so all agent-specific fork strategies (Claude, Codex, Antigravity,
        // OpenCode) run through Gato's canonical implementation.
        let profile = source.profile.clone();
        let src_id_owned = source_id.to_string();
        let existing_ids: std::collections::HashSet<String> =
            envelope.sessions.iter().map(|s| s.id.clone()).collect();

        let (success, stdout_str, stderr_str) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let bin = Self::find_gato_binary()
                    .ok_or_else(|| anyhow!("`gato` binary required to fork terminal sessions"))?;
                let mut cmd = Command::new(&bin);
                if !profile.is_empty() {
                    cmd.args(["-p", &profile]);
                }
                cmd.args(["add", &format!("--fork-from={src_id_owned}"), "--launch"]);
                if let Some(ref t) = title {
                    if !t.trim().is_empty() {
                        cmd.arg(format!("--title={}", t.trim()));
                    }
                }
                run_command_with_timeout(&mut cmd, Duration::from_secs(30))
                    .context("failed to run `gato add --fork-from`")
            })
            .await
            .context("fork task join failed")??;

        if !success {
            bail!(
                "Fork failed: {}",
                if !stderr_str.trim().is_empty() {
                    stderr_str.trim()
                } else {
                    stdout_str.trim()
                }
            );
        }

        // Re-fetch sessions to locate the newly forked instance.
        for _ in 0..8 {
            let updated = self.list_sessions(Some("all")).await?;
            if let Some(created) = updated
                .sessions
                .into_iter()
                .find(|s| !existing_ids.contains(&s.id))
            {
                return Ok(created);
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        bail!("Fork succeeded but new session did not appear in daemon list yet")
    }

    pub async fn open_terminal(&self, id: &str, index: u32) -> Result<serde_json::Value> {
        let path = if index == 0 {
            format!("/api/sessions/{}/terminal", url_encode(id))
        } else {
            format!("/api/sessions/{}/terminal?index={index}", url_encode(id))
        };
        self.post_empty_json(&path).await
    }

    pub async fn open_container_terminal(&self, id: &str, index: u32) -> Result<serde_json::Value> {
        let path = if index == 0 {
            format!("/api/sessions/{}/container-terminal", url_encode(id))
        } else {
            format!(
                "/api/sessions/{}/container-terminal?index={index}",
                url_encode(id)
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
    // Agent Chat Bus Operations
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
        self.get_json(&path).await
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
            params.push(format!("limit={}", lim.clamp(1, 500)));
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
        self.get_json(&path).await
    }

    pub async fn send_chat_message(&self, req: &SendChatPayload) -> Result<SendChatResponse> {
        self.request_json(Method::POST, "/api/chat/send", Some(req))
            .await
    }

    pub async fn instruct_chat_agent(
        &self,
        req: &InstructChatPayload,
    ) -> Result<InstructChatResponse> {
        self.request_json(Method::POST, "/api/chat/instruct", Some(req))
            .await
    }

    /// Graceful fallback session list directly from `<app_dir>/profiles/*/sessions.json`
    /// if `gato serve` is not reachable yet.
    pub fn fallback_read_sessions_from_disk(&self) -> SessionsEnvelope {
        read_sessions_from_disk(&self.app_dir)
    }

    /// Async wrapper running [`Self::fallback_read_sessions_from_disk`] off the
    /// Tokio worker thread.
    pub async fn fallback_read_sessions_from_disk_async(&self) -> SessionsEnvelope {
        let dir = self.app_dir.clone();
        tokio::task::spawn_blocking(move || read_sessions_from_disk(&dir))
            .await
            .unwrap_or_default()
    }

    /// Look up a single session's metadata from disk (`<app_dir>/profiles/*/sessions.json`),
    /// used as a fallback by `DirectPty` when launching an agent without daemon/tmux.
    pub fn lookup_session_from_disk(&self, session_id: &str) -> Option<GatoSession> {
        read_sessions_from_disk(&self.app_dir)
            .sessions
            .into_iter()
            .find(|s| s.id == session_id)
    }
}

pub fn read_sessions_from_disk(app_dir: &Path) -> SessionsEnvelope {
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
            let raw_status = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let status = to_pascal_status(raw_status).to_string();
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
            let branch = item
                .get("worktree_info")
                .and_then(|w| w.get("branch"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    item.get("workspace_info")
                        .and_then(|w| w.get("branch"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                });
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
                tool: item
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                status,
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
                branch,
                ssh_host,
                ssh_remote_tmux,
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
                view: item
                    .get("view")
                    .and_then(|v| v.as_str())
                    .unwrap_or("terminal")
                    .to_string(),
                profile: profile.clone(),
                ..Default::default()
            });
        }
    }
    SessionsEnvelope {
        sessions,
        workspace_ordering: Vec::new(),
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
    const MAX_CAPTURE_BYTES: u64 = 256 * 1024;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn child process")?;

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
                    drop(out_reader);
                    drop(err_reader);
                    bail!("command timed out after {}s", timeout.as_secs());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(out_reader);
                drop(err_reader);
                return Err(e).context("failed while waiting for child process");
            }
        }
    };

    let out_bytes = out_reader.join().unwrap_or_default();
    let err_bytes = err_reader.join().unwrap_or_default();
    Ok((
        status.success(),
        String::from_utf8_lossy(&out_bytes).into_owned(),
        String::from_utf8_lossy(&err_bytes).into_owned(),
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

fn extract_error_message(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("message")
        .and_then(|m| m.as_str())
        .or_else(|| v.get("error").and_then(|e| e.as_str()))
        .map(str::to_string)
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
}
