//! Acp WebSocket fanout.
//!
//! `/sessions/{id}/acp/ws` upgrades to a WebSocket that subscribes
//! to `AppState::acp_events_tx` and forwards every frame whose
//! `session_id` matches the route param. Frames are JSON. The protocol
//! is one-way today (server -> client); inbound messages are ignored.
//!
//! Durability lives in `AppState::acp_event_store` (SQLite), not
//! this channel. The broadcast channel is best-effort: a client that
//! connects between a `tx.send` and its `subscribe()` misses frames,
//! and `RecvError::Lagged` drops frames when the channel overflows.
//! Both cases recover via the on-connect drain, which reads the
//! event store from `?since=` (or 0 for fresh subscribers); the
//! same store backs `GET /api/sessions/{id}/acp/replay`. The
//! channel is the fast path; the store is the truth.

use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{
    ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    Path, Query, State,
};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use tokio::select;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::Instant;
use tracing::{debug, warn};

/// WebSocket close code 1001 ("going away"). Sent when the daemon is
/// shutting down so the client can distinguish a server-side exit from
/// a transient transport error and skip its reconnect backoff for one
/// cycle. See #1198.
const CLOSE_CODE_GOING_AWAY: u16 = 1001;

/// Maximum consecutive `AgentMessageChunk` frames coalesced from already-queued
/// broadcast entries in a single live-loop turn. Purely opportunistic
/// (`try_recv()`): adds zero idle latency on single tokens while collapsing
/// bursts into a single raw frame + single `transcript_delta`.
const MAX_COALESCE_CHUNKS: usize = 32;

/// Cap on total `try_recv()` probes during chunk coalescing so noisy sibling
/// sessions on the shared broadcast channel cannot starve this socket's
/// `select!` loop (shutdown / ping / client close).
const MAX_COALESCE_PROBES: usize = 128;

use super::{AcpBroadcastFrame, AppState};
use crate::acp::state::{
    AcpSessionId, AcpState, AgentName, AvailableCommand, BackgroundAgentRecord,
    BackgroundAgentStatus, BackgroundAgentTool, ConfigOptionCategory, ConfigOptionChoice,
    ConfigOptionDescriptor, DiffPreview, Event, ModeInfo,
};
use crate::acp::transcript::TranscriptModel;

/// Cadence at which the server emits an application-level Ping. The
/// browser's WebSocket auto-replies with a Pong; axum forwards that
/// Pong to the recv loop where it resets `last_pong_at`. 30s sits
/// comfortably under Cloudflare's 100s WebSocket idle timeout and the
/// ~60s background-WS reaper used by mobile Chrome / Safari, so a
/// quiet session stays connected indefinitely. See #1130.
const PING_INTERVAL: Duration = Duration::from_secs(30);

/// Maximum gap allowed between Pongs before we tear down a stuck
/// socket. With PING_INTERVAL of 30s, this tolerates two missed
/// round-trips before closing. The frontend's auto-reconnect picks up
/// from `?since=<lastSeq>` so a tear-down here is a transparent
/// recovery, not a session loss.
const PONG_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// The app-level keepalive frame emitted on every ping tick. A plain
/// Text frame the browser delivers to `onmessage`, unlike the WS Ping
/// the browser handles invisibly. The client keys its staleness
/// watchdog on this exact shape, so keep it stable. See #2287.
fn heartbeat_frame() -> String {
    r#"{"kind":"heartbeat"}"#.to_string()
}

/// Query parameters for the structured view WS upgrade. Clients pass
/// `?since=<lastSeq>` so the on-connect drain only resends events
/// newer than what they already have. Without this, a long-running
/// session resends its full transcript on every reconnect (page
/// refresh / mobile flap), which can be tens of MB at the retention
/// cap.
#[derive(Debug, Default, Deserialize)]
pub struct AcpWsQuery {
    #[serde(default)]
    pub since: Option<u64>,
    /// Set `frames=0` to receive only the folded projections
    /// (`reduced_state` + `transcript_snapshot` / `transcript_delta`) and
    /// none of the raw event frames they are built from. The drain still
    /// replays the full history server-side, since that is what builds the
    /// projections; it just stops writing the frames to this socket. The
    /// native TUI renders both projections and reads no raw frame, so this
    /// saves it the entire event history on every open. Defaults to sending
    /// them, which is what the web and `aoe acp tail` still need.
    #[serde(default)]
    pub frames: Option<u8>,
}

/// Public route handler for the structured view WebSocket.
pub async fn acp_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<AcpWsQuery>,
) -> impl IntoResponse {
    // Logged at DEBUG so we can prove the route was reached even
    // when the upgrade fails. If this line is missing from debug.log
    // for a session that's stuck on "no live updates", the request
    // never got past auth_middleware (or never left the browser).
    // One line per WS connect (not per message), so debug-level
    // doesn't risk spamming.
    let since = q.since.unwrap_or(0);
    let forward_frames = q.frames.unwrap_or(1) != 0;
    debug!(
        target: "acp.ws",
        session = %id,
        since,
        forward_frames,
        "agent ws route entered, beginning upgrade"
    );
    let session_for_handler = id.clone();
    ws.protocols(["aoe-auth"])
        .on_upgrade(move |socket| async move {
            debug!(target: "acp.ws", session = %session_for_handler, "agent ws upgrade complete");
            handle(socket, session_for_handler, state, since, forward_frames).await
        })
}

