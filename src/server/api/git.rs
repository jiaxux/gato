//! Git endpoints: repository cloning and branch listing.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};

use super::AppState;

// --- Clone repository ---

#[derive(Deserialize)]
pub struct CloneRepoBody {
    pub url: String,
    pub destination: Option<String>,
    #[serde(default)]
    pub shallow: bool,
    #[serde(default)]
    pub bare: bool,
}

/// Returns true if `url` looks like a git clone URL accepted by this
/// endpoint. Recognised forms: https, http, git, ssh, file schemes, and
/// scp-style (`user@host:path`). Anything starting with `-` (git option
/// injection) or containing whitespace/control characters is rejected with a
/// 400 before reaching `git clone`.
fn looks_like_git_url(url: &str) -> bool {
    if url.is_empty()
        || url.starts_with('-')
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    for scheme in ["https://", "http://", "git://", "ssh://", "file://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            return !rest.is_empty();
        }
    }
    // Strict scp-style: `user@host:path` where user and host are non-empty,
    // neither starts with `-` (preventing ssh option injection), neither
    // contains `/` or `@`, and path is non-empty and not scheme-like.
    if let Some((user_host, path)) = url.split_once(':') {
        if path.is_empty() || path.starts_with("//") {
            return false;
        }
        if let Some((user, host)) = user_host.split_once('@') {
            return !user.is_empty()
                && !host.is_empty()
                && !user.starts_with('-')
                && !host.starts_with('-')
                && !user.contains('/')
                && !host.contains('/')
                && !host.contains('@');
        }
    }
    false
}

/// Expand a leading `~` or `~/` to `home`.
fn expand_tilde_with_home(path: &str, home: Option<&std::path::Path>) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = home {
            return home.join(rest);
        }
    } else if path == "~" {
        if let Some(home) = home {
            return home.to_path_buf();
        }
    }
    std::path::PathBuf::from(path)
}

#[cfg(test)]
fn expand_tilde(path: &str) -> std::path::PathBuf {
    expand_tilde_with_home(path, dirs::home_dir().as_deref())
}

/// Validate that `destination` resolves strictly inside `home`, even when
/// `destination` or multiple intermediate parent directories do not exist yet.
///
/// Walks up from `destination` to the deepest existing ancestor (treating a
/// dangling symlink as a hard error rather than skipping past it),
/// canonicalizes both `home` and that ancestor, rejects any `..` (`ParentDir`)
/// component in the remaining non-existent suffix, and confirms the joined
/// target starts with the canonical `home`.
fn validate_destination_within_home(
    destination: &std::path::Path,
    home: &std::path::Path,
) -> Result<std::path::PathBuf, &'static str> {
    use std::path::Component;

    if !destination.is_absolute() {
        return Err("Destination must be within the home directory");
    }
    let canonical_home = home
        .canonicalize()
        .map_err(|_| "Cannot resolve home directory")?;

    let components: Vec<Component<'_>> = destination.components().collect();
    for k in (1..=components.len()).rev() {
        let candidate: std::path::PathBuf = components[..k].iter().collect();
        if std::fs::symlink_metadata(&candidate).is_ok() {
            let canonical_ancestor = candidate
                .canonicalize()
                .map_err(|_| "Destination must be within the home directory")?;
            let mut resolved = canonical_ancestor;
            for comp in &components[k..] {
                match comp {
                    Component::Normal(part) => resolved.push(part),
                    Component::CurDir => {}
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err("Destination must be within the home directory");
                    }
                }
            }
            if !resolved.starts_with(&canonical_home) {
                return Err("Destination must be within the home directory");
            }
            return Ok(resolved);
        }
    }

    Err("Destination must be within the home directory")
}

