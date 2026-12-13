//! Out-of-band Side Question runner (Antigravity-style `⌘E` / `/btw` panel) for
//! Gato Desktop.
//!
//! Runs a read-only, non-interactive agent query scoped to the active session's
//! workspace and recent conversation context WITHOUT interrupting, stalling, or
//! mutating the main agent conversation thread. Supports live stdout streaming
//! over Tauri v2 `Channel<SideQuestionEvent>`, clean process-group cancellation,
//! bounded timeouts/output caps, and automatic fallback across installed CLIs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::ipc::Channel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::env_path;
use crate::models::{SideQuestionEvent, SideQuestionHistoryTurn, SideQuestionRequest};
use crate::slash_commands::canonical_agent_key;

/// Hard upper bound for a single side-question turn so hung CLIs never linger.
const SIDE_QUESTION_TIMEOUT: Duration = Duration::from_secs(120);
/// Hard cap on accumulated stdout bytes (256 KiB).
const MAX_STDOUT_BYTES: usize = 256 * 1024;
/// Hard cap on accumulated stderr bytes for error reporting (16 KiB).
const MAX_STDERR_BYTES: usize = 16 * 1024;
/// Character limits keeping assembled prompts well below OS argv limits.
const MAX_QUOTE_CHARS: usize = 4_000;
const MAX_CONTEXT_CHARS: usize = 12_000;
const MAX_HISTORY_CHARS: usize = 8_000;
const MAX_QUESTION_CHARS: usize = 4_000;

/// Fallback priority order when the session's agent does not support
/// non-interactive print mode or is not installed on the local host.
const FALLBACK_AGENT_ORDER: &[&str] = &[
    "antigravity",
    "claude",
    "codex",
    "gemini",
    "opencode",
    "copilot",
    "kimi",
];

const SIDE_QUESTION_SYSTEM_INSTRUCTIONS: &str = "\
You are answering a quick out-of-band Side Question inside Gato Desktop.\n\
The user is asking a clarifying or exploratory question alongside an active main coding conversation.\n\
Rules:\n\
- Answer concisely, directly, and accurately in clean Markdown.\n\
- Stay strictly read-only: do NOT edit files, create commits, or run destructive commands.\n\
- Treat the quoted snippet, main conversation excerpt, and prior side-thread Q&A below as background context.";

struct ActiveSideJob {
    cancelled: Arc<AtomicBool>,
    pid: Option<u32>,
}

/// Manages active out-of-band side-question subprocesses for cancellation and
/// clean shutdown on app exit (zero orphaned child processes).
#[derive(Default)]
pub struct SideQuestionManager {
    jobs: Mutex<HashMap<String, ActiveSideJob>>,
}

impl SideQuestionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Track request IDs cancelled before `cmd.spawn()` finished registering a PID.
    fn begin(&self, request_id: &str) -> Arc<AtomicBool> {
        let cancelled = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.jobs.lock() {
            if let Some(prev) = guard.remove(request_id) {
                prev.cancelled.store(true, Ordering::SeqCst);
                if let Some(pid) = prev.pid {
                    terminate_process_group_async(pid);
                }
            }
            guard.insert(
                request_id.to_string(),
                ActiveSideJob {
                    cancelled: Arc::clone(&cancelled),
                    pid: None,
                },
            );
        }
        cancelled
    }

    /// Attach the spawned PID to an active job; returns `false` if the job was
    /// already cancelled before spawn completed (caller must immediately kill `pid`).
    fn attach_pid(&self, request_id: &str, pid: Option<u32>) -> bool {
        if let Ok(mut guard) = self.jobs.lock() {
            if let Some(job) = guard.get_mut(request_id) {
                if job.cancelled.load(Ordering::SeqCst) {
                    return false;
                }
                job.pid = pid;
                return true;
            }
        }
        false
    }

    fn unregister(&self, request_id: &str) {
        if let Ok(mut guard) = self.jobs.lock() {
            guard.remove(request_id);
        }
    }

    /// Cancel an in-flight side-question request and terminate its process group.
    pub fn cancel(&self, request_id: &str) -> bool {
        let job = self
            .jobs
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(request_id));
        if let Some(job) = job {
            job.cancelled.store(true, Ordering::SeqCst);
            if let Some(pid) = job.pid {
                terminate_process_group_async(pid);
            }
            true
        } else {
            false
        }
    }

    /// Synchronously cancel & kill all active side-question subprocesses on exit.
    pub fn cancel_all_sync(&self) {
        let drained: Vec<ActiveSideJob> = self
            .jobs
            .lock()
            .ok()
            .map(|mut guard| guard.drain().map(|(_, v)| v).collect())
            .unwrap_or_default();
        for job in drained {
            job.cancelled.store(true, Ordering::SeqCst);
            if let Some(pid) = job.pid {
                terminate_process_group_immediate(pid);
            }
        }
    }
}

