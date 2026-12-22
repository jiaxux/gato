//! Server-side remote-machine federation: HTTP reverse proxy, bidirectional
//! WebSocket relay, and non-blocking `GET /api/sessions` merge.
//!
//! Security invariants:
//! - [`remote_http_proxy_middleware`] runs INSIDE `auth_middleware` and
//!   `cityhall_gate`, so every proxied route is gated by this daemon's
//!   passphrase/token wall, DNS-rebinding check, and rate limiter.
//! - Targets are strictly allowlisted against registered `auto_connect` hosts
//!   in `remote-machines.json` (`endpoint_for_exact_host`) whose managed
//!   endpoints resolve exclusively to local loopback (`127.0.0.1` / `[::1]`).
//! - Remote session IDs are validated via `parse_remote_session_id` /
//!   `is_safe_remote_session_id` (rejecting nested `remote::`, path traversal,
//!   control chars, and leading `-`).
//! - Remote daemon Bearer tokens are injected ONLY server-side on the loopback
//!   upstream request and are never exposed to browsers; upstream `Set-Cookie`,
//!   `WWW-Authenticate`, and `X-Aoe-Token*` headers are stripped.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TungWsMsg;
use tokio_util::sync::CancellationToken;

use crate::session::{
    is_safe_remote_session_id, make_remote_session_id, parse_remote_session_id, SessionScope,
    REMOTE_SESSION_ID_PREFIX,
};
use crate::tui::remote_machines::{RemoteAction, FEDERATED_REQUEST_HEADER};

use super::api::sessions::SessionResponse;
use super::AppState;

const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PROXY_API_TIMEOUT: Duration = Duration::from_secs(30);
const PROXY_STREAM_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_REWRITE_JSON_BYTES: usize = 2 * 1024 * 1024;

const DEFAULT_BODY_LIMIT: usize = 1024 * 1024;
const PASTE_IMAGE_BODY_LIMIT: usize = 8 * 1024 * 1024;
const ACP_PROMPT_BODY_LIMIT: usize = 28 * 1024 * 1024;
const UPLOAD_FILE_BODY_LIMIT: usize = 36 * 1024 * 1024;

fn proxy_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(PROXY_CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("gato-serve-proxy")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Strict defense-in-depth check ensuring proxied upstream URLs can ONLY target
/// local loopback sockets (`http://127.0.0.1:<port>` or `http://[::1]:<port>`).
pub(crate) fn is_loopback_base_url(base_url: &str) -> bool {
    let trimmed = base_url.trim().trim_end_matches('/');
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return false;
    };
    let port_str = if let Some(p) = rest.strip_prefix("127.0.0.1:") {
        p
    } else if let Some(p) = rest.strip_prefix("[::1]:") {
        p
    } else {
        return false;
    };
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|p| p > 0)
}

