//! Server-owned prompt-queue HTTP handlers.
//!
//! The structured-view prompt queue's source of truth is the daemon (see
//! `docs/development/server-side-prompt-queue.md`), so a follow-up queued
//! behind a busy turn survives a client reload / closed PWA and drains
//! server-side. These handlers are the client's view/editor of that queue;
//! the drain and force-send-now live in the reconciler / supervisor.
//!
//! Attachments ride with a queued prompt: the enqueue POST carries the same
//! `PromptAttachmentUpload` shape as `/acp/prompt`, the bytes are validated and
//! buffered in the event store's pending-attachment table (keyed by the prompt
//! id, outside the seq-keyed retention prune), and the drain reloads and
//! forwards them. A per-session byte cap bounds how much a client can buffer.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;

use super::acp::{read_only_block, validate_attachments};
use crate::acp::protocol::PromptAttachmentUpload;
use crate::acp::state::PromptAttachmentRef;
use crate::server::session_service::EditQueuedOutcome;
use crate::server::AppState;

/// Cap on total queued-attachment bytes buffered per session. Generous enough
/// for several image follow-ups (`/acp/prompt` caps one prompt at 20 MiB) while
/// bounding what an undrained queue can hold on disk.
const MAX_QUEUED_ATTACHMENT_BYTES_PER_SESSION: u64 = 64 * 1024 * 1024;

/// Cap on queue depth per session. The queue lives on the `Instance`, and every
/// mutation rewrites the whole profile session file, so depth costs disk I/O on
/// each enqueue rather than just memory. Well above any plausible run of
/// follow-ups a person lines up behind one turn.
pub(super) const MAX_QUEUED_PROMPTS_PER_SESSION: usize = 100;

/// Cap on a single queued prompt's text. Matches nothing upstream because
/// `/acp/prompt` streams straight to the agent, while this text is persisted to
/// the session file and rewritten on every subsequent queue mutation. 256 KiB
/// is far past a pasted stack trace and still bounds that rewrite.
pub(super) const MAX_QUEUED_TEXT_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
pub struct EnqueueRequest {
    /// Client-minted stable id, so an optimistic UI row reconciles against the
    /// server row and a retry does not double-queue.
    pub id: String,
    pub text: String,
    /// RFC3339 enqueue time; the server stamps one if omitted.
    #[serde(default)]
    pub created_at: Option<String>,
    /// Optional provenance: which device queued it.
    #[serde(default)]
    pub origin_device: Option<String>,
    /// Image/file attachments to deliver with the prompt when it drains. Same
    /// untrusted wire shape as `/acp/prompt`; `#[serde(default)]` keeps
    /// text-only enqueues working unchanged.
    #[serde(default)]
    pub attachments: Vec<PromptAttachmentUpload>,
}

#[derive(Debug, Deserialize)]
pub struct EditRequest {
    pub text: String,
}

async fn session_exists(state: &AppState, id: &str) -> bool {
    state.instances.read().await.iter().any(|i| i.id == id)
}

