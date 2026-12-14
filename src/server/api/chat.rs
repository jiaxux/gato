//! HTTP REST endpoints for profile-scoped agent-to-agent chat.
//!
//! Exposes read/write access to `<profile_dir>/chat.jsonl` and live peer
//! discovery so the Web UI `AgentChatDrawer` and external HTTP clients share
//! the exact same bus as `gato chat` and the TUI `AgentChatDialog`.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Deserializer, Serialize};

use super::{error_response, AppState};
use crate::session::chat::{
    self, BroadcastRecipientResult, ChatActor, ChatKind, ChatMessage, DeliveryMode,
    DeliveryOutcome, MessageQuery, PeerSummary, ReplyTarget,
};
use crate::session::Storage;

const DEFAULT_MESSAGE_LIMIT: usize = 50;
const MAX_MESSAGE_LIMIT: usize = 500;

fn default_true() -> bool {
    true
}

/// Deserialize an optional integer query param, treating an empty string
/// (`?since_seq=`, `?limit=`) as `None` rather than failing query deserialization.
fn deserialize_optional_int<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de> + std::str::FromStr,
    T::Err: std::fmt::Display,
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value<T> {
        Num(T),
        Str(String),
    }

    match Option::<Value<T>>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Value::Num(n)) => Ok(Some(n)),
        Some(Value::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<T>()
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
    }
}

#[allow(clippy::result_large_err)]
fn resolve_target_profile(state: &AppState, requested: Option<&str>) -> Result<String, Response> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(profile) => {
            if let Err(msg) = super::validate_profile_name(profile) {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_profile",
                    msg,
                ));
            }
            Ok(profile.to_string())
        }
        None => Ok(state.profile.clone()),
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatPeersQuery {
    #[serde(default)]
    pub include_inactive: bool,
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ChatPeersResponse {
    pub profile: String,
    pub peers: Vec<PeerSummary>,
}

#[derive(Debug, Deserialize)]
pub struct ChatMessagesQuery {
    #[serde(default)]
    pub peer_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_int")]
    pub since_seq: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_int")]
    pub limit: Option<usize>,
    #[serde(default = "default_true")]
    pub include_broadcasts: bool,
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ChatMessagesResponse {
    pub profile: String,
    pub messages: Vec<ChatMessage>,
    pub latest_seq: u64,
}

#[derive(Debug, Deserialize)]
pub struct SendChatRequest {
    #[serde(default)]
    pub to: Option<String>,
    pub body: String,
    #[serde(default)]
    pub kind: Option<ChatKind>,
    #[serde(default)]
    pub reply_to: Option<u64>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default = "default_true")]
    pub deliver: bool,
    #[serde(default = "default_true")]
    pub revive: bool,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default, alias = "sourceTool")]
    pub source_tool: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SendChatResponse {
    pub profile: String,
    pub message: ChatMessage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipients: Option<Vec<BroadcastRecipientResult>>,
}

#[derive(Debug, Deserialize)]
pub struct InstructChatRequest {
    pub from: String,
    pub to: String,
    pub goal: String,
    #[serde(default)]
    pub revive: Option<bool>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default, alias = "sourceTool")]
    pub source_tool: Option<String>,
}

fn resolve_human_source_tool(requested: Option<&str>) -> String {
    let cleaned = requested.map(str::trim).unwrap_or("");
    if cleaned.is_empty()
        || cleaned.len() > 32
        || !cleaned
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        "web".to_string()
    } else {
        cleaned.to_ascii_lowercase()
    }
}

#[derive(Debug, Serialize)]
pub struct InstructChatResponse {
    pub profile: String,
    pub message: ChatMessage,
    pub delivery: DeliveryOutcome,
}

/// `GET /api/chat/peers?include_inactive=false`
pub async fn list_chat_peers(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ChatPeersQuery>,
) -> Response {
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }

    let profile = match resolve_target_profile(&state, query.profile.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let include_inactive = query.include_inactive;

    match tokio::task::spawn_blocking(move || chat::list_peers(&profile, include_inactive)).await {
        Ok(Ok((resolved_profile, _actor, peers))) => Json(ChatPeersResponse {
            profile: resolved_profile,
            peers,
        })
        .into_response(),
        Ok(Err(err)) => {
            tracing::warn!(target: "http.api.chat", error = %err, "failed to list chat peers");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "chat_peers_failed",
                err.to_string(),
            )
        }
        Err(err) => {
            tracing::error!(target: "http.api.chat", %err, "chat peers task failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Failed to list chat peers",
            )
        }
    }
}