/// Extract a repository name from a git URL.
///
/// Handles HTTPS, SSH, and scp-style URLs:
///   https://github.com/user/repo.git       -> repo
///   git@github.com:user/repo.git           -> repo
///   ssh://git@host/user/repo               -> repo
///   ssh://git@host:2222/user/repo.git      -> repo
fn repo_name_from_url(url: &str) -> Option<String> {
    // For scheme-based URLs (https://, ssh://, git://), take the last path segment.
    // For scp-style (git@host:path), split on ':' and take the last segment of the path.
    let last_segment = if url.contains("://") {
        url.rsplit_once('/')?.1
    } else if let Some((_host, path)) = url.split_once(':') {
        // scp-style: git@github.com:user/repo.git
        path.rsplit('/').next().unwrap_or(path)
    } else {
        url.rsplit_once('/')?.1
    };
    let name = last_segment.trim_end_matches(".git");
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

enum CloneOutcome {
    Created(String),
    ValidationFailed(&'static str),
    DestinationExists { name: String, path: String },
    CloneFailed { dest: String, msg: String },
}

pub async fn clone_repo(
    State(state): State<Arc<AppState>>,
    body: Result<Json<CloneRepoBody>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    // Cloning writes to $HOME and fetches from the network; the CityHall "Clone
    // URL" action is hidden in the UI, so close the endpoint too.
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };

    let url = body.url.trim().to_string();
    if url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                serde_json::json!({"error": "validation_failed", "message": "URL cannot be empty"}),
            ),
        )
            .into_response();
    }

    if !looks_like_git_url(&url) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "validation_failed", "message": "URL does not look like a git repository URL"})),
        )
            .into_response();
    }

    if body.bare && body.shallow {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "validation_failed", "message": "Cannot use both bare and shallow options"})),
        )
            .into_response();
    }

    let raw_destination = body.destination.and_then(|d| {
        let trimmed = d.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let shallow = body.shallow;
    let bare = body.bare;

    let result = tokio::task::spawn_blocking(move || {
        // Fail closed when the home directory cannot be resolved; never fall
        // back to /tmp or skip containment validation.
        let Some(home) = dirs::home_dir() else {
            return CloneOutcome::ValidationFailed("Cannot resolve home directory");
        };

        let destination = match raw_destination.as_deref() {
            Some(d) => expand_tilde_with_home(d, Some(&home)),
            None => {
                let repo_name =
                    repo_name_from_url(&url).unwrap_or_else(|| "cloned-repo".to_string());
                home.join(&repo_name)
            }
        };

        let resolved = match validate_destination_within_home(&destination, &home) {
            Ok(p) => p,
            Err(msg) => return CloneOutcome::ValidationFailed(msg),
        };

        let dest_display = resolved.display().to_string();
        if resolved.exists() {
            return CloneOutcome::DestinationExists {
                name: resolved
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                path: dest_display,
            };
        }

        let clone_res = if bare {
            crate::git::clone_bare_repo(&url, &resolved)
        } else {
            crate::git::clone_repo(&url, &resolved, shallow).map(|_| resolved.display().to_string())
        };
        match clone_res {
            Ok(path) => CloneOutcome::Created(path),
            Err(e) => CloneOutcome::CloneFailed {
                dest: dest_display,
                msg: e.to_string(),
            },
        }
    })
    .await;

    match result {
        Ok(CloneOutcome::Created(path)) => {
            (StatusCode::CREATED, Json(serde_json::json!({"path": path}))).into_response()
        }
        Ok(CloneOutcome::ValidationFailed(msg)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "validation_failed", "message": msg})),
        )
            .into_response(),
        Ok(CloneOutcome::DestinationExists { name, path }) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "destination_exists",
                "message": format!(
                    "Directory '{}' already exists. Choose a different destination or delete it first.",
                    name
                ),
                "path": path,
            })),
        )
            .into_response(),
        Ok(CloneOutcome::CloneFailed { dest, msg }) => {
            tracing::warn!(target: "http.api.git", "Clone failed for {dest}: {msg}");
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "clone_failed", "message": msg})),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(target: "http.api.git", "Clone task panicked: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "internal", "message": "Internal server error"})),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct BranchesQuery {
    pub path: String,
    /// Include remote-only branches alongside local ones. Used by the
    /// new-session wizard's base-branch picker so users can base a new
    /// worktree off a teammate's not-yet-fetched branch. See #948.
    #[serde(default)]
    pub include_remote: bool,
}

