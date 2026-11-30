//! Plugin management REST API: list plugins and enable/disable them. The web
//! twin of `aoe plugin`.
//!
//! The enable/disable toggle is a mutation that runs on the host, so it
//! requires read-write mode AND an elevated session when login is enabled,
//! mirroring the requires-elevation settings fields.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Mutex;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use cap_std::ambient_authority;
use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{error_response, mutation_gate, read_only_response, AppState};
use crate::plugin;
use crate::plugin::install::OperationLog;
use crate::server::auth::{AuthenticatedSession, LoopbackTrusted};

const CAP_COMPOSER_READ: &str = "composer.read";
const MAX_PLUGIN_ICON_BYTES: usize = 2 * 1024 * 1024;

/// `GET /api/plugins`: every known plugin plus load errors.
pub async fn list_plugins() -> Json<serde_json::Value> {
    let registry = plugin::registry();
    Json(json!({
        "plugins": registry.all().iter().map(|p| p.view()).collect::<Vec<_>>(),
        "load_errors": registry.load_errors(),
    }))
}

/// Resolve a plugin's declared `icon_asset` (repository-relative, already
/// `screenshot_path_ok`-checked) against its install directory, refusing to
/// serve anything outside that directory. Both `dir` and the joined path are
/// canonicalized so a symlink or `..` segment cannot escape containment; the
/// caller passes the already-loaded `dir`/`rel` rather than this function
/// touching the registry, so it is plain path logic and testable without a
/// running plugin host.
fn resolve_plugin_icon_path(dir: &std::path::Path, rel: &str) -> Option<PathBuf> {
    if !gato_plugin_api::screenshot_path_ok(rel) {
        return None;
    }
    let root = dir.canonicalize().ok()?;
    let target = root.join(rel).canonicalize().ok()?;
    target.starts_with(&root).then_some(target)
}