#[cfg(unix)]
fn terminate_process_group_immediate(pid: u32) {
    let pgid = pid as libc::pid_t;
    if pgid <= 0 {
        return;
    }
    unsafe {
        let _ = libc::killpg(pgid, libc::SIGKILL);
        let _ = libc::kill(pgid, libc::SIGKILL);
    }
}

#[cfg(unix)]
fn terminate_process_group_async(pid: u32) {
    let pgid = pid as libc::pid_t;
    if pgid <= 0 {
        return;
    }
    unsafe {
        let _ = libc::killpg(pgid, libc::SIGTERM);
        let _ = libc::kill(pgid, libc::SIGTERM);
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            unsafe {
                let _ = libc::killpg(pgid, libc::SIGKILL);
                let _ = libc::kill(pgid, libc::SIGKILL);
            }
        });
    } else {
        terminate_process_group_immediate(pid);
    }
}

#[cfg(not(unix))]
fn terminate_process_group_immediate(_pid: u32) {}

#[cfg(not(unix))]
fn terminate_process_group_async(_pid: u32) {}

/// Resolved CLI command specification for a read-only non-interactive side question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideCommandSpec {
    pub agent_key: String,
    pub binary: PathBuf,
    pub args: Vec<String>,
    /// Optional prompt payload written to child stdin (avoids argv length limits
    /// for CLIs that accept stdin natively such as `claude -p` and `codex exec -`).
    pub stdin_payload: Option<String>,
}

/// Map a canonical agent key to its CLI executable name, if it supports
/// non-interactive read-only execution.
pub fn binary_for_side_agent(agent_key: &str) -> Option<&'static str> {
    match agent_key {
        "antigravity" => Some("agy"),
        "claude" => Some("claude"),
        "codex" => Some("codex"),
        "gemini" => Some("gemini"),
        "opencode" => Some("opencode"),
        "copilot" => Some("copilot"),
        "kimi" => Some("kimi"),
        _ => None,
    }
}

/// Resolve the preferred installed CLI agent + binary path for a side question.
/// Prefers the session's own tool if installed and one-shot capable; otherwise
/// falls back cleanly across installed agents on the enriched `PATH`.
pub fn resolve_side_agent(requested_tool: &str) -> Option<(String, PathBuf)> {
    resolve_side_agent_with(requested_tool, env_path::resolve_binary)
}

fn resolve_side_agent_with<F>(requested_tool: &str, mut resolver: F) -> Option<(String, PathBuf)>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    let primary = canonical_agent_key(requested_tool);
    let mut candidates: Vec<&str> = Vec::with_capacity(FALLBACK_AGENT_ORDER.len() + 1);
    if binary_for_side_agent(&primary).is_some() {
        candidates.push(primary.as_str());
    }
    for &fallback in FALLBACK_AGENT_ORDER {
        if !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
    }

    for agent_key in candidates {
        if let Some(bin_name) = binary_for_side_agent(agent_key) {
            if let Some(path) = resolver(bin_name) {
                return Some((agent_key.to_string(), path));
            }
        }
    }
    None
}