#[derive(Serialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    /// Set when the branch only exists on the remote (no local copy).
    /// Omitted on responses where every branch is local.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_only: bool,
}

pub async fn list_branches(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<BranchesQuery>,
) -> impl IntoResponse {
    // Probes an arbitrary filesystem path for git branches; not reachable from
    // the CityHall name-only wizard, so close it to crafted requests too.
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let include_remote = query.include_remote;
    let result = tokio::task::spawn_blocking(move || {
        let path = std::path::Path::new(&query.path);
        if !crate::git::GitWorktree::is_git_repo(path) {
            return Err("Path is not a git repository".to_string());
        }

        let current = std::process::Command::new("git")
            .args(["branch", "--show-current"])
            .current_dir(path)
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_default();

        let mut result: Vec<BranchInfo> = if include_remote {
            crate::git::diff::list_branches_with_remotes(path)
                .map_err(|e| e.to_string())?
                .into_iter()
                .take(400)
                .map(|entry| BranchInfo {
                    is_current: entry.name == current,
                    name: entry.name,
                    remote_only: entry.remote_only,
                })
                .collect()
        } else {
            crate::git::diff::list_branches(path)
                .map_err(|e| e.to_string())?
                .into_iter()
                .take(200)
                .map(|name| BranchInfo {
                    is_current: name == current,
                    name,
                    remote_only: false,
                })
                .collect()
        };

        result.sort_by_key(|b| std::cmp::Reverse(b.is_current));

        Ok(result)
    })
    .await;

    match result {
        Ok(Ok(branches)) => (StatusCode::OK, Json(branches)).into_response(),
        Ok(Err(msg)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "not_a_repo", "message": msg})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal", "message": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct IsRepoQuery {
    pub path: String,
}

/// Reports whether `path` is a git repository, using the same
/// `GitWorktree::is_git_repo` gate the session builder enforces (`builder.rs`
/// single-worktree path). The new-session wizard probes this to disable the
/// worktree toggle for a plain folder. Returns 200 `{ "is_git_repo": bool }`;
/// a transient failure surfaces as a non-200 so the client can stay optimistic
/// rather than misreport a real repo as a non-repo.
pub async fn is_git_repo(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<IsRepoQuery>,
) -> impl IntoResponse {
    // Probes an arbitrary filesystem path; not reachable from the CityHall
    // name-only wizard, so close it to crafted requests too.
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let result = tokio::task::spawn_blocking(move || {
        crate::git::GitWorktree::is_git_repo(std::path::Path::new(&query.path))
    })
    .await;

    match result {
        Ok(is_git_repo) => (
            StatusCode::OK,
            Json(serde_json::json!({ "is_git_repo": is_git_repo })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "internal", "message": e.to_string()})),
        )
            .into_response(),
    }
}

// ── Session-Scoped Git Write, PR/CI & Workspace Checkpoints ──────────────────

/// Resolve the local git working directory for session `id`.
async fn resolve_session_repo_path(
    state: &AppState,
    id: &str,
) -> Result<std::path::PathBuf, axum::response::Response> {
    let instances = state.instances.read().await;
    let Some(inst) = instances.iter().find(|i| i.id == id).cloned() else {
        return Err(super::session_not_found());
    };
    drop(instances);

    if inst.is_ssh() {
        return Err(super::error_response(
            StatusCode::BAD_REQUEST,
            "remote_ssh_unsupported",
            "Git operations require running against the remote daemon for Remote SSH sessions",
        ));
    }

    let path = std::path::PathBuf::from(&inst.project_path);
    if !path.is_dir() {
        return Err(super::error_response(
            StatusCode::BAD_REQUEST,
            "not_a_repo",
            format!("Session project path does not exist: {}", path.display()),
        ));
    }
    Ok(path)
}