/// `GET /api/chat/messages?peer_id=&since_seq=&limit=50`
pub async fn list_chat_messages(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ChatMessagesQuery>,
) -> Response {
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }

    let profile = match resolve_target_profile(&state, query.profile.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let peer_id = query
        .peer_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let limit = query
        .limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .clamp(1, MAX_MESSAGE_LIMIT);
    let msg_query = MessageQuery {
        peer_id,
        actor_id: None,
        since_seq: query.since_seq,
        limit: Some(limit),
        include_broadcasts: query.include_broadcasts,
    };

    match tokio::task::spawn_blocking(move || -> anyhow::Result<ChatMessagesResponse> {
        let (messages, latest_seq) = chat::list_messages_with_latest(&profile, &msg_query)?;
        Ok(ChatMessagesResponse {
            profile,
            messages,
            latest_seq,
        })
    })
    .await
    {
        Ok(Ok(payload)) => Json(payload).into_response(),
        Ok(Err(err)) => {
            tracing::warn!(target: "http.api.chat", error = %err, "failed to list chat messages");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "chat_messages_failed",
                err.to_string(),
            )
        }
        Err(err) => {
            tracing::error!(target: "http.api.chat", %err, "chat messages task failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Failed to load chat messages",
            )
        }
    }
}

fn classify_peer_error(err: &anyhow::Error) -> Response {
    let msg = err.to_string();
    if msg.to_ascii_lowercase().contains("not found") {
        error_response(StatusCode::NOT_FOUND, "peer_not_found", msg)
    } else {
        error_response(StatusCode::BAD_REQUEST, "invalid_peer", msg)
    }
}

fn classify_send_error(err: &anyhow::Error) -> Response {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("not found") || lower.contains("no longer exists") {
        error_response(StatusCode::NOT_FOUND, "not_found", msg)
    } else if lower.contains("cannot be empty")
        || lower.contains("too large")
        || lower.contains("specify a peer")
        || lower.contains("ambiguous")
        || lower.contains("in the trash")
        || lower.contains("refusing to message")
        || lower.contains("chat with itself")
    {
        error_response(StatusCode::BAD_REQUEST, "invalid_request", msg)
    } else if lower.contains("not running")
        || lower.contains("mid-lifecycle")
        || lower.contains("resume failed")
    {
        error_response(StatusCode::CONFLICT, "delivery_failed", msg)
    } else {
        error_response(StatusCode::BAD_GATEWAY, "delivery_failed", msg)
    }
}