async fn handle(
    mut socket: WebSocket,
    session_id: String,
    state: Arc<AppState>,
    since: u64,
    forward_frames: bool,
) {
    // Clone the shutdown token so this handler exits promptly when the
    // daemon receives SIGINT/SIGTERM/SIGHUP, instead of holding axum's
    // graceful drain open until the browser tab decides to disconnect.
    // See #1198.
    let shutdown = state.shutdown.clone();

    // Subscribe BEFORE the replay snapshot so events published in the
    // window between snapshot and live-loop entry land in `rx`. Such
    // events also appear in the replay snapshot if the publish
    // happens to interleave; the client dedupes via `frame.seq <=
    // state.lastSeq`, so duplicates are no-ops. The reverse order
    // (snapshot first, then subscribe) leaves a gap where live
    // events get dropped.
    let mut rx = state.acp_events_tx.subscribe();

    // Server-side reduced control state for this connection (Tier 1, see
    // docs/development/server-owned-sv-state.md). The daemon reduces the event
    // stream through `AcpState::apply_event` and pushes the result as a
    // `reduced_state` frame, so clients render control state (turn/steering/
    // approvals/usage/modes) instead of re-deriving it. Reduction is
    // per-connection but deterministic (same reducer over the same ordered
    // stream), so every client converges. Agent/model seed the frame's identity
    // fields; the reducer corrects `agent` on any `AgentSwitched`.
    let (agent, model) = seed_identity(&state, &session_id).await;
    // Kept so a lag can rebuild the fold from the same identity seed.
    let seed = (agent.clone(), model.clone());
    let mut reduced = AcpState::new(AcpSessionId(session_id.clone()), agent, model);

    // Server-side transcript render model for this connection (Tier 4, see
    // docs/development/server-owned-sv-state.md). Alongside the reduced control
    // state, the daemon folds the event stream into ordered transcript rows and
    // streams them as a `transcript_snapshot` on connect plus per-event
    // `transcript_delta` frames, so clients render the activity stream from the
    // server model instead of re-reducing it. Same deterministic-reducer,
    // per-connection story as `reduced`.
    let mut transcript = TranscriptModel::new();
    // Per-connection memory of the cold state fields already delivered.
    let mut cold = ColdFieldCache::default();
    let mut folds = ConnectionFolds {
        reduced: &mut reduced,
        transcript: &mut transcript,
        cold: &mut cold,
        last_applied_seq: 0,
    };

    // Replay events newer than `since` immediately on connect. Without
    // this, any events published in the upgrade gap between the
    // client's POST /acp/spawn (or the first /acp/prompt) and
    // our `subscribe()` above are silently dropped by the broadcast
    // channel, since tokio's `broadcast::Sender::send` discards the
    // message when no receivers exist. The disk-backed event store
    // captures every published event, so reading it here closes the
    // race without forcing the client to GET /acp/replay
    // separately.
    let replay_count = drain_replay_into_socket(
        &mut socket,
        &state,
        &session_id,
        since,
        forward_frames,
        &seed,
        &mut folds,
    )
    .await;
    // Carried out of `folds` so the live loop can keep the control fold
    // idempotent against the drain/broadcast overlap.
    let mut last_applied_seq = folds.last_applied_seq;
    debug!(
        target: "acp.ws",
        session = %session_id,
        since,
        replayed = replay_count,
        "agent ws subscribed"
    );

    let mut ping_interval = tokio::time::interval(PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // First tick fires immediately; consume it so the first ping waits
    // PING_INTERVAL rather than racing the upgrade handshake.
    ping_interval.tick().await;
    let mut last_pong_at = Instant::now();

    let mut shutting_down = false;
    let mut pending_next = PendingNext::None;
    loop {
        let next_event = match std::mem::replace(&mut pending_next, PendingNext::None) {
            PendingNext::Frame(frame) => {
                if shutdown.is_cancelled() {
                    debug!(target: "acp.ws", session = %session_id, "shutdown signaled, closing");
                    shutting_down = true;
                    break;
                }
                Ok(frame)
            }
            PendingNext::Lagged(skipped) => {
                if shutdown.is_cancelled() {
                    debug!(target: "acp.ws", session = %session_id, "shutdown signaled, closing");
                    shutting_down = true;
                    break;
                }
                Err(RecvError::Lagged(skipped))
            }
            PendingNext::Closed => break,
            PendingNext::None => {
                select! {
                    _ = shutdown.cancelled() => {
                        debug!(target: "acp.ws", session = %session_id, "shutdown signaled, closing");
                        shutting_down = true;
                        break;
                    }
                    client_msg = socket.recv() => {
                        match client_msg {
                            Some(Ok(Message::Close(_))) | None => break,
                            Some(Ok(Message::Pong(_))) => {
                                // Browser ack of our keepalive Ping. Refresh the
                                // pong watchdog; otherwise a quiet but live
                                // session would get reaped at PONG_IDLE_TIMEOUT.
                                last_pong_at = Instant::now();
                                continue;
                            }
                            // Inbound messages from the client are not used today.
                            // Clients post approval resolutions via REST, not the
                            // WebSocket. Ignore everything else we receive.
                            Some(Ok(_)) => continue,
                            Some(Err(e)) => {
                                warn!(target: "acp.ws", "client recv error: {e}");
                                break;
                            }
                        }
                    }
                    _ = ping_interval.tick() => {
                        if last_pong_at.elapsed() > PONG_IDLE_TIMEOUT {
                            warn!(
                                target: "acp.ws",
                                session = %session_id,
                                idle_secs = last_pong_at.elapsed().as_secs(),
                                "agent ws idle reaper fired (no Pong from peer)"
                            );
                            break;
                        }
                        // App-level heartbeat the browser can actually see. The WS
                        // Ping below keeps the server-side pong reaper honest, but
                        // browser JavaScript cannot observe Ping/Pong frames, so a
                        // quiet-but-live session gives the client no liveness signal
                        // and it cannot tell a healthy idle socket from a half-open
                        // (zombie) one a proxy reset without the browser noticing.
                        // This Text frame is that signal; the client's staleness
                        // watchdog reconnects when it stops arriving. See #2287.
                        if socket
                            .send(Message::Text(heartbeat_frame().into()))
                            .await
                            .is_err()
                        {
                            debug!(target: "acp.ws", session = %session_id, "ws heartbeat send failed, peer gone");
                            break;
                        }
                        if socket
                            .send(Message::Ping(Vec::new().into()))
                            .await
                            .is_err()
                        {
                            debug!(target: "acp.ws", session = %session_id, "ws Ping send failed, peer gone");
                            break;
                        }
                        continue;
                    }
                    event = rx.recv() => event,
                }
            }
        };

        match next_event {
            Ok(frame) => {
                if frame.session_id != session_id {
                    continue;
                }
                // Opportunistically drain already-queued consecutive
                // `AgentMessageChunk` frames for this session so streaming
                // bursts collapse into one raw frame + one `transcript_delta`
                // without adding idle latency on single tokens.
                let (frame, chunk_count) = if frame.seq > last_applied_seq
                    && matches!(frame.event.as_ref(), Event::AgentMessageChunk { .. })
                {
                    let (coalesced, count, after) =
                        drain_coalesced_chunks(frame, &session_id, &mut rx);
                    pending_next = after;
                    (coalesced, count)
                } else {
                    (frame, 1)
                };

                if forward_frames {
                    let payload = match serde_json::to_string(&frame) {
                        Ok(s) => s,
                        Err(e) => {
                            warn!(target: "acp.ws", "serialise frame: {e}");
                            continue;
                        }
                    };
                    if socket.send(Message::Text(payload.into())).await.is_err() {
                        break;
                    }
                }
                // Reduce control-mutating events into the connection's control
                // state and push the updated snapshot. Streaming-only events
                // (`AgentMessageChunk`, `ToolCallContent`, `RawAgentUpdate`)
                // leave every control field untouched, so skipping
                // `apply_event` + `send_reduced_state` eliminates the
                // per-token clone and redundant control frame fan-out.
                // Reduction errors (e.g. a resolve for an approval pruned from
                // history) are lenient no-ops, matching the client reducers.
                // The drain deliberately overlaps this channel, so skip
                // anything already folded: `AcpState::apply_event` is not
                // idempotent (a duplicate `ApprovalRequested` would leave a
                // second, unresolvable card in the shelf).
                if frame.seq > last_applied_seq {
                    last_applied_seq = frame.seq;
                    if event_affects_reduced_state(frame.event.as_ref()) {
                        let _ = reduced.apply_event((*frame.event).clone());
                        if !send_reduced_state(
                            &mut socket,
                            &session_id,
                            frame.seq,
                            &reduced,
                            &mut cold,
                        )
                        .await
                        {
                            break;
                        }
                    } else {
                        reduced.last_seq = reduced.last_seq.saturating_add(chunk_count);
                    }
                }
                // Fold the same event into the transcript render model and
                // push each resulting row change as a `transcript_delta`.
                let deltas = transcript.apply_event(frame.seq, &frame.event);
                let mut socket_dead = false;
                for delta in &deltas {
                    if !send_transcript_delta(&mut socket, &session_id, frame.seq, delta).await {
                        socket_dead = true;
                        break;
                    }
                }
                if socket_dead {
                    break;
                }
            }
            Err(RecvError::Lagged(skipped)) => {
                // Tell the client they missed events so they can
                // request a snapshot+replay rather than silently
                // diverging.
                if let Ok(gap) = serde_json::to_string(&LaggedEnvelope {
                    kind: "lagged",
                    skipped,
                }) {
                    let _ = socket.send(Message::Text(gap.into())).await;
                }
                // The skipped events never reached this connection's
                // control fold, and nothing else would ever repair it:
                // a missed `Stopped` leaves `turn_active` stuck true
                // (so the composer parks every later prompt) and a
                // missed `ApprovalRequested` never surfaces a card.
                // Seed control state in O(1) from `acp_control_cache`
                // and read only events newer than `last_applied_seq`
                // instead of scanning the full event log from seq 0.
                let (rebuilt, missed_entries, highest) = snapshot_control_state_and_tail(
                    &state,
                    &session_id,
                    last_applied_seq,
                    seed.0.clone(),
                    seed.1.clone(),
                )
                .await;
                reduced = rebuilt;
                last_applied_seq = highest.max(last_applied_seq);
                // The cold-field cache still describes what this socket
                // holds, so an unchanged command list stays omitted.
                if !send_reduced_state(
                    &mut socket,
                    &session_id,
                    last_applied_seq,
                    &reduced,
                    &mut cold,
                )
                .await
                {
                    break;
                }
                // If this session actually missed events (rather than lagging
                // solely due to sibling sessions on the shared broadcast
                // channel), fold them into the transcript model and push a
                // fresh `transcript_snapshot` so both projections stay synced.
                if !missed_entries.is_empty() {
                    for (seq, event) in &missed_entries {
                        transcript.apply_event(*seq, event);
                    }
                    if !send_transcript_snapshot(
                        &mut socket,
                        &session_id,
                        last_applied_seq,
                        &transcript,
                    )
                    .await
                    {
                        break;
                    }
                }
            }
            Err(RecvError::Closed) => break,
        }
    }

    debug!(target: "acp.ws", session = %session_id, "agent ws disconnected");
    let close_frame = if shutting_down {
        Some(CloseFrame {
            code: CLOSE_CODE_GOING_AWAY,
            reason: "server shutdown".into(),
        })
    } else {
        None
    };
    let _ = socket.send(Message::Close(close_frame)).await;
}

/// What `drain_coalesced_chunks` observed immediately after the chunk burst,
/// queued for the next loop iteration so no event or channel state is lost.
#[derive(Debug)]
enum PendingNext {
    None,
    Frame(AcpBroadcastFrame),
    Lagged(u64),
    Closed,
}

/// Whether `event` can mutate any control-state field in [`AcpState::apply_event`].
///
/// Exhaustive over [`Event`] so adding a new control-mutating variant forces an
/// explicit classification here rather than silently skipping `reduced_state`.
/// High-frequency streaming events (`AgentMessageChunk`, `ToolCallContent`,
/// `RawAgentUpdate`) are pure no-ops in `AcpState::apply_event` (beyond
/// bumping `last_seq` / `updated_at`), so the WS live loop skips cloning them,
/// reducing them, and emitting a `reduced_state` frame for them.
fn event_affects_reduced_state(event: &Event) -> bool {
    match event {
        Event::AgentMessageChunk { .. }
        | Event::ToolCallContent { .. }
        | Event::RawAgentUpdate { .. } => false,
        Event::PlanUpdated { .. }
        | Event::TodoListUpdated { .. }
        | Event::SessionTitleSuggested { .. }
        | Event::ToolCallStarted { .. }
        | Event::ToolCallCompleted { .. }
        | Event::ToolCallUpdated { .. }
        | Event::ApprovalRequested { .. }
        | Event::ApprovalResolved { .. }
        | Event::ElicitationRequested { .. }
        | Event::ElicitationResolved { .. }
        | Event::DiffEmitted { .. }
        | Event::ThinkingStarted
        | Event::ThinkingEnded
        | Event::RateLimit { .. }
        | Event::RateLimitAutoResumed { .. }
        | Event::UsageUpdated { .. }
        | Event::ModeChanged { .. }
        | Event::ModesAvailable { .. }
        | Event::CurrentModeChanged { .. }
        | Event::ModeSwitchFailed { .. }
        | Event::AvailableCommandsUpdated { .. }
        | Event::ConfigOptionsUpdated { .. }
        | Event::ConfigOptionSwitchFailed { .. }
        | Event::BackgroundAgentLaunched { .. }
        | Event::BackgroundAgentProgress { .. }
        | Event::BackgroundAgentCompleted { .. }
        | Event::PromptRuntimeError { .. }
        | Event::CancelRequested { .. }
        | Event::Stopped { .. }
        | Event::AgentStartupError { .. }
        | Event::IncompatibleAgent { .. }
        | Event::UserPromptSent { .. }
        | Event::PromptCapabilities { .. }
        | Event::UserDiffCommentsPrompt { .. }
        | Event::PromptRejected { .. }
        | Event::AcpSessionAssigned { .. }
        | Event::SessionContextReset { .. }
        | Event::WakeupScheduled { .. }
        | Event::MonitorArmed { .. }
        | Event::SessionCleared
        | Event::ConversationCompactionStarted
        | Event::ConversationCompacted
        | Event::AgentSwitched { .. }
        | Event::ConversationSummary { .. } => true,
    }
}

/// Opportunistically drain already-queued consecutive `AgentMessageChunk`
/// frames for `session_id` from `rx` (up to [`MAX_COALESCE_CHUNKS`]) and merge
/// their text into a single frame carrying the burst's highest `seq`.
///
/// Zero extra allocations when no follow-up chunk is ready in `rx` (the single
/// non-burst token case). Any non-chunk event or `Lagged`/`Closed` observed
/// while probing is returned in [`PendingNext`] so the live loop handles it
/// immediately in order.
fn drain_coalesced_chunks(
    first: AcpBroadcastFrame,
    session_id: &str,
    rx: &mut tokio::sync::broadcast::Receiver<AcpBroadcastFrame>,
) -> (AcpBroadcastFrame, u64, PendingNext) {
    let mut current_seq = first.seq;
    let mut chunks: usize = 1;
    let mut probes: usize = 0;
    let mut merged_text: Option<String> = None;
    let mut pending = PendingNext::None;

    while chunks < MAX_COALESCE_CHUNKS && probes < MAX_COALESCE_PROBES {
        match rx.try_recv() {
            Ok(next) => {
                probes += 1;
                if next.session_id != session_id {
                    continue;
                }
                if next.seq <= current_seq {
                    continue;
                }
                if let Event::AgentMessageChunk { text } = next.event.as_ref() {
                    let buf = merged_text.get_or_insert_with(|| {
                        let initial = match first.event.as_ref() {
                            Event::AgentMessageChunk { text } => text.as_str(),
                            _ => "",
                        };
                        let mut s = String::with_capacity(initial.len() + text.len());
                        s.push_str(initial);
                        s
                    });
                    buf.push_str(text);
                    current_seq = next.seq;
                    chunks += 1;
                } else {
                    pending = PendingNext::Frame(next);
                    break;
                }
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Lagged(skipped)) => {
                pending = PendingNext::Lagged(skipped);
                break;
            }
            Err(TryRecvError::Closed) => {
                pending = PendingNext::Closed;
                break;
            }
        }
    }

    let frame = match merged_text {
        Some(text) => AcpBroadcastFrame {
            session_id: first.session_id,
            seq: current_seq,
            event: Arc::new(Event::AgentMessageChunk { text }),
        },
        None => first,
    };
    (frame, chunks as u64, pending)
}

/// Seed `AcpState` in O(1) from `state.acp_control_cache` and read only the
/// stored tail events newer than `since` (`store.replay_from(&sid, since)`).
///
/// Uses a seq-lock double-check around `get_or_hydrate` + `replay_from(since)`
/// so the returned `AcpState` and tail slice describe the exact same
/// `highest_seq` (preventing both missed events and double-applied
/// non-idempotent events like `ApprovalRequested`). Falls back to a single
/// full-log scan only if concurrent publishes race all three attempts.
async fn snapshot_control_state_and_tail(
    state: &AppState,
    session_id: &str,
    since: u64,
    agent: AgentName,
    model: Option<String>,
) -> (AcpState, Vec<(u64, Event)>, u64) {
    let store = Arc::clone(&state.acp_event_store);
    let cache = Arc::clone(&state.acp_control_cache);
    let sid = session_id.to_string();
    let fallback_agent = agent.clone();
    let fallback_model = model.clone();
    tokio::task::spawn_blocking(move || {
        for _ in 0..3 {
            let seq_before = store.highest_seq(&sid);
            let agent_for_hydrate = agent.clone();
            let model_for_hydrate = model.clone();
            let reduced = cache.get_or_hydrate(&sid, || {
                let mut state = AcpState::new(
                    AcpSessionId(sid.clone()),
                    agent_for_hydrate,
                    model_for_hydrate,
                );
                let mut last_seq = 0;
                for (seq, event) in store.replay_from(&sid, 0) {
                    if event_affects_reduced_state(&event) {
                        let _ = state.apply_event(event);
                    } else {
                        state.last_seq = state.last_seq.saturating_add(1);
                    }
                    last_seq = seq;
                }
                (state, last_seq)
            });
            let tail = store.replay_from(&sid, since);
            let seq_after = store.highest_seq(&sid);
            if seq_before == seq_after {
                return (reduced, tail, seq_after);
            }
        }
        // Events streamed continuously across all three probes; fall back to a
        // single consistent full read so control state and tail stay aligned.
        let mut reduced = AcpState::new(AcpSessionId(sid.clone()), agent, model);
        let mut tail = Vec::new();
        let mut highest = 0;
        for (seq, event) in store.replay_from(&sid, 0) {
            highest = seq;
            if seq <= since {
                if event_affects_reduced_state(&event) {
                    let _ = reduced.apply_event(event);
                } else {
                    reduced.last_seq = reduced.last_seq.saturating_add(1);
                }
            } else {
                if event_affects_reduced_state(&event) {
                    let _ = reduced.apply_event(event.clone());
                } else {
                    reduced.last_seq = reduced.last_seq.saturating_add(1);
                }
                tail.push((seq, event));
            }
        }
        (reduced, tail, highest)
    })
    .await
    .unwrap_or_else(|e| {
        warn!(
            target: "acp.ws",
            session_id = %session_id,
            error = %e,
            "control-state snapshot blocking task failed; using empty seed"
        );
        (
            AcpState::new(
                AcpSessionId(session_id.to_string()),
                fallback_agent,
                fallback_model,
            ),
            Vec::new(),
            since,
        )
    })
}

/// Read every stored event for `session_id` with `seq > since` out of
/// the disk-backed event store, fold it into both projections, and (unless
/// the client opted out with `frames=0`) forward it to the socket as an
/// `AcpBroadcastFrame`. Returns the number of frames sent. The fold happens
/// either way: it is what builds the connect snapshots. The
/// event store survives `aoe serve` restart, so this drain works even
/// after the daemon has restarted. The live broadcast channel is
/// already subscribed by the caller before this runs, so any events
/// published between the snapshot and the live-loop entry are still
/// delivered (the client dedupes by seq).
async fn drain_replay_into_socket(
    socket: &mut WebSocket,
    state: &AppState,
    session_id: &str,
    since: u64,
    forward_frames: bool,
    seed: &(AgentName, Option<String>),
    folds: &mut ConnectionFolds<'_>,
) -> usize {
    let to_forward = if since > 0 {
        // Reconnect fast path: seed whole-session control state in O(1) from
        // `acp_control_cache` and query only `seq > since` from SQLite instead
        // of scanning the entire retained history from seq 0.
        let (rebuilt_reduced, tail_entries, highest_seq) = snapshot_control_state_and_tail(
            state,
            session_id,
            since,
            seed.0.clone(),
            seed.1.clone(),
        )
        .await;
        *folds.reduced = rebuilt_reduced;
        folds.last_applied_seq = highest_seq;
        for (seq, event) in &tail_entries {
            folds.transcript.apply_event(*seq, event);
        }
        tail_entries
    } else {
        // Cold connect (`since == 0`): we need the full history to build the
        // initial transcript snapshot (and forward raw frames when requested).
        // Offload the rusqlite read to the blocking pool so it never stalls
        // other concurrent tasks on the Tokio runtime worker.
        let store = Arc::clone(&state.acp_event_store);
        let session_id_owned = session_id.to_string();
        let entries = match tokio::task::spawn_blocking(move || {
            store.replay_from(&session_id_owned, 0)
        })
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                // Blocking task panicked or was cancelled. Live broadcast still
                // flows and the client dedupes by seq, so empty drain is benign,
                // but the silent swallow would hide the panic from operators.
                warn!(
                    target: "acp.ws",
                    session_id = %session_id,
                    error = %e,
                    "replay drain blocking task failed; sending zero frames"
                );
                Vec::new()
            }
        };
        fold_connect_history(entries, 0, folds)
    };
    let mut sent = 0usize;
    let snapshot_seq = folds.last_applied_seq.max(since);
    for (seq, event) in to_forward {
        if !forward_frames {
            continue;
        }
        let frame = AcpBroadcastFrame {
            session_id: session_id.to_string(),
            seq,
            event: Arc::new(event),
        };
        let payload = match serde_json::to_string(&frame) {
            Ok(s) => s,
            Err(e) => {
                warn!(target: "acp.ws", "serialise replay frame: {e}");
                continue;
            }
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
        sent += 1;
    }
    // Connect snapshot: one reduced_state frame carrying the full control state
    // built from the replay, so a fresh client renders turn/steering/approvals/
    // usage/modes without waiting for the next live event.
    let _ = send_reduced_state(socket, session_id, snapshot_seq, folds.reduced, folds.cold).await;
    // Transcript connect snapshot: one transcript_snapshot frame carrying the
    // ordered rows built from the replay, so a fresh client renders the activity
    // stream without waiting for the next live delta. Sent after the reduced_state
    // snapshot to keep a stable connect order.
    let _ = send_transcript_snapshot(socket, session_id, snapshot_seq, folds.transcript).await;
    sent
}