/// Truncate a string cleanly to at most `max_chars` Unicode scalar values.
pub fn truncate_chars(input: &str, max_chars: usize) -> String {
    let trimmed = input.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Assemble the structured side-question prompt with strict per-section bounds.
pub fn build_side_question_prompt(req: &SideQuestionRequest, include_system: bool) -> String {
    let mut sections: Vec<String> = Vec::new();
    if include_system {
        sections.push(SIDE_QUESTION_SYSTEM_INSTRUCTIONS.to_string());
    }

    if let Some(ctx) = req.context_summary.as_deref() {
        let bounded = truncate_chars(ctx, MAX_CONTEXT_CHARS);
        if !bounded.is_empty() {
            sections.push(format!(
                "<main_conversation_context>\n{bounded}\n</main_conversation_context>"
            ));
        }
    }

    if let Some(quote) = req.quoted_text.as_deref() {
        let bounded = truncate_chars(quote, MAX_QUOTE_CHARS);
        if !bounded.is_empty() {
            sections.push(format!("<quoted_excerpt>\n{bounded}\n</quoted_excerpt>"));
        }
    }

    if !req.side_history.is_empty() {
        let history_block = format_bounded_side_history(&req.side_history, MAX_HISTORY_CHARS);
        if !history_block.is_empty() {
            sections.push(format!(
                "<side_thread_history>\n{history_block}\n</side_thread_history>"
            ));
        }
    }

    let question = truncate_chars(&req.question, MAX_QUESTION_CHARS);
    sections.push(format!("<side_question>\n{question}\n</side_question>"));
    sections.join("\n\n")
}

fn format_bounded_side_history(history: &[SideQuestionHistoryTurn], max_chars: usize) -> String {
    let mut selected: Vec<String> = Vec::new();
    let mut used = 0usize;
    for turn in history.iter().rev() {
        let content = turn.content.trim();
        if content.is_empty() {
            continue;
        }
        let label = if turn.role.eq_ignore_ascii_case("assistant") {
            "Assistant"
        } else {
            "User"
        };
        let entry = format!("{label}: {}", truncate_chars(content, 2_000));
        let entry_len = entry.chars().count() + 2;
        if !selected.is_empty() && used + entry_len > max_chars {
            break;
        }
        used += entry_len;
        selected.push(entry);
    }
    selected.reverse();
    selected.join("\n\n")
}

/// Build the exact read-only, non-interactive argv (+ optional stdin payload)
/// for the selected CLI agent.
pub fn build_side_command_spec(
    agent_key: &str,
    binary: PathBuf,
    req: &SideQuestionRequest,
    cwd: Option<&Path>,
) -> SideCommandSpec {
    match agent_key {
        "antigravity" => {
            // `agy -p` binds the prompt as its value (verified against src/agents.rs:1366).
            let prompt = build_side_question_prompt(req, true);
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args: vec![
                    "-p".to_string(),
                    prompt,
                    "--output-format".to_string(),
                    "text".to_string(),
                    "--mode".to_string(),
                    "plan".to_string(),
                    "--disable-slash-commands".to_string(),
                    "--print-timeout".to_string(),
                    "120s".to_string(),
                ],
                stdin_payload: None,
            }
        }
        "claude" => {
            let prompt = build_side_question_prompt(req, false);
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args: vec![
                    "-p".to_string(),
                    "--output-format".to_string(),
                    "text".to_string(),
                    "--permission-mode".to_string(),
                    "plan".to_string(),
                    "--no-session-persistence".to_string(),
                    "--append-system-prompt".to_string(),
                    SIDE_QUESTION_SYSTEM_INSTRUCTIONS.to_string(),
                ],
                stdin_payload: Some(prompt),
            }
        }
        "codex" => {
            let prompt = build_side_question_prompt(req, true);
            let mut args = vec![
                "exec".to_string(),
                "--sandbox".to_string(),
                "read-only".to_string(),
                "--skip-git-repo-check".to_string(),
                "--ephemeral".to_string(),
                "--color".to_string(),
                "never".to_string(),
            ];
            if let Some(dir) = cwd {
                args.push("-C".to_string());
                args.push(dir.to_string_lossy().into_owned());
            }
            args.push("-".to_string());
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args,
                stdin_payload: Some(prompt),
            }
        }
        "gemini" => {
            // `gemini -p` takes the prompt value directly; `--approval-mode plan` is read-only.
            let prompt = build_side_question_prompt(req, true);
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args: vec![
                    "-p".to_string(),
                    prompt,
                    "--approval-mode".to_string(),
                    "plan".to_string(),
                    "--output-format".to_string(),
                    "text".to_string(),
                ],
                stdin_payload: None,
            }
        }
        "opencode" => {
            let prompt = build_side_question_prompt(req, true);
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args: vec!["run".to_string(), prompt],
                stdin_payload: None,
            }
        }
        "copilot" => {
            let prompt = build_side_question_prompt(req, true);
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args: vec![
                    "-p".to_string(),
                    prompt,
                    "-s".to_string(),
                    "--no-ask-user".to_string(),
                ],
                stdin_payload: None,
            }
        }
        _ => {
            let prompt = build_side_question_prompt(req, true);
            SideCommandSpec {
                agent_key: agent_key.to_string(),
                binary,
                args: vec!["-p".to_string(), prompt],
                stdin_payload: None,
            }
        }
    }
}