#[derive(Deserialize)]
pub struct GitStageBody {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub hunk_patch: Option<String>,
    #[serde(default)]
    pub all: bool,
}

pub async fn session_git_stage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<GitStageBody>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::ops::git_stage(
            &repo_path,
            body.path.as_deref(),
            body.hunk_patch.as_deref(),
            body.all,
        )
    })
    .await
    {
        Ok(Ok(())) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Ok(Err(e)) => {
            super::error_response(StatusCode::BAD_REQUEST, "git_stage_failed", e.to_string())
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

pub async fn session_git_unstage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<GitStageBody>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::ops::git_unstage(
            &repo_path,
            body.path.as_deref(),
            body.hunk_patch.as_deref(),
            body.all,
        )
    })
    .await
    {
        Ok(Ok(())) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Ok(Err(e)) => {
            super::error_response(StatusCode::BAD_REQUEST, "git_unstage_failed", e.to_string())
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Deserialize)]
pub struct GitDiscardBody {
    pub path: String,
    #[serde(default)]
    pub hunk_patch: Option<String>,
}

pub async fn session_git_discard(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<GitDiscardBody>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::ops::git_discard(&repo_path, &body.path, body.hunk_patch.as_deref())
    })
    .await
    {
        Ok(Ok(())) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Ok(Err(e)) => {
            super::error_response(StatusCode::BAD_REQUEST, "git_discard_failed", e.to_string())
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Deserialize)]
pub struct GitCommitBody {
    pub message: String,
    #[serde(default)]
    pub amend: bool,
}

pub async fn session_git_commit(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<GitCommitBody>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::ops::git_commit(&repo_path, &body.message, body.amend)
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => {
            super::error_response(StatusCode::BAD_REQUEST, "git_commit_failed", e.to_string())
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Default, Deserialize)]
pub struct GitPushBody {
    #[serde(default)]
    pub force_with_lease: bool,
    #[serde(default)]
    pub set_upstream: bool,
}

pub async fn session_git_push(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<GitPushBody>>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::ops::git_push(&repo_path, body.force_with_lease, body.set_upstream)
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "git_push_failed",
                "message": e.to_string(),
                "output": e.to_string(),
            })),
        )
            .into_response(),
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

pub async fn session_git_conflicts(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || crate::git::ops::git_conflicts(&repo_path)).await {
        Ok(Ok(files)) => {
            (StatusCode::OK, Json(serde_json::json!({ "files": files }))).into_response()
        }
        Ok(Err(e)) => super::error_response(
            StatusCode::BAD_REQUEST,
            "git_conflicts_failed",
            e.to_string(),
        ),
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

pub async fn session_git_pr_checks(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || crate::github::gh_pr_checks(&repo_path)).await {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => {
            super::error_response(StatusCode::BAD_REQUEST, "pr_checks_failed", e.to_string())
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Deserialize)]
pub struct FailedCheckLogsQuery {
    #[serde(default)]
    pub run_id: Option<u64>,
}

pub async fn session_git_failed_check_logs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<FailedCheckLogsQuery>,
) -> impl IntoResponse {
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::github::gh_failed_check_logs(&repo_path, query.run_id)
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => super::error_response(
            StatusCode::BAD_REQUEST,
            "failed_check_logs_error",
            e.to_string(),
        ),
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Deserialize)]
pub struct GitPrCreateBody {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub draft: bool,
}