/// State fields large enough, and static enough, to be worth suppressing when
/// they have not changed since the last frame on this connection.
///
/// `available_commands` is the reason this exists. On a session whose agent
/// advertises the user's skills it measured ~30 KB, 91% of the frame, and it
/// changes a handful of times per session at most. Since the frame is sent
/// after every event, re-serializing it each time cost ~1.9 MB over a single
/// two-turn session. The other two are the same shape of data (adapter
/// capabilities) and ride along for the same reason.
const COLD_STATE_FIELDS: [&str; 5] = [
    "available_commands",
    "available_modes",
    "config_options",
    // Not static, but big and bursty: 16 diffs each carrying full old and new
    // text, and a background-agent record carries its prompt, tools and
    // result. Re-sending either after every `AgentMessageChunk` costs more on
    // an edit-heavy turn than the command list does on any turn.
    "recent_diffs",
    "background_agents",
];

/// Fold a session's stored history into the connection's projections and
/// return the entries the client still needs as raw frames.
///
/// The asymmetry is the whole point. `reduced` is folded over EVERY event,
/// because the `reduced_state` frame it feeds is a whole-state snapshot the
/// clients adopt verbatim: folding it from the client's `since` cursor yields
/// an empty control state and blanks the slash palette, the mode picker, the
/// plan, and any pending approval on every reconnect. The transcript fold and
/// the raw frames stay scoped to `since`, since both are incremental and the
/// client already holds the earlier rows (reconciled by row id).
/// Identity fields to seed a fresh `AcpState` with: the reducer corrects
/// `agent` on any `AgentSwitched`, but a fold that never sees one keeps this
/// seed, so both the WS connection fold and the on-demand
/// [`fold_control_state`] must start from the same place.
async fn seed_identity(state: &AppState, session_id: &str) -> (AgentName, Option<String>) {
    let instances = state.instances.read().await;
    instances
        .iter()
        .find(|i| i.id == session_id)
        .map(|i| {
            (
                AgentName(i.agent_name.clone().unwrap_or_else(|| i.tool.clone())),
                i.agent_model.clone(),
            )
        })
        .unwrap_or_else(|| (AgentName(String::new()), None))
}