fn is_safe_proxy_suffix(suffix: &str) -> bool {
    if suffix.is_empty() {
        return true;
    }
    if !suffix.starts_with('/')
        || suffix.contains('\0')
        || suffix.contains('\\')
        || suffix.chars().any(|c| c.is_control())
    {
        return false;
    }
    for seg in suffix.split('/').skip(1) {
        if seg == ".." || seg == "." {
            return false;
        }
        if let Ok(decoded) = percent_decode_str(seg).decode_utf8() {
            if decoded == ".."
                || decoded == "."
                || decoded.contains('/')
                || decoded.contains('\\')
                || decoded.contains('\0')
                || decoded.chars().any(|c| c.is_control())
            {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

/// Inspect a request URI path under `/api/sessions/{id}[/{*rest}]`.
///
/// Returns:
/// - `None` when the path is not a `/api/sessions/remote::*` path (so local
///   handlers execute untouched with zero overhead).
/// - `Some(Err(status))` when the `{id}` starts with `remote::` but is
///   malformed, nested, unsafe, or carries a traversal suffix.
/// - `Some(Ok((host, remote_id, suffix)))` when valid.
fn extract_remote_api_session_path(
    path: &str,
) -> Option<Result<(String, String, String), StatusCode>> {
    let after = path.strip_prefix("/api/sessions/")?;
    if after.is_empty() {
        return None;
    }
    let (raw_id_seg, suffix) = match after.find('/') {
        Some(idx) => (&after[..idx], &after[idx..]),
        None => (after, ""),
    };
    let decoded_id = match percent_decode_str(raw_id_seg).decode_utf8() {
        Ok(cow) => cow,
        Err(_) => return None,
    };
    if !decoded_id.starts_with(REMOTE_SESSION_ID_PREFIX) {
        return None;
    }
    let Some((host, remote_id)) = parse_remote_session_id(&decoded_id) else {
        return Some(Err(StatusCode::BAD_REQUEST));
    };
    if !is_safe_proxy_suffix(suffix) {
        return Some(Err(StatusCode::BAD_REQUEST));
    }
    Some(Ok((
        host.to_string(),
        remote_id.to_string(),
        suffix.to_string(),
    )))
}

fn body_limit_for_suffix(suffix: &str) -> usize {
    match suffix {
        "/upload-file" => UPLOAD_FILE_BODY_LIMIT,
        "/acp/prompt" | "/queue" => ACP_PROMPT_BODY_LIMIT,
        "/paste-image" => PASTE_IMAGE_BODY_LIMIT,
        _ => DEFAULT_BODY_LIMIT,
    }
}

fn timeout_for_suffix(suffix: &str) -> Duration {
    if suffix == "/media"
        || suffix == "/upload-file"
        || suffix == "/paste-image"
        || suffix == "/acp/prompt"
        || suffix == "/queue"
        || suffix.starts_with("/artifacts/")
    {
        PROXY_STREAM_TIMEOUT
    } else {
        PROXY_API_TIMEOUT
    }
}

fn may_return_session_response(method: &Method, suffix: &str) -> bool {
    matches!(
        (method, suffix),
        (
            &Method::PATCH,
            "" | "/group"
                | "/pin"
                | "/color"
                | "/archive"
                | "/snooze"
                | "/unread"
                | "/diff-base"
                | "/worktree-name"
                | "/notifications"
                | "/checkpoint-meta"
        ) | (
            &Method::POST,
            "/start"
                | "/stop"
                | "/trash"
                | "/restore"
                | "/hibernate"
                | "/projects"
                | "/smart-rename"
        )
    )
}

fn is_allowed_request_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "content-type"
            | "accept"
            | "range"
            | "if-range"
            | "if-none-match"
            | "if-modified-since"
            | "if-match"
            | "if-unmodified-since"
    )
}

fn is_allowed_response_header(name: &HeaderName, value: &HeaderValue) -> bool {
    match name.as_str() {
        "content-type"
        | "content-length"
        | "content-range"
        | "accept-ranges"
        | "cache-control"
        | "etag"
        | "last-modified"
        | "content-disposition"
        | "x-content-type-options"
        | "vary" => true,
        // Preserve SVG sandbox CSP emitted by remote `/media`, while never
        // allowing an upstream response to weaken the host's default CSP.
        "content-security-policy" => value
            .to_str()
            .ok()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("sandbox")),
        _ => false,
    }
}

/// Rewrite one remote daemon `SessionResponse` JSON object into its federated
/// composite form (`remote::<host>::<remote_id>`), preserving every field
/// losslessly and leaving `ssh_host` untouched so native remote daemon
/// sessions keep full chat-feed, diff, files, and photo-upload support.
pub(crate) fn rewrite_remote_session_value(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    machine_host: &str,
    machine_label: &str,
) -> bool {
    let Some(orig_id) = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .filter(|id| !id.starts_with(REMOTE_SESSION_ID_PREFIX) && is_safe_remote_session_id(id))
    else {
        return false;
    };

    let composite_id = make_remote_session_id(machine_host, &orig_id);
    obj.insert("id".to_string(), serde_json::Value::String(composite_id));

    let orig_group = obj
        .get("group_path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_matches('/');
    let prefixed_group = if orig_group.is_empty() {
        machine_label.to_string()
    } else {
        format!("{machine_label}/{orig_group}")
    };
    obj.insert(
        "group_path".to_string(),
        serde_json::Value::String(prefixed_group),
    );
    obj.insert(
        "profile".to_string(),
        serde_json::Value::String(format!("remote:{machine_label}")),
    );
    obj.insert(
        "remote_machine_host".to_string(),
        serde_json::Value::String(machine_host.to_string()),
    );
    obj.insert(
        "remote_machine_label".to_string(),
        serde_json::Value::String(machine_label.to_string()),
    );
    obj.insert(
        "remote_session_id".to_string(),
        serde_json::Value::String(orig_id),
    );
    true
}

fn session_response_matches_scope(resp: &SessionResponse, scope: Option<SessionScope>) -> bool {
    match scope {
        None | Some(SessionScope::All) => true,
        Some(SessionScope::Live) => resp.archived_at.is_none() && resp.trashed_at.is_none(),
        Some(SessionScope::Trashed) => resp.trashed_at.is_some(),
    }
}

/// Non-blocking merge helper for `GET /api/sessions`. Reads the in-memory
/// snapshots maintained by [`RemoteMachineManager`] in microseconds without
/// performing any network I/O, so a slow or offline remote host never delays
/// the dashboard session list.
pub fn merged_remote_session_responses(
    state: &AppState,
    scope: Option<SessionScope>,
) -> Vec<SessionResponse> {
    if state.cityhall_mode {
        return Vec::new();
    }
    let Some(ref mgr) = state.remote_machines else {
        return Vec::new();
    };
    let snapshots = mgr.cached_remote_snapshots();
    let mut out = Vec::new();
    for snap in snapshots {
        for raw in snap.sessions {
            let serde_json::Value::Object(mut map) = raw else {
                continue;
            };
            if !rewrite_remote_session_value(&mut map, &snap.machine_host, &snap.machine_label) {
                continue;
            }
            match serde_json::from_value::<SessionResponse>(serde_json::Value::Object(map)) {
                Ok(resp) => {
                    if session_response_matches_scope(&resp, scope) {
                        out.push(resp);
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        target: "server.remote_proxy",
                        host = %snap.machine_host,
                        error = %err,
                        "skipped remote session JSON that failed SessionResponse deserialization"
                    );
                }
            }
        }
    }
    out
}

/// Axum middleware that reverse-proxies `/api/sessions/remote::<host>::<id>*`
/// requests to the registered remote machine's loopback `gato serve` tunnel.
///
/// Mounted INSIDE `auth_middleware` and `cityhall_gate` so every proxied call
/// inherits full passphrase/token authentication, Host/Origin DNS-rebinding
/// enforcement, and rate limiting.
pub async fn remote_http_proxy_middleware(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let parsed = match extract_remote_api_session_path(request.uri().path()) {
        None => return next.run(request).await,
        Some(Ok(parts)) => parts,
        Some(Err(status)) => {
            return (
                status,
                Json(serde_json::json!({
                    "error": "invalid_remote_session",
                    "message": "Malformed remote session identifier or path"
                })),
            )
                .into_response();
        }
    };

    if state.cityhall_mode {
        return super::api::cityhall_response();
    }

    let method = request.method().clone();
    let is_mutation = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    if state.read_only && is_mutation {
        return super::api::read_only_response();
    }

    let (host, remote_id, suffix) = parsed;
    let Some(ref mgr) = state.remote_machines else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": "not_found",
                "message": "Remote machine federation is not enabled"
            })),
        )
            .into_response();
    };

    let endpoint = match mgr.endpoint_for_exact_host(&host) {
        Some(ep) => ep,
        None if mgr.is_configured_host(&host) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "error": "remote_offline",
                    "message": format!("Remote machine '{host}' is currently offline")
                })),
            )
                .into_response();
        }
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": "not_found",
                    "message": "Unknown remote machine"
                })),
            )
                .into_response();
        }
    };

    if !is_loopback_base_url(&endpoint.base_url) {
        tracing::error!(
            target: "server.remote_proxy",
            host = %host,
            "refusing to proxy to non-loopback remote endpoint"
        );
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "error": "invalid_upstream",
                "message": "Remote endpoint is not a valid loopback tunnel"
            })),
        )
            .into_response();
    }

    let Ok(req_method) = reqwest::Method::from_bytes(method.as_str().as_bytes()) else {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    };

    let encoded_rid = utf8_percent_encode(&remote_id, NON_ALPHANUMERIC);
    let mut upstream_url = format!(
        "{}/api/sessions/{}{}",
        endpoint.base_url.trim_end_matches('/'),
        encoded_rid,
        suffix
    );
    if let Some(q) = request.uri().query() {
        let sanitized = strip_token_query_param(q);
        if !sanitized.is_empty() {
            upstream_url.push('?');
            upstream_url.push_str(&sanitized);
        }
    }

    let max_body = body_limit_for_suffix(&suffix);
    let (parts, body) = request.into_parts();
    let body_bytes = if matches!(method, Method::GET | Method::HEAD) {
        axum::body::Bytes::new()
    } else {
        match axum::body::to_bytes(body, max_body).await {
            Ok(b) => b,
            Err(_) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(serde_json::json!({
                        "error": "payload_too_large",
                        "message": "Request body exceeds proxy size limit"
                    })),
                )
                    .into_response();
            }
        }
    };

    let mut req_builder = proxy_http_client()
        .request(req_method, &upstream_url)
        .timeout(timeout_for_suffix(&suffix))
        .header(FEDERATED_REQUEST_HEADER, "1");

    for (name, value) in &parts.headers {
        if is_allowed_request_header(name) {
            req_builder = req_builder.header(name, value);
        }
    }
    if let Some(tok) = endpoint
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req_builder = req_builder.bearer_auth(tok);
    }
    if !body_bytes.is_empty() {
        req_builder = req_builder.body(body_bytes);
    }

    let upstream_resp = match req_builder.send().await {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(
                target: "server.remote_proxy",
                host = %host,
                error = %err,
                "upstream remote HTTP request failed"
            );
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "error": "remote_unreachable",
                    "message": format!("Failed to reach remote machine '{host}'")
                })),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

    if is_mutation && status.is_success() {
        mgr.dispatch(RemoteAction::RefreshHost { host: host.clone() });
    }

    let is_json_ct = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/json"));
    let upstream_len = upstream_resp.content_length();
    let should_try_rewrite = status.is_success()
        && is_json_ct
        && may_return_session_response(&method, &suffix)
        && upstream_len.is_none_or(|n| n <= MAX_REWRITE_JSON_BYTES as u64);

    let mut resp_builder = Response::builder().status(status);
    for (name, value) in upstream_resp.headers() {
        if is_allowed_response_header(name, value) {
            if should_try_rewrite && name == header::CONTENT_LENGTH {
                continue;
            }
            resp_builder = resp_builder.header(name, value);
        }
    }

    if should_try_rewrite {
        let label = mgr.label_for_host(&host);
        let raw_bytes = match upstream_resp.bytes().await {
            Ok(b) => b,
            Err(_) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({
                        "error": "remote_read_failed",
                        "message": "Failed reading response from remote machine"
                    })),
                )
                    .into_response();
            }
        };
        let final_bytes = if raw_bytes.len() <= MAX_REWRITE_JSON_BYTES {
            match serde_json::from_slice::<serde_json::Value>(&raw_bytes) {
                Ok(serde_json::Value::Object(mut map))
                    if map.get("id").and_then(|v| v.as_str()) == Some(remote_id.as_str())
                        && map.contains_key("project_path")
                        && map.contains_key("status") =>
                {
                    rewrite_remote_session_value(&mut map, &host, &label);
                    serde_json::to_vec(&serde_json::Value::Object(map))
                        .unwrap_or_else(|_| raw_bytes.to_vec())
                }
                _ => raw_bytes.to_vec(),
            }
        } else {
            raw_bytes.to_vec()
        };
        resp_builder = resp_builder.header(header::CONTENT_LENGTH, final_bytes.len());
        return resp_builder
            .body(Body::from(final_bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let stream = upstream_resp.bytes_stream().map_err(std::io::Error::other);
    resp_builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn strip_token_query_param(raw_query: &str) -> String {
    raw_query
        .split('&')
        .filter(|part| !part.is_empty())
        .filter(|part| {
            let key = part.split_once('=').map_or(*part, |(k, _)| k);
            let decoded_key = percent_decode_str(key).decode_utf8_lossy();
            !decoded_key.eq_ignore_ascii_case("token")
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn build_sanitized_ws_query(raw_query: Option<&str>, force_observe: bool) -> String {
    let mut pairs: Vec<(String, String)> = raw_query
        .map(|q| {
            url_query_pairs(q)
                .into_iter()
                // Never forward a client-supplied token query param upstream.
                .filter(|(k, _)| !k.eq_ignore_ascii_case("token"))
                .filter(|(k, _)| !(force_observe && k.eq_ignore_ascii_case("observe")))
                .collect()
        })
        .unwrap_or_default();
    if force_observe {
        pairs.push(("observe".to_string(), "1".to_string()));
    }
    pairs
        .into_iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                utf8_percent_encode(&k, NON_ALPHANUMERIC),
                utf8_percent_encode(&v, NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn url_query_pairs(raw: &str) -> Vec<(String, String)> {
    raw.split('&')
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            let dk = percent_decode_str(k).decode_utf8().ok()?.into_owned();
            let dv = percent_decode_str(v).decode_utf8().ok()?.into_owned();
            Some((dk, dv))
        })
        .collect()
}

fn client_ws_frame_blocked_in_read_only(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_string))
        .is_some_and(|t| {
            matches!(
                t.as_str(),
                "input" | "resize" | "claim" | "mouse" | "wheel" | "paste"
            )
        })
}

/// Bidirectional WebSocket reverse proxy for remote-machine terminal & ACP
/// streams (`/sessions/remote::<host>::<id>/{live-ws,terminal/live-ws,container-terminal/live-ws,acp/ws}`).
///
/// Connects to the remote loopback tunnel BEFORE upgrading the browser socket
/// so offline/unreachable remotes return a clean HTTP 503/502 error.
pub async fn proxy_session_ws(
    ws: WebSocketUpgrade,
    state: &Arc<AppState>,
    host: &str,
    remote_id: &str,
    ws_suffix: &str,
    raw_query: Option<&str>,
    force_observe_when_read_only: bool,
) -> Response {
    if let Some(resp) = super::api::cityhall_block(state) {
        return resp;
    }
    if !is_safe_remote_session_id(remote_id) {
        return (StatusCode::BAD_REQUEST, "Invalid remote session id").into_response();
    }
    let Some(ref mgr) = state.remote_machines else {
        return (
            StatusCode::NOT_FOUND,
            "Remote machine federation not enabled",
        )
            .into_response();
    };
    let endpoint = match mgr.endpoint_for_exact_host(host) {
        Some(ep) => ep,
        None if mgr.is_configured_host(host) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Remote machine '{host}' is offline"),
            )
                .into_response();
        }
        None => return (StatusCode::NOT_FOUND, "Unknown remote machine").into_response(),
    };
    if !is_loopback_base_url(&endpoint.base_url) {
        return (StatusCode::BAD_GATEWAY, "Invalid remote loopback endpoint").into_response();
    }

    let ws_base = endpoint
        .base_url
        .trim_end_matches('/')
        .replacen("http://", "ws://", 1);
    let encoded_rid = utf8_percent_encode(remote_id, NON_ALPHANUMERIC);
    let suffix = ws_suffix.trim_start_matches('/');
    let force_observe = force_observe_when_read_only && state.read_only;
    let sanitized_query = build_sanitized_ws_query(raw_query, force_observe);
    let upstream_url = if sanitized_query.is_empty() {
        format!("{ws_base}/sessions/{encoded_rid}/{suffix}")
    } else {
        format!("{ws_base}/sessions/{encoded_rid}/{suffix}?{sanitized_query}")
    };

    let mut req = match upstream_url.into_client_request() {
        Ok(r) => r,
        Err(_) => return (StatusCode::BAD_GATEWAY, "Invalid upstream WS request").into_response(),
    };
    req.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static("aoe-auth"),
    );
    req.headers_mut().insert(
        HeaderName::from_static(FEDERATED_REQUEST_HEADER),
        HeaderValue::from_static("1"),
    );
    if let Some(tok) = endpoint
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}")) {
            req.headers_mut().insert(header::AUTHORIZATION, val);
        }
    }

    let (upstream_ws, _) =
        match tokio::time::timeout(PROXY_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(req))
            .await
        {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                tracing::warn!(
                    target: "server.remote_proxy",
                    host = %host,
                    suffix = %suffix,
                    error = %err,
                    "upstream remote WebSocket connect failed"
                );
                return (StatusCode::BAD_GATEWAY, "Upstream remote WebSocket failed")
                    .into_response();
            }
            Err(_) => {
                tracing::warn!(
                    target: "server.remote_proxy",
                    host = %host,
                    suffix = %suffix,
                    "upstream remote WebSocket connect timed out"
                );
                return (
                    StatusCode::GATEWAY_TIMEOUT,
                    "Upstream remote WebSocket timed out",
                )
                    .into_response();
            }
        };

    let shutdown = state.shutdown.clone();
    let drop_mutating_input = force_observe;
    ws.protocols(["aoe-auth"])
        .on_upgrade(move |client_ws| {
            relay_bidirectional_ws(client_ws, upstream_ws, shutdown, drop_mutating_input)
        })
        .into_response()
}