pub async fn session_git_pr_create(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<GitPrCreateBody>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let Json(body) = match body {
        Ok(b) => b,
        Err(rej) => return rej.into_response(),
    };
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::github::gh_pr_create(
            &repo_path,
            &body.title,
            body.body.as_deref(),
            body.base.as_deref(),
            body.draft,
        )
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => {
            super::error_response(StatusCode::BAD_REQUEST, "pr_create_failed", e.to_string())
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Default, Deserialize)]
pub struct GitPrMergeBody {
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub delete_branch: bool,
}

pub async fn session_git_pr_merge(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<GitPrMergeBody>>,
) -> impl IntoResponse {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::github::gh_pr_merge(&repo_path, body.method.as_deref(), body.delete_branch)
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "pr_merge_failed",
                "message": e.to_string(),
                "output": e.to_string(),
            })),
        )
            .into_response(),
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

pub async fn session_list_checkpoints(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Some(resp) = super::sessions::cityhall_block_non_structured(&state, &id).await {
        return resp;
    }
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || crate::git::checkpoint::list_checkpoints(&repo_path))
        .await
    {
        Ok(Ok(checkpoints)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "checkpoints": checkpoints })),
        )
            .into_response(),
        Ok(Err(e)) => super::error_response(
            StatusCode::BAD_REQUEST,
            "checkpoints_list_failed",
            e.to_string(),
        ),
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[derive(Default, Deserialize)]
pub struct CreateCheckpointBody {
    #[serde(default)]
    pub label: Option<String>,
}

pub async fn session_create_checkpoint(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<CreateCheckpointBody>>,
) -> impl IntoResponse {
    if let Some(resp) = super::sessions::cityhall_block_non_structured(&state, &id).await {
        return resp;
    }
    if state.read_only {
        return super::read_only_response();
    }
    let label = body.and_then(|Json(b)| b.label);
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::checkpoint::create_checkpoint(&repo_path, label.as_deref())
    })
    .await
    {
        Ok(Ok(checkpoint)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "checkpoint": checkpoint })),
        )
            .into_response(),
        Ok(Err(e)) => super::error_response(
            StatusCode::BAD_REQUEST,
            "checkpoint_create_failed",
            e.to_string(),
        ),
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