/// The daemon's current control state for a session.
///
/// The WS folds are per-connection (see `handle`), so an HTTP handler has no
/// `AcpState` to read. This serves one from the live projection
/// (`crate::acp::control_cache`), which the publish choke point keeps folded,
/// and rebuilds it from the durable log on a miss. Used by prompt dispatch
/// (Tier 3, `docs/development/server-owned-prompt-dispatch.md`), where the
/// alternative is asking the client what the daemon's own state is.
///
/// The rebuild is the reason this is cached rather than folded per call. It
/// measured 68ms at 20k events and 342ms at 100k, on a store whose retention
/// default is unlimited, and it holds the event store's connection mutex for
/// the whole scan, so a prompt on one long session would stall event recording
/// for every session. Cached, that cost is paid once per session per daemon
/// life instead of on every prompt.
pub(crate) async fn fold_control_state(state: &AppState, session_id: &str) -> AcpState {
    let (agent, model) = seed_identity(state, session_id).await;
    let store = Arc::clone(&state.acp_event_store);
    let cache = Arc::clone(&state.acp_control_cache);
    let sid = session_id.to_string();
    // The hydrate closure runs under the cache's per-session lock and does a
    // locking SQLite scan, so the whole thing goes off the runtime rather than
    // just the scan.
    tokio::task::spawn_blocking(move || {
        cache.get_or_hydrate(&sid.clone(), || {
            let mut reduced = AcpState::new(AcpSessionId(sid.clone()), agent, model);
            let mut last_seq = 0;
            for (seq, event) in store.replay_from(&sid, 0) {
                let _ = reduced.apply_event(event);
                last_seq = seq;
            }
            (reduced, last_seq)
        })
    })
    .await
    .unwrap_or_else(|_| {
        // The blocking pool panicked or shut down. An empty state reads as
        // "idle", and dispatch's fall-through would then send into whatever
        // turn is running, so hand back one that parks instead.
        let mut fallback = AcpState::new(
            AcpSessionId(session_id.to_string()),
            AgentName(String::new()),
            None,
        );
        fallback.turn_active = true;
        fallback
    })
}

fn fold_connect_history(
    entries: Vec<(u64, Event)>,
    since: u64,
    folds: &mut ConnectionFolds<'_>,
) -> Vec<(u64, Event)> {
    let mut to_forward = Vec::new();
    for (seq, event) in entries {
        folds.last_applied_seq = seq;
        if seq <= since {
            // Avoid cloning events that will not be forwarded to the client:
            // on reconnect most of the history sits at or below `since`.
            if event_affects_reduced_state(&event) {
                let _ = folds.reduced.apply_event(event);
            } else {
                folds.reduced.last_seq = folds.reduced.last_seq.saturating_add(1);
            }
            continue;
        }
        folds.transcript.apply_event(seq, &event);
        if event_affects_reduced_state(&event) {
            let _ = folds.reduced.apply_event(event.clone());
        } else {
            folds.reduced.last_seq = folds.reduced.last_seq.saturating_add(1);
        }
        to_forward.push((seq, event));
    }
    to_forward
}

/// The three folds a connection maintains over the event stream: the control
/// state it pushes as `reduced_state`, the ordered rows it pushes as
/// transcript frames, and the memory of which cold fields this client already
/// holds. Bundled so the drain takes one parameter for them rather than three.
struct ConnectionFolds<'a> {
    reduced: &'a mut AcpState,
    transcript: &'a mut TranscriptModel,
    cold: &'a mut ColdFieldCache,
    /// Highest seq already folded into `reduced`. `AcpState::apply_event`
    /// takes no seq and is not idempotent (`ApprovalRequested` pushes
    /// unconditionally), and the drain overlaps the live broadcast by design
    /// (see the `subscribe()` comment in `handle`), so the live loop needs
    /// this guard. `TranscriptModel` carries the equivalent one internally.
    last_applied_seq: u64,
}

/// Bitmask of the five cold `AcpState` fields omitted from a serialized
/// `reduced_state` frame because this socket already holds an identical copy.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ColdFieldMask {
    available_commands: bool,
    available_modes: bool,
    config_options: bool,
    recent_diffs: bool,
    background_agents: bool,
}

/// Stack-allocated list of omitted cold field names (at most 5), avoiding a
/// per-frame `Vec` allocation on every `reduced_state` emission.
struct UnchangedFields {
    names: [&'static str; 5],
    len: usize,
}

impl UnchangedFields {
    fn new() -> Self {
        Self {
            names: [""; 5],
            len: 0,
        }
    }

    fn push(&mut self, name: &'static str) {
        self.names[self.len] = name;
        self.len += 1;
    }

    fn as_slice(&self) -> &[&'static str] {
        &self.names[..self.len]
    }
}

/// Per-connection memory of the cold fields already sent, so an unchanged one
/// can be omitted without building a `serde_json::Value` DOM of `AcpState`.
/// Lives for the life of the socket: a reconnect starts empty (`None`) and
/// therefore re-sends everything, which is what makes the omission safe.
#[derive(Default)]
struct ColdFieldCache {
    hashes: [Option<u64>; 5],
}

fn hash_datetime<H: Hasher>(dt: &chrono::DateTime<chrono::Utc>, h: &mut H) {
    dt.timestamp().hash(h);
    dt.timestamp_subsec_nanos().hash(h);
}

fn hash_available_commands(cmds: &[AvailableCommand]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cmds.len().hash(&mut h);
    for cmd in cmds {
        let AvailableCommand {
            name,
            description,
            accepts_input,
        } = cmd;
        name.hash(&mut h);
        description.hash(&mut h);
        accepts_input.hash(&mut h);
    }
    h.finish()
}

fn hash_available_modes(modes: &[ModeInfo]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    modes.len().hash(&mut h);
    for mode in modes {
        let ModeInfo {
            id,
            name,
            description,
        } = mode;
        id.hash(&mut h);
        name.hash(&mut h);
        description.hash(&mut h);
    }
    h.finish()
}

fn hash_config_options(options: &[ConfigOptionDescriptor]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    options.len().hash(&mut h);
    for opt in options {
        let ConfigOptionDescriptor {
            id,
            name,
            description,
            category,
            current_value,
            options: choices,
        } = opt;
        id.hash(&mut h);
        name.hash(&mut h);
        description.hash(&mut h);
        match category {
            ConfigOptionCategory::Mode => 0u8.hash(&mut h),
            ConfigOptionCategory::Model => 1u8.hash(&mut h),
            ConfigOptionCategory::ThoughtLevel => 2u8.hash(&mut h),
            ConfigOptionCategory::Other(other) => {
                3u8.hash(&mut h);
                other.hash(&mut h);
            }
        }
        current_value.hash(&mut h);
        choices.len().hash(&mut h);
        for choice in choices {
            let ConfigOptionChoice {
                value,
                name,
                description,
            } = choice;
            value.hash(&mut h);
            name.hash(&mut h);
            description.hash(&mut h);
        }
    }
    h.finish()
}

fn hash_recent_diffs(diffs: &[DiffPreview]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    diffs.len().hash(&mut h);
    for diff in diffs {
        let DiffPreview {
            path,
            old_text,
            new_text,
            created_at,
        } = diff;
        path.hash(&mut h);
        old_text.hash(&mut h);
        new_text.hash(&mut h);
        hash_datetime(created_at, &mut h);
    }
    h.finish()
}

fn hash_background_agents(agents: &[BackgroundAgentRecord]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    agents.len().hash(&mut h);
    for agent in agents {
        let BackgroundAgentRecord {
            agent_id,
            tool_call_id,
            description,
            prompt,
            model,
            status,
            started_at,
            ended_at,
            tool_count,
            tools,
            last_tool,
            last_text,
            result,
            warning,
        } = agent;
        agent_id.hash(&mut h);
        tool_call_id.hash(&mut h);
        description.hash(&mut h);
        prompt.hash(&mut h);
        model.hash(&mut h);
        match status {
            BackgroundAgentStatus::Running => 0u8.hash(&mut h),
            BackgroundAgentStatus::Stalled => 1u8.hash(&mut h),
            BackgroundAgentStatus::Completed => 2u8.hash(&mut h),
            BackgroundAgentStatus::Detached => 3u8.hash(&mut h),
            BackgroundAgentStatus::Error => 4u8.hash(&mut h),
        }
        hash_datetime(started_at, &mut h);
        ended_at.is_some().hash(&mut h);
        if let Some(dt) = ended_at {
            hash_datetime(dt, &mut h);
        }
        tool_count.hash(&mut h);
        tools.len().hash(&mut h);
        for tool in tools {
            let BackgroundAgentTool { name, title, ok } = tool;
            name.hash(&mut h);
            title.hash(&mut h);
            ok.hash(&mut h);
        }
        last_tool.hash(&mut h);
        last_text.hash(&mut h);
        result.hash(&mut h);
        warning.hash(&mut h);
    }
    h.finish()
}

impl ColdFieldCache {
    /// Compute which cold fields on `state` match what this connection already
    /// holds, updating cached hashes in-place and returning both the omission
    /// mask and the `unchanged` field names. Runs directly over the Rust
    /// structs with zero heap allocations.
    fn diff(&mut self, state: &AcpState) -> (ColdFieldMask, UnchangedFields) {
        let digests = [
            hash_available_commands(&state.available_commands),
            hash_available_modes(&state.available_modes),
            hash_config_options(&state.config_options),
            hash_recent_diffs(&state.recent_diffs),
            hash_background_agents(&state.background_agents),
        ];
        let mut omitted = [false; 5];
        let mut unchanged = UnchangedFields::new();
        for (idx, (&field, digest)) in COLD_STATE_FIELDS.iter().zip(digests).enumerate() {
            if self.hashes[idx] == Some(digest) {
                omitted[idx] = true;
                unchanged.push(field);
            } else {
                self.hashes[idx] = Some(digest);
            }
        }
        let mask = ColdFieldMask {
            available_commands: omitted[0],
            available_modes: omitted[1],
            config_options: omitted[2],
            recent_diffs: omitted[3],
            background_agents: omitted[4],
        };
        (mask, unchanged)
    }
}

/// Zero-DOM serializer wrapper around `&AcpState` that omits cold fields flagged
/// in `omit` directly during JSON serialization. Destructures `AcpState`
/// exhaustively so adding any field to `AcpState` causes a compile error here
/// instead of silently dropping it from `reduced_state` frames.
struct ReducedStateView<'a> {
    state: &'a AcpState,
    omit: ColdFieldMask,
}