/// `POST /api/chat/send`
pub async fn send_chat_message(
    State(state): State<Arc<AppState>>,
    req: Result<Json<SendChatRequest>, JsonRejection>,
) -> Response {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }

    let Json(req) = match req {
        Ok(j) => j,
        Err(rej) => return rej.into_response(),
    };

    let profile = match resolve_target_profile(&state, req.profile.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let body = match chat::validate_and_normalize_body(&req.body) {
        Ok(b) => b,
        Err(err) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid_body", err.to_string());
        }
    };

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

    let source_tool = resolve_human_source_tool(req.source_tool.as_deref());
    let actor = ChatActor::human(&source_tool);

    let is_broadcast = req.kind == Some(ChatKind::Broadcast)
        || to_clean.is_some_and(|t| {
            t.eq_ignore_ascii_case("@all")
                || t.eq_ignore_ascii_case("all")
                || t.starts_with("@group:")
        })
        || (to_clean.is_none()
            && req.reply_to.is_none()
            && (group_clean.is_some() || tool_clean.is_some()));

    if is_broadcast {
        return match chat::broadcast(
            &profile,
            &actor,
            &body,
            group_clean,
            tool_clean,
            req.deliver,
        )
        .await
        {
            Ok(result) => Json(SendChatResponse {
                profile,
                message: result.message,
                delivery: None,
                recipients: Some(result.recipients),
            })
            .into_response(),
            Err(err) => classify_send_error(&err),
        };
    }

    // Explicit `reply_to` without a `to` target delegates directly to
    // `chat::reply_to`, which resolves the parent message's sender/recipient.
    if let (Some(parent_seq), None) = (req.reply_to, to_clean) {
        let mode = if req.deliver {
            DeliveryMode::DeliverUnlessWaiter { revive: req.revive }
        } else {
            DeliveryMode::InboxOnly
        };
        return match chat::reply_to(
            &profile,
            &actor,
            ReplyTarget::Message(parent_seq),
            &body,
            mode,
        )
        .await
        {
            Ok(result) => Json(SendChatResponse {
                profile,
                message: result.message,
                delivery: Some(result.delivery),
                recipients: None,
            })
            .into_response(),
            Err(err) => classify_send_error(&err),
        };
    }

    let Some(target_ident) = to_clean else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_target",
            "Specify a target peer (`to`), `reply_to`, or use `kind: \"broadcast\"`",
        );
    };

    let profile_for_load = profile.clone();
    let target_ident_owned = target_ident.to_string();
    let target =
        match tokio::task::spawn_blocking(move || -> anyhow::Result<crate::session::Instance> {
            let storage = Storage::open_unwatched(&profile_for_load)?;
            let (instances, _) = storage.load_with_groups()?;
            let resolved = chat::resolve_peer(&target_ident_owned, &instances, None, true)?;
            Ok(resolved.clone())
        })
        .await
        {
            Ok(Ok(inst)) => inst,
            Ok(Err(err)) => return classify_peer_error(&err),
            Err(err) => {
                tracing::error!(target: "http.api.chat", %err, "peer resolution task failed");
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "Failed to resolve target peer",
                );
            }
        };

    let kind = if req.reply_to.is_some() {
        ChatKind::Reply
    } else {
        req.kind.unwrap_or(ChatKind::Message)
    };
    let mode = if !req.deliver {
        DeliveryMode::InboxOnly
    } else if kind == ChatKind::Reply {
        DeliveryMode::DeliverUnlessWaiter { revive: req.revive }
    } else {
        DeliveryMode::Deliver { revive: req.revive }
    };

    match chat::send_direct(&profile, &actor, &target, &body, kind, req.reply_to, mode).await {
        Ok(result) => Json(SendChatResponse {
            profile,
            message: result.message,
            delivery: Some(result.delivery),
            recipients: None,
        })
        .into_response(),
        Err(err) => classify_send_error(&err),
    }
}