/// `POST /api/sessions/{id}/queue`: append a prompt to the server queue.
pub async fn queue_enqueue(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Result<Json<EnqueueRequest>, JsonRejection>,
) -> impl IntoResponse {
    if let Some(resp) = read_only_block(&state) {
        return resp;
    }
    let Json(req) = match req {
        Ok(j) => j,
        Err(rej) => return rej.into_response(),
    };
    if !session_exists(&state, &id).await {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    }
    // A text-only prompt may be empty ONLY if it carries attachments (an
    // image-only follow-up). A truly empty enqueue is rejected.
    if req.text.trim().is_empty() && req.attachments.is_empty() {
        return (StatusCode::BAD_REQUEST, "empty prompt").into_response();
    }
    if req.text.len() > MAX_QUEUED_TEXT_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "queued prompt text exceeds the {} KiB limit",
                MAX_QUEUED_TEXT_BYTES / 1024
            ),
        )
            .into_response();
    }
    // Depth cap. Re-enqueuing an existing id replaces that row rather than
    // adding one, so it must not count against a full queue.
    {
        let queue = state.session_service.queued_prompts_snapshot(&id).await;
        if queue.len() >= MAX_QUEUED_PROMPTS_PER_SESSION && !queue.iter().any(|q| q.id == req.id) {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                format!("queue is full ({MAX_QUEUED_PROMPTS_PER_SESSION} prompts)"),
            )
                .into_response();
        }
    }

    // Decode + validate + capability-gate the attachments off-thread exactly as
    // the live prompt path does (size / MIME / count caps, image magic-byte sniff).
    let blobs = match validate_attachments(&state, &id, req.attachments).await {
        Ok(b) => b,
        Err((status, msg)) => return (status, msg).into_response(),
    };
    let created_at = req
        .created_at
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    match buffer_and_enqueue(
        &state,
        &id,
        &req.id,
        req.text,
        blobs,
        req.origin_device,
        created_at,
    )
    .await
    {
        Ok(entry) => (StatusCode::OK, Json(entry)).into_response(),
        Err((status, msg)) => (status, msg).into_response(),
    }
}

/// Buffer already-validated attachment blobs under `prompt_id` and append the
/// prompt to the session's server-owned queue.
///
/// Shared by `queue_enqueue` and the prompt endpoint's `Queued` disposition
/// (Tier 3), so a prompt the daemon decides to park is byte-for-byte the same
/// queue row a client would have created itself: same per-session cap, same
/// idempotent-by-id replace, same blob bookkeeping.
#[allow(clippy::too_many_arguments)]
pub(super) async fn buffer_and_enqueue(
    state: &Arc<AppState>,
    id: &str,
    prompt_id: &str,
    text: String,
    blobs: Vec<crate::acp::event_store::AttachmentBlob>,
    origin_device: Option<String>,
    created_at: String,
) -> Result<crate::acp::state::QueuedPromptEntry, (StatusCode, String)> {
    // Build metadata-only refs before moving the blob bytes into the blocking
    // SQLite write task (avoids cloning up to 20 MiB of attachment bytes).
    let refs: Vec<PromptAttachmentRef> = blobs
        .iter()
        .map(|b| PromptAttachmentRef {
            id: b.id.clone(),
            kind: b.kind,
            mime_type: b.mime_type.clone(),
            name: b.name.clone(),
            size: b.data.len() as u64,
        })
        .collect();

    // Offload the per-session byte-cap check, prior-blob replacement, and
    // BLOB inserts onto the blocking pool in one task so multi-megabyte SQLite
    // I/O never stalls Tokio worker threads.
    let store = Arc::clone(&state.acp_event_store);
    let sid = id.to_string();
    let pid = prompt_id.to_string();
    let buffer_res = tokio::task::spawn_blocking(move || -> Result<(), (StatusCode, String)> {
        if !blobs.is_empty() {
            let incoming: u64 = blobs.iter().map(|b| b.data.len() as u64).sum();
            let existing_for_prompt = store.pending_attachment_bytes_for_ref(&sid, &pid);
            let session_total = store.pending_attachment_bytes(&sid);
            let projected = session_total.saturating_sub(existing_for_prompt) + incoming;
            if projected > MAX_QUEUED_ATTACHMENT_BYTES_PER_SESSION {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "queued attachments exceed the {} MiB per-session limit",
                        MAX_QUEUED_ATTACHMENT_BYTES_PER_SESSION / (1024 * 1024)
                    ),
                ));
            }
        }
        // Unconditional, not gated on whether this request carried attachments:
        // `enqueue_prompt` replaces the row's refs with whatever came in, so a
        // re-enqueue that drops the attachments would otherwise orphan the prior
        // blobs, holding bytes against the per-session cap that nothing can ever
        // deliver or reclaim before the 24h sweep.
        store.delete_pending_attachments_for_ref(&sid, &pid);
        for blob in &blobs {
            if !store.record_pending_attachment(&sid, &pid, blob) {
                store.delete_pending_attachments_for_ref(&sid, &pid);
                tracing::error!(
                    target: "http.api.acp",
                    session = %sid,
                    prompt_id = %pid,
                    attachment_id = %blob.id,
                    "failed to persist pending attachment blob"
                );
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to persist queued attachments".to_string(),
                ));
            }
        }
        Ok(())
    })
    .await;
    match buffer_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(err),
        Err(e) => {
            tracing::error!(
                target: "http.api.acp",
                session = %id,
                "pending-attachment buffer task failed: {e}"
            );
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to buffer queued attachments".to_string(),
            ));
        }
    }

    match state
        .session_service
        .enqueue_prompt(
            id,
            prompt_id.to_string(),
            text,
            refs,
            origin_device,
            created_at,
        )
        .await
    {
        Some(entry) => Ok(entry),
        None => {
            // Session vanished between the existence check and the enqueue;
            // drop any blobs we just buffered so they don't leak.
            let store = Arc::clone(&state.acp_event_store);
            let sid = id.to_string();
            let pid = prompt_id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                store.delete_pending_attachments_for_ref(&sid, &pid);
            })
            .await;
            Err((StatusCode::NOT_FOUND, "session not found".to_string()))
        }
    }
}