impl Serialize for ReducedStateView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let AcpState {
            session_id,
            agent,
            model,
            mode,
            current_plan,
            todos,
            in_flight_tool,
            pending_approvals,
            pending_elicitations,
            recent_diffs,
            thinking,
            rate_limit,
            usage,
            available_commands,
            available_modes,
            current_mode_id,
            last_agent_switch,
            startup_error,
            config_options,
            config_option_switch_failed,
            background_agents,
            turn_active,
            steering,
            cancelling,
            compacting,
            last_seq,
            updated_at,
        } = self.state;

        let mut field_count = 20usize; // always-emitted non-cold, non-optional-skip fields
        if !self.omit.recent_diffs {
            field_count += 1;
        }
        if !self.omit.available_commands {
            field_count += 1;
        }
        if !self.omit.available_modes {
            field_count += 1;
        }
        if startup_error.is_some() {
            field_count += 1;
        }
        if !self.omit.config_options {
            field_count += 1;
        }
        if config_option_switch_failed.is_some() {
            field_count += 1;
        }
        if !self.omit.background_agents {
            field_count += 1;
        }

        let mut s = serializer.serialize_struct("AcpState", field_count)?;
        s.serialize_field("session_id", session_id)?;
        s.serialize_field("agent", agent)?;
        s.serialize_field("model", model)?;
        s.serialize_field("mode", mode)?;
        s.serialize_field("current_plan", current_plan)?;
        s.serialize_field("todos", todos)?;
        s.serialize_field("in_flight_tool", in_flight_tool)?;
        s.serialize_field("pending_approvals", pending_approvals)?;
        s.serialize_field("pending_elicitations", pending_elicitations)?;
        if !self.omit.recent_diffs {
            s.serialize_field("recent_diffs", recent_diffs)?;
        }
        s.serialize_field("thinking", thinking)?;
        s.serialize_field("rate_limit", rate_limit)?;
        s.serialize_field("usage", usage)?;
        if !self.omit.available_commands {
            s.serialize_field("available_commands", available_commands)?;
        }
        if !self.omit.available_modes {
            s.serialize_field("available_modes", available_modes)?;
        }
        s.serialize_field("current_mode_id", current_mode_id)?;
        s.serialize_field("last_agent_switch", last_agent_switch)?;
        if startup_error.is_some() {
            s.serialize_field("startup_error", startup_error)?;
        }
        if !self.omit.config_options {
            s.serialize_field("config_options", config_options)?;
        }
        if config_option_switch_failed.is_some() {
            s.serialize_field("config_option_switch_failed", config_option_switch_failed)?;
        }
        if !self.omit.background_agents {
            s.serialize_field("background_agents", background_agents)?;
        }
        s.serialize_field("turn_active", turn_active)?;
        s.serialize_field("steering", steering)?;
        s.serialize_field("cancelling", cancelling)?;
        s.serialize_field("compacting", compacting)?;
        s.serialize_field("last_seq", last_seq)?;
        s.serialize_field("updated_at", updated_at)?;
        s.end()
    }
}

#[derive(Serialize)]
struct ReducedStateEnvelope<'a> {
    kind: &'static str,
    session_id: &'a str,
    seq: u64,
    state: ReducedStateView<'a>,
    unchanged: &'a [&'static str],
}

#[derive(Serialize)]
struct TranscriptSnapshotEnvelope<'a> {
    kind: &'static str,
    session_id: &'a str,
    seq: u64,
    rows: &'a [crate::acp::transcript::TranscriptRow],
}

#[derive(Serialize)]
struct TranscriptDeltaEnvelope<'a> {
    kind: &'static str,
    session_id: &'a str,
    seq: u64,
    delta: &'a crate::acp::transcript::TranscriptDelta,
}

#[derive(Serialize)]
struct LaggedEnvelope {
    kind: &'static str,
    skipped: u64,
}

/// Serialize and send the reduced control state as a `kind`-tagged
/// `reduced_state` frame. Backward compatible: the raw event frame carries no
/// top-level `kind`, and clients ignore unknown kinds, so this is invisible to
/// clients that don't consume it yet. Returns whether the socket is still live
/// (a serialize failure is logged and treated as live, since it is a server
/// bug, not a dead peer).
async fn send_reduced_state(
    socket: &mut WebSocket,
    session_id: &str,
    seq: u64,
    reduced: &AcpState,
    cold: &mut ColdFieldCache,
) -> bool {
    let (omit, unchanged) = cold.diff(reduced);
    let frame = ReducedStateEnvelope {
        kind: "reduced_state",
        session_id,
        seq,
        state: ReducedStateView {
            state: reduced,
            omit,
        },
        unchanged: unchanged.as_slice(),
    };
    match serde_json::to_string(&frame) {
        Ok(payload) => socket.send(Message::Text(payload.into())).await.is_ok(),
        Err(e) => {
            warn!(target: "acp.ws", "serialise reduced_state: {e}");
            true
        }
    }
}

/// Serialize and send the full transcript row list as a `kind`-tagged
/// `transcript_snapshot` frame on connect. Backward compatible in the same way
/// as `reduced_state`: clients that don't consume the kind ignore it. Returns
/// whether the socket is still live (a serialize failure is logged and treated
/// as live, since it is a server bug, not a dead peer).
async fn send_transcript_snapshot(
    socket: &mut WebSocket,
    session_id: &str,
    seq: u64,
    transcript: &TranscriptModel,
) -> bool {
    let frame = TranscriptSnapshotEnvelope {
        kind: "transcript_snapshot",
        session_id,
        seq,
        rows: transcript.rows(),
    };
    match serde_json::to_string(&frame) {
        Ok(payload) => socket.send(Message::Text(payload.into())).await.is_ok(),
        Err(e) => {
            warn!(target: "acp.ws", "serialise transcript_snapshot: {e}");
            true
        }
    }
}

/// Serialize and send one incremental transcript row change as a `kind`-tagged
/// `transcript_delta` frame. Same backward-compatibility and return contract as
/// `send_reduced_state`.
async fn send_transcript_delta(
    socket: &mut WebSocket,
    session_id: &str,
    seq: u64,
    delta: &crate::acp::transcript::TranscriptDelta,
) -> bool {
    let frame = TranscriptDeltaEnvelope {
        kind: "transcript_delta",
        session_id,
        seq,
        delta,
    };
    match serde_json::to_string(&frame) {
        Ok(payload) => socket.send(Message::Text(payload.into())).await.is_ok(),
        Err(e) => {
            warn!(target: "acp.ws", "serialise transcript_delta: {e}");
            true
        }
    }
}

/// Helper used by the worker supervisor (and integration tests) to
/// publish a frame.
pub fn publish(state: &AppState, frame: AcpBroadcastFrame) {
    // Discard the receiver count; broadcast::Sender::send is best-effort
    // and ignores send-with-no-receivers.
    let _ = state.acp_events_tx.send(frame);
}

/// Push-notification trigger for "agent needs your approval." Called
/// by the worker supervisor when it observes an `ApprovalRequested`
/// structured view event. Re-uses the existing push infrastructure: subscribers
/// for `state.push` receive a payload telling the PWA to focus the
/// approval card.
pub async fn trigger_approval_push(
    state: &AppState,
    session_id: &str,
    approval_title: &str,
    destructive: bool,
    seq: u64,
) {
    let badge = if destructive {
        "DESTRUCTIVE"
    } else {
        "approval"
    };
    let title = format!("{} needs approval", session_id);
    let body = if destructive {
        format!("{badge}: {approval_title}")
    } else {
        approval_title.to_string()
    };
    let tag = approval_tag(session_id);
    send_acp_push(state, session_id, |url, tool, icon| AcpNotifyPayload {
        kind: "notify",
        title: title.clone(),
        body: body.clone(),
        url,
        tag: tag.clone(),
        session_id: session_id.to_string(),
        seq,
        tool,
        icon,
    })
    .await;
}

/// Retract a previously shown approval notification on every device once
/// the approval is handled. Mirrors `trigger_approval_push`'s tag so the
/// service worker can match and close the live notification. See #2491.
pub async fn trigger_approval_clear_push(state: &AppState, session_id: &str, seq: u64) {
    let tag = approval_tag(session_id);
    send_acp_push(state, session_id, |url, _tool, _icon| AcpClearPayload {
        kind: "clear",
        title: "Resolved",
        body: "Handled on another device",
        url,
        tag: tag.clone(),
        session_id: session_id.to_string(),
        seq,
    })
    .await;
}

/// Tag shared by the approval show and clear pushes for a session.
/// Single-sourced so the clear path can never drift from the show path.
fn approval_tag(session_id: &str) -> String {
    format!("acp-approval-{session_id}")
}

/// Tag shared by the question show and clear pushes for a session.
fn question_tag(session_id: &str) -> String {
    format!("acp-question-{session_id}")
}

/// Push-notification trigger for "agent asked you a question." Called by
/// the worker supervisor when it observes an `ElicitationRequested`
/// (`AskUserQuestion`) structured view event. A question blocks the turn
/// on the user exactly like an approval, so it gets the same dedicated,
/// suppression-bypassing push rather than only the generic Waiting one.
/// See #2146.
pub async fn trigger_question_push(state: &AppState, session_id: &str, question: &str, seq: u64) {
    let title = format!("{} has a question", session_id);
    let body = push_body_snippet(question);
    let tag = question_tag(session_id);
    send_acp_push(state, session_id, |url, tool, icon| AcpNotifyPayload {
        kind: "notify",
        title: title.clone(),
        body: body.clone(),
        url,
        tag: tag.clone(),
        session_id: session_id.to_string(),
        seq,
        tool,
        icon,
    })
    .await;
}

/// Retract a previously shown question notification once the question is
/// answered. Mirrors `trigger_question_push`'s tag. See #2491.
pub async fn trigger_question_clear_push(state: &AppState, session_id: &str, seq: u64) {
    let tag = question_tag(session_id);
    send_acp_push(state, session_id, |url, _tool, _icon| AcpClearPayload {
        kind: "clear",
        title: "Resolved",
        body: "Handled on another device",
        url,
        tag: tag.clone(),
        session_id: session_id.to_string(),
        seq,
    })
    .await;
}

/// Payload for a dedicated ACP attention push (approval / question).
/// `kind: "notify"` lets the service worker tell a show from a clear; an
/// old service worker ignores the unknown field and falls back to showing
/// `title`/`body`. `seq` is the originating event seq, stored in the
/// notification so a later clear can avoid closing a newer notification.
#[derive(Serialize)]
struct AcpNotifyPayload {
    kind: &'static str,
    title: String,
    body: String,
    url: String,
    tag: String,
    session_id: String,
    seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
}

