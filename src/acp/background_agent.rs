//! Background async sub-agent transcript tailer.
//!
//! Claude's `Task` tool, when launched with `isAsync`, completes
//! immediately on the parent ACP stream and runs off-protocol. The
//! parent stream never reports the sub-agent's progress or completion;
//! that lives only in an on-disk JSONL transcript (the launch payload's
//! `outputFile`, a symlink into `~/.claude/projects/<proj>/subagents/`).
//!
//! For each launch the daemon spawns one [`spawn_tailer`] task that
//! follows that transcript and emits `BackgroundAgentProgress` /
//! `BackgroundAgentCompleted` events so the web "Background agents" panel
//! and the inline Task card can show live status, activity, and result.
//!
//! Design (see the design debate on this feature):
//!
//! - One task per agent, keyed by the launch. It self-terminates on
//!   completion, on a hard-idle cap, or when `event_tx` closes (the
//!   session went away), so it can never outlive its session.
//! - Completion is set on a terminal `end_turn` assistant message, or, at
//!   the idle timeout, inferred from a substantial final text block with
//!   no dangling tool call (Claude Code doesn't always tag the true final
//!   record `end_turn`; see `infer_idle_outcome`, #3232). A genuine hang
//!   (no final text, or a tool call never resolved) still reports
//!   `Stalled`, never faked as done.
//! - Progress is a throttled, coalesced snapshot (tool count + last
//!   action), not one event per transcript line, so the SQLite event log
//!   stays bounded while a mid-run reload still sees in-flight agents.
//! - Parsing is fully defensive: the transcript is an undocumented Claude
//!   SDK format. Malformed lines are counted and skipped; a format we
//!   cannot read at all degrades to a visible warning, never a panic.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc::Sender;

use crate::acp::state::{BackgroundAgentStatus, Event};

/// How often to poll the transcript for new bytes (no inotify).
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Upper bound on backoff when idling on a `Container` transcript source
/// (each poll forks a `<runtime> exec` subprocess). Steps: 500ms -> 1s -> 2s,
/// resetting to `POLL_INTERVAL` as soon as new bytes arrive.
const CONTAINER_MAX_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Minimum gap between two persisted `BackgroundAgentProgress` snapshots.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(1500);
/// No transcript growth for this long flips the agent to `Stalled`.
const STALL_AFTER: Duration = Duration::from_secs(90);
/// No transcript growth for this long stops tracking entirely.
const ABORT_AFTER: Duration = Duration::from_secs(300);
/// Give the transcript file this long to appear after launch.
const WAIT_FILE_FOR: Duration = Duration::from_secs(30);
/// Bound on a single `docker`/`podman exec` used to read the transcript.
///
/// Both reads are awaited outside the tailer's `tokio::select!`, so a wedged
/// container runtime would block the loop before it could observe
/// `event_tx.closed()` or its own idle timeout, holding the task's
/// `ActiveGuard` (and therefore the off-protocol work grace) indefinitely.
/// Paired with `kill_on_drop`, so a timed-out exec is reaped rather than left
/// behind. Comfortably above a healthy exec while still well under
/// `POLL_INTERVAL * a few`, so a slow runtime degrades to fewer reads rather
/// than a stuck tailer.
const CONTAINER_EXEC_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap on the assistant-text preview carried in progress/result.
const TEXT_PREVIEW_CHARS: usize = 240;
/// Cap on bytes read per poll tick so a huge transcript burst cannot spike
/// memory or stall a single poll iteration.
const MAX_POLL_READ_BYTES: usize = 2 * 1024 * 1024;
/// Cap on an unterminated partial JSONL line buffered across polls.
const MAX_LINE_BUF_BYTES: usize = 4 * 1024 * 1024;