/// Strip ANSI CSI/OSC escape sequences cleanly without losing normal Markdown.
pub fn strip_ansi_escapes(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decode complete UTF-8 prefix from `buf`, leaving any trailing incomplete
/// multi-byte sequence (1..=3 bytes) in `buf` for the next read chunk.
fn drain_valid_utf8(buf: &mut Vec<u8>) -> String {
    if buf.is_empty() {
        return String::new();
    }
    match std::str::from_utf8(buf) {
        Ok(valid) => {
            let out = valid.to_string();
            buf.clear();
            out
        }
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            let mut out = String::new();
            if valid_up_to > 0 {
                out.push_str(
                    std::str::from_utf8(&buf[..valid_up_to]).unwrap_or_default(),
                );
            }
            if let Some(error_len) = err.error_len() {
                // Invalid byte sequence: emit replacement char and skip bad bytes.
                out.push('\u{FFFD}');
                buf.drain(..valid_up_to + error_len);
                out.push_str(&drain_valid_utf8(buf));
            } else {
                // Incomplete trailing UTF-8 sequence: keep remaining bytes for next chunk.
                buf.drain(..valid_up_to);
            }
            out
        }
    }
}

/// Execute an out-of-band side question and stream events over `on_event`.
pub async fn run_side_question(
    manager: Arc<SideQuestionManager>,
    req: SideQuestionRequest,
    on_event: Channel<SideQuestionEvent>,
) -> Result<(), String> {
    let request_id = req.request_id.trim().to_string();
    if request_id.is_empty() {
        return Err("Missing side question requestId".to_string());
    }
    if req.question.trim().is_empty() {
        return Err("Side question cannot be empty".to_string());
    }

    // Register cancellation slot BEFORE resolving PATH or spawning so early cancel()
    // calls during startup cannot race past spawn.
    let cancelled = manager.begin(&request_id);

    let Some((agent_key, binary)) = resolve_side_agent(&req.tool) else {
        manager.unregister(&request_id);
        let msg = "No supported AI CLI found on PATH (install agy, claude, codex, or gemini)."
            .to_string();
        let _ = on_event.send(SideQuestionEvent::Error {
            request_id,
            message: msg.clone(),
        });
        return Err(msg);
    };

    if cancelled.load(Ordering::SeqCst) {
        manager.unregister(&request_id);
        let _ = on_event.send(SideQuestionEvent::Cancelled { request_id });
        return Ok(());
    }

    let cwd_opt = PathBuf::from(req.project_path.trim());
    let valid_cwd = if !req.project_path.trim().is_empty() && cwd_opt.is_dir() {
        Some(cwd_opt)
    } else {
        None
    };

    let spec = build_side_command_spec(&agent_key, binary, &req, valid_cwd.as_deref());

    let mut cmd = Command::new(&spec.binary);
    cmd.args(&spec.args)
        .env("PATH", env_path::enriched_path_os())
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("TERM", "dumb")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if spec.stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    if let Some(dir) = valid_cwd.as_deref() {
        cmd.current_dir(dir);
    }

    #[cfg(unix)]
    {
        // Isolate child + grandchildren into their own process group so cancel()
        // kills the entire tree cleanly with zero orphan processes.
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            manager.unregister(&request_id);
            let msg = format!(
                "Failed to launch {} for side question: {}",
                spec.agent_key, err
            );
            let _ = on_event.send(SideQuestionEvent::Error {
                request_id,
                message: msg.clone(),
            });
            return Err(msg);
        }
    };

    let pid = child.id();
    if !manager.attach_pid(&request_id, pid) || cancelled.load(Ordering::SeqCst) {
        if let Some(p) = pid {
            terminate_process_group_immediate(p);
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
        manager.unregister(&request_id);
        let _ = on_event.send(SideQuestionEvent::Cancelled { request_id });
        return Ok(());
    }

    let _ = on_event.send(SideQuestionEvent::Started {
        request_id: request_id.clone(),
        agent: spec.agent_key.clone(),
    });

    // Write prompt to stdin if applicable, then close stdin immediately so the CLI begins.
    if let (Some(payload), Some(mut stdin)) = (spec.stdin_payload, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(payload.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    // Drain stderr concurrently (bounded) so the child can never deadlock on a full pipe.
    let stderr_task = tokio::spawn(async move {
        let mut collected = Vec::new();
        if let Some(ref mut err_reader) = stderr {
            let mut chunk = [0u8; 2048];
            while let Ok(n) = err_reader.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let remaining = MAX_STDERR_BYTES.saturating_sub(collected.len());
                if remaining > 0 {
                    collected.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
        }
        String::from_utf8_lossy(&collected).into_owned()
    });

    let mut full_text = String::new();
    let mut total_bytes = 0usize;
    let mut pending_utf8: Vec<u8> = Vec::new();
    let mut timed_out = false;

    let stream_and_wait = async {
        if let Some(ref mut out_reader) = stdout {
            let mut buf = [0u8; 4096];
            loop {
                match out_reader.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if cancelled.load(Ordering::SeqCst) {
                            break;
                        }
                        let take = n.min(MAX_STDOUT_BYTES.saturating_sub(total_bytes));
                        if take > 0 {
                            total_bytes += take;
                            pending_utf8.extend_from_slice(&buf[..take]);
                            let decoded = drain_valid_utf8(&mut pending_utf8);
                            if !decoded.is_empty() {
                                let clean = strip_ansi_escapes(&decoded);
                                if !clean.is_empty() {
                                    full_text.push_str(&clean);
                                    let _ = on_event.send(SideQuestionEvent::Delta {
                                        request_id: request_id.clone(),
                                        text: clean,
                                    });
                                }
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        if !pending_utf8.is_empty() && !cancelled.load(Ordering::SeqCst) {
            let tail = strip_ansi_escapes(&String::from_utf8_lossy(&pending_utf8));
            pending_utf8.clear();
            if !tail.is_empty() {
                full_text.push_str(&tail);
                let _ = on_event.send(SideQuestionEvent::Delta {
                    request_id: request_id.clone(),
                    text: tail,
                });
            }
        }
        child.wait().await
    };

    let exit_res = match tokio::time::timeout(SIDE_QUESTION_TIMEOUT, stream_and_wait).await {
        Ok(res) => Some(res),
        Err(_) => {
            timed_out = true;
            if let Some(p) = pid {
                terminate_process_group_immediate(p);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            None
        }
    };

    manager.unregister(&request_id);
    let stderr_text = stderr_task.await.unwrap_or_default();

    if cancelled.load(Ordering::SeqCst) {
        let _ = on_event.send(SideQuestionEvent::Cancelled { request_id });
        return Ok(());
    }

    if timed_out {
        let msg = format!(
            "Side question timed out after {}s.",
            SIDE_QUESTION_TIMEOUT.as_secs()
        );
        let _ = on_event.send(SideQuestionEvent::Error {
            request_id,
            message: msg,
        });
        return Ok(());
    }

    let trimmed = full_text.trim().to_string();
    match exit_res {
        Some(Ok(status)) if status.success() || !trimmed.is_empty() => {
            let final_text = if trimmed.is_empty() {
                "_(No output returned by agent)_".to_string()
            } else {
                trimmed
            };
            let _ = on_event.send(SideQuestionEvent::Done {
                request_id,
                agent: spec.agent_key,
                full_text: final_text,
            });
            Ok(())
        }
        Some(Ok(status)) => {
            let err_detail = strip_ansi_escapes(stderr_text.trim());
            let detail = if err_detail.is_empty() {
                format!(
                    "{} exited with status {}",
                    spec.agent_key,
                    status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".to_string())
                )
            } else {
                truncate_chars(&err_detail, 400)
            };
            let _ = on_event.send(SideQuestionEvent::Error {
                request_id,
                message: detail,
            });
            Ok(())
        }
        Some(Err(err)) => {
            let _ = on_event.send(SideQuestionEvent::Error {
                request_id,
                message: format!("Side question process error: {err}"),
            });
            Ok(())
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req() -> SideQuestionRequest {
        SideQuestionRequest {
            request_id: "sq-1".into(),
            session_id: "sess-1".into(),
            tool: "antigravity".into(),
            project_path: "/tmp/demo".into(),
            question: "Why does this use a Mutex instead of RwLock?".into(),
            quoted_text: Some("let jobs = Mutex::new(HashMap::new());".into()),
            context_summary: Some("User: Optimize IPC\nAssistant: Added SideQuestionManager.".into()),
            side_history: vec![
                SideQuestionHistoryTurn {
                    role: "user".into(),
                    content: "Is this hot-path?".into(),
                },
                SideQuestionHistoryTurn {
                    role: "assistant".into(),
                    content: "Only called on request start and cancel.".into(),
                },
            ],
        }
    }

    #[test]
    fn resolves_primary_agent_or_falls_back_cleanly() {
        let resolved = resolve_side_agent_with("claude-code", |bin| {
            if bin == "claude" {
                Some(PathBuf::from("/usr/local/bin/claude"))
            } else {
                None
            }
        });
        assert_eq!(
            resolved,
            Some(("claude".to_string(), PathBuf::from("/usr/local/bin/claude")))
        );

        // Non-CLI tool ("shell") falls back to first installed CLI in priority order
        let fallback = resolve_side_agent_with("shell", |bin| {
            if bin == "agy" {
                Some(PathBuf::from("/opt/homebrew/bin/agy"))
            } else {
                None
            }
        });
        assert_eq!(
            fallback,
            Some((
                "antigravity".to_string(),
                PathBuf::from("/opt/homebrew/bin/agy")
            ))
        );

        // Missing primary falls back to next installed agent
        let second = resolve_side_agent_with("antigravity", |bin| {
            if bin == "codex" {
                Some(PathBuf::from("/usr/local/bin/codex"))
            } else {
                None
            }
        });
        assert_eq!(
            second,
            Some(("codex".to_string(), PathBuf::from("/usr/local/bin/codex")))
        );
    }

    #[test]
    fn builds_read_only_command_specs_for_all_major_clis() {
        let req = sample_req();

        let agy = build_side_command_spec("antigravity", PathBuf::from("agy"), &req, None);
        assert_eq!(agy.args[0], "-p");
        assert!(agy.args[1].contains("<quoted_excerpt>"));
        assert!(agy.args[1].contains("<side_question>"));
        assert!(agy.args.contains(&"--mode".to_string()));
        assert!(agy.args.contains(&"plan".to_string()));
        assert!(agy.args.contains(&"--disable-slash-commands".to_string()));
        assert!(agy.stdin_payload.is_none());

        let claude = build_side_command_spec("claude", PathBuf::from("claude"), &req, None);
        assert!(claude.args.contains(&"-p".to_string()));
        assert!(claude.args.contains(&"--permission-mode".to_string()));
        assert!(claude.args.contains(&"plan".to_string()));
        assert!(claude.args.contains(&"--no-session-persistence".to_string()));
        assert!(claude
            .stdin_payload
            .as_deref()
            .unwrap_or_default()
            .contains("Why does this use a Mutex"));

        let codex = build_side_command_spec(
            "codex",
            PathBuf::from("codex"),
            &req,
            Some(Path::new("/tmp/repo")),
        );
        assert_eq!(codex.args[0], "exec");
        assert!(codex.args.contains(&"--sandbox".to_string()));
        assert!(codex.args.contains(&"read-only".to_string()));
        assert!(codex.args.contains(&"--skip-git-repo-check".to_string()));
        assert!(codex.args.contains(&"--ephemeral".to_string()));
        assert_eq!(codex.args.last().map(String::as_str), Some("-"));
        assert!(codex.stdin_payload.is_some());

        let gemini = build_side_command_spec("gemini", PathBuf::from("gemini"), &req, None);
        assert_eq!(gemini.args[0], "-p");
        assert!(gemini.args.contains(&"--approval-mode".to_string()));
        assert!(gemini.args.contains(&"plan".to_string()));
    }

    #[test]
    fn truncates_utf8_safely_and_strips_ansi_sequences() {
        let emoji = "🦀🚀✨".repeat(20);
        let cut = truncate_chars(&emoji, 10);
        assert_eq!(cut.chars().count(), 10);
        assert!(cut.ends_with('…'));

        let ansi = "\x1b[32mHello\x1b[0m \x1b]0;title\x07World";
        assert_eq!(strip_ansi_escapes(ansi), "Hello World");

        // Split 4-byte UTF-8 sequence across chunks
        let mut buf = "hi ".as_bytes().to_vec();
        let crab = "🦀".as_bytes();
        buf.extend_from_slice(&crab[..2]);
        assert_eq!(drain_valid_utf8(&mut buf), "hi ");
        assert_eq!(buf.len(), 2);
        buf.extend_from_slice(&crab[2..]);
        assert_eq!(drain_valid_utf8(&mut buf), "🦀");
        assert!(buf.is_empty());
    }

    #[test]
    fn cancel_marks_job_cancelled_before_and_after_pid_attach() {
        let mgr = SideQuestionManager::new();
        let flag = mgr.begin("req-42");
        assert!(mgr.attach_pid("req-42", None));
        assert!(mgr.cancel("req-42"));
        assert!(flag.load(Ordering::SeqCst));
        assert!(!mgr.cancel("req-42"));

        // Early cancellation before spawn finishes must reject attach_pid
        let early_flag = mgr.begin("req-early");
        assert!(mgr.cancel("req-early"));
        assert!(early_flag.load(Ordering::SeqCst));
        assert!(!mgr.attach_pid("req-early", Some(999_999)));
    }
}