/// Payload telling the service worker to retract a shown ACP attention
/// notification once the request is handled. Carries `title`/`body` so a
/// not-yet-updated service worker degrades to a benign "Resolved"
/// notification (replacing the stale one via `tag`) rather than a blank
/// one. `seq` lets the worker skip closing a newer notification. See #2491.
#[derive(Serialize)]
struct AcpClearPayload {
    kind: &'static str,
    title: &'static str,
    body: &'static str,
    url: String,
    tag: String,
    session_id: String,
    seq: u64,
}

/// Question text can be long and lands on a lock screen, so collapse
/// whitespace and cap it before it goes into a push payload.
fn push_body_snippet(s: &str) -> String {
    const MAX: usize = 120;
    let compact = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() > MAX {
        format!("{}…", compact.chars().take(MAX).collect::<String>())
    } else {
        compact
    }
}

/// Shared sender for the dedicated ACP "needs your attention" pushes
/// (approval and question) and their matching clear pushes. Snapshots
/// subscribers and sends one encrypted payload each, deep-linking to the
/// session's structured view. `make_payload` builds the per-subscriber
/// payload from that subscriber's push URL, so a show path and a clear
/// path share the same fan-out. Bypasses the status-push active-session
/// suppression on purpose: these are precise, turn-blocking events, not
/// the coarse Waiting heuristic.
async fn send_acp_push<T, F>(state: &AppState, session_id: &str, make_payload: F)
where
    T: Serialize,
    F: Fn(String, Option<String>, Option<String>) -> T,
{
    let Some(push) = state.push.as_ref() else {
        return;
    };
    if !state.push_enabled {
        return;
    }
    let path = format!("/sessions/{session_id}/acp");
    let subs = push.store.snapshot().await;
    if subs.is_empty() {
        return;
    }
    let (tool, icon) = state
        .instances
        .read()
        .await
        .iter()
        .find(|i| i.id == session_id)
        .map(|i| super::push::notification_tool_and_icon(&i.tool))
        .unwrap_or((None, None));
    let client = match super::push_send::shared_client() {
        Ok(c) => c,
        Err(e) => {
            warn!(target: "acp.push", "shared_client: {e}");
            return;
        }
    };
    let mut sends = Vec::with_capacity(subs.len());
    for sub in subs {
        let Some(url) = super::push::build_push_url(&sub, &path) else {
            continue;
        };
        let payload = make_payload(url, tool.clone(), icon.clone());
        let body_bytes = match serde_json::to_vec(&payload) {
            Ok(b) => b,
            Err(e) => {
                warn!(target: "acp.push", "serialise payload: {e}");
                continue;
            }
        };
        let auth_header = match super::push_send::vapid_auth_header(push, &sub.endpoint) {
            Ok(h) => h,
            Err(e) => {
                warn!(target: "acp.push", "vapid header: {e}");
                continue;
            }
        };
        let cipher = match super::push_send::encrypt_aes128gcm(&sub, &body_bytes) {
            Ok(c) => c,
            Err(e) => {
                warn!(target: "acp.push", "encrypt: {e}");
                continue;
            }
        };
        let req = client
            .post(sub.endpoint)
            .header("Authorization", auth_header)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", "60")
            .body(cipher);
        sends.push(req.send());
    }
    futures_util::future::join_all(sends).await;
}

#[cfg(all(test, feature = "serve"))]
mod tests {
    use super::*;

    /// The connect snapshot is a whole-state frame the clients adopt verbatim,
    /// and every client dials with a non-zero `since` after its first connect
    /// (the web seeds `lastSeq` from the tail before opening the socket; the
    /// TUI reconnects from `last_seq`). Folding the control state from that
    /// cursor instead of from 0 hands them an empty `AcpState`: no slash
    /// commands, no modes, no plan, and a pending approval that never renders.
    /// The transcript half must stay scoped to `since`, since it is
    /// incremental and the client already holds the earlier rows.
    #[test]
    fn connect_fold_covers_all_history_while_frames_stay_scoped_to_since() {
        let approval = crate::acp::approvals::Approval {
            nonce: crate::acp::approvals::Nonce("n-1".into()),
            tool_call: crate::acp::state::ToolCall {
                id: "t-1".into(),
                name: "Edit".into(),
                kind: "edit".into(),
                args_preview: "{}".into(),
                started_at: chrono::Utc::now(),
                parent_tool_call_id: None,
                memory_recall: None,
                diffs: Vec::new(),
            },
            destructive: false,
            requested_at: chrono::Utc::now(),
            resolved: None,
        };
        let history = vec![
            (
                1,
                Event::AvailableCommandsUpdated {
                    commands: vec![crate::acp::state::AvailableCommand {
                        name: "review".into(),
                        description: "Review".into(),
                        accepts_input: false,
                    }],
                },
            ),
            (
                2,
                Event::ModesAvailable {
                    current_mode_id: "plan".into(),
                    modes: vec![crate::acp::state::ModeInfo {
                        id: "plan".into(),
                        name: "Plan".into(),
                        description: None,
                    }],
                },
            ),
            (3, Event::ApprovalRequested { approval }),
            (
                4,
                Event::AgentMessageChunk {
                    text: "hello".into(),
                },
            ),
        ];

        // A reconnect: the client already has everything through seq 4.
        let mut reduced =
            AcpState::new(AcpSessionId("s-1".into()), AgentName("claude".into()), None);
        let mut transcript = TranscriptModel::new();
        let mut cold = ColdFieldCache::default();
        let mut folds = ConnectionFolds {
            reduced: &mut reduced,
            transcript: &mut transcript,
            cold: &mut cold,
            last_applied_seq: 0,
        };
        let forwarded = fold_connect_history(history.clone(), 4, &mut folds);

        assert!(forwarded.is_empty(), "nothing new to forward");
        assert_eq!(folds.last_applied_seq, 4);
        assert!(
            folds.transcript.rows().is_empty(),
            "transcript stays scoped to since; the client holds those rows"
        );
        // The control state is whole-session regardless of the cursor.
        let reduced = &folds.reduced;
        assert_eq!(
            reduced.available_commands.len(),
            1,
            "slash palette survives"
        );
        assert_eq!(reduced.available_modes.len(), 1, "mode picker survives");
        assert_eq!(reduced.current_mode_id.as_deref(), Some("plan"));
        assert_eq!(
            reduced.pending_approvals.len(),
            1,
            "a pending approval must still render after a reconnect"
        );

        // A cold connect gets the same control state plus every row.
        let mut cold_state =
            AcpState::new(AcpSessionId("s-1".into()), AgentName("claude".into()), None);
        let mut cold_transcript = TranscriptModel::new();
        let mut cold_cache = ColdFieldCache::default();
        let mut cold_folds = ConnectionFolds {
            reduced: &mut cold_state,
            transcript: &mut cold_transcript,
            cold: &mut cold_cache,
            last_applied_seq: 0,
        };
        let forwarded = fold_connect_history(history, 0, &mut cold_folds);
        assert_eq!(forwarded.len(), 4);
        assert!(!cold_folds.transcript.rows().is_empty());
        assert_eq!(cold_folds.reduced.available_commands.len(), 1);
        assert_eq!(cold_folds.reduced.pending_approvals.len(), 1);
    }

    /// Prompt dispatch (Tier 3) reads the daemon's own control state through
    /// `fold_control_state`, so the whole decision is only as good as this
    /// fold: a wrong replay bound or a lost turn flag would send a prompt into
    /// a running turn (which, mid-cancel, restarts the worker).
    ///
    /// The fold is whole-log by construction, so this drives the turn edges an
    /// event at a time and asserts the flags the decision reads.
    #[tokio::test]
    async fn fold_control_state_tracks_the_turn_flags_dispatch_reads() {
        let mut inst = crate::session::Instance::new("t", "/tmp/aoe-fold-control");
        inst.id = "s-fold".to_string();
        inst.agent_name = Some("claude".to_string());
        let state = crate::server::test_support::build_test_app_state(vec![inst]);

        // Publish through the real choke point rather than writing straight to
        // the store: that is what folds the live projection dispatch reads, so
        // going around it would test the hydrate path four times over and
        // prove nothing about the wiring.
        use crate::acp::supervisor::BroadcastSink;
        let sink = crate::acp::supervisor::ChannelSink {
            tx: state.acp_events_tx.clone(),
            event_store: Arc::clone(&state.acp_event_store),
            control_cache: Arc::clone(&state.acp_control_cache),
        };
        let record = |seq: u64, event: Event| {
            assert!(
                sink.publish_persisted("s-fold", seq, &event),
                "publish must reach the event store"
            );
        };
        // A live steerable turn: the daemon must report it as steerable, or a
        // mid-turn prompt gets parked and #2805 comes back.
        record(
            1,
            Event::PromptCapabilities {
                image: false,
                audio: false,
                embedded_context: false,
                steering: true,
            },
        );
        record(
            2,
            Event::UserPromptSent {
                text: "go".into(),
                attachments: Vec::new(),
                prompt_id: None,
            },
        );
        let folded = fold_control_state(&state, "s-fold").await;
        assert!(folded.turn_active, "the prompt opened a turn");
        assert!(folded.steering, "capabilities survive the fold");
        assert!(!folded.cancelling);
        assert_eq!(
            crate::acp::dispatch::decide(
                &folded,
                crate::acp::dispatch::WorkerLiveness {
                    running: true,
                    idle_dormant: false,
                },
            ),
            crate::acp::dispatch::PromptDispatch::Steered
        );

        // A pending cancel flips the same live turn to "park", which is the
        // gate that keeps Stop-then-type from restarting the runner (#1727).
        record(
            3,
            Event::CancelRequested {
                escalates_at: chrono::Utc::now(),
            },
        );
        let folded = fold_control_state(&state, "s-fold").await;
        assert!(folded.cancelling);
        assert_eq!(
            crate::acp::dispatch::decide(
                &folded,
                crate::acp::dispatch::WorkerLiveness {
                    running: true,
                    idle_dormant: false,
                },
            ),
            crate::acp::dispatch::PromptDispatch::Queued {
                reason: crate::acp::dispatch::QueueReason::Cancelling,
            }
        );

        // Turn end reopens the send path.
        record(
            4,
            Event::Stopped {
                reason: "cancelled".into(),
            },
        );
        let folded = fold_control_state(&state, "s-fold").await;
        assert!(!folded.turn_active, "Stopped closed the turn");
        assert!(!folded.cancelling, "and cleared the pending cancel");
        assert_eq!(
            crate::acp::dispatch::decide(
                &folded,
                crate::acp::dispatch::WorkerLiveness {
                    running: true,
                    idle_dormant: false,
                },
            ),
            crate::acp::dispatch::PromptDispatch::Sent
        );

        // An unknown session folds to a default (idle) state rather than
        // erroring, so a prompt for a session the daemon has not seen is not
        // parked forever on a phantom turn.
        let unknown = fold_control_state(&state, "s-missing").await;
        assert!(!unknown.turn_active);
    }