/// Where a sub-agent transcript lives, and how to read it.
///
/// A host session's transcript is an ordinary file the daemon reads
/// directly. A sandboxed session's transcript lives inside the container's
/// home directory (`~/.claude/.../subagents/`), which is NOT one of the
/// session's mounted volumes, so there is no host path to read and no mount
/// to translate through. It must be read across the container boundary via
/// the runtime's `exec`, exactly as `terminal_handler` runs sandboxed
/// commands. Before this existed the tailer always used host `tokio::fs`, so
/// a sandboxed sub-agent's transcript "never appeared" and every async Task
/// in a sandbox reported a spurious error. See the module docs and #(sandbox
/// sub-agent transcript).
#[derive(Clone)]
pub enum TranscriptSource {
    /// Read the transcript directly from the host filesystem.
    Host,
    /// Read the transcript from inside the session's container via
    /// `<runtime> exec <container> …` (`docker` / `podman`).
    Container {
        /// Container runtime binary, e.g. `docker`.
        runtime: &'static str,
        /// The session's container name for `<runtime> exec`.
        container: String,
    },
}

impl TranscriptSource {
    /// Whether the transcript file exists yet. The launch payload's
    /// `outputFile` is a symlink into the subagents dir; `test -e` and the
    /// host `metadata` call both follow it to the real target.
    async fn exists(&self, path: &str) -> bool {
        match self {
            TranscriptSource::Host => tokio::fs::metadata(path).await.is_ok(),
            TranscriptSource::Container { runtime, container } => {
                let mut cmd = tokio::process::Command::new(runtime);
                cmd.args(["exec", container, "test", "-e", path])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                matches!(
                    tokio::time::timeout(CONTAINER_EXEC_TIMEOUT, cmd.status()).await,
                    Ok(Ok(s)) if s.success()
                )
            }
        }
    }

    /// Read the bytes appended since `offset` (0-based). Returns an empty
    /// vec when nothing is new or the file is momentarily unreadable, so the
    /// poll loop keeps waiting rather than aborting; mirrors the host
    /// open-failure path.
    async fn read_from(&self, path: &str, offset: u64) -> Vec<u8> {
        match self {
            TranscriptSource::Host => {
                let Ok(mut file) = tokio::fs::File::open(path).await else {
                    return Vec::new();
                };
                if file.seek(SeekFrom::Start(offset)).await.is_err() {
                    return Vec::new();
                }
                let mut chunk = Vec::new();
                if file
                    .take(MAX_POLL_READ_BYTES as u64)
                    .read_to_end(&mut chunk)
                    .await
                    .is_err()
                {
                    return Vec::new();
                }
                chunk
            }
            TranscriptSource::Container { runtime, container } => {
                // `tail -c +N` prints bytes from the 1-based byte offset N to
                // EOF, so a 0-based `offset` maps to `+(offset + 1)`. On the
                // first read (offset 0) this is `+1`, i.e. the whole file.
                let start = format!("+{}", offset.saturating_add(1));
                let mut cmd = tokio::process::Command::new(runtime);
                cmd.args(["exec", container, "tail", "-c", &start, path])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                let Ok(mut child) = cmd.spawn() else {
                    return Vec::new();
                };
                let Some(stdout) = child.stdout.take() else {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Vec::new();
                };
                let read_fut = async move {
                    let mut buf = Vec::new();
                    let mut limited = stdout.take(MAX_POLL_READ_BYTES as u64);
                    if limited.read_to_end(&mut buf).await.is_err() {
                        return Vec::new();
                    }
                    if buf.len() >= MAX_POLL_READ_BYTES {
                        drop(limited);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return buf;
                    }
                    match child.wait().await {
                        Ok(status) if status.success() => buf,
                        _ => Vec::new(),
                    }
                };
                tokio::time::timeout(CONTAINER_EXEC_TIMEOUT, read_fut)
                    .await
                    .unwrap_or_default()
            }
        }
    }
}

/// Removes an agent from the shared in-flight set on any tailer exit
/// (terminal event, hard-idle abort, or `event_tx` close). The
/// between-prompt idle watchdog treats a non-empty set as work in flight,
/// so this drop guard is what lets the session end once the sub-agent is
/// done, on every exit path. See #2573.
struct ActiveGuard {
    active: Arc<Mutex<HashSet<String>>>,
    agent_id: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.active.lock() {
            set.remove(&self.agent_id);
        }
    }
}