fn content_type_for_icon(path: &std::path::Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg") | Some("jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

#[derive(Debug)]
enum IconReadError {
    NotFound,
    TooLarge,
}

/// Open and read a plugin's icon beneath its install directory using a
/// `cap_std` capability handle, rejecting directories/special files and capping
/// reads at `max_bytes`.
fn read_plugin_icon(
    dir: &std::path::Path,
    rel: &str,
    max_bytes: usize,
) -> Result<(&'static str, Vec<u8>), IconReadError> {
    let target = resolve_plugin_icon_path(dir, rel).ok_or(IconReadError::NotFound)?;
    let content_type = content_type_for_icon(&target).ok_or(IconReadError::NotFound)?;
    let root = dir.canonicalize().map_err(|_| IconReadError::NotFound)?;
    let rel_canonical = target
        .strip_prefix(&root)
        .map_err(|_| IconReadError::NotFound)?;
    let cap_dir =
        Dir::open_ambient_dir(&root, ambient_authority()).map_err(|_| IconReadError::NotFound)?;
    let mut file = cap_dir
        .open(rel_canonical)
        .map_err(|_| IconReadError::NotFound)?;
    let meta = file.metadata().map_err(|_| IconReadError::NotFound)?;
    if !meta.is_file() {
        return Err(IconReadError::NotFound);
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| IconReadError::NotFound)?;
    if bytes.len() > max_bytes {
        return Err(IconReadError::TooLarge);
    }
    Ok((content_type, bytes))
}

/// `GET /api/plugins/{id}/icon`: stream an installed plugin's `icon_asset`
/// from its install directory. Mirrors `serve_sound_file`'s allowlist-then-read
/// shape: the manifest path is re-validated and re-joined against the
/// plugin's own directory rather than trusted from a cached URL. A builtin
/// (no install directory) or a plugin with no `icon_asset` 404s.
pub async fn serve_plugin_icon(Path(id): Path<String>) -> Response {
    let registry = plugin::registry();
    let Some(plugin) = registry.all().iter().find(|p| p.id() == id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (Some(dir), Some(rel)) = (plugin.dir.clone(), plugin.manifest.icon_asset.clone()) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let read =
        tokio::task::spawn_blocking(move || read_plugin_icon(&dir, &rel, MAX_PLUGIN_ICON_BYTES))
            .await;
    let (content_type, bytes) = match read {
        Ok(Ok(pair)) => pair,
        Ok(Err(IconReadError::TooLarge)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Ok(Err(IconReadError::NotFound)) | Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "private, max-age=3600"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

/// One active plugin command, normalized for the dashboard command palette and
/// keymap: the namespaced `fqid`, its declared keybind chords, and its optional
/// client-executed `action`. The web binds and renders these without parsing
/// raw manifests.
#[derive(Serialize)]
struct PluginCommandView {
    fqid: String,
    plugin_id: String,
    id: String,
    title: String,
    description: String,
    keybinds: Vec<String>,
    action: Option<gato_plugin_api::ClientAction>,
}

/// `GET /api/plugins/commands`: active plugins' contributed commands, each with
/// the chords bound to it and its client action. Reads the registry (manifests),
/// not workers, so it is safe in read-only mode.
pub async fn plugin_commands() -> Json<serde_json::Value> {
    let registry = plugin::registry();
    let mut commands = Vec::new();
    for p in registry.active() {
        let plugin_id = p.id().to_string();
        for c in &p.manifest.commands {
            let fqid = format!("plugin.{plugin_id}.{}", c.id);
            let keybinds = p
                .manifest
                .keybinds
                .iter()
                .filter(|kb| kb.command == c.id || kb.command == fqid)
                .map(|kb| kb.key.clone())
                .collect();
            commands.push(PluginCommandView {
                fqid: fqid.clone(),
                plugin_id: plugin_id.clone(),
                id: c.id.clone(),
                title: c.title.clone(),
                description: c.description.clone(),
                keybinds,
                action: c.action.clone(),
            });
        }
    }
    Json(json!({ "commands": commands }))
}

/// `GET /api/plugins/ui-state`: the plugin host's aggregated UI-state snapshot
/// (the slots workers have pushed, plus the notification ring). Empty when no
/// host is running (read-only mode, or a TUI-only build with no daemon). The
/// dashboard polls this alongside `/api/sessions` and renders each slot itself.
pub async fn plugin_ui_state(
    State(state): State<std::sync::Arc<AppState>>,
) -> Json<serde_json::Value> {
    let empty = || json!({ "entries": [], "notifications": [] });
    match state.plugin_host.as_ref().map(|h| h.ui_snapshot()) {
        Some(snapshot) => Json(serde_json::to_value(snapshot).unwrap_or_else(|e| {
            // Serializing the snapshot should never fail; if it somehow does,
            // keep the response shape stable rather than returning JSON null.
            tracing::warn!(target: "serve.api", "failed to serialize plugin UI snapshot: {e}");
            empty()
        })),
        None => Json(empty()),
    }
}

/// `GET /api/plugins/updates`: which installed external plugins have an update
/// available. An explicit, on-demand network check (the dashboard "Check for
/// updates" button), kept off the always-on `GET /api/plugins` list path so a
/// settings render never blocks on git/network. Allowed in read-only mode: it
/// reads remote state and mutates nothing.
pub async fn plugin_updates() -> Json<serde_json::Value> {
    Json(json!({ "updates": plugin::update_check::outdated().await }))
}

#[derive(Deserialize)]
pub struct DiscoverQuery {
    #[serde(default)]
    pub q: Option<String>,
}

/// `GET /api/plugins/discover?q=`: search the `aoe-plugin` GitHub topic. The
/// dashboard "Search GitHub" button. Browse-only: the dashboard has no install
/// path (capability approval needs a terminal), so each result carries an
/// `install_command` the user copies. On a GitHub failure (notably the
/// unauthenticated search rate limit) the message is returned for the UI to
/// show, rather than a generic 500.
pub async fn plugin_discover(Query(query): Query<DiscoverQuery>) -> Response {
    match plugin::discover::discover(query.q.as_deref()).await {
        Ok(results) => Json(json!({ "results": results })).into_response(),
        Err(e) => error_response(StatusCode::BAD_GATEWAY, "discover_failed", format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub struct DetailsQuery {
    pub source: String,
}

/// `GET /api/plugins/details?source=gh:owner/repo`: the on-demand detail for one
/// plugin source (manifest fields + release tags) backing the dashboard detail
/// modal. Allowed in read-only mode; reads remote state and mutates nothing.
pub async fn plugin_details(Query(query): Query<DetailsQuery>) -> Response {
    match plugin::discover::details(&query.source).await {
        Ok(detail) => Json(detail).into_response(),
        // `details()` only hard-errors on an invalid / unsupported `source`; a
        // GitHub fetch failure is reported in-band (manifest_error / empty
        // release tags), so a hard error here is bad client input, not an
        // upstream outage.
        Err(e) => error_response(StatusCode::BAD_REQUEST, "invalid_source", format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub struct PluginActionBody {
    /// The worker method to invoke (the plugin names it in its UI action
    /// payload, e.g. `github.refresh`).
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
    /// The session whose UI fired the action, if any. The host reads the
    /// baseline revision for this `(plugin, session)` scope so the dashboard
    /// waits only for that scope's re-pushed state. It is merged into
    /// `params.session_id` before forwarding to the worker.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `POST /api/plugins/{id}/action`: forward a dashboard UI action to the
/// plugin's worker as a fire-and-forget JSON-RPC notification.
/// The worker is the trust boundary: it acts only on methods it implements and
/// ignores the rest, so this never waits for or returns a worker result.
///
/// Gated on read-write mode only, not elevation. Unlike enable/disable, a UI
/// action does not mutate host-managed state (config, registry, grants,
/// lockfile) and grants no new host capability, so it does not warrant the
/// passphrase step-up, the same reasoning as `update_theme` in `system.rs`.
/// A routine `github.refresh` should not prompt for the passphrase.
pub async fn invoke_plugin_action(
    State(state): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<PluginActionBody>, JsonRejection>,
) -> Response {
    if state.read_only {
        return read_only_response();
    }
    // Plugin panes are hidden in CityHall (plugins are display only).
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let Some(host) = state.plugin_host.as_ref() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_host",
            "Plugin host is not running",
        );
    };
    // Read the UI revision before forwarding, not the value the dashboard
    // last polled: that one is stale, so an unrelated push between the last poll
    // and this click would already exceed it and clear the spinner before the
    // worker has done anything. Scoped to the firing UI's session so another
    // session's activity cannot move it. The dashboard holds the spinner until
    // this scope's revision moves off the baseline.
    let baseline_revision = host.ui_revision(&id, body.session_id.as_deref());
    // Forward the firing UI's session to the worker so a per-session action
    // (e.g. github.refresh) can scope its work to that session instead of every
    // one. Merged into the params object; a worker that does not use it ignores
    // it (the honest-plugin model).
    let mut params = body.params;
    strip_composer_snapshot_without_capability(&id, &mut params);
    if let Some(sid) = &body.session_id {
        match &mut params {
            serde_json::Value::Object(map) => {
                map.insert("session_id".into(), serde_json::Value::String(sid.clone()));
            }
            serde_json::Value::Null => params = json!({ "session_id": sid }),
            _ => {}
        }
    }
    if host.notify_worker(&id, &body.method, params).await {
        (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "baseline_revision": baseline_revision })),
        )
            .into_response()
    } else {
        error_response(
            StatusCode::NOT_FOUND,
            "no_worker",
            format!("No running worker for plugin {id}"),
        )
    }
}

#[derive(Deserialize)]
pub struct InvokeCommandBody {
    /// The session the command is invoked from. Forwarded to the worker so a
    /// per-session command scopes its work, and validated to exist first.
    pub session_id: String,
}

/// `POST /api/plugins/commands/{fqid}/invoke`: dispatch an action-less plugin
/// command to its worker as a fixed `plugin.command.invoke` fire-and-forget
/// notification.
///
/// This is the invocation path for a command with no client `action` (the
/// GitHub plugin's `status` / `refresh`), which the palette and keybinds cannot
/// reach through `open-ui-link`. Unlike `/action` (an arbitrary caller-named
/// worker method), the command is resolved from the registry and must exist,
/// carry no client action (a client action runs on the surface, not the
/// worker), and name a live session. The fixed `plugin.command.invoke` method
/// carries `{ command, session_id }`; the worker acts on commands it knows and
/// ignores the rest.
///
/// Read-write only, no elevation, the same reasoning as `invoke_plugin_action`:
/// it mutates no host-managed state and grants no capability.
pub async fn invoke_plugin_command(
    State(state): State<std::sync::Arc<AppState>>,
    Path(fqid): Path<String>,
    body: Result<Json<InvokeCommandBody>, JsonRejection>,
) -> Response {
    if state.read_only {
        return read_only_response();
    }
    // Plugin commands are not surfaced in CityHall (plugins are display only).
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    // Resolve fqid -> (plugin_id, has_action). Plugin ids contain dots, so match
    // against the registry rather than string-splitting the fqid.
    let mut resolved: Option<(String, bool)> = None;
    for p in plugin::registry().active() {
        let plugin_id = p.id().to_string();
        for c in &p.manifest.commands {
            if fqid == format!("plugin.{plugin_id}.{}", c.id) {
                resolved = Some((plugin_id.clone(), c.action.is_some()));
            }
        }
    }
    let Some((plugin_id, has_action)) = resolved else {
        return error_response(
            StatusCode::NOT_FOUND,
            "unknown_command",
            format!("No active plugin command {fqid}"),
        );
    };
    if has_action {
        return error_response(
            StatusCode::BAD_REQUEST,
            "client_action_command",
            format!(
                "{fqid} carries a client action; it is executed on the surface, not the worker"
            ),
        );
    }
    if !state
        .instances
        .read()
        .await
        .iter()
        .any(|i| i.id == body.session_id)
    {
        return error_response(
            StatusCode::NOT_FOUND,
            "unknown_session",
            format!("No session {}", body.session_id),
        );
    }
    let Some(host) = state.plugin_host.as_ref() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_host",
            "Plugin host is not running",
        );
    };
    let params = json!({ "command": fqid, "session_id": body.session_id });
    if host
        .notify_worker(&plugin_id, "plugin.command.invoke", params)
        .await
    {
        (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
    } else {
        error_response(
            StatusCode::NOT_FOUND,
            "no_worker",
            format!("No running worker for plugin {plugin_id}"),
        )
    }
}

fn strip_composer_snapshot_without_capability(plugin_id: &str, params: &mut serde_json::Value) {
    let can_read = plugin::registry()
        .get(plugin_id)
        .filter(|p| p.active())
        .is_some_and(|p| {
            p.manifest
                .capabilities
                .iter()
                .any(|cap| cap.as_str() == CAP_COMPOSER_READ)
        });
    if can_read {
        return;
    }
    if let serde_json::Value::Object(map) = params {
        map.remove("composer");
    }
}

/// `GET /api/plugins/{id}/update/preview`: classify the available update for one
/// installed external plugin (no_update / safe_update / consent_required) and,
/// when consent is required, return the structured disclosure the dashboard and
/// TUI render. Gated on read-write mode only, NOT elevation: it mutates no host
/// state and it powers the approval UI, so a non-elevated session must be able
/// to fetch the capability diff before deciding (elevation is required on the
/// actual apply). Network failures (no release, dead remote) surface as a 502.
pub async fn plugin_update_preview(
    State(state): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    if state.read_only {
        return read_only_response();
    }
    // Plugin updates are hidden and closed in CityHall (plugins are display only).
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    match plugin::install::preview_update(&id).await {
        Ok(preview) => Json(preview).into_response(),
        Err(e) => error_response(StatusCode::BAD_GATEWAY, "preview_failed", format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub struct ApplyUpdateBody {
    /// The fingerprint the user approved, from the preview. Pins the apply to
    /// exactly what was shown: if the remote moved since, the apply is refused.
    #[serde(default)]
    pub expected_fingerprint: Option<String>,
}

/// `POST /api/plugins/{id}/update/apply`: apply an update the user approved in
/// the dashboard, granting whatever the fetched manifest declares. A privileged
/// host mutation (it can expand the capability set and run build steps), so it
/// is gated on read-write mode AND elevation, like enable/disable. Runs as a
/// host-side job so the build is observable; returns a `job_id` the dashboard
/// polls for the live log. A fingerprint mismatch (the remote moved since the
/// preview) surfaces as a failed job, which the UI recovers from by
/// re-previewing.
pub async fn apply_plugin_update(
    State(state): State<std::sync::Arc<AppState>>,
    session: Option<axum::Extension<AuthenticatedSession>>,
    loopback: Option<axum::Extension<LoopbackTrusted>>,
    Path(id): Path<String>,
    body: Result<Json<ApplyUpdateBody>, JsonRejection>,
) -> Response {
    if let Err(resp) = mutation_gate(&state, session.as_deref(), loopback.is_some()).await {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let plugin_id = id.clone();
    let fingerprint = body.expected_fingerprint;
    start_job(state, PluginJobKind::Update, id, move |log| async move {
        plugin::install::apply_update(&plugin_id, fingerprint, &log)
            .await
            .map(|_| ())
    })
}

#[derive(Deserialize)]
pub struct DismissUpdateBody {
    /// The fingerprint of the update the user declined, from the preview.
    pub fingerprint: String,
}

/// `POST /api/plugins/{id}/update/dismiss`: record that the user declined an
/// available update, so the popup and the auto-update notification stop nagging
/// until the next version. Mutates host config and suppresses a security
/// signal, so it is gated like apply (read-write + elevation).
pub async fn dismiss_plugin_update(
    State(state): State<std::sync::Arc<AppState>>,
    session: Option<axum::Extension<AuthenticatedSession>>,
    loopback: Option<axum::Extension<LoopbackTrusted>>,
    Path(id): Path<String>,
    body: Result<Json<DismissUpdateBody>, JsonRejection>,
) -> Response {
    if let Err(resp) = mutation_gate(&state, session.as_deref(), loopback.is_some()).await {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let result = tokio::task::spawn_blocking(move || {
        plugin::install::dismiss_update(&id, &body.fingerprint)
    })
    .await;
    match result {
        Ok(Ok(())) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Ok(Err(e)) => error_response(StatusCode::BAD_REQUEST, "plugin_error", format!("{e:#}")),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()),
    }
}

#[derive(Deserialize)]
pub struct SetEnabledBody {
    pub enabled: bool,
}

/// `POST /api/plugins/{id}/enabled`
pub async fn set_plugin_enabled(
    State(state): State<std::sync::Arc<AppState>>,
    session: Option<axum::Extension<AuthenticatedSession>>,
    loopback: Option<axum::Extension<LoopbackTrusted>>,
    Path(id): Path<String>,
    body: Result<Json<SetEnabledBody>, JsonRejection>,
) -> Response {
    if let Err(resp) = mutation_gate(&state, session.as_deref(), loopback.is_some()).await {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let result =
        tokio::task::spawn_blocking(move || plugin::install::set_enabled(&id, body.enabled)).await;
    match result {
        Ok(Ok(())) => {
            // set_enabled reloaded the global registry on disk; reconcile the
            // live host so enabling launches the worker and disabling tears it
            // down, without waiting for a full daemon restart. reconcile is
            // async, so it runs here after the sync spawn_blocking returns,
            // never inside it.
            if let Some(host) = state.plugin_host.clone() {
                host.reconcile(&crate::plugin::registry()).await;
            }
            list_plugins().await.into_response()
        }
        Ok(Err(e)) => error_response(StatusCode::BAD_REQUEST, "plugin_error", format!("{e:#}")),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()),
    }
}

// Plugin lifecycle jobs: install, update, and uninstall.

use std::sync::atomic::{AtomicBool, Ordering};

/// A host-side plugin lifecycle operation the dashboard started and tails. The
/// daemon owns the work; the browser polls `GET /api/plugins/jobs/{id}` for
/// status plus the live log tail.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginJobKind {
    Install,
    Update,
    Uninstall,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PluginJobStatus {
    Running,
    Succeeded,
    Failed { error: String },
}

#[derive(Clone, Serialize)]
pub struct PluginJob {
    pub id: String,
    pub kind: PluginJobKind,
    /// What is being operated on: a source slug for install, a plugin id else.
    pub target: String,
    pub status: PluginJobStatus,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// On-disk log file; never serialized (read via the tail endpoint instead).
    #[serde(skip)]
    log_path: PathBuf,
}

/// Drop finished jobs and their log files older than this when a new job
/// starts. A dashboard polls a job for seconds to minutes; an hour is a wide
/// margin that bounds the in-memory map and the on-disk logs over a long-lived
/// daemon.
const FINISHED_JOB_TTL_SECS: i64 = 3600;

/// In-memory registry of plugin lifecycle jobs. Dies with the daemon: a job
/// running at shutdown is gone, but its on-disk log survives so a tail after a
/// restart still shows what happened, just without live status.
// ponytail: in-memory only; a persisted job table would need process
// supervision and orphaned-build recovery to mean anything. Add that only if
// restart-survival of in-flight jobs is ever required.
pub struct PluginJobRegistry {
    jobs: Mutex<HashMap<String, PluginJob>>,
    /// At most one lifecycle mutation runs at a time. Config + lockfile writes
    /// and in-place tree mutations are not concurrency-safe, so a second start
    /// is rejected with 409 rather than queued (a queued mutation can go stale
    /// before it runs).
    active: AtomicBool,
}

impl Default for PluginJobRegistry {
    fn default() -> Self {
        Self::new()
    }
}

enum BeginJobError {
    AlreadyActive,
    DirUnavailable(anyhow::Error),
}

struct ActiveJobGuard {
    jobs: std::sync::Arc<PluginJobRegistry>,
    id: String,
    finished: bool,
}

impl ActiveJobGuard {
    fn finish(mut self, result: anyhow::Result<()>) {
        self.finished = true;
        self.jobs.finish(&self.id, result);
    }
}

impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.jobs.finish(
                &self.id,
                Err(anyhow::anyhow!("plugin lifecycle job panicked")),
            );
        }
    }
}

impl PluginJobRegistry {
    pub fn new() -> Self {
        Self {
            jobs: Mutex::new(HashMap::new()),
            active: AtomicBool::new(false),
        }
    }

    fn lock_jobs(&self) -> std::sync::MutexGuard<'_, HashMap<String, PluginJob>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Begin a job if no other lifecycle mutation is active. Returns the job id,
    /// its log path, and any stale finished-job log paths to unlink off-thread.
    fn begin(
        &self,
        kind: PluginJobKind,
        target: String,
    ) -> Result<(String, PathBuf, Vec<PathBuf>), BeginJobError> {
        if self
            .active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(BeginJobError::AlreadyActive);
        }
        let log_path = match plugin::plugins_dir() {
            Ok(dir) => dir
                .join("jobs")
                .join(format!("{}.log", uuid::Uuid::new_v4())),
            Err(e) => {
                self.active.store(false, Ordering::SeqCst);
                return Err(BeginJobError::DirUnavailable(e));
            }
        };
        let id = uuid::Uuid::new_v4().to_string();
        let stale_logs = self.prune_stale_entries();
        let job = PluginJob {
            id: id.clone(),
            kind,
            target,
            status: PluginJobStatus::Running,
            started_at: chrono::Utc::now().timestamp(),
            finished_at: None,
            log_path: log_path.clone(),
        };
        self.lock_jobs().insert(id.clone(), job);
        Ok((id, log_path, stale_logs))
    }

    /// Mark a job done and release the single-active guard.
    fn finish(&self, id: &str, result: anyhow::Result<()>) {
        if let Some(job) = self.lock_jobs().get_mut(id) {
            job.finished_at = Some(chrono::Utc::now().timestamp());
            job.status = match result {
                Ok(()) => PluginJobStatus::Succeeded,
                Err(e) => PluginJobStatus::Failed {
                    error: format!("{e:#}"),
                },
            };
        }
        self.active.store(false, Ordering::SeqCst);
    }

    pub fn get(&self, id: &str) -> Option<PluginJob> {
        self.lock_jobs().get(id).cloned()
    }

    /// Drop finished jobs older than the TTL from the in-memory map and return
    /// their log paths so filesystem removal happens outside the mutex and off
    /// the async executor.
    fn prune_stale_entries(&self) -> Vec<PathBuf> {
        let cutoff = chrono::Utc::now().timestamp() - FINISHED_JOB_TTL_SECS;
        let mut stale_paths = Vec::new();
        self.lock_jobs().retain(|_, job| {
            let stale = job.finished_at.is_some_and(|t| t < cutoff);
            if stale {
                stale_paths.push(job.log_path.clone());
            }
            !stale
        });
        stale_paths
    }
}

/// Begin a lifecycle job, spawn its work, and return `202 { job_id }`. Returns
/// `409` when another lifecycle mutation is already running, or `500` if the
/// plugins directory cannot be resolved. The work runs in a detached task; its
/// build output and host-side progress lines land in the job log file, which
/// the dashboard tails via `plugin_job_status`.
// ponytail: install/update run their (synchronous) build inside this async
// task, parking one runtime worker for the build's duration. The single-active
// guard caps that at one parked worker; switch to a dedicated blocking thread
// only if that ever matters.
fn start_job<F, Fut>(
    state: std::sync::Arc<AppState>,
    kind: PluginJobKind,
    target: String,
    run: F,
) -> Response
where
    F: FnOnce(OperationLog) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let (job_id, log_path, stale_logs) = match state.plugin_jobs.begin(kind, target) {
        Ok(tuple) => tuple,
        Err(BeginJobError::AlreadyActive) => {
            return error_response(
                StatusCode::CONFLICT,
                "plugin_job_active",
                "Another plugin operation is already running",
            );
        }
        Err(BeginJobError::DirUnavailable(e)) => {
            tracing::error!(target: "http.api.plugins", "failed to resolve plugins dir: {e:#}");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("Failed to resolve plugins directory: {e:#}"),
            );
        }
    };
    if !stale_logs.is_empty() {
        tokio::task::spawn_blocking(move || {
            for path in stale_logs {
                let _ = std::fs::remove_file(path);
            }
        });
    }
    let jobs = state.plugin_jobs.clone();
    let id = job_id.clone();
    tokio::spawn(async move {
        // RAII guard ensures `active` is released and the job is marked Failed
        // even if `run` panics or the task is cancelled.
        let guard = ActiveJobGuard {
            jobs,
            id,
            finished: false,
        };
        let result = match OperationLog::file(&log_path) {
            Ok(log) => run(log).await,
            Err(e) => Err(e),
        };
        guard.finish(result);
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

#[derive(Deserialize)]
pub struct InstallPreviewBody {
    pub source: String,
}

/// `POST /api/plugins/install/preview`: classify a `gh:` install candidate and
/// return the capability / build / UI disclosure the dashboard renders before
/// the user approves. Read-write only, NOT elevation: it mutates nothing and
/// powers the approval UI (elevation is required on the actual install).
pub async fn preview_plugin_install(
    State(state): State<std::sync::Arc<AppState>>,
    body: Result<Json<InstallPreviewBody>, JsonRejection>,
) -> Response {
    if state.read_only {
        return read_only_response();
    }
    // The marketplace / install flow is hidden and closed in CityHall.
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    match plugin::install::preview_install(&body.source).await {
        Ok(consent) => Json(consent).into_response(),
        Err(e) => error_response(StatusCode::BAD_GATEWAY, "preview_failed", format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub struct StartInstallBody {
    pub source: String,
    /// The fingerprint the user approved, from the preview. Pins the install to
    /// exactly what was shown.
    pub expected_fingerprint: String,
}

/// `POST /api/plugins/install`: start a host-side install job for a `gh:` source
/// the user approved in the dashboard. Read-write + elevation, like update
/// apply. Returns a `job_id` to poll; `409` if another lifecycle job is running.
pub async fn start_plugin_install(
    State(state): State<std::sync::Arc<AppState>>,
    session: Option<axum::Extension<AuthenticatedSession>>,
    loopback: Option<axum::Extension<LoopbackTrusted>>,
    body: Result<Json<StartInstallBody>, JsonRejection>,
) -> Response {
    if let Err(resp) = mutation_gate(&state, session.as_deref(), loopback.is_some()).await {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let source = body.source.clone();
    let fingerprint = body.expected_fingerprint;
    start_job(
        state,
        PluginJobKind::Install,
        source.clone(),
        move |log| async move {
            plugin::install::apply_install(&source, &fingerprint, &log)
                .await
                .map(|_| ())
        },
    )
}

/// `POST /api/plugins/{id}/uninstall`: start a host-side uninstall job. Removes
/// the plugin's tree, config entry, and lockfile entry. Read-write + elevation;
/// returns a `job_id` to poll; `409` if another lifecycle job is running.
pub async fn start_plugin_uninstall(
    State(state): State<std::sync::Arc<AppState>>,
    session: Option<axum::Extension<AuthenticatedSession>>,
    loopback: Option<axum::Extension<LoopbackTrusted>>,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = mutation_gate(&state, session.as_deref(), loopback.is_some()).await {
        return resp;
    }
    let plugin_id = id.clone();
    start_job(state, PluginJobKind::Uninstall, id, move |log| async move {
        // Uninstall is synchronous filesystem work; run it off the async task so
        // it never parks a runtime worker.
        match tokio::task::spawn_blocking(move || {
            plugin::install::uninstall_logged(&plugin_id, &log)
        })
        .await
        {
            Ok(r) => r,
            Err(e) => Err(anyhow::anyhow!("uninstall task failed: {e}")),
        }
    })
}

#[derive(Deserialize)]
pub struct JobLogQuery {
    /// Trailing lines to return; clamped to [1, 2000], default 200.
    pub tail: Option<usize>,
}

/// `GET /api/plugins/jobs/{job_id}`: a lifecycle job's status plus a bounded
/// tail of its host-side log. Polled by the dashboard progress modal. Reads job
/// state only, so no elevation; the global auth middleware still applies.
pub async fn plugin_job_status(
    State(state): State<std::sync::Arc<AppState>>,
    Path(job_id): Path<String>,
    Query(q): Query<JobLogQuery>,
) -> Response {
    let Some(job) = state.plugin_jobs.get(&job_id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "job_not_found",
            format!("No plugin job {job_id}"),
        );
    };
    let tail = q.tail.unwrap_or(200).clamp(1, 2000);
    let log_path = job.log_path.clone();
    let read = tokio::task::spawn_blocking(move || {
        crate::server::api::acp::read_log_tail(&log_path, tail)
    })
    .await;
    match read {
        Ok(Ok((lines, truncated, exists))) => Json(json!({
            "job": job,
            "log": {
                "exists": exists,
                "tail": lines.join("\n"),
                "lines_returned": lines.len(),
                "truncated": truncated,
            }
        }))
        .into_response(),
        Ok(Err(e)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "log_read_failed",
            format!("{e}"),
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{update_config, CapabilityGrant, Config, PluginConfig};
    use gato_plugin_api::PluginManifest;

    #[test]
    fn registry_allows_one_active_job_then_releases_on_finish() {
        let reg = PluginJobRegistry::new();
        let (id1, _, _) = reg
            .begin(PluginJobKind::Install, "gh:a/b".into())
            .ok()
            .expect("first job begins");
        // A second lifecycle mutation is rejected while one is active: config
        // and lockfile writes are not concurrency-safe.
        assert!(
            matches!(
                reg.begin(PluginJobKind::Uninstall, "x".into()),
                Err(BeginJobError::AlreadyActive)
            ),
            "second job rejected while one is active"
        );
        assert!(matches!(
            reg.get(&id1).unwrap().status,
            PluginJobStatus::Running
        ));

        reg.finish(&id1, Ok(()));
        assert!(matches!(
            reg.get(&id1).unwrap().status,
            PluginJobStatus::Succeeded
        ));

        // The guard is released, so a new job can begin and a failure records
        // its message.
        let (id2, _, _) = reg
            .begin(PluginJobKind::Update, "gh:c/d".into())
            .ok()
            .expect("job begins after the prior one finished");
        reg.finish(&id2, Err(anyhow::anyhow!("boom")));
        match reg.get(&id2).unwrap().status {
            PluginJobStatus::Failed { error } => assert!(error.contains("boom"), "{error}"),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn start_job_releases_lock_and_marks_failed_on_task_panic() {
        let state = crate::server::test_support::build_test_app_state(Vec::new());
        let resp = start_job(
            std::sync::Arc::clone(&state),
            PluginJobKind::Install,
            "gh:panic/test".into(),
            |_log| async move {
                panic!("simulated plugin job panic");
            },
        );
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("body");
        let v: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let job_id = v["job_id"].as_str().expect("job_id").to_string();

        // Wait briefly for the spawned task to panic and unwind ActiveJobGuard.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let status = loop {
            if let Some(job) = state.plugin_jobs.get(&job_id) {
                if !matches!(job.status, PluginJobStatus::Running) {
                    break job.status;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for panicked job to mark failed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert!(
            matches!(status, PluginJobStatus::Failed { ref error } if error.contains("panicked")),
            "expected Failed(panicked), got {status:?}"
        );

        // Subsequent job MUST succeed rather than being permanently locked out with 409.
        let (id2, _, _) = state
            .plugin_jobs
            .begin(PluginJobKind::Update, "gh:after/panic".into())
            .ok()
            .expect("next job must not be permanently locked out");
        state.plugin_jobs.finish(&id2, Ok(()));
    }

    #[test]
    fn read_plugin_icon_enforces_regular_file_and_size_cap() {
        let dir = tempfile::tempdir().unwrap();
        // A directory named `dir.png` must be rejected (is_file check).
        std::fs::create_dir(dir.path().join("dir.png")).unwrap();
        assert!(matches!(
            read_plugin_icon(dir.path(), "dir.png", 1024),
            Err(IconReadError::NotFound)
        ));

        // Oversized icon must return TooLarge instead of reading unbounded bytes.
        std::fs::write(dir.path().join("big.png"), vec![0u8; 2048]).unwrap();
        assert!(matches!(
            read_plugin_icon(dir.path(), "big.png", 1024),
            Err(IconReadError::TooLarge)
        ));

        // Normal file within cap succeeds.
        std::fs::write(dir.path().join("ok.png"), b"pngdata").unwrap();
        let (ct, bytes) = read_plugin_icon(dir.path(), "ok.png", 1024).expect("reads icon");
        assert_eq!(ct, "image/png");
        assert_eq!(bytes, b"pngdata");
    }

    #[cfg(feature = "serve")]
    #[tokio::test]
    async fn plugin_update_preview_blocked_in_cityhall_mode() {
        let state = crate::server::test_support::build_test_app_state_cityhall(Vec::new());
        let resp = plugin_update_preview(State(state), Path("dev.example.p".into())).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[cfg(feature = "serve")]
    #[tokio::test]
    async fn plugin_mutations_return_403_read_only_on_malformed_json() {
        use axum::body::Body;
        use axum::http::Request;
        use axum::routing::post;
        use axum::Router;
        use tower::ServiceExt;

        let mut raw = std::sync::Arc::try_unwrap(
            crate::server::test_support::build_test_app_state(Vec::new()),
        )
        .ok()
        .expect("unique test AppState");
        raw.read_only = true;
        let state = std::sync::Arc::new(raw);

        let app = Router::new()
            .route("/api/plugins/{id}/action", post(invoke_plugin_action))
            .route(
                "/api/plugins/commands/{fqid}/invoke",
                post(invoke_plugin_command),
            )
            .route("/api/plugins/{id}/update/apply", post(apply_plugin_update))
            .route(
                "/api/plugins/{id}/update/dismiss",
                post(dismiss_plugin_update),
            )
            .route("/api/plugins/{id}/enabled", post(set_plugin_enabled))
            .route("/api/plugins/install/preview", post(preview_plugin_install))
            .route("/api/plugins/install", post(start_plugin_install))
            .with_state(state);

        for uri in [
            "/api/plugins/p1/action",
            "/api/plugins/commands/plugin.p1.run/invoke",
            "/api/plugins/p1/update/apply",
            "/api/plugins/p1/update/dismiss",
            "/api/plugins/p1/enabled",
            "/api/plugins/install/preview",
            "/api/plugins/install",
        ] {
            let req = Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from("{not-valid-json"))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "{uri} must return 403 read_only before JSON parsing, not 422"
            );
            let body = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"], "read_only", "{uri} body={v}");
        }
    }

    #[test]
    fn resolve_plugin_icon_path_serves_a_file_inside_the_install_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("icon.png"), b"fake png bytes").unwrap();
        let resolved = resolve_plugin_icon_path(dir.path(), "icon.png").expect("resolves");
        assert_eq!(
            resolved,
            dir.path().canonicalize().unwrap().join("icon.png")
        );
    }

    #[test]
    fn resolve_plugin_icon_path_rejects_traversal_and_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("icon.png"), b"x").unwrap();
        // "../secret.png" is rejected by screenshot_path_ok's shape check
        // alone, before any filesystem access, so no sibling file is needed
        // to prove containment holds.
        for bad in [
            "../secret.png",
            "/etc/passwd.png",
            "icon.svg",
            "missing.png",
        ] {
            assert!(
                resolve_plugin_icon_path(dir.path(), bad).is_none(),
                "{bad:?} should not resolve"
            );
        }
    }

    #[test]
    fn content_type_for_icon_covers_raster_extensions_only() {
        assert_eq!(
            content_type_for_icon(std::path::Path::new("a.png")),
            Some("image/png")
        );
        assert_eq!(
            content_type_for_icon(std::path::Path::new("a.jpg")),
            Some("image/jpeg")
        );
        assert_eq!(
            content_type_for_icon(std::path::Path::new("a.jpeg")),
            Some("image/jpeg")
        );
        assert_eq!(
            content_type_for_icon(std::path::Path::new("a.gif")),
            Some("image/gif")
        );
        assert_eq!(
            content_type_for_icon(std::path::Path::new("a.webp")),
            Some("image/webp")
        );
        assert_eq!(content_type_for_icon(std::path::Path::new("a.svg")), None);
        assert_eq!(content_type_for_icon(std::path::Path::new("a")), None);
    }

    /// Reloads the process-global plugin registry on Drop. Ordered as a field
    /// AFTER `AppDirEnvGuard::_env` so it runs once the env has been restored
    /// (matching the pre-consolidation Drop, which reloaded after restoring).
    struct ReloadRegistryOnDrop;

    impl Drop for ReloadRegistryOnDrop {
        fn drop(&mut self) {
            // Re-acquire the process-global env lock (released when the sibling
            // `_env` field dropped just before this) so the registry reload
            // reads a HOME/XDG that no peer test is concurrently mutating.
            // `reload_registry` resolves the app dir from those vars, so an
            // unlocked reload here could otherwise read a racing test's dirs.
            let _lock = crate::session::test_support::EnvGuard::unset(&[]);
            crate::plugin::reload_registry();
        }
    }

    struct AppDirEnvGuard {
        // Field drop order is load-bearing: `_env` restores HOME / XDG /
        // USERPROFILE (and releases the shared env lock) first, then
        // `_reload` reloads the registry against the restored dirs, then
        // `_temp` deletes the tempdir. `_env` also holds the process-global
        // env lock for the guard's whole lifetime (issues #2864, #2600).
        _env: crate::session::test_support::EnvGuard,
        _reload: ReloadRegistryOnDrop,
        _temp: tempfile::TempDir,
    }

    impl AppDirEnvGuard {
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("tempdir");
            let env = crate::session::test_support::EnvGuard::set(&[
                ("XDG_CONFIG_HOME", temp.path().to_path_buf()),
                ("HOME", temp.path().to_path_buf()),
                ("USERPROFILE", temp.path().to_path_buf()),
            ]);
            crate::plugin::reload_registry();
            Self {
                _env: env,
                _reload: ReloadRegistryOnDrop,
                _temp: temp,
            }
        }
    }

    fn write_plugin_manifest(dir_name: &str, id: &str, capabilities: &[&str]) -> String {
        let capabilities = capabilities
            .iter()
            .map(|cap| format!("{cap:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest = format!(
            r#"
id = "{id}"
name = "Test Plugin"
version = "1.0.0"
api_version = 8
capabilities = [{capabilities}]

[[ui]]
slot = "composer-action"
id = "voice"
"#
        );
        let dir = crate::plugin::plugins_dir()
            .expect("plugins dir")
            .join(dir_name);
        std::fs::create_dir_all(&dir).expect("create plugin dir");
        std::fs::write(dir.join("aoe-plugin.toml"), &manifest).expect("write manifest");
        PluginManifest::hash_bytes(manifest.as_bytes())
    }

    #[test]
    #[serial_test::serial]
    fn composer_snapshot_forwarding_requires_active_composer_read_capability() {
        let _app_dir = AppDirEnvGuard::new();

        let reader_id = "dev.example.reader";
        let plain_id = "dev.example.plain";
        let reader_caps = ["runtime.worker", CAP_COMPOSER_READ];
        let plain_caps = ["runtime.worker"];
        let reader_hash = write_plugin_manifest("reader", reader_id, &reader_caps);
        let plain_hash = write_plugin_manifest("plain", plain_id, &plain_caps);

        let mut config = Config::default();
        config.plugins.insert(
            reader_id.to_string(),
            PluginConfig {
                grant: Some(CapabilityGrant {
                    manifest_hash: reader_hash,
                    capabilities: reader_caps.iter().map(|cap| cap.to_string()).collect(),
                    granted_at: chrono::Utc::now(),
                }),
                ..PluginConfig::default()
            },
        );
        config.plugins.insert(
            plain_id.to_string(),
            PluginConfig {
                grant: Some(CapabilityGrant {
                    manifest_hash: plain_hash,
                    capabilities: plain_caps.iter().map(|cap| cap.to_string()).collect(),
                    granted_at: chrono::Utc::now(),
                }),
                ..PluginConfig::default()
            },
        );
        update_config(|c| *c = config).expect("save config");
        crate::plugin::reload_registry();

        let mut reader_params = json!({
            "composer": {"text": "secret draft", "selection_start": 0, "selection_end": 6},
            "other": true,
        });
        strip_composer_snapshot_without_capability(reader_id, &mut reader_params);
        assert!(reader_params.get("composer").is_some());

        let mut plain_params = json!({
            "composer": {"text": "secret draft", "selection_start": 0, "selection_end": 6},
            "other": true,
        });
        strip_composer_snapshot_without_capability(plain_id, &mut plain_params);
        assert!(plain_params.get("composer").is_none());
        assert_eq!(plain_params.get("other"), Some(&json!(true)));
    }
}