/// `GET /api/sessions/{id}/queue`: the queue ordered by `seq`.
pub async fn queue_list(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    Json(state.session_service.queued_prompts_snapshot(&id).await).into_response()
}

/// `PATCH /api/sessions/{id}/queue/{promptId}`: replace a queued prompt's text.
pub async fn queue_edit(
    State(state): State<Arc<AppState>>,
    Path((id, prompt_id)): Path<(String, String)>,
    req: Result<Json<EditRequest>, JsonRejection>,
) -> impl IntoResponse {
    if let Some(resp) = read_only_block(&state) {
        return resp;
    }
    let Json(req) = match req {
        Ok(j) => j,
        Err(rej) => return rej.into_response(),
    };
    // Same bound as enqueue: an edit is another write of this text into the
    // session file, so it cannot be a way around the cap.
    if req.text.len() > MAX_QUEUED_TEXT_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "queued prompt text exceeds the {} KiB limit",
                MAX_QUEUED_TEXT_BYTES / 1024
            ),
        )
            .into_response();
    }
    match state
        .session_service
        .edit_queued_prompt(&id, prompt_id, req.text)
        .await
    {
        EditQueuedOutcome::Updated => StatusCode::NO_CONTENT.into_response(),
        EditQueuedOutcome::NotFound => {
            (StatusCode::NOT_FOUND, "queued prompt not found").into_response()
        }
        // Same rule as enqueue: a row with neither text nor attachments cannot
        // be delivered. The drain retires such a row rather than wedging on it
        // now, but silently discarding what the user typed is worse than a 400.
        EditQueuedOutcome::WouldEmpty => (StatusCode::BAD_REQUEST, "empty prompt").into_response(),
    }
}