/// Spawn the tailer for one async sub-agent. Returns immediately; the
/// task runs until the agent reaches a terminal state or `event_tx`
/// closes. `output_file` is the launch payload's transcript path.
/// `active` is the connection's in-flight background-agent set: the id is
/// inserted here and removed when the tailer task exits (see `ActiveGuard`).
pub fn spawn_tailer(
    agent_id: String,
    output_file: String,
    source: TranscriptSource,
    event_tx: Sender<Event>,
    active: Arc<Mutex<HashSet<String>>>,
) {
    active
        .lock()
        .expect("bg-agent active set mutex poisoned")
        .insert(agent_id.clone());
    if output_file.is_empty() {
        // No transcript path: we can never tail it. Mark it so the panel
        // doesn't show a forever-running agent.
        tokio::spawn(async move {
            let _guard = ActiveGuard {
                active,
                agent_id: agent_id.clone(),
            };
            let _ = event_tx
                .send(completed(
                    agent_id,
                    BackgroundAgentStatus::Error,
                    Vec::new(),
                    None,
                    Some("no transcript path reported for this sub-agent".into()),
                ))
                .await;
        });
        return;
    }
    tokio::spawn(async move {
        let _guard = ActiveGuard {
            active,
            agent_id: agent_id.clone(),
        };
        run_tailer(agent_id, output_file, source, event_tx).await;
    });
}

/// One tool call parsed from the transcript, tracked by its tool_use id
/// so a later `tool_result` can fill in the outcome.
struct ToolEntry {
    id: String,
    name: String,
    title: Option<String>,
    ok: Option<bool>,
}

/// Hard cap on per-agent tool entries carried in events, so a runaway
/// sub-agent can't bloat the snapshot payload. Excess keeps the count
/// accurate (`tool_count`) but stops growing the detailed list.
const MAX_TOOLS: usize = 250;

/// Running accumulator for one agent's parsed transcript state.
#[derive(Default)]
struct Snapshot {
    tool_count: u32,
    /// Individual tool calls in order, with outcomes filled in from
    /// matching tool_result records. Capped at `MAX_TOOLS`.
    tools: Vec<ToolEntry>,
    last_tool: Option<String>,
    last_text: Option<String>,
    /// Final assistant text seen alongside an `end_turn` stop reason.
    result: Option<String>,
    /// Set once a terminal `end_turn` assistant message is parsed.
    done: bool,
    parse_errors: u32,
    parsed_any: bool,
    /// True when the most recently folded content block was `text`, false
    /// when it was `tool_use`. Claude Code's async-Task transcripts don't
    /// always tag the final assistant record `stop_reason: "end_turn"`, so
    /// this is the fallback signal an idle-timeout uses to tell "the
    /// sub-agent finished speaking" from "it's mid tool-call". See
    /// `infer_idle_outcome`.
    last_was_text: bool,
    /// Tool-use ids with no matching `tool_result` yet. Tracked separately
    /// from `tools`, which stops growing at `MAX_TOOLS` to bound the event
    /// payload; completion state must stay accurate past that cap, so it
    /// cannot be derived from the truncated list. Never sent on the wire.
    unresolved_tools: HashSet<String>,
}

fn next_idle_poll_interval(source: &TranscriptSource, current: Duration) -> Duration {
    match source {
        TranscriptSource::Host => POLL_INTERVAL,
        TranscriptSource::Container { .. } => {
            current.saturating_mul(2).min(CONTAINER_MAX_POLL_INTERVAL)
        }
    }
}