/// `POST /api/chat/instruct`
pub async fn instruct_chat_message(
    State(state): State<Arc<AppState>>,
    req: Result<Json<InstructChatRequest>, JsonRejection>,
) -> Response {
    if state.read_only {
        return super::read_only_response();
    }
    if let Some(resp) = super::cityhall_block(&state) {
        return resp;
    }

    let Json(req) = match req {
        Ok(j) => j,
        Err(rej) => return rej.into_response(),
    };

    let profile = match resolve_target_profile(&state, req.profile.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let from_ident = req.from.trim();
    if from_ident.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_source",
            "Specify a source session (`from`)",
        );
    }

    let to_ident = req.to.trim();
    if to_ident.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_target",
            "Specify a target session (`to`)",
        );
    }

    let goal = match chat::validate_and_normalize_body(&req.goal) {
        Ok(g) => g,
        Err(err) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid_goal", err.to_string());
        }
    };

    let profile_for_load = profile.clone();
    let from_ident_owned = from_ident.to_string();
    let to_ident_owned = to_ident.to_string();
    let (source, target) = match tokio::task::spawn_blocking(
        move || -> anyhow::Result<(crate::session::Instance, crate::session::Instance)> {
            let storage = Storage::open_unwatched(&profile_for_load)?;
            let (instances, _) = storage.load_with_groups()?;
            let source = chat::resolve_peer(&from_ident_owned, &instances, None, true)?;
            let target = chat::resolve_peer(&to_ident_owned, &instances, None, true)?;
            Ok((source.clone(), target.clone()))
        },
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => return classify_peer_error(&err),
        Err(err) => {
            tracing::error!(target: "http.api.chat", %err, "peer resolution task failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Failed to resolve chat peers",
            );
        }
    };

    if source.id == target.id {
        return error_response(
            StatusCode::BAD_REQUEST,
            "same_session",
            format!(
                "Cannot ask '{}' to chat with itself; choose a different target session",
                source.title
            ),
        );
    }

    let source_tool = resolve_human_source_tool(req.source_tool.as_deref());
    let actor = ChatActor::human(&source_tool);
    match chat::instruct_agent_chat(
        &profile,
        &actor,
        &source,
        &target,
        &goal,
        req.revive.unwrap_or(true),
    )
    .await
    {
        Ok(result) => Json(InstructChatResponse {
            profile,
            message: result.message,
            delivery: result.delivery,
        })
        .into_response(),
        Err(err) => classify_send_error(&err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use std::net::SocketAddr;
    use tower::ServiceExt;

    use crate::server::test_support;
    use crate::session::test_support::isolate_app_dir;
    use crate::session::{Instance, Storage};

    fn make_instance(id: &str, title: &str, tool: &str, path: &str) -> Instance {
        let mut inst = Instance::new(title, path);
        inst.id = id.to_string();
        inst.tool = tool.to_string();
        inst
    }

    fn build_request(method: Method, uri: &str, body: Option<String>) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1");
        let req_body = match body {
            Some(json) => {
                builder = builder.header("content-type", "application/json");
                Body::from(json)
            }
            None => Body::empty(),
        };
        let mut req = builder.body(req_body).unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from((
                [127, 0, 0, 1],
                43210,
            ))));
        req
    }

    async fn read_json(resp: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "expected JSON body, got error {e}: {:?}",
                String::from_utf8_lossy(&bytes)
            )
        })
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn chat_peers_messages_and_send_round_trip() {
        let _app = isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();
        let a = make_instance("peer-alpha-1111", "Alpha", "claude", "/repo/alpha");
        let b = make_instance("peer-beta-2222", "Beta", "codex", "/repo/beta");
        storage
            .update(|instances, _| {
                instances.push(a.clone());
                instances.push(b.clone());
                Ok(())
            })
            .unwrap();

        let state = test_support::build_test_app_state(vec![a.clone(), b.clone()]);
        let app = test_support::build_router_for_test(state);

        // 1. GET /api/chat/peers returns both active peers.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::GET,
                "/api/chat/peers?include_inactive=false",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_json(resp).await;
        assert_eq!(body["profile"], "test");
        let peers = body["peers"].as_array().unwrap();
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0]["title"], "Alpha");
        assert_eq!(peers[1]["title"], "Beta");

        // 2. POST /api/chat/send direct ask (deliver: false so no tmux required).
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(
                    serde_json::json!({
                        "to": "Alpha",
                        "body": "Status check?",
                        "kind": "ask",
                        "deliver": false
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let sent = read_json(resp).await;
        assert_eq!(sent["profile"], "test");
        assert_eq!(sent["message"]["seq"], 1);
        assert_eq!(sent["message"]["from_id"], "human");
        assert_eq!(sent["message"]["from_tool"], "web");
        assert_eq!(sent["message"]["to_id"], "peer-alpha-1111");
        assert_eq!(sent["message"]["kind"], "ask");
        assert_eq!(sent["delivery"]["delivered"], false);

        // 3. POST /api/chat/send reply via reply_to (without explicit `to`).
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(
                    serde_json::json!({
                        "reply_to": 1,
                        "body": "Follow-up on #1",
                        "deliver": false
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let reply = read_json(resp).await;
        assert_eq!(reply["message"]["seq"], 2);
        assert_eq!(reply["message"]["kind"], "reply");
        assert_eq!(reply["message"]["reply_to"], 1);
        assert_eq!(reply["message"]["to_id"], "peer-alpha-1111");

        // 4. POST /api/chat/send broadcast via `@all`.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(
                    serde_json::json!({
                        "to": "@all",
                        "body": "Heads up everyone",
                        "deliver": false
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bc = read_json(resp).await;
        assert_eq!(bc["message"]["seq"], 3);
        assert_eq!(bc["message"]["kind"], "broadcast");
        assert_eq!(bc["message"]["to_title"], "@all");
        assert_eq!(bc["recipients"].as_array().unwrap().len(), 2);

        // 5. GET /api/chat/messages with empty query params (?peer_id=&since_seq=&limit=50).
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::GET,
                "/api/chat/messages?peer_id=&since_seq=&limit=50",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let list = read_json(resp).await;
        assert_eq!(list["profile"], "test");
        assert_eq!(list["latest_seq"], 3);
        assert_eq!(list["messages"].as_array().unwrap().len(), 3);

        // 6. Incremental polling with since_seq=2 returns only #3.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::GET,
                "/api/chat/messages?since_seq=2&limit=50",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let delta = read_json(resp).await;
        assert_eq!(delta["latest_seq"], 3);
        let msgs = delta["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["seq"], 3);

        // 7. Filtering by peer_id=peer-beta-2222 returns only the broadcast (#3).
        let resp = app
            .oneshot(build_request(
                Method::GET,
                "/api/chat/messages?peer_id=peer-beta-2222&limit=50",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let beta_msgs = read_json(resp).await;
        let msgs = beta_msgs["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["seq"], 3);
    }

    #[tokio::test]
    async fn chat_send_rejects_read_only_even_with_malformed_body() {
        let mut state = Arc::try_unwrap(test_support::build_test_app_state(vec![]))
            .ok()
            .expect("unique test AppState");
        state.read_only = true;
        let app = test_support::build_router_for_test(Arc::new(state));

        let resp = app
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some("{not valid json".to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = read_json(resp).await;
        assert_eq!(body["error"], "read_only");
    }

    #[tokio::test]
    async fn chat_endpoints_are_closed_in_cityhall_mode() {
        let state = test_support::build_test_app_state_cityhall(vec![]);
        let app = test_support::build_router_for_test(state);

        for (method, uri, body) in [
            (Method::GET, "/api/chat/peers", None),
            (Method::GET, "/api/chat/messages", None),
            (
                Method::POST,
                "/api/chat/send",
                Some(r#"{"to":"@all","body":"hi"}"#.to_string()),
            ),
            (
                Method::POST,
                "/api/chat/instruct",
                Some(r#"{"from":"Alpha","to":"Beta","goal":"learn routing"}"#.to_string()),
            ),
        ] {
            let resp = app
                .clone()
                .oneshot(build_request(method, uri, body))
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for {uri} in CityHall mode"
            );
            let json = read_json(resp).await;
            assert_eq!(json["error"], "cityhall_mode");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn chat_send_validates_body_and_target() {
        let _app = isolate_app_dir();
        let _ = Storage::new_unwatched("test").unwrap();
        let state = test_support::build_test_app_state(vec![]);
        let app = test_support::build_router_for_test(state);

        // Empty body -> 400.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(r#"{"to":"@all","body":"   "}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Missing target without broadcast -> 400.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(r#"{"body":"hello"}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Unknown peer -> 404.
        let resp = app
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(r#"{"to":"does-not-exist","body":"hello","deliver":false}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn chat_instruct_rejects_read_only_even_with_malformed_body() {
        let mut state = Arc::try_unwrap(test_support::build_test_app_state(vec![]))
            .ok()
            .expect("unique test AppState");
        state.read_only = true;
        let app = test_support::build_router_for_test(Arc::new(state));

        let resp = app
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some("{not valid json".to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = read_json(resp).await;
        assert_eq!(body["error"], "read_only");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn chat_instruct_validates_rejects_same_session_and_records_task() {
        let _app = isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();
        let a = make_instance("peer-alpha-1111", "Alpha", "claude", "/repo/alpha");
        let b = make_instance("peer-beta-2222", "Beta", "codex", "/repo/beta");
        let mut trashed = make_instance("peer-trash-3333", "Trashy", "gemini", "/repo/trash");
        trashed.trash();
        storage
            .update(|instances, _| {
                instances.push(a.clone());
                instances.push(b.clone());
                instances.push(trashed.clone());
                Ok(())
            })
            .unwrap();

        let state = test_support::build_test_app_state(vec![a.clone(), b.clone(), trashed.clone()]);
        let app = test_support::build_router_for_test(state);

        // 1. Empty `from` -> 400 missing_source.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(r#"{"from":"   ","to":"Beta","goal":"learn routing"}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"], "missing_source");

        // 2. Empty `to` -> 400 missing_target.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(r#"{"from":"Alpha","to":"","goal":"learn routing"}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"], "missing_target");

        // 3. Empty `goal` -> 400 invalid_goal.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(r#"{"from":"Alpha","to":"Beta","goal":"   \n  "}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"], "invalid_goal");

        // 4. Unknown peer -> 404 peer_not_found.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(r#"{"from":"Alpha","to":"ghost","goal":"learn routing"}"#.to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(read_json(resp).await["error"], "peer_not_found");

        // 5. Same session (even when referenced via id + title) -> 400 same_session.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(
                    r#"{"from":"peer-alpha-1111","to":"Alpha","goal":"talk to self","revive":false}"#
                        .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"], "same_session");

        // 6. Trashed session -> 400 invalid_peer.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(
                    r#"{"from":"Alpha","to":"peer-trash-3333","goal":"learn routing","revive":false}"#
                        .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // None of the rejected requests wrote to chat.jsonl.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::GET,
                "/api/chat/messages?limit=50",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            read_json(resp).await["messages"].as_array().unwrap().len(),
            0
        );

        // 7. Valid request invokes instruct_agent_chat, persists the web-actor
        // record in chat.jsonl, and surfaces stopped-session delivery failure
        // as 409 Conflict when revive=false.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/instruct",
                Some(
                    serde_json::json!({
                        "from": "Alpha",
                        "to": "Beta",
                        "goal": "ask this chat to learn how routing works",
                        "revive": false
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let err_body = read_json(resp).await;
        assert_eq!(err_body["error"], "delivery_failed");

        // Verify chat.jsonl recorded the web-instructed message addressed to Alpha.
        let resp = app
            .oneshot(build_request(
                Method::GET,
                "/api/chat/messages?limit=50",
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let list = read_json(resp).await;
        let msgs = list["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["from_id"], "human");
        assert_eq!(msgs[0]["from_tool"], "web");
        assert_eq!(msgs[0]["to_id"], "peer-alpha-1111");
        assert_eq!(msgs[0]["to_title"], "Alpha");
        assert_eq!(
            msgs[0]["body"],
            "[chat with Beta] ask this chat to learn how routing works"
        );
    }

    #[test]
    fn instruct_chat_response_serializes_profile_message_and_delivery() {
        let payload = InstructChatResponse {
            profile: "test".to_string(),
            message: ChatMessage {
                seq: 7,
                ts: chrono::Utc::now(),
                from_id: "human".to_string(),
                from_title: "user".to_string(),
                from_tool: "web".to_string(),
                to_id: Some("peer-alpha-1111".to_string()),
                to_group: None,
                to_title: "Alpha".to_string(),
                reply_to: None,
                kind: ChatKind::Message,
                body: "[chat with Beta] learn how routing works".to_string(),
                delivered: true,
            },
            delivery: DeliveryOutcome {
                delivered: true,
                woke_waiter: false,
                note: None,
            },
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["profile"], "test");
        assert_eq!(value["message"]["seq"], 7);
        assert_eq!(value["message"]["to_id"], "peer-alpha-1111");
        assert_eq!(value["delivery"]["delivered"], true);
        assert_eq!(value["delivery"]["woke_waiter"], false);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn chat_send_honors_optional_source_tool_and_defaults_to_web() {
        let _app = isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();
        let a = make_instance("peer-alpha-1111", "Alpha", "claude", "/repo/alpha");
        storage
            .update(|instances, _| {
                instances.push(a.clone());
                Ok(())
            })
            .unwrap();

        let state = test_support::build_test_app_state(vec![a]);
        let app = test_support::build_router_for_test(state);

        // Explicit snake_case `source_tool: "desktop"` stamps `from_tool = "desktop"`.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(
                    serde_json::json!({
                        "to": "Alpha",
                        "body": "Hello from desktop",
                        "deliver": false,
                        "source_tool": "desktop"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let sent = read_json(resp).await;
        assert_eq!(sent["message"]["from_tool"], "desktop");

        // camelCase alias `sourceTool: "Desktop"` also works and normalizes to lowercase.
        let resp = app
            .clone()
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(
                    serde_json::json!({
                        "to": "Alpha",
                        "body": "Hello via alias",
                        "deliver": false,
                        "sourceTool": "Desktop"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let sent = read_json(resp).await;
        assert_eq!(sent["message"]["from_tool"], "desktop");

        // Invalid/blank `source_tool` safely falls back to `"web"`.
        let resp = app
            .oneshot(build_request(
                Method::POST,
                "/api/chat/send",
                Some(
                    serde_json::json!({
                        "to": "Alpha",
                        "body": "Hello invalid source",
                        "deliver": false,
                        "source_tool": "bad source\n!"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let sent = read_json(resp).await;
        assert_eq!(sent["message"]["from_tool"], "web");
    }
}