/// `DELETE /api/sessions/{id}/queue/{promptId}`: remove one queued prompt.
pub async fn queue_remove(
    State(state): State<Arc<AppState>>,
    Path((id, prompt_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Some(resp) = read_only_block(&state) {
        return resp;
    }
    if state
        .session_service
        .remove_queued_prompt(&id, prompt_id)
        .await
    {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "queued prompt not found").into_response()
    }
}

/// `DELETE /api/sessions/{id}/queue`: drop every queued prompt.
pub async fn queue_clear(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Some(resp) = read_only_block(&state) {
        return resp;
    }
    state.session_service.clear_queued_prompts(&id).await;
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::event_store::AttachmentBlob;
    use crate::acp::state::PromptAttachmentKind;
    use crate::server::test_support::build_test_app_state;
    use crate::session::Instance;

    fn sample_blob(id: &str, bytes: &[u8]) -> AttachmentBlob {
        AttachmentBlob {
            id: id.to_string(),
            kind: PromptAttachmentKind::Image,
            mime_type: "image/png".to_string(),
            name: Some("pic.png".to_string()),
            data: bytes.to_vec(),
        }
    }

    #[tokio::test]
    async fn buffer_and_enqueue_stores_blobs_and_replaces_on_reenqueue() {
        let mut inst = Instance::new("q-test", "/tmp/aoe-queue-test");
        inst.id = "sess-q1".to_string();
        let state = build_test_app_state(vec![inst]);

        let entry = buffer_and_enqueue(
            &state,
            "sess-q1",
            "p-1",
            "hello".to_string(),
            vec![sample_blob("a1", b"png-bytes")],
            None,
            "2026-01-01T00:00:00Z".to_string(),
        )
        .await
        .expect("enqueue succeeds");
        assert_eq!(entry.attachments.len(), 1);
        assert_eq!(entry.attachments[0].size, 9);
        assert_eq!(state.acp_event_store.pending_attachment_bytes("sess-q1"), 9);

        // Re-enqueuing the same prompt id without attachments must drop the
        // prior pending blobs rather than leaking bytes against the cap.
        let entry2 = buffer_and_enqueue(
            &state,
            "sess-q1",
            "p-1",
            "hello without image".to_string(),
            Vec::new(),
            None,
            "2026-01-01T00:00:01Z".to_string(),
        )
        .await
        .expect("re-enqueue succeeds");
        assert!(entry2.attachments.is_empty());
        assert_eq!(state.acp_event_store.pending_attachment_bytes("sess-q1"), 0);
    }

    #[tokio::test]
    async fn buffer_and_enqueue_rolls_back_blobs_when_session_missing() {
        let state = build_test_app_state(Vec::new());

        let err = buffer_and_enqueue(
            &state,
            "missing-sess",
            "p-1",
            "hello".to_string(),
            vec![sample_blob("a1", b"some-bytes")],
            None,
            "2026-01-01T00:00:00Z".to_string(),
        )
        .await
        .expect_err("missing session returns 404");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
        assert_eq!(
            state
                .acp_event_store
                .pending_attachment_bytes("missing-sess"),
            0,
            "buffered blobs must be cleaned up on rollback"
        );
    }

    #[tokio::test]
    async fn buffer_and_enqueue_returns_500_and_cleans_up_when_blob_insert_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("acp_events.db");
        let store =
            Arc::new(crate::acp::event_store::EventStore::open(&db_path, 100).expect("open store"));
        // Force the second attachment insert to fail inside SQLite so we prove
        // partial writes are cleaned up and no dangling queue row is enqueued.
        {
            let conn = rusqlite::Connection::open(&db_path).expect("open sqlite");
            conn.execute_batch(
                "CREATE TRIGGER fail_second_blob \
                 BEFORE INSERT ON acp_pending_attachments \
                 WHEN NEW.attachment_id = 'a2' \
                 BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;",
            )
            .expect("create trigger");
        }

        let mut inst = Instance::new("q-fail-test", "/tmp/aoe-queue-fail-test");
        inst.id = "sess-q-fail".to_string();
        let mut raw_state = Arc::try_unwrap(build_test_app_state(vec![inst]))
            .ok()
            .expect("unique test AppState");
        raw_state.acp_event_store = Arc::clone(&store);
        let state = Arc::new(raw_state);

        let err = buffer_and_enqueue(
            &state,
            "sess-q-fail",
            "p-fail",
            "prompt with two images".to_string(),
            vec![
                sample_blob("a1", b"first-blob"),
                sample_blob("a2", b"second-blob"),
            ],
            None,
            "2026-01-01T00:00:00Z".to_string(),
        )
        .await
        .expect_err("failed blob insert must return 500");
        assert_eq!(err.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            store.pending_attachment_bytes("sess-q-fail"),
            0,
            "partially written first blob must be cleaned up"
        );
        assert!(
            state
                .session_service
                .queued_prompts_snapshot("sess-q-fail")
                .await
                .is_empty(),
            "queue must not contain a row with dangling attachment refs"
        );
    }
}