pub async fn session_restore_checkpoint(
    State(state): State<Arc<AppState>>,
    Path((id, checkpoint_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Some(resp) = super::sessions::cityhall_block_non_structured(&state, &id).await {
        return resp;
    }
    if state.read_only {
        return super::read_only_response();
    }
    let repo_path = match resolve_session_repo_path(&state, &id).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match tokio::task::spawn_blocking(move || {
        crate::git::checkpoint::restore_checkpoint(&repo_path, &checkpoint_id)
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(e)) => {
            let msg = e.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            super::error_response(status, "checkpoint_restore_failed", msg)
        }
        Err(e) => {
            super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // ── repo_name_from_url tests ─────────────────────────────────────────────

    #[test]
    fn repo_name_from_https_url() {
        assert_eq!(
            repo_name_from_url("https://github.com/user/my-repo.git"),
            Some("my-repo".to_string())
        );
    }

    #[test]
    fn repo_name_from_https_url_no_dotgit() {
        assert_eq!(
            repo_name_from_url("https://github.com/user/my-repo"),
            Some("my-repo".to_string())
        );
    }

    #[test]
    fn repo_name_from_scp_url() {
        assert_eq!(
            repo_name_from_url("git@github.com:user/my-repo.git"),
            Some("my-repo".to_string())
        );
    }

    #[test]
    fn repo_name_from_ssh_url() {
        assert_eq!(
            repo_name_from_url("ssh://git@github.com/user/my-repo.git"),
            Some("my-repo".to_string())
        );
    }

    #[test]
    fn repo_name_from_ssh_url_with_port() {
        assert_eq!(
            repo_name_from_url("ssh://git@host:2222/user/my-repo.git"),
            Some("my-repo".to_string())
        );
    }

    // ── looks_like_git_url tests ──────────────────────────────────────────────

    #[test]
    fn looks_like_git_url_accepts_https() {
        assert!(looks_like_git_url("https://github.com/u/r.git"));
    }

    #[test]
    fn looks_like_git_url_accepts_http() {
        assert!(looks_like_git_url("http://example.com/r.git"));
    }

    #[test]
    fn looks_like_git_url_accepts_git_protocol() {
        assert!(looks_like_git_url("git://example.com/u/r.git"));
    }

    #[test]
    fn looks_like_git_url_accepts_ssh() {
        assert!(looks_like_git_url("ssh://git@github.com/u/r.git"));
    }

    #[test]
    fn looks_like_git_url_accepts_scp_style() {
        assert!(looks_like_git_url("git@github.com:u/r.git"));
    }

    #[test]
    fn looks_like_git_url_accepts_file_scheme() {
        assert!(looks_like_git_url("file:///tmp/bare.git"));
    }

    #[test]
    fn looks_like_git_url_rejects_bare_word() {
        assert!(!looks_like_git_url("not-a-url"));
    }

    #[test]
    fn looks_like_git_url_rejects_empty() {
        assert!(!looks_like_git_url(""));
    }

    #[test]
    fn looks_like_git_url_rejects_scp_style_with_space() {
        assert!(!looks_like_git_url("git@host: /path"));
    }

    #[test]
    fn expand_tilde_expands_home() {
        let home = dirs::home_dir().expect("home dir");
        assert_eq!(expand_tilde("~/foo"), home.join("foo"));
        assert_eq!(expand_tilde("~"), home);
    }

    #[test]
    fn expand_tilde_leaves_absolute_paths_alone() {
        assert_eq!(
            expand_tilde("/tmp/foo"),
            std::path::PathBuf::from("/tmp/foo")
        );
        assert_eq!(expand_tilde("foo/bar"), std::path::PathBuf::from("foo/bar"));
    }

    // ── P0 security regressions ───────────────────────────────────────────────

    #[test]
    fn looks_like_git_url_rejects_option_injection_and_malformed_scp() {
        for bad in [
            "--upload-pack=x@y:z",
            "-oProxyCommand=touch /tmp/pwned@host:repo",
            "-u@host:repo.git",
            "git@-oProxyCommand=evil:repo.git",
            "@github.com:user/repo.git",
            "git@:user/repo.git",
            "git@github.com:",
            "git@github.com://user/repo.git",
            "a/b@github.com:user/repo.git",
            "git@a/b:user/repo.git",
            "git@a@b:user/repo.git",
            "https://",
            "https://example.com/repo\n--upload-pack=evil",
            "git@host:path\tflag",
        ] {
            assert!(
                !looks_like_git_url(bad),
                "looks_like_git_url must reject {bad:?}"
            );
        }
    }

    #[test]
    fn validate_destination_within_home_rejects_traversal_through_nonexistent_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        // Deep nonexistent intermediate dir followed by `..` escaping $HOME.
        let escape = home.join("nonexistent/../../tmp/escape");
        assert!(
            validate_destination_within_home(&escape, &home).is_err(),
            "must reject traversal through nonexistent intermediate dir"
        );

        // Direct parent escape.
        let direct_escape = home.join("../outside");
        assert!(validate_destination_within_home(&direct_escape, &home).is_err());

        // Relative paths must never be accepted.
        assert!(validate_destination_within_home(std::path::Path::new("rel/repo"), &home).is_err());

        // Legitimate nested non-existent directory inside home is accepted.
        let ok_nested = home.join("projects/nested/my-repo");
        let resolved = validate_destination_within_home(&ok_nested, &home)
            .expect("nested path inside home should be accepted");
        assert!(resolved.starts_with(home.canonicalize().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn validate_destination_within_home_rejects_symlink_and_dangling_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let escape_link = home.join("link-out");
        std::os::unix::fs::symlink(&outside, &escape_link).unwrap();
        assert!(
            validate_destination_within_home(&escape_link.join("repo"), &home).is_err(),
            "symlink to outside dir must be rejected"
        );

        let dangling = home.join("dangling");
        std::os::unix::fs::symlink(outside.join("does-not-exist"), &dangling).unwrap();
        assert!(
            validate_destination_within_home(&dangling.join("repo"), &home).is_err(),
            "dangling symlink must fail closed"
        );

        // Symlinked $HOME itself must still allow children inside it.
        let home_link = tmp.path().join("home-link");
        std::os::unix::fs::symlink(&home, &home_link).unwrap();
        let child = home_link.join("new-dir/repo");
        let resolved = validate_destination_within_home(&child, &home_link)
            .expect("child under symlinked home should be allowed");
        assert!(resolved.starts_with(home.canonicalize().unwrap()));
    }

    #[cfg(feature = "serve")]
    #[tokio::test]
    async fn clone_repo_handler_rejects_option_injection_and_home_escape() {
        use axum::body::Body;
        use axum::http::Request;
        use axum::routing::post;
        use axum::Router;
        use tower::ServiceExt;

        let state = crate::server::test_support::build_test_app_state(Vec::new());
        let app = Router::new()
            .route("/api/git/clone", post(clone_repo))
            .with_state(state);

        // 1. Git option injection URL must be rejected with 400.
        let req = Request::builder()
            .method("POST")
            .uri("/api/git/clone")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "url": "--upload-pack=x@y:z",
                    "destination": "~/safe-dest"
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 2. Traversal through a nonexistent intermediate directory under ~ must be rejected with 400.
        let req = Request::builder()
            .method("POST")
            .uri("/api/git/clone")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "url": "https://example.com/user/repo.git",
                    "destination": "~/nonexistent/../../tmp/escape"
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[cfg(feature = "serve")]
    #[tokio::test]
    async fn session_git_and_checkpoint_http_handlers_roundtrip() {
        use axum::body::{to_bytes, Body};
        use axum::http::Request;
        use axum::routing::{get, post};
        use axum::Router;
        use tower::ServiceExt;

        let repo = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(repo.path().join("a.txt"), "v1\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);

        let mut inst = crate::session::Instance::new("git-http", repo.path().to_str().unwrap());
        inst.id = "git-1".to_string();
        let state = crate::server::test_support::build_test_app_state(vec![inst]);

        let app = Router::new()
            .route("/api/sessions/{id}/git/stage", post(session_git_stage))
            .route("/api/sessions/{id}/git/commit", post(session_git_commit))
            .route(
                "/api/sessions/{id}/git/conflicts",
                get(session_git_conflicts),
            )
            .route(
                "/api/sessions/{id}/checkpoints",
                get(session_list_checkpoints).post(session_create_checkpoint),
            )
            .route(
                "/api/sessions/{id}/checkpoints/{checkpoint_id}/restore",
                post(session_restore_checkpoint),
            )
            .with_state(state);

        // Create checkpoint on dirty edit.
        std::fs::write(repo.path().join("a.txt"), "v2-dirty\n").unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/sessions/git-1/checkpoints")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"label":"before-agent"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let cp_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let cp_id = cp_json["checkpoint"]["id"].as_str().unwrap().to_string();

        // Overwrite file, then restore checkpoint.
        std::fs::write(repo.path().join("a.txt"), "v3-bad\n").unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/sessions/git-1/checkpoints/{cp_id}/restore"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
            "v2-dirty\n"
        );

        // Stage and commit via HTTP.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/sessions/git-1/git/stage")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"path":"a.txt"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/sessions/git-1/git/commit")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"message":"feat: v2"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let commit_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(commit_json["summary"], "feat: v2");

        // Conflicts endpoint returns empty array.
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/sessions/git-1/git/conflicts")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let conflicts_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(conflicts_json["files"], serde_json::json!([]));
    }
}