async fn run_tailer(
    agent_id: String,
    output_file: String,
    source: TranscriptSource,
    event_tx: Sender<Event>,
) {
    // Wait for the transcript to appear (the SDK writes it shortly after
    // the launch event). Bail to Error if it never shows. For a sandboxed
    // session this checks inside the container, not the host. Use monotonic
    // time so slow `source.exists()` execs count against `WAIT_FILE_FOR`.
    let wait_deadline = tokio::time::Instant::now() + WAIT_FILE_FOR;
    let mut wait_interval = POLL_INTERVAL;
    while !source.exists(&output_file).await {
        let now = tokio::time::Instant::now();
        if now >= wait_deadline {
            let _ = event_tx
                .send(completed(
                    agent_id,
                    BackgroundAgentStatus::Error,
                    Vec::new(),
                    None,
                    Some("sub-agent transcript never appeared".into()),
                ))
                .await;
            return;
        }
        let sleep_for = wait_interval.min(wait_deadline.saturating_duration_since(now));
        tokio::select! {
            _ = tokio::time::sleep(sleep_for) => {}
            _ = event_tx.closed() => return, // session gone
        }
        wait_interval = next_idle_poll_interval(&source, wait_interval);
    }

    let mut offset: u64 = 0;
    let mut line_buf: Vec<u8> = Vec::new();
    let mut snap = Snapshot::default();
    let mut last_progress: Option<tokio::time::Instant> = None;
    let mut last_growth = tokio::time::Instant::now();
    let mut stalled_emitted = false;
    let mut poll_interval = POLL_INTERVAL;

    loop {
        let grew =
            read_new_lines(&source, &output_file, &mut offset, &mut line_buf, &mut snap).await;
        let now = tokio::time::Instant::now();
        if grew {
            last_growth = now;
            stalled_emitted = false;
            poll_interval = POLL_INTERVAL;
        }

        if snap.done {
            // The explicit end_turn completion path. The idle timeout
            // below can also infer completion; see infer_idle_outcome.
            let warning = format_warning(&snap);
            let _ = event_tx
                .send(completed(
                    agent_id,
                    BackgroundAgentStatus::Completed,
                    snapshot_tools(&snap),
                    snap.result.clone(),
                    warning,
                ))
                .await;
            return;
        }

        let idle = now.saturating_duration_since(last_growth);
        if idle >= ABORT_AFTER {
            // Stopped tracking. No end_turn marker was ever seen, but the
            // transcript may still show the sub-agent actually finished;
            // see infer_idle_outcome.
            let (status, result, warning) = infer_idle_outcome(&snap);
            let _ = event_tx
                .send(completed(
                    agent_id,
                    status,
                    snapshot_tools(&snap),
                    result,
                    warning,
                ))
                .await;
            return;
        }

        let status = if idle >= STALL_AFTER {
            BackgroundAgentStatus::Stalled
        } else {
            BackgroundAgentStatus::Running
        };

        // Emit a throttled snapshot on real growth, or once when the
        // agent first transitions to Stalled so the panel reflects it.
        let throttle_ok = last_progress
            .map(|prev| now.saturating_duration_since(prev) >= PROGRESS_THROTTLE)
            .unwrap_or(true);
        let stall_edge = status == BackgroundAgentStatus::Stalled && !stalled_emitted;
        if (grew && throttle_ok) || stall_edge {
            if event_tx
                .send(progress(agent_id.clone(), status, &snap))
                .await
                .is_err()
            {
                return; // session gone
            }
            last_progress = Some(now);
            if stall_edge {
                stalled_emitted = true;
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(poll_interval) => {}
            _ = event_tx.closed() => return,
        }
        if !grew {
            poll_interval = next_idle_poll_interval(&source, poll_interval);
        }
    }
}

/// Read any bytes appended since `offset`, splitting on newlines and
/// folding complete JSONL records into `snap`. Returns true if the file
/// grew. A partial trailing line stays in `line_buf` (as raw bytes, so a
/// multi-byte UTF-8 sequence split across poll boundaries is not corrupted)
/// until its terminating `\n` arrives.
async fn read_new_lines(
    source: &TranscriptSource,
    path: &str,
    offset: &mut u64,
    line_buf: &mut Vec<u8>,
    snap: &mut Snapshot,
) -> bool {
    let chunk = source.read_from(path, *offset).await;
    if chunk.is_empty() {
        return false;
    }
    *offset += chunk.len() as u64;
    line_buf.extend_from_slice(&chunk);
    let mut pos = 0;
    while let Some(rel_nl) = line_buf[pos..].iter().position(|&b| b == b'\n') {
        let end = pos + rel_nl;
        let decoded = String::from_utf8_lossy(&line_buf[pos..end]);
        let line = decoded.trim();
        if !line.is_empty() {
            fold_line(line, snap);
        }
        pos = end + 1;
    }
    if pos > 0 {
        line_buf.drain(..pos);
    }
    if line_buf.len() > MAX_LINE_BUF_BYTES {
        line_buf.clear();
        snap.parse_errors += 1;
    }
    true
}

/// Parse one JSONL transcript line and fold it into the snapshot. Fully
/// defensive: any shape we don't recognize is ignored, not fatal.
/// Assistant lines carry `tool_use` (a tool call) and `text`; user lines
/// carry `tool_result` (the outcome), matched back by `tool_use_id`.
fn fold_line(line: &str, snap: &mut Snapshot) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        snap.parse_errors += 1;
        return;
    };
    let kind = v.get("type").and_then(|t| t.as_str());
    let Some(msg) = v.get("message") else {
        return;
    };
    let Some(blocks) = msg.get("content").and_then(|c| c.as_array()) else {
        return;
    };
    match kind {
        Some("assistant") => {
            snap.parsed_any = true;
            let end_turn = msg.get("stop_reason").and_then(|s| s.as_str()) == Some("end_turn");
            for block in blocks {
                match block.get("type").and_then(|t| t.as_str()) {
                    Some("tool_use") => fold_tool_use(block, snap),
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                            let preview = preview(text);
                            if !preview.is_empty() {
                                snap.last_text = Some(preview.clone());
                                snap.last_was_text = true;
                                if end_turn {
                                    snap.result = Some(preview);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if end_turn {
                snap.done = true;
            }
        }
        Some("user") => {
            for block in blocks {
                if block.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                    fold_tool_result(block, snap);
                }
            }
        }
        // attachment / system bookkeeping lines: ignore.
        _ => {}
    }
}

/// Record a tool call. Bumps the count and the unresolved set always;
/// appends a detailed entry only until the cap, so a huge sub-agent can't
/// bloat the event payload.
fn fold_tool_use(block: &serde_json::Value, snap: &mut Snapshot) {
    snap.tool_count += 1;
    snap.last_was_text = false;
    let name = block
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("tool")
        .to_string();
    snap.last_tool = Some(name.clone());
    let id = block
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or_default()
        .to_string();
    // Tracked past the cap: `tools` is truncated to bound the event
    // payload, but completion state must stay accurate for every call.
    // Omit missing/empty ids so an unkeyed tool_use can never poison
    // `infer_idle_outcome` into permanently reporting `Stalled`.
    if !id.is_empty() {
        snap.unresolved_tools.insert(id.clone());
    }
    if snap.tools.len() >= MAX_TOOLS {
        return;
    }
    let title = block.get("input").and_then(tool_title);
    snap.tools.push(ToolEntry {
        id,
        name,
        title,
        ok: None,
    });
}

/// Fill in a tool's outcome from its `tool_result`, matched by id, and
/// clear it from the unresolved set (which, unlike `tools`, is uncapped).
fn fold_tool_result(block: &serde_json::Value, snap: &mut Snapshot) {
    let Some(id) = block.get("tool_use_id").and_then(|i| i.as_str()) else {
        return;
    };
    let is_error = block
        .get("is_error")
        .and_then(|e| e.as_bool())
        .unwrap_or(false);
    snap.unresolved_tools.remove(id);
    if let Some(entry) = snap.tools.iter_mut().find(|t| t.id == id) {
        entry.ok = Some(!is_error);
    }
}

/// Pick a short label from a tool's input: the command, file path,
/// pattern, url, or description, whichever is present first.
fn tool_title(input: &serde_json::Value) -> Option<String> {
    for key in [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
    ] {
        if let Some(s) = input.get(key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(preview(s));
            }
        }
    }
    None
}

/// Convert the tracked tool entries into the wire shape (drops the
/// internal id used only for result matching).
fn snapshot_tools(snap: &Snapshot) -> Vec<crate::acp::state::BackgroundAgentTool> {
    snap.tools
        .iter()
        .map(|t| crate::acp::state::BackgroundAgentTool {
            name: t.name.clone(),
            title: t.title.clone(),
            ok: t.ok,
        })
        .collect()
}

/// First `TEXT_PREVIEW_CHARS` characters of `text`, trimmed, with an
/// ellipsis if truncated.
fn preview(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= TEXT_PREVIEW_CHARS {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(TEXT_PREVIEW_CHARS).collect();
    format!("{}…", head.trim_end())
}

/// A non-fatal note when the transcript was readable but we never parsed
/// a usable assistant record (likely an SDK format change).
fn format_warning(snap: &Snapshot) -> Option<String> {
    if !snap.parsed_any && snap.parse_errors > 0 {
        Some("sub-agent transcript format not recognized; details unavailable".into())
    } else {
        None
    }
}

/// Decide what an idle-timeout (`ABORT_AFTER`, no `end_turn` ever seen)
/// really means: a genuine hang, or a sub-agent that finished speaking and
/// simply stopped writing. Claude Code's async-Task transcripts don't
/// always tag the final assistant record `stop_reason: "end_turn"` (see
/// #3232), so a substantial final text block with no dangling tool call is
/// treated as done, not stalled. A tool call still awaiting its result
/// (`ok: None`) means the sub-agent was mid-action, never done.
fn infer_idle_outcome(snap: &Snapshot) -> (BackgroundAgentStatus, Option<String>, Option<String>) {
    let dangling_tool = !snap.unresolved_tools.is_empty();
    if snap.last_was_text && snap.last_text.is_some() && !dangling_tool {
        (
            BackgroundAgentStatus::Completed,
            snap.last_text.clone(),
            Some("no explicit end_turn marker; completion inferred from final text".into()),
        )
    } else {
        (
            BackgroundAgentStatus::Stalled,
            snap.result.clone(),
            Some("no transcript activity; stopped tracking".into()),
        )
    }
}

fn progress(agent_id: String, status: BackgroundAgentStatus, snap: &Snapshot) -> Event {
    Event::BackgroundAgentProgress {
        agent_id,
        status,
        tool_count: snap.tool_count,
        tools: snapshot_tools(snap),
        last_tool: snap.last_tool.clone(),
        last_text: snap.last_text.clone(),
        at: Utc::now(),
    }
}

fn completed(
    agent_id: String,
    status: BackgroundAgentStatus,
    tools: Vec<crate::acp::state::BackgroundAgentTool>,
    result: Option<String>,
    warning: Option<String>,
) -> Event {
    Event::BackgroundAgentCompleted {
        agent_id,
        status,
        tools,
        result,
        warning,
        ended_at: Utc::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host read path returns only bytes appended since `offset`, and
    /// `read_new_lines` folds each complete line while a partial trailing
    /// line waits for the next poll. This is the same offset contract the
    /// container `tail -c +N` path mirrors, so pinning it here guards both.
    #[tokio::test]
    async fn host_read_new_lines_reads_from_offset_and_buffers_partials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let path_str = path.to_string_lossy().to_string();
        let source = TranscriptSource::Host;

        let line =
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#;
        // First write ends mid-line (no trailing newline): nothing folds yet.
        tokio::fs::write(&path, line).await.unwrap();
        let mut offset = 0u64;
        let mut buf = Vec::new();
        let mut snap = Snapshot::default();
        assert!(read_new_lines(&source, &path_str, &mut offset, &mut buf, &mut snap).await);
        assert_eq!(snap.tool_count, 0, "a partial line must not fold");
        assert_eq!(offset, line.len() as u64);

        // Append the newline plus a second full line; the read starts at the
        // saved offset, so the first line completes and the second folds too.
        tokio::fs::write(&path, format!("{line}\n{line}\n"))
            .await
            .unwrap();
        assert!(read_new_lines(&source, &path_str, &mut offset, &mut buf, &mut snap).await);
        assert_eq!(snap.tool_count, 2);

        // No growth → no new bytes → false, offset unchanged.
        let before = offset;
        assert!(!read_new_lines(&source, &path_str, &mut offset, &mut buf, &mut snap).await);
        assert_eq!(offset, before);
    }

    #[test]
    fn fold_counts_tools_and_tracks_last_text() {
        let mut snap = Snapshot::default();
        fold_line(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash"}]}}"#,
            &mut snap,
        );
        fold_line(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"working on it"}]}}"#,
            &mut snap,
        );
        assert_eq!(snap.tool_count, 1);
        assert_eq!(snap.last_tool.as_deref(), Some("Bash"));
        assert_eq!(snap.last_text.as_deref(), Some("working on it"));
        assert!(!snap.done);
    }

    #[test]
    fn fold_captures_tool_entries_with_titles_and_results() {
        let mut snap = Snapshot::default();
        fold_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls -la","description":"list"}}]}}"#,
            &mut snap,
        );
        fold_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"src/main.rs"}}]}}"#,
            &mut snap,
        );
        // tool_result for t1 (success) and t2 (error) arrive on user lines.
        fold_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":false}]}}"#,
            &mut snap,
        );
        fold_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true}]}}"#,
            &mut snap,
        );
        let tools = snapshot_tools(&snap);
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].name, "Bash");
        assert_eq!(tools[0].title.as_deref(), Some("ls -la"));
        assert_eq!(tools[0].ok, Some(true));
        assert_eq!(tools[1].name, "Read");
        assert_eq!(tools[1].title.as_deref(), Some("src/main.rs"));
        assert_eq!(tools[1].ok, Some(false));
        assert_eq!(snap.tool_count, 2);
    }

    #[test]
    fn fold_marks_done_and_result_on_end_turn() {
        let mut snap = Snapshot::default();
        fold_line(
            r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"final answer"}]}}"#,
            &mut snap,
        );
        assert!(snap.done);
        assert_eq!(snap.result.as_deref(), Some("final answer"));
    }

    #[test]
    fn fold_skips_non_assistant_and_attachment_lines() {
        let mut snap = Snapshot::default();
        fold_line(
            r#"{"type":"user","message":{"content":"prompt"}}"#,
            &mut snap,
        );
        fold_line(r#"{"attachment":{"type":"skill_listing"}}"#, &mut snap);
        assert_eq!(snap.tool_count, 0);
        assert!(!snap.done);
        assert!(!snap.parsed_any);
    }

    #[test]
    fn fold_counts_parse_errors_without_panicking() {
        let mut snap = Snapshot::default();
        fold_line("not json at all", &mut snap);
        assert_eq!(snap.parse_errors, 1);
        assert!(!snap.parsed_any);
        assert!(format_warning(&snap).is_some());
    }

    #[test]
    fn preview_truncates_long_text() {
        let long = "x".repeat(TEXT_PREVIEW_CHARS + 50);
        let p = preview(&long);
        assert!(p.ends_with('…'));
        assert!(p.chars().count() <= TEXT_PREVIEW_CHARS + 1);
    }

    /// #3232: Claude Code's async-Task transcripts don't always tag the
    /// final assistant record `stop_reason: "end_turn"`. `infer_idle_outcome`
    /// is what an `ABORT_AFTER` idle-timeout falls back on to tell a
    /// sub-agent that actually finished from one genuinely hung.
    #[test]
    fn infer_idle_outcome_distinguishes_finished_from_hung() {
        // (lines, expected status, expected result, warning substring, case)
        #[allow(clippy::type_complexity)]
        let cases: Vec<(Vec<&str>, BackgroundAgentStatus, Option<&str>, &str, &str)> = vec![
            (
                vec![
                    r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash"}]}}"#,
                    r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":false}]}}"#,
                    r#"{"type":"assistant","message":{"stop_reason":null,"content":[{"type":"text","text":"final report"}]}}"#,
                ],
                BackgroundAgentStatus::Completed,
                Some("final report"),
                "completion inferred from final text",
                "final text block, no dangling tool, no end_turn marker: genuinely done (#3232)",
            ),
            (
                vec![
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working on it"}]}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash"}]}}"#,
                ],
                BackgroundAgentStatus::Stalled,
                None,
                "no transcript activity",
                "last content is a tool call still awaiting its result: genuinely hung",
            ),
            (
                vec![
                    r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash"},{"type":"text","text":"spoke after the call"}]}}"#,
                ],
                BackgroundAgentStatus::Stalled,
                None,
                "no transcript activity",
                "text after an unresolved tool call: still mid-action, not done",
            ),
            (
                vec!["not json at all"],
                BackgroundAgentStatus::Stalled,
                None,
                "no transcript activity",
                "nothing parsed at all: genuinely hung",
            ),
        ];
        for (lines, expected_status, expected_result, warn_contains, desc) in cases {
            let mut snap = Snapshot::default();
            for line in lines {
                fold_line(line, &mut snap);
            }
            let (status, result, warning) = infer_idle_outcome(&snap);
            assert_eq!(status, expected_status, "{desc}");
            assert_eq!(result.as_deref(), expected_result, "result for: {desc}");
            let warning = warning.unwrap_or_default();
            assert!(
                warning.contains(warn_contains),
                "warning for {desc}: expected {warn_contains:?}, got {warning:?}"
            );
        }
    }

    /// `tools` stops growing at `MAX_TOOLS` to bound the event payload, so
    /// completion state cannot be read off it: a call issued past the cap
    /// would be invisible and a trailing text block would wrongly infer
    /// `Completed`. `unresolved_tools` is uncapped for exactly this reason.
    #[test]
    fn infer_idle_outcome_sees_unresolved_tool_past_the_display_cap() {
        let mut snap = Snapshot::default();
        for i in 0..=MAX_TOOLS {
            fold_line(
                &format!(
                    r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"t{i}","name":"Bash"}}]}}}}"#
                ),
                &mut snap,
            );
        }
        // Resolve every call the capped display list actually holds, so the
        // only unresolved one is the call past the cap.
        for i in 0..MAX_TOOLS {
            fold_line(
                &format!(
                    r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t{i}","is_error":false}}]}}}}"#
                ),
                &mut snap,
            );
        }
        fold_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"all done"}]}}"#,
            &mut snap,
        );

        assert_eq!(snap.tools.len(), MAX_TOOLS, "display list stays capped");
        assert!(
            snap.tools.iter().all(|t| t.ok.is_some()),
            "every tool in the capped list is resolved, so the cap hides the dangling one"
        );
        assert_eq!(snap.tool_count as usize, MAX_TOOLS + 1);
        let (status, ..) = infer_idle_outcome(&snap);
        assert_eq!(
            status,
            BackgroundAgentStatus::Stalled,
            "a tool call past the display cap is still unresolved, so not done"
        );
    }

    #[test]
    fn container_idle_poll_interval_backs_off_and_caps() {
        let container = TranscriptSource::Container {
            runtime: "docker",
            container: "aoe-test".into(),
        };
        let d1 = next_idle_poll_interval(&container, POLL_INTERVAL);
        assert_eq!(d1, Duration::from_secs(1));
        let d2 = next_idle_poll_interval(&container, d1);
        assert_eq!(d2, Duration::from_secs(2));
        let d3 = next_idle_poll_interval(&container, d2);
        assert_eq!(d3, Duration::from_secs(2));

        // Host reads stay at the fixed 500ms cadence.
        assert_eq!(
            next_idle_poll_interval(&TranscriptSource::Host, POLL_INTERVAL),
            POLL_INTERVAL
        );
    }

    #[test]
    fn tool_use_without_id_does_not_poison_infer_idle_outcome() {
        let mut snap = Snapshot::default();
        fold_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            &mut snap,
        );
        fold_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"all finished"}]}}"#,
            &mut snap,
        );
        assert!(snap.unresolved_tools.is_empty());
        let (status, result, _) = infer_idle_outcome(&snap);
        assert_eq!(status, BackgroundAgentStatus::Completed);
        assert_eq!(result.as_deref(), Some("all finished"));
    }

    #[tokio::test]
    async fn multibyte_utf8_split_across_poll_chunks_parses_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("utf8.jsonl");
        let path_str = path.to_string_lossy().to_string();
        let source = TranscriptSource::Host;

        let full =
            "{\"type\":\"assistant\",\"message\":{\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"done 🚀 日本語\"}]}}\n";
        let bytes = full.as_bytes();
        // Split right in the middle of the 4-byte emoji '🚀'.
        let rocket_pos = full.find('🚀').unwrap();
        let split_at = rocket_pos + 2;

        tokio::fs::write(&path, &bytes[..split_at]).await.unwrap();
        let mut offset = 0u64;
        let mut buf = Vec::new();
        let mut snap = Snapshot::default();
        assert!(read_new_lines(&source, &path_str, &mut offset, &mut buf, &mut snap).await);
        assert!(!snap.done);

        tokio::fs::write(&path, bytes).await.unwrap();
        assert!(read_new_lines(&source, &path_str, &mut offset, &mut buf, &mut snap).await);
        assert!(snap.done);
        assert_eq!(snap.result.as_deref(), Some("done 🚀 日本語"));
    }
}