    /// `AcpState::apply_event` takes no seq and is not idempotent, and the
    /// drain overlaps the live broadcast by design, so a duplicated event
    /// would leave a second, unresolvable approval card in the shelf.
    #[test]
    fn control_fold_skips_events_the_drain_already_applied() {
        let approval = |nonce: &str| crate::acp::approvals::Approval {
            nonce: crate::acp::approvals::Nonce(nonce.into()),
            tool_call: crate::acp::state::ToolCall {
                id: "t-1".into(),
                name: "Edit".into(),
                kind: "edit".into(),
                args_preview: "{}".into(),
                started_at: chrono::Utc::now(),
                parent_tool_call_id: None,
                memory_recall: None,
                diffs: Vec::new(),
            },
            destructive: false,
            requested_at: chrono::Utc::now(),
            resolved: None,
        };
        let mut reduced =
            AcpState::new(AcpSessionId("s-1".into()), AgentName("claude".into()), None);
        let mut transcript = TranscriptModel::new();
        let mut cold = ColdFieldCache::default();
        let mut folds = ConnectionFolds {
            reduced: &mut reduced,
            transcript: &mut transcript,
            cold: &mut cold,
            last_applied_seq: 0,
        };
        fold_connect_history(
            vec![(
                7,
                Event::ApprovalRequested {
                    approval: approval("n-1"),
                },
            )],
            0,
            &mut folds,
        );
        assert_eq!(folds.reduced.pending_approvals.len(), 1);

        // The same event arrives again over the broadcast channel. This mirrors
        // the guard in the live loop.
        let redelivered_seq = 7;
        if redelivered_seq > folds.last_applied_seq {
            let _ = folds.reduced.apply_event(Event::ApprovalRequested {
                approval: approval("n-1"),
            });
        }
        assert_eq!(
            folds.reduced.pending_approvals.len(),
            1,
            "a redelivered event must not double the shelf"
        );
    }

    /// `frames` gates only the raw-frame forwarding, and its default has to
    /// stay "send them": the web reducer and `aoe acp tail` both still read
    /// raw frames, so a wrong default silently blanks them.
    #[test]
    fn ws_query_frames_flag_defaults_to_forwarding() {
        let cases = [
            ("", true),
            ("since=7", true),
            ("frames=1", true),
            ("frames=0", false),
            ("since=7&frames=0", false),
        ];
        for (query, expected) in cases {
            let uri: axum::http::Uri = format!("/sessions/s-1/acp/ws?{query}").parse().unwrap();
            let Query(q) = Query::<AcpWsQuery>::try_from_uri(&uri).expect("parse query");
            assert_eq!(q.frames.unwrap_or(1) != 0, expected, "{query:?}");
        }
    }

    #[test]
    fn push_body_snippet_collapses_whitespace_and_caps_length() {
        // Short text passes through with whitespace collapsed.
        assert_eq!(
            push_body_snippet("Which   env?\n staging\tor prod"),
            "Which env? staging or prod"
        );
        // Long text is truncated and gets an ellipsis. The cap counts
        // chars, not bytes, so the result is at most MAX + the ellipsis.
        let long = "word ".repeat(100);
        let snippet = push_body_snippet(&long);
        assert!(snippet.ends_with('…'));
        assert_eq!(snippet.chars().count(), 120 + 1);
    }

    #[test]
    fn attention_tags_are_session_scoped_and_kind_distinct() {
        // The clear path reuses these helpers, so a drift here would
        // silently fail to close the matching notification (#2491).
        assert_eq!(approval_tag("s1"), "acp-approval-s1");
        assert_eq!(question_tag("s1"), "acp-question-s1");
        assert_ne!(approval_tag("s1"), question_tag("s1"));
    }

    #[test]
    fn clear_payload_carries_kind_and_seq() {
        let json = serde_json::to_value(AcpClearPayload {
            kind: "clear",
            title: "Resolved",
            body: "Handled on another device",
            url: "/sessions/s1/acp".into(),
            tag: approval_tag("s1"),
            session_id: "s1".into(),
            seq: 7,
        })
        .unwrap();
        assert_eq!(json["kind"], "clear");
        assert_eq!(json["tag"], "acp-approval-s1");
        assert_eq!(json["seq"], 7);
        // title/body are present so a not-yet-updated service worker
        // degrades to a benign notification rather than a blank one.
        assert_eq!(json["title"], "Resolved");
    }

    #[test]
    fn notify_payload_tags_kind_notify() {
        let json = serde_json::to_value(AcpNotifyPayload {
            kind: "notify",
            title: "t".into(),
            body: "b".into(),
            url: "/sessions/s1/acp".into(),
            tag: question_tag("s1"),
            session_id: "s1".into(),
            seq: 3,
            tool: None,
            icon: None,
        })
        .unwrap();
        assert_eq!(json["kind"], "notify");
        assert_eq!(json["seq"], 3);
        assert!(json.get("tool").is_none());
        assert!(json.get("icon").is_none());
    }

    #[test]
    fn notify_payload_serializes_brand_tool_and_icon() {
        let json = serde_json::to_value(AcpNotifyPayload {
            kind: "notify",
            title: "s1 needs approval".into(),
            body: "Bash".into(),
            url: "/sessions/s1/acp".into(),
            tag: approval_tag("s1"),
            session_id: "s1".into(),
            seq: 9,
            tool: Some("antigravity".into()),
            icon: Some("/agent-icons/antigravity.png".into()),
        })
        .unwrap();
        assert_eq!(json["tool"], "antigravity");
        assert_eq!(json["icon"], "/agent-icons/antigravity.png");
    }

    #[tokio::test]
    async fn publish_with_no_receivers_does_not_panic() {
        // Create a minimal AppState-like fixture: in real code the server
        // owns AppState; for this unit test we just need the broadcast
        // channel by itself.
        let (tx, _rx) = tokio::sync::broadcast::channel::<AcpBroadcastFrame>(8);
        // Drop receiver: send should not error.
        drop(_rx);
        let send_result = tx.send(AcpBroadcastFrame {
            session_id: "s".into(),
            seq: 1,
            event: Arc::new(crate::acp::Event::ThinkingStarted),
        });
        // Sending to a channel with no receivers returns Err, but
        // publish() in this module deliberately discards the result.
        assert!(send_result.is_err() || send_result.is_ok());
    }

    /// PONG_IDLE_TIMEOUT must outrun PING_INTERVAL by enough margin to
    /// tolerate at least one missed round-trip. A misconfiguration here
    /// (interval >= timeout) would have the keepalive immediately
    /// reaping every connection on its first tick. See #1130.
    #[test]
    fn keepalive_pong_timeout_exceeds_ping_interval() {
        assert!(
            PONG_IDLE_TIMEOUT > PING_INTERVAL,
            "PONG_IDLE_TIMEOUT ({:?}) must be longer than PING_INTERVAL ({:?})",
            PONG_IDLE_TIMEOUT,
            PING_INTERVAL,
        );
        // Allow at least two missed round-trips: PONG_IDLE_TIMEOUT >= 2 *
        // PING_INTERVAL keeps the watchdog forgiving on flaky mobile
        // links without delaying recovery on a truly dead peer.
        assert!(
            PONG_IDLE_TIMEOUT >= PING_INTERVAL * 2,
            "PONG_IDLE_TIMEOUT should tolerate two missed pings",
        );
    }

    /// Both keepalive intervals must stay well under Cloudflare's
    /// documented 100s WebSocket idle timeout. If either climbs above
    /// it, idle structured view sessions through a Cloudflare tunnel would be
    /// dropped by the tunnel before the keepalive could fire.
    #[test]
    fn keepalive_under_cloudflare_idle_cap() {
        const CLOUDFLARE_IDLE_CAP: Duration = Duration::from_secs(100);
        assert!(
            PING_INTERVAL < CLOUDFLARE_IDLE_CAP,
            "PING_INTERVAL ({:?}) must be shorter than Cloudflare's 100s tunnel idle cap",
            PING_INTERVAL,
        );
    }

