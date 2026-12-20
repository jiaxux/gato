//! Chat-feed endpoints for terminal agents: the conversation as messages, and
//! one-tap answers to the agent's own permission prompt.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::{error_response, AppState};
use crate::session::feed::{read_feed, FeedWindow};

const DEFAULT_PAGE: usize = 60;
const MAX_PAGE: usize = 200;

#[derive(Deserialize)]
pub struct FeedQuery {
    /// First index wanted. Takes precedence over `before`.
    from: Option<usize>,
    /// Return the items just before this index.
    before: Option<usize>,
    limit: Option<usize>,
}

/// `GET /api/sessions/{id}/feed`
///
/// `supported: false` means this session has no chat feed and the client
/// should fall back to the terminal view.
pub async fn session_feed(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<FeedQuery>,
) -> Response {
    // Same content as the terminal pane, so the same gate as `read_output`.
    if let Some(response) = super::cityhall_block(&state) {
        return response;
    }
    let instance = state
        .instances
        .read()
        .await
        .iter()
        .find(|inst| inst.id == id)
        .cloned();
    let Some(instance) = instance else {
        return error_response(StatusCode::NOT_FOUND, "not_found", "No such session");
    };
    let window = match (query.from, query.before) {
        (Some(from), _) => FeedWindow::From(from),
        (None, Some(before)) => FeedWindow::Before(before),
        (None, None) => FeedWindow::Latest,
    };
    let limit = query.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let permission = permission_choices(&instance);
    let page = tokio::task::spawn_blocking(move || {
        if instance.is_structured() {
            return None;
        }
        read_feed(&instance, window, limit)
    })
    .await;
    match page {
        Ok(Some(page)) => Json(serde_json::json!({
            "supported": true,
            "conversation": page.conversation,
            "total": page.total,
            "start": page.start,
            "items": page.items,
            "permission": permission,
        }))
        .into_response(),
        Ok(None) => Json(serde_json::json!({ "supported": false })).into_response(),
        Err(error) => {
            tracing::error!(target: "http.api.feed", "feed task failed for {id}: {error}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Feed read failed",
            )
        }
    }
}

/// Which answers the agent's permission prompt accepts, or `null` when the
/// agent has no keystroke mapping for it.
fn permission_choices(instance: &crate::session::Instance) -> serde_json::Value {
    match crate::agents::get_agent(&instance.tool).and_then(|agent| agent.permission_response) {
        Some(response) => serde_json::json!({ "allow_always": response.allow_always.is_some() }),
        None => serde_json::Value::Null,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionChoice {
    Allow,
    AllowAlways,
    Deny,
}

#[derive(Deserialize)]
pub struct PermissionRequest {
    choice: PermissionChoice,
}

/// `POST /api/sessions/{id}/permission`
///
/// Answer the agent's own "Do you want to proceed?" prompt by sending the
/// keystrokes mapped for that agent, like the TUI's respond action. The caller
/// has seen the prompt; nothing here checks that one is showing.
pub async fn respond_permission(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    request: Result<Json<PermissionRequest>, JsonRejection>,
) -> Response {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(response) = super::cityhall_block(&state) {
        return response;
    }
    let Json(request) = match request {
        Ok(request) => request,
        Err(rejection) => return rejection.into_response(),
    };
    // Serialize with other keystroke injection for this session.
    let Some(lock) = super::existing_instance_lock(&state, &id).await else {
        return error_response(StatusCode::NOT_FOUND, "not_found", "No such session");
    };
    let _guard = lock.lock().await;
    let instance = state
        .instances
        .read()
        .await
        .iter()
        .find(|inst| inst.id == id)
        .cloned();
    let Some(instance) = instance else {
        return error_response(StatusCode::NOT_FOUND, "not_found", "No such session");
    };
    let mapping = (!instance.is_structured())
        .then(|| crate::agents::get_agent(&instance.tool)?.permission_response)
        .flatten();
    let tokens = mapping.and_then(|mapping| match request.choice {
        PermissionChoice::Allow => Some(mapping.allow),
        PermissionChoice::AllowAlways => mapping.allow_always,
        PermissionChoice::Deny => Some(mapping.deny),
    });
    let Some(tokens) = tokens else {
        return error_response(
            StatusCode::CONFLICT,
            "unsupported",
            "This agent has no such permission answer",
        );
    };
    let sent = tokio::task::spawn_blocking(move || {
        let session = instance.tmux_session()?;
        if !session.exists() {
            anyhow::bail!("session is not running");
        }
        session.send_key_tokens(tokens)
    })
    .await;
    match sent {
        Ok(Ok(())) => Json(serde_json::json!({ "sent": true })).into_response(),
        Ok(Err(error)) => error_response(StatusCode::CONFLICT, "send_failed", error.to_string()),
        Err(error) => {
            tracing::error!(target: "http.api.feed", "permission task failed for {id}: {error}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Send failed")
        }
    }
}