async fn relay_bidirectional_ws(
    client_ws: WebSocket,
    upstream_ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    shutdown: CancellationToken,
    drop_mutating_input: bool,
) {
    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut up_tx, mut up_rx) = upstream_ws.split();

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = client_tx.send(AxumWsMsg::Close(None)).await;
                let _ = up_tx.send(TungWsMsg::Close(None)).await;
                break;
            }
            maybe_client = client_rx.next() => {
                match maybe_client {
                    Some(Ok(AxumWsMsg::Text(text))) => {
                        if drop_mutating_input && client_ws_frame_blocked_in_read_only(&text) {
                            continue;
                        }
                        if up_tx.send(TungWsMsg::Text(text.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Binary(bin))) => {
                        if drop_mutating_input {
                            continue;
                        }
                        if up_tx.send(TungWsMsg::Binary(bin)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Ping(data))) => {
                        if up_tx.send(TungWsMsg::Ping(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Pong(data))) => {
                        if up_tx.send(TungWsMsg::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Close(_))) | None | Some(Err(_)) => {
                        let _ = up_tx.send(TungWsMsg::Close(None)).await;
                        break;
                    }
                }
            }
            maybe_up = up_rx.next() => {
                match maybe_up {
                    Some(Ok(TungWsMsg::Text(text))) => {
                        if client_tx.send(AxumWsMsg::Text(text.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungWsMsg::Binary(bin))) => {
                        if client_tx.send(AxumWsMsg::Binary(bin)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungWsMsg::Ping(data))) => {
                        if client_tx.send(AxumWsMsg::Ping(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungWsMsg::Pong(data))) => {
                        if client_tx.send(AxumWsMsg::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungWsMsg::Frame(_))) => {}
                    Some(Ok(TungWsMsg::Close(_))) | None | Some(Err(_)) => {
                        let _ = client_tx.send(AxumWsMsg::Close(None)).await;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Mutex;

    use axum::extract::{Path as AxumPath, Query as AxumQuery};
    use axum::routing::{get, patch, post};
    use axum::Router;
    use tower::ServiceExt;

    use crate::session::remote_machines::RemoteMachineConfig;
    use crate::session::Instance;
    use crate::tui::remote_machines::{
        CachedRemoteMachineSnapshot, RemoteDaemonEndpoint, RemoteMachineManager,
    };

    const MOCK_REMOTE_BEARER: &str = "p16-super-secret-remote-token-987654";

    fn mock_p16_session_json(id: &str, title: &str, status: &str) -> serde_json::Value {
        let mut inst = Instance::new(title, "/home/jixing/Code/email");
        inst.id = id.to_string();
        inst.tool = "claude".to_string();
        let mut val = serde_json::to_value(SessionResponse::from_instance(&inst, false))
            .expect("serialize SessionResponse");
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "status".to_string(),
                serde_json::Value::String(status.to_string()),
            );
            obj.insert(
                "branch".to_string(),
                serde_json::Value::String("main".to_string()),
            );
        }
        val
    }

    async fn spawn_mock_remote_daemon(
        seen_auth: Arc<Mutex<Vec<Option<String>>>>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let auth_media = Arc::clone(&seen_auth);
        let auth_start = Arc::clone(&seen_auth);
        let auth_send = Arc::clone(&seen_auth);
        let auth_ws = Arc::clone(&seen_auth);

        let app = Router::new()
            .route(
                "/api/sessions/{id}/media",
                get(
                    move |AxumPath(id): AxumPath<String>,
                          AxumQuery(q): AxumQuery<HashMap<String, String>>,
                          headers: axum::http::HeaderMap| {
                        let seen = Arc::clone(&auth_media);
                        async move {
                            seen.lock().unwrap().push(
                                headers
                                    .get(header::AUTHORIZATION)
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_string),
                            );
                            let path = q.get("path").cloned().unwrap_or_default();
                            if path.ends_with(".svg") {
                                return Response::builder()
                                    .status(StatusCode::OK)
                                    .header(header::CONTENT_TYPE, "image/svg+xml")
                                    .header(header::CONTENT_SECURITY_POLICY, "sandbox")
                                    .header(header::SET_COOKIE, "p16_secret=leaked; HttpOnly")
                                    .header("x-aoe-token", MOCK_REMOTE_BEARER)
                                    .body(Body::from("<svg></svg>"))
                                    .unwrap();
                            }
                            let payload = format!("MEDIA-{id}-0123456789abcdef");
                            let bytes = payload.as_bytes();
                            if let Some(range) =
                                headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                            {
                                if range == "bytes=0-9" {
                                    return Response::builder()
                                        .status(StatusCode::PARTIAL_CONTENT)
                                        .header(header::CONTENT_TYPE, "video/mp4")
                                        .header(header::ACCEPT_RANGES, "bytes")
                                        .header(
                                            header::CONTENT_RANGE,
                                            format!("bytes 0-9/{}", bytes.len()),
                                        )
                                        .header(header::CONTENT_LENGTH, 10)
                                        .header(header::SET_COOKIE, "remote_session=bad")
                                        .body(Body::from(bytes[..10].to_vec()))
                                        .unwrap();
                                }
                            }
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "video/mp4")
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(header::CONTENT_LENGTH, bytes.len())
                                .body(Body::from(bytes.to_vec()))
                                .unwrap()
                        }
                    },
                ),
            )
            .route(
                "/api/sessions/{id}/start",
                post(
                    move |AxumPath(id): AxumPath<String>, headers: axum::http::HeaderMap| {
                        let seen = Arc::clone(&auth_start);
                        async move {
                            seen.lock().unwrap().push(
                                headers
                                    .get(header::AUTHORIZATION)
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_string),
                            );
                            let json = mock_p16_session_json(&id, "email", "Running");
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .header(header::SET_COOKIE, "p16_cookie=nope")
                                .header("x-aoe-token", MOCK_REMOTE_BEARER)
                                .body(Body::from(serde_json::to_vec(&json).unwrap()))
                                .unwrap()
                        }
                    },
                ),
            )
            .route(
                "/api/sessions/{id}/send",
                post(
                    move |AxumPath(id): AxumPath<String>,
                          headers: axum::http::HeaderMap,
                          Json(body): Json<serde_json::Value>| {
                        let seen = Arc::clone(&auth_send);
                        async move {
                            seen.lock().unwrap().push(
                                headers
                                    .get(header::AUTHORIZATION)
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_string),
                            );
                            Json(serde_json::json!({
                                "ok": true,
                                "remote_id": id,
                                "echo": body["message"],
                                "had_client_cookie": headers.contains_key(header::COOKIE),
                            }))
                        }
                    },
                ),
            )
            .route(
                "/api/sessions/{id}/pin",
                patch(|AxumPath(id): AxumPath<String>| async move {
                    Json(mock_p16_session_json(&id, "email", "Idle"))
                }),
            )
            .route(
                "/sessions/{id}/live-ws",
                get(
                    move |ws: WebSocketUpgrade,
                          AxumPath(id): AxumPath<String>,
                          AxumQuery(q): AxumQuery<HashMap<String, String>>,
                          headers: axum::http::HeaderMap| {
                        let seen = Arc::clone(&auth_ws);
                        async move {
                            seen.lock().unwrap().push(
                                headers
                                    .get(header::AUTHORIZATION)
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_string),
                            );
                            let observe = q.get("observe").cloned().unwrap_or_default();
                            ws.protocols(["aoe-auth"])
                                .on_upgrade(move |mut socket| async move {
                                    let _ = socket
                                        .send(AxumWsMsg::Text(
                                            serde_json::json!({
                                                "type": "hello",
                                                "id": id,
                                                "observe": observe,
                                            })
                                            .to_string()
                                            .into(),
                                        ))
                                        .await;
                                    let _ = socket
                                        .send(AxumWsMsg::Binary(
                                            vec![0xde, 0xad, 0xbe, 0xef].into(),
                                        ))
                                        .await;
                                    while let Some(Ok(msg)) = socket.recv().await {
                                        match msg {
                                            AxumWsMsg::Text(t) => {
                                                let _ = socket
                                                    .send(AxumWsMsg::Text(
                                                        format!("echo:{t}").into(),
                                                    ))
                                                    .await;
                                            }
                                            AxumWsMsg::Binary(b) => {
                                                let _ = socket.send(AxumWsMsg::Binary(b)).await;
                                            }
                                            AxumWsMsg::Close(_) => break,
                                            _ => {}
                                        }
                                    }
                                })
                        }
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (port, handle)
    }

    fn build_federated_test_state(
        remote_port: u16,
        passphrase: Option<&str>,
        read_only: bool,
    ) -> Arc<AppState> {
        let mut local = Instance::new("workstation-local", "/home/jixing/Code/local");
        local.id = "local-111".to_string();

        let configured = vec![
            RemoteMachineConfig {
                host: "p16".to_string(),
                label: "p16".to_string(),
                auto_connect: true,
                remote_bin: None,
                last_connected_at: None,
                via: None,
            },
            RemoteMachineConfig {
                host: "offline-box".to_string(),
                label: "offline-box".to_string(),
                auto_connect: true,
                remote_bin: None,
                last_connected_at: None,
                via: None,
            },
        ];
        let mut endpoints = HashMap::new();
        endpoints.insert(
            "p16".to_string(),
            RemoteDaemonEndpoint {
                base_url: format!("http://127.0.0.1:{remote_port}"),
                token: Some(MOCK_REMOTE_BEARER.to_string()),
                remote_bin: None,
                via: None,
            },
        );
        let mut snapshots = HashMap::new();
        snapshots.insert(
            "p16".to_string(),
            CachedRemoteMachineSnapshot {
                machine_host: "p16".to_string(),
                machine_label: "p16".to_string(),
                sessions: vec![mock_p16_session_json("fb44b305731d43a2", "email", "Idle")],
            },
        );

        let mgr = Arc::new(RemoteMachineManager::for_tests(
            configured, endpoints, snapshots,
        ));
        crate::server::test_support::build_federated_test_app_state(
            vec![local],
            passphrase,
            read_only,
            Some(mgr),
        )
    }

    fn remote_connect_info(req: &mut axum::http::Request<Body>, ip: [u8; 4]) {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from((ip, 45678))));
    }

    #[test]
    fn loopback_base_url_and_suffix_validation_block_ssrf_and_traversal() {
        assert!(is_loopback_base_url("http://127.0.0.1:42813"));
        assert!(is_loopback_base_url("http://127.0.0.1:42813/"));
        assert!(is_loopback_base_url("http://[::1]:42813"));
        assert!(!is_loopback_base_url("http://169.254.169.254:80"));
        assert!(!is_loopback_base_url("https://127.0.0.1:42813"));
        assert!(!is_loopback_base_url("http://127.0.0.1:0"));
        assert!(!is_loopback_base_url("http://127.0.0.1:42813/evil"));
        assert!(!is_loopback_base_url("http://evil.com:8080"));

        assert!(is_safe_proxy_suffix(""));
        assert!(is_safe_proxy_suffix("/media"));
        assert!(is_safe_proxy_suffix("/diff/files"));
        assert!(!is_safe_proxy_suffix("/../settings"));
        assert!(!is_safe_proxy_suffix("/%2e%2e/settings"));
        assert!(!is_safe_proxy_suffix("/media\\foo"));

        assert_eq!(
            strip_token_query_param("path=demo%201.png&token=workstation-secret&limit=60"),
            "path=demo%201.png&limit=60"
        );
        assert_eq!(strip_token_query_param("TOKEN=secret&%74oken=encoded"), "");
    }

    #[tokio::test]
    async fn passphrase_auth_wall_blocks_unauthenticated_remote_routes_with_401() {
        let seen_auth = Arc::new(Mutex::new(Vec::new()));
        let (port, server) = spawn_mock_remote_daemon(Arc::clone(&seen_auth)).await;
        let state = build_federated_test_state(port, Some("correct-horse-battery"), false);
        let app = crate::server::build_router(state);

        // Non-loopback peer without login cookie must hit workstation's passphrase wall (401).
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/media?path=demo.mp4")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [100, 64, 1, 2]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(
            seen_auth.lock().unwrap().is_empty(),
            "unauthenticated request must never reach upstream remote daemon"
        );

        let mut ws_req = axum::http::Request::builder()
            .uri("/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/live-ws")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut ws_req, [100, 64, 1, 2]);
        let ws_resp = app.oneshot(ws_req).await.unwrap();
        assert_eq!(ws_resp.status(), StatusCode::UNAUTHORIZED);
        server.abort();
    }

    #[tokio::test]
    async fn allowlist_ssrf_and_offline_host_handling() {
        let seen_auth = Arc::new(Mutex::new(Vec::new()));
        let (port, server) = spawn_mock_remote_daemon(Arc::clone(&seen_auth)).await;
        let state = build_federated_test_state(port, None, false);
        let app = crate::server::build_router(state);

        // Unregistered host -> 404 (never attempts network I/O).
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3A169.254.169.254%3A%3Asess1/feed")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        // Nested remote:: ID -> 400.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Aremote%3A%3Aws%3A%3Asess1/feed")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Path traversal suffix -> 400.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/%2e%2e/settings")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Configured host currently offline -> 503.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3Aoffline-box%3A%3Asess1/feed")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        assert!(seen_auth.lock().unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn list_sessions_merges_remote_losslessly_and_honors_local_only() {
        let seen_auth = Arc::new(Mutex::new(Vec::new()));
        let (port, server) = spawn_mock_remote_daemon(seen_auth).await;
        let state = build_federated_test_state(port, None, false);
        let app = crate::server::build_router(state);

        // Default GET /api/sessions merges local + p16 (while offline-box does not block).
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let sessions = json["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);

        let remote_row = sessions
            .iter()
            .find(|s| s["id"] == "remote::p16::fb44b305731d43a2")
            .expect("merged remote session present");
        assert_eq!(remote_row["title"], "email");
        assert_eq!(remote_row["branch"], "main");
        assert_eq!(remote_row["group_path"], "p16");
        assert_eq!(remote_row["profile"], "remote:p16");
        assert_eq!(remote_row["remote_machine_host"], "p16");
        assert_eq!(remote_row["remote_machine_label"], "p16");
        assert_eq!(remote_row["remote_session_id"], "fb44b305731d43a2");
        assert!(
            remote_row.get("ssh_host").is_none(),
            "federated native remote sessions must not set ssh_host"
        );

        // `?local_only=1` returns only local sessions.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions?local_only=1")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(json["sessions"][0]["id"], "local-111");

        // `X-Gato-Federated: 1` header also returns only local sessions.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions")
            .header(header::HOST, "127.0.0.1")
            .header(FEDERATED_REQUEST_HEADER, "1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.oneshot(req).await.unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["sessions"].as_array().unwrap().len(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn media_range_206_svg_sandbox_and_header_sanitization() {
        let seen_auth = Arc::new(Mutex::new(Vec::new()));
        let (port, server) = spawn_mock_remote_daemon(Arc::clone(&seen_auth)).await;
        let state = build_federated_test_state(port, None, false);
        let app = crate::server::build_router(state);

        // 1. Streaming Range -> 206 Partial Content with stripped Set-Cookie.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/media?path=demo.mp4")
            .header(header::HOST, "127.0.0.1")
            .header(header::RANGE, "bytes=0-9")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("video/mp4")
        );
        assert_eq!(
            resp.headers()
                .get(header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert!(resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("bytes 0-9/")));
        assert!(
            !resp.headers().contains_key(header::SET_COOKIE),
            "remote Set-Cookie must never leak to browser"
        );
        assert!(
            !resp.headers().contains_key("x-aoe-token"),
            "remote auth token header must never leak to browser"
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body.len(), 10);
        assert_eq!(&body[..], b"MEDIA-fb44");

        // 2. SVG preserves `Content-Security-Policy: sandbox` and strips remote token/cookie.
        let mut req = axum::http::Request::builder()
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/media?path=diagram.svg")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("sandbox")
        );
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        assert!(!resp.headers().contains_key("x-aoe-token"));

        // Upstream received the remote Bearer token injected server-side.
        let auths = seen_auth.lock().unwrap().clone();
        assert_eq!(auths.len(), 2);
        assert_eq!(
            auths[0].as_deref(),
            Some(format!("Bearer {MOCK_REMOTE_BEARER}").as_str())
        );
        server.abort();
    }

    #[tokio::test]
    async fn mutation_rewrites_session_id_strips_cookies_and_enforces_read_only() {
        let seen_auth = Arc::new(Mutex::new(Vec::new()));
        let (port, server) = spawn_mock_remote_daemon(Arc::clone(&seen_auth)).await;

        // Writable daemon: POST /start rewrites returned SessionResponse.id to remote::p16::...
        let state = build_federated_test_state(port, None, false);
        let app = crate::server::build_router(state);

        let mut req = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/start")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        assert!(!resp.headers().contains_key("x-aoe-token"));
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["id"], "remote::p16::fb44b305731d43a2");
        assert_eq!(json["remote_machine_host"], "p16");
        assert_eq!(json["remote_machine_label"], "p16");
        assert_eq!(json["remote_session_id"], "fb44b305731d43a2");
        assert_eq!(json["group_path"], "p16");
        assert_eq!(json["status"], "Running");

        // POST /send forwards JSON body and strips workstation's client Cookie before upstream.
        let mut req = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/send")
            .header(header::HOST, "127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, "aoe_login=workstation-secret")
            .body(Body::from(r#"{"message":"hi p16"}"#))
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["echo"], "hi p16");
        assert_eq!(json["had_client_cookie"], false);

        // Read-only daemon: POST /start rejected with 403 before touching upstream.
        let prev_calls = seen_auth.lock().unwrap().len();
        let ro_state = build_federated_test_state(port, None, true);
        let ro_app = crate::server::build_router(ro_state);
        let mut req = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/start")
            .header(header::HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        remote_connect_info(&mut req, [127, 0, 0, 1]);
        let resp = ro_app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(seen_auth.lock().unwrap().len(), prev_calls);

        server.abort();
    }

    #[tokio::test]
    async fn bidirectional_ws_proxy_relays_text_and_binary_and_exits_on_shutdown() {
        let seen_auth = Arc::new(Mutex::new(Vec::new()));
        let (remote_port, remote_server) = spawn_mock_remote_daemon(Arc::clone(&seen_auth)).await;

        let state = build_federated_test_state(remote_port, None, false);
        let shutdown = state.shutdown.clone();
        let app = crate::server::build_router(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let proxy_server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let ws_url = format!(
            "ws://127.0.0.1:{proxy_port}/sessions/remote%3A%3Ap16%3A%3Afb44b305731d43a2/live-ws?observe=1"
        );
        let mut req = ws_url.into_client_request().unwrap();
        req.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("aoe-auth"),
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

        // 1. Receive initial JSON text hello from mock p16.
        let first = ws.next().await.unwrap().unwrap();
        let TungWsMsg::Text(hello_text) = first else {
            panic!("expected text hello frame");
        };
        let hello: serde_json::Value = serde_json::from_str(&hello_text).unwrap();
        assert_eq!(hello["id"], "fb44b305731d43a2");
        assert_eq!(hello["observe"], "1");

        // 2. Receive binary frame verbatim.
        let second = ws.next().await.unwrap().unwrap();
        assert_eq!(
            second,
            TungWsMsg::Binary(vec![0xde, 0xad, 0xbe, 0xef].into())
        );

        // 3. Send client text frame -> receives echo from mock p16.
        ws.send(TungWsMsg::Text("ping-from-phone".into()))
            .await
            .unwrap();
        let third = ws.next().await.unwrap().unwrap();
        assert_eq!(third, TungWsMsg::Text("echo:ping-from-phone".into()));

        // Upstream WS received the remote Bearer token server-side.
        assert_eq!(
            seen_auth.lock().unwrap().last().and_then(|o| o.as_deref()),
            Some(format!("Bearer {MOCK_REMOTE_BEARER}").as_str())
        );

        // 4. Cancelling shutdown token closes the proxied WS promptly.
        shutdown.cancel();
        let closed = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        assert!(
            matches!(
                closed,
                Ok(None) | Ok(Some(Ok(TungWsMsg::Close(_)))) | Ok(Some(Err(_)))
            ),
            "WS relay must close cleanly on shutdown cancel, got {closed:?}"
        );

        proxy_server.abort();
        remote_server.abort();
    }
}