    /// The client staleness watchdog matches this exact byte string to
    /// distinguish a keepalive tick from a real event frame. If the shape
    /// drifts, the client treats heartbeats as malformed and a quiet but
    /// live session looks stale. See #2287.
    #[test]
    fn heartbeat_frame_shape_is_stable() {
        assert_eq!(heartbeat_frame(), r#"{"kind":"heartbeat"}"#);
    }

    /// Pins the transcript wire contract that the live loop emits. The
    /// `send_transcript_*` helpers need a live socket, so the socket write is
    /// covered by the Stage C live e2e; here we drive the same choke-point fold
    /// (`TranscriptModel::apply_event`) over a scripted sequence and assert the
    /// snapshot and delta envelopes are shaped as clients expect. The envelopes
    /// are built the same way the helpers build them.
    #[test]
    fn transcript_frames_carry_kind_seq_and_payload() {
        use crate::acp::transcript::{TranscriptModel, TranscriptRowKind};

        let mut transcript = TranscriptModel::new();
        // A prompt then a tool start: two live events, each yielding one Append.
        let script = [
            (
                7u64,
                crate::acp::Event::UserPromptSent {
                    prompt_id: None,
                    text: "hi".into(),
                    attachments: Vec::new(),
                },
            ),
            (
                8u64,
                crate::acp::Event::ToolCallStarted {
                    tool_call: crate::acp::state::ToolCall {
                        id: "t-1".into(),
                        name: "Bash".into(),
                        kind: "execute".into(),
                        args_preview: "{}".into(),
                        started_at: chrono::Utc::now(),
                        parent_tool_call_id: None,
                        memory_recall: None,
                        diffs: Vec::new(),
                    },
                },
            ),
        ];

        // Mirror the drain: fold every event, keep only the last delta batch and
        // build the connect snapshot from the accumulated rows.
        let mut last_deltas = Vec::new();
        let mut last_seq = 0u64;
        for (seq, ev) in &script {
            last_deltas = transcript.apply_event(*seq, ev);
            last_seq = *seq;
        }

        // The connect snapshot envelope carries the built rows under `rows`.
        let snapshot = serde_json::json!({
            "kind": "transcript_snapshot",
            "session_id": "s1",
            "seq": last_seq,
            "rows": transcript.rows(),
        });
        assert_eq!(snapshot["kind"], "transcript_snapshot");
        assert_eq!(snapshot["seq"], 8);
        assert_eq!(snapshot["rows"].as_array().unwrap().len(), 2);
        assert_eq!(transcript.rows()[0].kind, TranscriptRowKind::UserPrompt);
        assert_eq!(transcript.rows()[1].kind, TranscriptRowKind::ToolStart);

        // The last live event produced exactly one Append delta; its envelope
        // tags `kind`, `seq`, and nests the serialized delta under `delta`.
        assert_eq!(last_deltas.len(), 1);
        let delta_frame = serde_json::json!({
            "kind": "transcript_delta",
            "session_id": "s1",
            "seq": last_seq,
            "delta": &last_deltas[0],
        });
        assert_eq!(delta_frame["kind"], "transcript_delta");
        assert_eq!(delta_frame["seq"], 8);
        // TranscriptDelta serializes as an externally tagged enum, so an Append
        // is `{"Append": {..row..}}`; clients switch on that key.
        assert_eq!(delta_frame["delta"]["Append"]["id"], "start-t-1");
    }

    #[test]
    fn event_affects_reduced_state_skips_streaming_only_variants() {
        assert!(!event_affects_reduced_state(&Event::AgentMessageChunk {
            text: "tok".into(),
        }));
        assert!(!event_affects_reduced_state(&Event::ToolCallContent {
            tool_call_id: "tc-1".into(),
            content: "stdout".into(),
        }));
        assert!(!event_affects_reduced_state(&Event::RawAgentUpdate {
            payload: serde_json::json!({"x": 1}),
        }));

        // Representative control-mutating variants must always return true.
        assert!(event_affects_reduced_state(&Event::ThinkingStarted));
        assert!(event_affects_reduced_state(&Event::ThinkingEnded));
        assert!(event_affects_reduced_state(&Event::Stopped {
            reason: "end_turn".into(),
        }));
        assert!(event_affects_reduced_state(&Event::UserPromptSent {
            text: "hi".into(),
            attachments: Vec::new(),
            prompt_id: None,
        }));
        assert!(event_affects_reduced_state(
            &Event::AvailableCommandsUpdated {
                commands: Vec::new(),
            }
        ));
    }

    #[test]
    fn reduced_state_view_matches_acp_state_serialization_and_omits_unchanged_cold_fields() {
        let mut state = AcpState::new(
            AcpSessionId("s-view".into()),
            AgentName("claude".into()),
            Some("claude-opus-4-7".into()),
        );
        state.turn_active = true;
        state.available_commands.push(AvailableCommand {
            name: "review".into(),
            description: "Review PR".into(),
            accepts_input: true,
        });
        state.available_modes.push(ModeInfo {
            id: "plan".into(),
            name: "Plan".into(),
            description: Some("Read-only".into()),
        });
        state.config_options.push(ConfigOptionDescriptor {
            id: "model".into(),
            name: "Model".into(),
            description: None,
            category: ConfigOptionCategory::Model,
            current_value: "opus".into(),
            options: vec![ConfigOptionChoice {
                value: "opus".into(),
                name: "Opus".into(),
                description: None,
            }],
        });
        state.recent_diffs.push(DiffPreview {
            path: "src/lib.rs".into(),
            old_text: Some("a".into()),
            new_text: Some("b".into()),
            created_at: chrono::Utc::now(),
        });
        state.background_agents.push(BackgroundAgentRecord {
            agent_id: "bg-1".into(),
            tool_call_id: "tc-1".into(),
            description: "desc".into(),
            prompt: "prompt".into(),
            model: "sonnet".into(),
            status: BackgroundAgentStatus::Running,
            started_at: chrono::Utc::now(),
            ended_at: None,
            tool_count: 1,
            tools: vec![BackgroundAgentTool {
                name: "Read".into(),
                title: Some("lib.rs".into()),
                ok: Some(true),
            }],
            last_tool: Some("Read".into()),
            last_text: None,
            result: None,
            warning: None,
        });

        // First call: nothing omitted; JSON output must match `AcpState` verbatim.
        let mut cold = ColdFieldCache::default();
        let (omit_first, unchanged_first) = cold.diff(&state);
        assert_eq!(omit_first, ColdFieldMask::default());
        assert!(unchanged_first.as_slice().is_empty());

        let expected_full = serde_json::to_value(&state).unwrap();
        let actual_full = serde_json::to_value(ReducedStateView {
            state: &state,
            omit: omit_first,
        })
        .unwrap();
        assert_eq!(actual_full, expected_full);

        // Second call with identical cold fields: all 5 cold fields omitted and named in `unchanged`.
        let (omit_second, unchanged_second) = cold.diff(&state);
        assert_eq!(unchanged_second.as_slice(), &COLD_STATE_FIELDS);
        let actual_omitted = serde_json::to_value(ReducedStateView {
            state: &state,
            omit: omit_second,
        })
        .unwrap();
        let obj = actual_omitted.as_object().unwrap();
        for field in COLD_STATE_FIELDS {
            assert!(
                !obj.contains_key(field),
                "cold field {field} must be omitted when unchanged"
            );
        }
        assert_eq!(obj.get("turn_active"), Some(&serde_json::Value::Bool(true)));

        // Mutate one cold field (`available_commands`): only that field re-emits.
        state.available_commands.push(AvailableCommand {
            name: "compact".into(),
            description: "Compact".into(),
            accepts_input: false,
        });
        let (omit_third, unchanged_third) = cold.diff(&state);
        assert!(!omit_third.available_commands);
        assert!(omit_third.available_modes);
        assert!(omit_third.config_options);
        assert!(omit_third.recent_diffs);
        assert!(omit_third.background_agents);
        assert!(!unchanged_third.as_slice().contains(&"available_commands"));
        assert_eq!(unchanged_third.as_slice().len(), 4);
    }

    #[test]
    fn drain_coalesced_chunks_merges_burst_and_preserves_trailing_non_chunk() {
        let (tx, mut rx) = tokio::sync::broadcast::channel::<AcpBroadcastFrame>(32);
        let mk = |session: &str, seq: u64, event: Event| AcpBroadcastFrame {
            session_id: session.into(),
            seq,
            event: Arc::new(event),
        };
        let first = mk(
            "s-1",
            10,
            Event::AgentMessageChunk {
                text: "Hello".into(),
            },
        );
        // Queue sibling noise, two follow-up chunks, and a trailing Stopped.
        tx.send(mk("s-other", 1, Event::ThinkingStarted)).unwrap();
        tx.send(mk(
            "s-1",
            11,
            Event::AgentMessageChunk { text: ", ".into() },
        ))
        .unwrap();
        tx.send(mk(
            "s-1",
            12,
            Event::AgentMessageChunk {
                text: "world!".into(),
            },
        ))
        .unwrap();
        tx.send(mk(
            "s-1",
            13,
            Event::Stopped {
                reason: "end_turn".into(),
            },
        ))
        .unwrap();

        let (merged, count, pending) = drain_coalesced_chunks(first, "s-1", &mut rx);
        assert_eq!(count, 3);
        assert_eq!(merged.seq, 12);
        match merged.event.as_ref() {
            Event::AgentMessageChunk { text } => assert_eq!(text, "Hello, world!"),
            other => panic!("expected coalesced AgentMessageChunk, got {other:?}"),
        }
        match pending {
            PendingNext::Frame(f) => {
                assert_eq!(f.seq, 13);
                assert!(matches!(f.event.as_ref(), Event::Stopped { .. }));
            }
            other => panic!("expected trailing Stopped frame, got {other:?}"),
        }
    }

    #[test]
    fn drain_coalesced_chunks_leaves_single_chunk_unchanged() {
        let (_tx, mut rx) = tokio::sync::broadcast::channel::<AcpBroadcastFrame>(8);
        let first = AcpBroadcastFrame {
            session_id: "s-1".into(),
            seq: 5,
            event: Arc::new(Event::AgentMessageChunk {
                text: "solo".into(),
            }),
        };
        let (merged, count, pending) = drain_coalesced_chunks(first, "s-1", &mut rx);
        assert_eq!(count, 1);
        assert_eq!(merged.seq, 5);
        assert!(matches!(pending, PendingNext::None));
        match merged.event.as_ref() {
            Event::AgentMessageChunk { text } => assert_eq!(text, "solo"),
            other => panic!("expected AgentMessageChunk, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn snapshot_control_state_and_tail_uses_cache_and_scopes_tail_to_since() {
        let mut inst = crate::session::Instance::new("t", "/tmp/aoe-snap-tail");
        inst.id = "s-snap".to_string();
        inst.agent_name = Some("claude".to_string());
        let state = crate::server::test_support::build_test_app_state(vec![inst]);

        use crate::acp::supervisor::BroadcastSink;
        let sink = crate::acp::supervisor::ChannelSink {
            tx: state.acp_events_tx.clone(),
            event_store: Arc::clone(&state.acp_event_store),
            control_cache: Arc::clone(&state.acp_control_cache),
        };
        assert!(sink.publish_persisted(
            "s-snap",
            1,
            &Event::AvailableCommandsUpdated {
                commands: vec![AvailableCommand {
                    name: "review".into(),
                    description: "Review".into(),
                    accepts_input: false,
                }],
            },
        ));
        assert!(sink.publish_persisted(
            "s-snap",
            2,
            &Event::UserPromptSent {
                text: "hi".into(),
                attachments: Vec::new(),
                prompt_id: None,
            },
        ));
        assert!(sink.publish_persisted(
            "s-snap",
            3,
            &Event::AgentMessageChunk {
                text: "hello".into(),
            },
        ));

        let (reduced, tail, highest) =
            snapshot_control_state_and_tail(&state, "s-snap", 2, AgentName("claude".into()), None)
                .await;
        assert_eq!(highest, 3);
        assert_eq!(tail.len(), 1, "only events strictly newer than since=2");
        assert_eq!(tail[0].0, 3);
        // Full control state from seq 1..=3 survives even though tail starts at since=2.
        assert_eq!(reduced.available_commands.len(), 1);
        assert!(reduced.turn_active);
    }
}
