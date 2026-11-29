//! Read-only unified session chat timeline reader for Gato Desktop.
//!
//! Produces a normalized [`SessionChatTimeline`] for any Gato session from
//! three ordered sources:
//! 1. **ACP Structured View** (`view == "structured"`): replays server-folded
//!    `TranscriptRow`s from `GET /api/sessions/{id}/acp/replay?view=rows`.
//! 2. **Live Local JSONL Transcript** (terminal sessions): reads Claude Code,
//!    Codex, Antigravity, or Gemini local session transcripts using the
//!    captured `agent_session_id` (tail-bounded to 2 MiB with fast
//!    `(path, mtime_ns, len)` fingerprint short-circuiting for near-zero idle
//!    CPU).
//! 3. **Terminal Output Mirror** (fallback for SSH, shell, or pre-flush
//!    sessions): wraps ANSI-stripped `get_session_output` into clean blocks.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::bridge::GatoBridge;
use crate::models::{ChatTimelineItem, ChatTimelineToolCall, SessionChatTimeline};

/// Maximum bytes read from the tail of any local transcript file (2 MiB).
pub const MAX_TRANSCRIPT_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_TIMELINE_LIMIT: usize = 120;
const MAX_TIMELINE_LIMIT: usize = 400;
const MAX_TOOL_SUMMARY_CHARS: usize = 160;
const MAX_TOOL_OUTPUT_CHARS: usize = 800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptFormat {
    Claude,
    Codex,
    Antigravity,
    Gemini,
}

#[derive(Debug, Clone)]
pub struct DiscoveredTranscript {
    pub format: TranscriptFormat,
    pub path: PathBuf,
    pub artifact_dir: Option<PathBuf>,
}

/// Encode a project path into Claude Code's `~/.claude/projects/<encoded>/`
/// directory name (`src/session/capture.rs::encode_claude_project_path`).
pub fn encode_claude_project_path(project_path: &str) -> String {
    project_path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn file_fingerprint(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let len = meta.len();
    let path_hash = fnv1a_64(path.to_string_lossy().as_bytes());
    Some(format!("jsonl:{path_hash:016x}:{mtime_ns}:{len}"))
}

/// Read at most the last `max_bytes` of a file, dropping any partial leading
/// UTF-8 line when seeking into the middle of a JSONL file.
pub fn read_tail_text(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let truncated = len > max_bytes;
    if truncated {
        let start = len - max_bytes;
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    if truncated {
        if let Some(idx) = raw.find('\n') {
            return Some(raw[idx + 1..].to_string());
        }
    }
    Some(raw.into_owned())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn unquote_json_string(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(parsed) = serde_json::from_str::<String>(t) {
            return parsed;
        }
        // Fallback when Antigravity truncates or embeds raw newlines inside a
        // double-quoted JSON-encoded arg string: strip outer quotes and
        // unescape common JSON escape sequences.
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    t.to_string()
}

fn normalize_tool_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("default_api:").unwrap_or(trimmed);
    if stripped.is_empty() {
        "tool".to_string()
    } else {
        stripped.to_string()
    }
}

fn collapse_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn shorten_path_for_summary(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return path.trim().to_string();
    }
    let is_abs_or_home = trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.starts_with('\\')
        || (trimmed.len() >= 3 && trimmed.as_bytes()[1] == b':');
    if !is_abs_or_home && trimmed.chars().count() <= 40 {
        return trimmed.to_string();
    }
    trimmed
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

fn append_paragraph(dst: &mut String, addition: &str) {
    let trimmed = addition.trim();
    if trimmed.is_empty() {
        return;
    }
    if !dst.is_empty() {
        dst.push_str("\n\n");
    }
    dst.push_str(trimmed);
}

fn append_optional_paragraph(dst: &mut Option<String>, addition: Option<String>) {
    let Some(text) = addition else {
        return;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    match dst {
        Some(existing) if !existing.is_empty() => {
            existing.push_str("\n\n");
            existing.push_str(trimmed);
        }
        _ => *dst = Some(trimmed.to_string()),
    }
}

fn extract_file_path_from_args(args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    for key in [
        "file_path",
        "path",
        "Path",
        "TargetFile",
        "target_file",
        "filepath",
        "AbsolutePath",
        "DirectoryPath",
        "SearchPath",
    ] {
        if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
            let clean = unquote_json_string(val);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn summarize_tool_args(args: &Value) -> Option<String> {
    if let Some(s) = args.as_str() {
        let clean = unquote_json_string(s);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if parsed.is_object() {
                return summarize_tool_args(&parsed);
            }
        }
        let single = collapse_single_line(trimmed);
        return Some(truncate_chars(&single, MAX_TOOL_SUMMARY_CHARS));
    }
    let obj = args.as_object()?;

    // 1. High-signal human summary, command, and search keys first.
    for key in [
        "toolSummary",
        "description",
        "Description",
        "command",
        "CommandLine",
        "cmd",
        "pattern",
        "Pattern",
        "query",
        "Query",
    ] {
        if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
            let clean = collapse_single_line(&unquote_json_string(val));
            if !clean.is_empty() {
                return Some(truncate_chars(&clean, MAX_TOOL_SUMMARY_CHARS));
            }
        }
    }

    // 2. File / directory paths — shorten long or absolute paths to basename.
    for key in [
        "file_path",
        "path",
        "Path",
        "TargetFile",
        "target_file",
        "filepath",
        "AbsolutePath",
        "DirectoryPath",
        "SearchPath",
    ] {
        if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
            let clean = unquote_json_string(val);
            if !clean.is_empty() {
                let short = shorten_path_for_summary(&clean);
                return Some(truncate_chars(&short, MAX_TOOL_SUMMARY_CHARS));
            }
        }
    }

    // 3. Action + optional target name (e.g. `swarm` / `manage_task`).
    if let Some(action_val) = obj
        .get("action")
        .or_else(|| obj.get("Action"))
        .and_then(|v| v.as_str())
    {
        let action = collapse_single_line(&unquote_json_string(action_val));
        if !action.is_empty() {
            let target = obj
                .get("name")
                .or_else(|| obj.get("TaskId"))
                .and_then(|v| v.as_str())
                .map(|v| collapse_single_line(&unquote_json_string(v)))
                .filter(|s| !s.is_empty());
            let label = match target {
                Some(t) => format!("{action} {t}"),
                None => action,
            };
            return Some(truncate_chars(&label, MAX_TOOL_SUMMARY_CHARS));
        }
    }

    // 4. Secondary readable keys.
    for key in ["url", "Url", "text", "Prompt", "name"] {
        if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
            let clean = collapse_single_line(&unquote_json_string(val));
            if !clean.is_empty() {
                return Some(truncate_chars(&clean, MAX_TOOL_SUMMARY_CHARS));
            }
        }
    }

    if obj.is_empty() {
        return None;
    }

    // 5. Compact key=value fallback instead of raw double-escaped JSON dumps.
    let mut parts = Vec::new();
    for (k, v) in obj {
        let val_str = match v {
            Value::String(s) => collapse_single_line(&unquote_json_string(s)),
            Value::Array(arr) => format!("[{} items]", arr.len()),
            Value::Object(_) => "{…}".to_string(),
            Value::Null => continue,
            other => other.to_string(),
        };
        if !val_str.is_empty() {
            parts.push(format!("{k}={}", truncate_chars(&val_str, 48)));
        }
        if parts.len() >= 3 {
            break;
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(truncate_chars(&parts.join(", "), MAX_TOOL_SUMMARY_CHARS))
}

fn extract_content_text(val: &Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(obj) = item.as_object() {
                if let Some(t) = obj
                    .get("text")
                    .or_else(|| obj.get("content"))
                    .and_then(|v| v.as_str())
                {
                    parts.push(t.to_string());
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn cap_items(mut items: Vec<ChatTimelineItem>, limit: usize) -> Vec<ChatTimelineItem> {
    let cap = limit.clamp(1, MAX_TIMELINE_LIMIT);
    if items.len() > cap {
        let drain_n = items.len() - cap;
        items.drain(0..drain_n);
    }
    items
}

// ============================================================================
// On-disk Transcript Discovery
// ============================================================================

fn find_newest_file(dir: &Path, ext: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

fn discover_claude_transcript(
    home: &Path,
    project_path: &str,
    agent_session_id: Option<&str>,
) -> Option<DiscoveredTranscript> {
    let claude_projects = home.join(".claude").join("projects");
    if !claude_projects.is_dir() {
        return None;
    }

    let mut project_dirs: Vec<PathBuf> = Vec::new();
    if !project_path.is_empty() {
        project_dirs.push(claude_projects.join(encode_claude_project_path(project_path)));
        if let Ok(canon) = Path::new(project_path).canonicalize() {
            let encoded = encode_claude_project_path(&canon.to_string_lossy());
            let dir = claude_projects.join(encoded);
            if !project_dirs.iter().any(|d| d == &dir) {
                project_dirs.push(dir);
            }
        }
    }

    if let Some(sid) = agent_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\'))
    {
        let fname = format!("{sid}.jsonl");
        for dir in &project_dirs {
            let candidate = dir.join(&fname);
            if candidate.is_file() {
                return Some(DiscoveredTranscript {
                    format: TranscriptFormat::Claude,
                    path: candidate,
                    artifact_dir: None,
                });
            }
        }
        // Fallback: scan direct project subdirs for `<sid>.jsonl`
        if let Ok(entries) = fs::read_dir(&claude_projects) {
            for entry in entries.flatten() {
                let candidate = entry.path().join(&fname);
                if candidate.is_file() {
                    return Some(DiscoveredTranscript {
                        format: TranscriptFormat::Claude,
                        path: candidate,
                        artifact_dir: None,
                    });
                }
            }
        }
    }

    for dir in &project_dirs {
        if let Some(newest) = find_newest_file(dir, "jsonl") {
            return Some(DiscoveredTranscript {
                format: TranscriptFormat::Claude,
                path: newest,
                artifact_dir: None,
            });
        }
    }

    None
}

fn discover_codex_transcript(
    home: &Path,
    agent_session_id: Option<&str>,
) -> Option<DiscoveredTranscript> {
    let sessions_dir = home.join(".codex").join("sessions");
    if !sessions_dir.is_dir() {
        return None;
    }

    let sid = agent_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\'))?;

    let pattern = format!(
        "{}/**/*{}*.jsonl",
        sessions_dir.to_string_lossy().trim_end_matches('/'),
        sid
    );
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(paths) = glob::glob(&pattern) {
        for entry in paths.flatten() {
            if let Ok(meta) = fs::metadata(&entry) {
                if meta.is_file() {
                    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                    if best.as_ref().is_none_or(|(t, _)| modified > *t) {
                        best = Some((modified, entry));
                    }
                }
            }
        }
    }

    best.map(|(_, path)| DiscoveredTranscript {
        format: TranscriptFormat::Codex,
        path,
        artifact_dir: None,
    })
}

fn transcript_head_looks_like_worker_wakeup(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut buf = Vec::with_capacity(4096);
    if file.take(4096).read_to_end(&mut buf).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&buf);
    text.contains("sender=")
        && (text.contains("SYSTEM_MESSAGE")
            || text.contains("[Message]")
            || text.contains("You have just started"))
}

fn resolve_antigravity_root_id(agy_home: &Path, sid: &str) -> String {
    if let Some(root) = crate::antigravity_swarm::resolve_swarm_root_id(agy_home, sid) {
        return root;
    }

    // Fallback for subagent/worker transcripts without `swarm/members.json`:
    // follow `sender=<parent_uuid>` from system wakeup heads up to 3 hops,
    // only when the parent has a real `transcript.jsonl` on disk.
    let brain_root = agy_home.join("brain");
    let mut current = sid.to_string();
    for _ in 0..3 {
        let transcript = brain_root
            .join(&current)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if !transcript_head_looks_like_worker_wakeup(&transcript) {
            break;
        }
        let Some(parent) =
            crate::antigravity_swarm::extract_sender_id_from_transcript_head(&transcript)
        else {
            break;
        };
        if parent == current {
            break;
        }
        let parent_transcript = brain_root
            .join(&parent)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if !parent_transcript.is_file() {
            break;
        }
        current = parent;
    }
    current
}

fn discover_antigravity_transcript_in(
    agy_home: &Path,
    agent_session_id: Option<&str>,
) -> Option<DiscoveredTranscript> {
    let sid = agent_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\') && !s.contains(".."))?;

    let resolved_sid = resolve_antigravity_root_id(agy_home, sid);
    for candidate_sid in [resolved_sid.as_str(), sid] {
        let brain_dir = agy_home.join("brain").join(candidate_sid);
        let transcript = brain_dir
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");

        if transcript.is_file() {
            return Some(DiscoveredTranscript {
                format: TranscriptFormat::Antigravity,
                path: transcript,
                artifact_dir: Some(brain_dir),
            });
        }
    }
    None
}

fn discover_antigravity_transcript(
    home: &Path,
    agent_session_id: Option<&str>,
) -> Option<DiscoveredTranscript> {
    let agy_home = home.join(".gemini").join("antigravity-cli");
    discover_antigravity_transcript_in(&agy_home, agent_session_id)
}

fn discover_gemini_transcript(
    home: &Path,
    agent_session_id: Option<&str>,
) -> Option<DiscoveredTranscript> {
    let tmp_dir = home.join(".gemini").join("tmp");
    if !tmp_dir.is_dir() {
        return None;
    }
    let sid = agent_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\'))?;

    let pattern = format!(
        "{}/*/chats/*{}*.json",
        tmp_dir.to_string_lossy().trim_end_matches('/'),
        sid
    );
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(paths) = glob::glob(&pattern) {
        for entry in paths.flatten() {
            if let Ok(meta) = fs::metadata(&entry) {
                if meta.is_file() {
                    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                    if best.as_ref().is_none_or(|(t, _)| modified > *t) {
                        best = Some((modified, entry));
                    }
                }
            }
        }
    }

    best.map(|(_, path)| DiscoveredTranscript {
        format: TranscriptFormat::Gemini,
        path,
        artifact_dir: None,
    })
}

/// Locate an on-disk transcript file for a local terminal session.
pub fn discover_local_transcript(
    home: &Path,
    tool: &str,
    project_path: &str,
    agent_session_id: Option<&str>,
) -> Option<DiscoveredTranscript> {
    let normalized = tool.trim().to_ascii_lowercase();
    if normalized.starts_with("claude") {
        return discover_claude_transcript(home, project_path, agent_session_id);
    }
    if normalized.starts_with("codex") {
        return discover_codex_transcript(home, agent_session_id);
    }
    if normalized.starts_with("antigravity") || normalized == "agy" {
        return discover_antigravity_transcript(home, agent_session_id);
    }
    if normalized.starts_with("gemini") {
        return discover_gemini_transcript(home, agent_session_id);
    }
    None
}

// ============================================================================
// Format-Specific Parsers
// ============================================================================

/// Parse Claude Code `.jsonl` lines into normalized [`ChatTimelineItem`]s.
pub fn parse_claude_jsonl(raw: &str, limit: usize) -> Vec<ChatTimelineItem> {
    let mut items: Vec<ChatTimelineItem> = Vec::new();
    // Map tool_use_id -> (item_idx, tool_idx) for attaching tool_result rows.
    let mut tool_index: HashMap<String, (usize, usize)> = HashMap::new();

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if v.get("isSidechain")
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
            || v.get("isMeta").and_then(|b| b.as_bool()).unwrap_or(false)
        {
            continue;
        }
        let rec_type = v.get("type").and_then(|s| s.as_str()).unwrap_or("");
        let timestamp = v
            .get("timestamp")
            .and_then(|s| s.as_str())
            .map(str::to_string);
        let id = v
            .get("uuid")
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("claude-{line_idx}"));
        let turn_id = v
            .get("promptId")
            .and_then(|s| s.as_str())
            .map(str::to_string);

        match rec_type {
            "user" => {
                let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
                    continue;
                };
                if let Some(text) = content.as_str() {
                    let clean = text.trim();
                    if !clean.is_empty() {
                        items.push(ChatTimelineItem {
                            id,
                            role: "user".to_string(),
                            markdown: clean.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id,
                            streaming: false,
                        });
                    }
                } else if let Some(blocks) = content.as_array() {
                    let mut user_texts: Vec<String> = Vec::new();
                    for blk in blocks {
                        let btype = blk.get("type").and_then(|s| s.as_str()).unwrap_or("");
                        match btype {
                            "text" => {
                                if let Some(t) = blk.get("text").and_then(|s| s.as_str()) {
                                    let clean = t.trim();
                                    if !clean.is_empty() {
                                        user_texts.push(clean.to_string());
                                    }
                                }
                            }
                            "tool_result" => {
                                let tool_id = blk
                                    .get("tool_use_id")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("");
                                let is_err = blk
                                    .get("is_error")
                                    .and_then(|b| b.as_bool())
                                    .unwrap_or(false);
                                let out_raw = blk
                                    .get("content")
                                    .map(extract_content_text)
                                    .unwrap_or_default();
                                if let Some(&(item_i, tool_i)) = tool_index.get(tool_id) {
                                    if let Some(tc) = items
                                        .get_mut(item_i)
                                        .and_then(|it| it.tool_calls.get_mut(tool_i))
                                    {
                                        tc.status =
                                            if is_err { "error" } else { "done" }.to_string();
                                        let trimmed_out = out_raw.trim();
                                        if !trimmed_out.is_empty() {
                                            tc.output_preview = Some(truncate_chars(
                                                trimmed_out,
                                                MAX_TOOL_OUTPUT_CHARS,
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if !user_texts.is_empty() {
                        items.push(ChatTimelineItem {
                            id,
                            role: "user".to_string(),
                            markdown: user_texts.join("\n\n"),
                            thinking: None,
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id,
                            streaming: false,
                        });
                    }
                }
            }
            "assistant" => {
                let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
                    continue;
                };
                let mut md_parts: Vec<String> = Vec::new();
                let mut thinking_parts: Vec<String> = Vec::new();
                let mut tools: Vec<ChatTimelineToolCall> = Vec::new();

                if let Some(s) = content.as_str() {
                    if !s.trim().is_empty() {
                        md_parts.push(s.trim().to_string());
                    }
                } else if let Some(blocks) = content.as_array() {
                    for (bi, blk) in blocks.iter().enumerate() {
                        let btype = blk.get("type").and_then(|s| s.as_str()).unwrap_or("");
                        match btype {
                            "text" => {
                                if let Some(t) = blk.get("text").and_then(|s| s.as_str()) {
                                    if !t.trim().is_empty() {
                                        md_parts.push(t.trim().to_string());
                                    }
                                }
                            }
                            "thinking" => {
                                if let Some(t) = blk.get("thinking").and_then(|s| s.as_str()) {
                                    if !t.trim().is_empty() {
                                        thinking_parts.push(t.trim().to_string());
                                    }
                                }
                            }
                            "tool_use" => {
                                let tid = blk
                                    .get("id")
                                    .and_then(|s| s.as_str())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("{id}-tool-{bi}"));
                                let name = normalize_tool_name(
                                    blk.get("name").and_then(|s| s.as_str()).unwrap_or("tool"),
                                );
                                let input = blk.get("input").unwrap_or(&Value::Null);
                                tools.push(ChatTimelineToolCall {
                                    id: tid,
                                    name,
                                    status: "running".to_string(),
                                    input_summary: summarize_tool_args(input),
                                    output_preview: None,
                                    file_path: extract_file_path_from_args(input),
                                });
                            }
                            _ => {}
                        }
                    }
                }

                if md_parts.is_empty() && thinking_parts.is_empty() && tools.is_empty() {
                    continue;
                }

                // Coalesce consecutive assistant steps between user turns into
                // one cohesive assistant turn (including tool-only steps followed
                // by text or narration + tool loops).
                let msg_id = v
                    .get("message")
                    .and_then(|m| m.get("id"))
                    .and_then(|s| s.as_str());
                let item_idx =
                    if let Some(prev) = items.last_mut().filter(|it| it.role == "assistant") {
                        if !md_parts.is_empty() {
                            append_paragraph(&mut prev.markdown, &md_parts.join("\n\n"));
                        }
                        if !thinking_parts.is_empty() {
                            append_optional_paragraph(
                                &mut prev.thinking,
                                Some(thinking_parts.join("\n\n")),
                            );
                        }
                        if timestamp.is_some() {
                            prev.timestamp = timestamp;
                        }
                        items.len() - 1
                    } else {
                        items.push(ChatTimelineItem {
                            id,
                            role: "assistant".to_string(),
                            markdown: md_parts.join("\n\n"),
                            thinking: if thinking_parts.is_empty() {
                                None
                            } else {
                                Some(thinking_parts.join("\n\n"))
                            },
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id: msg_id.map(str::to_string).or(turn_id),
                            streaming: false,
                        });
                        items.len() - 1
                    };

                for tc in tools {
                    let tool_idx = items[item_idx].tool_calls.len();
                    tool_index.insert(tc.id.clone(), (item_idx, tool_idx));
                    items[item_idx].tool_calls.push(tc);
                }
            }
            _ => {}
        }
    }

    cap_items(items, limit)
}

const ANTIGRAVITY_SYSTEM_PREAMBLE: &str =
    "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum AntigravityUserInput {
    UserMessage(String),
    Status(String),
    Skip,
}

fn strip_xml_block(input: &str, open_tag: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open_tag) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open_tag.len()..];
        if let Some(end) = after_open.find(close_tag) {
            rest = &after_open[end + close_tag.len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn strip_antigravity_wrapper_blocks(input: &str) -> String {
    // Strip the Antigravity system-message preamble first so its inline
    // `<SYSTEM_MESSAGE>` mention never confuses block stripping.
    let without_exact_preamble = input.replace(ANTIGRAVITY_SYSTEM_PREAMBLE, "");
    let without_preamble_lines: String = without_exact_preamble
        .lines()
        .filter(|line| {
            !line
                .trim_start()
                .starts_with("The following is a <SYSTEM_MESSAGE> not actually sent by the user.")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let no_sys = strip_xml_block(
        &without_preamble_lines,
        "<SYSTEM_MESSAGE>",
        "</SYSTEM_MESSAGE>",
    );
    let no_meta = strip_xml_block(&no_sys, "<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>");
    no_meta.trim().to_string()
}

fn is_antigravity_internal_wakeup(cleaned: &str) -> bool {
    let lower = cleaned.to_ascii_lowercase();
    lower.starts_with("[board] the latest message is") || lower.starts_with("[message] timestamp=")
}

fn classify_antigravity_user_input(content: &str) -> AntigravityUserInput {
    if content.contains("<USER_REQUEST>") {
        let mut parts = Vec::new();
        let mut rest = content;
        while let Some(start) = rest.find("<USER_REQUEST>") {
            let after_open = &rest[start + "<USER_REQUEST>".len()..];
            let segment = if let Some(end) = after_open.find("</USER_REQUEST>") {
                rest = &after_open[end + "</USER_REQUEST>".len()..];
                &after_open[..end]
            } else {
                rest = "";
                after_open
            };
            let cleaned = strip_antigravity_wrapper_blocks(segment);
            if !cleaned.is_empty() {
                parts.push(cleaned);
            }
        }
        if !parts.is_empty() {
            return AntigravityUserInput::UserMessage(parts.join("\n\n"));
        }
    }

    if content.contains("<CONTEXT_SUMMARY>") {
        return AntigravityUserInput::Status("Conversation compacted".to_string());
    }

    let cleaned = strip_antigravity_wrapper_blocks(content);
    if cleaned.is_empty() || is_antigravity_internal_wakeup(&cleaned) {
        return AntigravityUserInput::Skip;
    }

    AntigravityUserInput::UserMessage(cleaned)
}

fn strip_antigravity_tool_header(content: &str) -> String {
    let mut lines = content.lines().peekable();
    while let Some(line) = lines.peek() {
        let t = line.trim();
        if t.starts_with("Created At:") || t.starts_with("Completed At:") || t.is_empty() {
            lines.next();
        } else {
            break;
        }
    }
    lines.collect::<Vec<_>>().join("\n").trim().to_string()
}

/// Parse Antigravity `.system_generated/logs/transcript.jsonl` into normalized
/// [`ChatTimelineItem`]s.
pub fn parse_antigravity_jsonl(raw: &str, limit: usize) -> Vec<ChatTimelineItem> {
    let mut items: Vec<ChatTimelineItem> = Vec::new();
    // Queue of (item_idx, tool_idx) awaiting paired GENERIC tool output steps.
    let mut pending_tools: Vec<(usize, usize)> = Vec::new();
    let mut pending_cursor: usize = 0;

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let rec_type = v.get("type").and_then(|s| s.as_str()).unwrap_or("");
        let step_index = v
            .get("step_index")
            .and_then(|n| n.as_u64())
            .unwrap_or(line_idx as u64);
        let timestamp = v
            .get("created_at")
            .and_then(|s| s.as_str())
            .map(str::to_string);
        let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("DONE");

        match rec_type {
            "USER_INPUT" => {
                pending_tools.clear();
                pending_cursor = 0;
                let content = v.get("content").and_then(|s| s.as_str()).unwrap_or("");
                match classify_antigravity_user_input(content) {
                    AntigravityUserInput::UserMessage(clean) => {
                        items.push(ChatTimelineItem {
                            id: format!("agy-step-{step_index}"),
                            role: "user".to_string(),
                            markdown: clean,
                            thinking: None,
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id: Some(format!("step-{step_index}")),
                            streaming: false,
                        });
                    }
                    AntigravityUserInput::Status(label) => {
                        items.push(ChatTimelineItem {
                            id: format!("agy-step-{step_index}"),
                            role: "status".to_string(),
                            markdown: label,
                            thinking: None,
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id: Some(format!("step-{step_index}")),
                            streaming: false,
                        });
                    }
                    AntigravityUserInput::Skip => {}
                }
            }
            "PLANNER_RESPONSE" | "FINAL_RESPONSE" => {
                let thinking = v
                    .get("thinking")
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let markdown = v
                    .get("content")
                    .or_else(|| v.get("response"))
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();

                let mut tools: Vec<ChatTimelineToolCall> = Vec::new();
                if let Some(arr) = v.get("tool_calls").and_then(|a| a.as_array()) {
                    for (ti, tc) in arr.iter().enumerate() {
                        let name = normalize_tool_name(
                            tc.get("name").and_then(|s| s.as_str()).unwrap_or("tool"),
                        );
                        let args = tc.get("args").unwrap_or(&Value::Null);
                        tools.push(ChatTimelineToolCall {
                            id: format!("agy-step-{step_index}-tool-{ti}"),
                            name,
                            status: if status.eq_ignore_ascii_case("DONE") {
                                "done"
                            } else {
                                "running"
                            }
                            .to_string(),
                            input_summary: summarize_tool_args(args),
                            output_preview: None,
                            file_path: extract_file_path_from_args(args),
                        });
                    }
                }

                if markdown.is_empty() && thinking.is_none() && tools.is_empty() {
                    continue;
                }

                let is_streaming = !status.eq_ignore_ascii_case("DONE");
                let (item_idx, tool_offset) =
                    if let Some(prev) = items.last_mut().filter(|it| it.role == "assistant") {
                        append_optional_paragraph(&mut prev.thinking, thinking);
                        append_paragraph(&mut prev.markdown, &markdown);
                        let offset = prev.tool_calls.len();
                        prev.tool_calls.extend(tools);
                        if timestamp.is_some() {
                            prev.timestamp = timestamp;
                        }
                        prev.streaming = is_streaming;
                        (items.len() - 1, offset)
                    } else {
                        let idx = items.len();
                        items.push(ChatTimelineItem {
                            id: format!("agy-step-{step_index}"),
                            role: "assistant".to_string(),
                            markdown,
                            thinking,
                            tool_calls: tools,
                            timestamp,
                            turn_id: Some(format!("step-{step_index}")),
                            streaming: is_streaming,
                        });
                        (idx, 0)
                    };

                pending_tools.clear();
                pending_cursor = 0;
                let total_tools = items[item_idx].tool_calls.len();
                for ti in tool_offset..total_tools {
                    pending_tools.push((item_idx, ti));
                }
            }
            "GENERIC" if pending_cursor < pending_tools.len() => {
                let (item_i, tool_i) = pending_tools[pending_cursor];
                pending_cursor += 1;
                let content = v.get("content").and_then(|s| s.as_str()).unwrap_or("");
                let cleaned = strip_antigravity_tool_header(content);
                if let Some(tc) = items
                    .get_mut(item_i)
                    .and_then(|it| it.tool_calls.get_mut(tool_i))
                {
                    tc.status = if status.eq_ignore_ascii_case("ERROR") {
                        "error"
                    } else if status.eq_ignore_ascii_case("RUNNING")
                        || status.eq_ignore_ascii_case("PENDING")
                    {
                        "running"
                    } else {
                        "done"
                    }
                    .to_string();
                    if !cleaned.is_empty() {
                        tc.output_preview = Some(truncate_chars(&cleaned, MAX_TOOL_OUTPUT_CHARS));
                    }
                }
            }
            _ => {}
        }
    }

    cap_items(items, limit)
}

fn is_codex_injected_user_boilerplate(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("# AGENTS.md instructions")
        || t.starts_with("<INSTRUCTIONS>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<user_instructions>")
}

/// Parse Codex CLI `.jsonl` lines (`~/.codex/sessions/**/*.jsonl`) into
/// normalized [`ChatTimelineItem`]s.
pub fn parse_codex_jsonl(raw: &str, limit: usize) -> Vec<ChatTimelineItem> {
    let mut items: Vec<ChatTimelineItem> = Vec::new();
    let mut tool_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut pending_thinking: Option<String> = None;

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let rec_type = v.get("type").and_then(|s| s.as_str()).unwrap_or("");
        let timestamp = v
            .get("timestamp")
            .and_then(|s| s.as_str())
            .map(str::to_string);

        if rec_type != "response_item" {
            continue;
        }
        let Some(payload) = v.get("payload") else {
            continue;
        };
        let ptype = payload.get("type").and_then(|s| s.as_str()).unwrap_or("");
        let pid = payload
            .get("id")
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("codex-{line_idx}"));

        match ptype {
            "reasoning" => {
                if let Some(summary) = payload.get("summary").and_then(|s| s.as_array()) {
                    let text: String = summary
                        .iter()
                        .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let clean = text.trim();
                    if !clean.is_empty() {
                        match pending_thinking {
                            Some(ref mut existing) => {
                                existing.push_str("\n\n");
                                existing.push_str(clean);
                            }
                            None => pending_thinking = Some(clean.to_string()),
                        }
                    }
                }
            }
            "message" => {
                let role = payload.get("role").and_then(|s| s.as_str()).unwrap_or("");
                let content = payload
                    .get("content")
                    .map(extract_content_text)
                    .unwrap_or_default();
                let clean = content.trim();
                if clean.is_empty() {
                    continue;
                }
                match role {
                    "user" => {
                        if is_codex_injected_user_boilerplate(clean) {
                            continue;
                        }
                        pending_thinking = None;
                        items.push(ChatTimelineItem {
                            id: pid,
                            role: "user".to_string(),
                            markdown: clean.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id: None,
                            streaming: false,
                        });
                    }
                    "assistant" => {
                        let status = payload
                            .get("status")
                            .and_then(|s| s.as_str())
                            .unwrap_or("completed");
                        let is_streaming = status == "in_progress";
                        if let Some(prev) = items.last_mut().filter(|it| it.role == "assistant") {
                            append_paragraph(&mut prev.markdown, clean);
                            append_optional_paragraph(&mut prev.thinking, pending_thinking.take());
                            if timestamp.is_some() {
                                prev.timestamp = timestamp;
                            }
                            prev.streaming = is_streaming;
                        } else {
                            items.push(ChatTimelineItem {
                                id: pid,
                                role: "assistant".to_string(),
                                markdown: clean.to_string(),
                                thinking: pending_thinking.take(),
                                tool_calls: Vec::new(),
                                timestamp,
                                turn_id: None,
                                streaming: is_streaming,
                            });
                        }
                    }
                    _ => {}
                }
            }
            "function_call" | "custom_tool_call" => {
                let call_id = payload
                    .get("call_id")
                    .and_then(|s| s.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| pid.clone());
                let name = normalize_tool_name(
                    payload
                        .get("name")
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool"),
                );
                let args_val = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .unwrap_or(&Value::Null);
                let parsed_args = args_val
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or_else(|| args_val.clone());

                let tc = ChatTimelineToolCall {
                    id: call_id.clone(),
                    name,
                    status: "running".to_string(),
                    input_summary: summarize_tool_args(&parsed_args),
                    output_preview: None,
                    file_path: extract_file_path_from_args(&parsed_args),
                };

                let item_idx =
                    if let Some(prev) = items.last_mut().filter(|it| it.role == "assistant") {
                        append_optional_paragraph(&mut prev.thinking, pending_thinking.take());
                        if timestamp.is_some() {
                            prev.timestamp = timestamp;
                        }
                        items.len() - 1
                    } else {
                        items.push(ChatTimelineItem {
                            id: format!("codex-tools-{line_idx}"),
                            role: "assistant".to_string(),
                            markdown: String::new(),
                            thinking: pending_thinking.take(),
                            tool_calls: Vec::new(),
                            timestamp,
                            turn_id: None,
                            streaming: false,
                        });
                        items.len() - 1
                    };
                let tool_idx = items[item_idx].tool_calls.len();
                tool_index.insert(call_id, (item_idx, tool_idx));
                items[item_idx].tool_calls.push(tc);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let call_id = payload
                    .get("call_id")
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                let out_raw = payload
                    .get("output")
                    .map(extract_content_text)
                    .unwrap_or_default();
                if let Some(&(item_i, tool_i)) = tool_index.get(call_id) {
                    if let Some(tc) = items
                        .get_mut(item_i)
                        .and_then(|it| it.tool_calls.get_mut(tool_i))
                    {
                        tc.status = "done".to_string();
                        let trimmed_out = out_raw.trim();
                        if !trimmed_out.is_empty() {
                            tc.output_preview =
                                Some(truncate_chars(trimmed_out, MAX_TOOL_OUTPUT_CHARS));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    cap_items(items, limit)
}

/// Parse Gemini CLI chat JSON (`~/.gemini/tmp/*/chats/session-*.json`).
pub fn parse_gemini_json(raw: &str, limit: usize) -> Vec<ChatTimelineItem> {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(messages) = v.get("messages").and_then(|m| m.as_array()) else {
        return Vec::new();
    };
    let mut items: Vec<ChatTimelineItem> = Vec::new();
    for (idx, msg) in messages.iter().enumerate() {
        let mtype = msg.get("type").and_then(|s| s.as_str()).unwrap_or("");
        let role = match mtype {
            "user" => "user",
            "gemini" | "model" | "assistant" => "assistant",
            _ => continue,
        };
        let markdown = msg
            .get("content")
            .map(extract_content_text)
            .unwrap_or_default()
            .trim()
            .to_string();
        let thinking = msg
            .get("thoughts")
            .and_then(|t| t.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|th| th.get("description").and_then(|s| s.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.trim().is_empty());

        let mut tools = Vec::new();
        if let Some(arr) = msg.get("toolCalls").and_then(|t| t.as_array()) {
            for (ti, tc) in arr.iter().enumerate() {
                let name =
                    normalize_tool_name(tc.get("name").and_then(|s| s.as_str()).unwrap_or("tool"));
                let args = tc.get("args").unwrap_or(&Value::Null);
                let st = tc
                    .get("status")
                    .and_then(|s| s.as_str())
                    .unwrap_or("success");
                let status = if st.eq_ignore_ascii_case("error") {
                    "error"
                } else if st.eq_ignore_ascii_case("executing") {
                    "running"
                } else {
                    "done"
                };
                tools.push(ChatTimelineToolCall {
                    id: tc
                        .get("id")
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("gemini-{idx}-tool-{ti}")),
                    name,
                    status: status.to_string(),
                    input_summary: summarize_tool_args(args),
                    output_preview: tc
                        .get("resultDisplay")
                        .and_then(|s| s.as_str())
                        .map(|s| truncate_chars(s, MAX_TOOL_OUTPUT_CHARS)),
                    file_path: extract_file_path_from_args(args),
                });
            }
        }

        if markdown.is_empty() && thinking.is_none() && tools.is_empty() {
            continue;
        }
        let timestamp = msg
            .get("timestamp")
            .and_then(|s| s.as_str())
            .map(str::to_string);
        if role == "assistant" {
            if let Some(prev) = items.last_mut().filter(|it| it.role == "assistant") {
                append_paragraph(&mut prev.markdown, &markdown);
                append_optional_paragraph(&mut prev.thinking, thinking);
                prev.tool_calls.extend(tools);
                if timestamp.is_some() {
                    prev.timestamp = timestamp;
                }
                continue;
            }
        }
        items.push(ChatTimelineItem {
            id: msg
                .get("id")
                .and_then(|s| s.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("gemini-{idx}")),
            role: role.to_string(),
            markdown,
            thinking,
            tool_calls: tools,
            timestamp,
            turn_id: None,
            streaming: false,
        });
    }
    cap_items(items, limit)
}

/// Fold ACP replay rows (`GET /api/sessions/{id}/acp/replay?view=rows`) into
/// normalized [`ChatTimelineItem`]s.
pub fn fold_acp_replay_rows(rows: &[Value], limit: usize) -> Vec<ChatTimelineItem> {
    let mut items: Vec<ChatTimelineItem> = Vec::new();
    let mut tool_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut last_msg_group: Option<String> = None;

    for (idx, row) in rows.iter().enumerate() {
        let kind = row.get("kind").and_then(|s| s.as_str()).unwrap_or("");
        let id = row
            .get("id")
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("acp-{idx}"));
        let group_id = row
            .get("group_id")
            .and_then(|s| s.as_str())
            .map(str::to_string);
        let text = row
            .get("text")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let at = row.get("at").and_then(|s| s.as_str()).map(str::to_string);

        match kind {
            "user_prompt" | "user_diff_comments" => {
                last_msg_group = None;
                items.push(ChatTimelineItem {
                    id,
                    role: "user".to_string(),
                    markdown: text,
                    thinking: None,
                    tool_calls: Vec::new(),
                    timestamp: at,
                    turn_id: group_id,
                    streaming: false,
                });
            }
            "message" => {
                let same_group = group_id.is_some() && group_id == last_msg_group;
                if let Some(last) = items.last_mut().filter(|it| it.role == "assistant") {
                    if same_group {
                        last.markdown.push_str(&text);
                    } else if !text.is_empty() {
                        if !last.markdown.is_empty() && !text.trim().is_empty() {
                            last.markdown.push_str("\n\n");
                        }
                        last.markdown.push_str(&text);
                    }
                    if at.is_some() {
                        last.timestamp = at;
                    }
                    last_msg_group = group_id;
                    continue;
                }
                last_msg_group = group_id.clone();
                items.push(ChatTimelineItem {
                    id,
                    role: "assistant".to_string(),
                    markdown: text,
                    thinking: None,
                    tool_calls: Vec::new(),
                    timestamp: at,
                    turn_id: group_id,
                    streaming: false,
                });
            }
            "tool_start" => {
                last_msg_group = None;
                let call_id = row
                    .get("tool_call_id")
                    .and_then(|s| s.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| id.clone());
                let tool_obj = row.get("tool").unwrap_or(&Value::Null);
                let name = normalize_tool_name(
                    tool_obj
                        .get("name")
                        .and_then(|s| s.as_str())
                        .unwrap_or("tool"),
                );
                let args_preview = tool_obj.get("args_preview").unwrap_or(&Value::Null);
                let parsed_args = args_preview
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or_else(|| args_preview.clone());

                let tc = ChatTimelineToolCall {
                    id: call_id.clone(),
                    name,
                    status: "running".to_string(),
                    input_summary: summarize_tool_args(&parsed_args).or_else(|| {
                        let t = text.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(truncate_chars(t, MAX_TOOL_SUMMARY_CHARS))
                        }
                    }),
                    output_preview: None,
                    file_path: extract_file_path_from_args(&parsed_args),
                };

                if let Some(&(item_i, tool_i)) = tool_index.get(&call_id) {
                    if let Some(existing) = items
                        .get_mut(item_i)
                        .and_then(|it| it.tool_calls.get_mut(tool_i))
                    {
                        existing.name = tc.name;
                        if tc.input_summary.is_some() {
                            existing.input_summary = tc.input_summary;
                        }
                        if tc.file_path.is_some() {
                            existing.file_path = tc.file_path;
                        }
                    }
                    continue;
                }

                let item_idx =
                    if let Some(prev) = items.last_mut().filter(|it| it.role == "assistant") {
                        if at.is_some() {
                            prev.timestamp = at;
                        }
                        items.len() - 1
                    } else {
                        items.push(ChatTimelineItem {
                            id: format!("acp-tools-{idx}"),
                            role: "assistant".to_string(),
                            markdown: String::new(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            timestamp: at,
                            turn_id: group_id,
                            streaming: false,
                        });
                        items.len() - 1
                    };
                let tool_idx = items[item_idx].tool_calls.len();
                tool_index.insert(call_id, (item_idx, tool_idx));
                items[item_idx].tool_calls.push(tc);
            }
            "tool_complete" | "tool_error" | "tool_stopped" => {
                let call_id = row
                    .get("tool_call_id")
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                let status = if kind == "tool_complete" {
                    "done"
                } else {
                    "error"
                };
                if let Some(&(item_i, tool_i)) = tool_index.get(call_id) {
                    if let Some(tc) = items
                        .get_mut(item_i)
                        .and_then(|it| it.tool_calls.get_mut(tool_i))
                    {
                        tc.status = status.to_string();
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            tc.output_preview =
                                Some(truncate_chars(trimmed, MAX_TOOL_OUTPUT_CHARS));
                        }
                    }
                }
            }
            "compacted"
            | "summary"
            | "context_reset"
            | "session_cleared"
            | "notice"
            | "empty_output"
            | "elicitation_answered" => {
                last_msg_group = None;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    items.push(ChatTimelineItem {
                        id,
                        role: "status".to_string(),
                        markdown: trimmed.to_string(),
                        thinking: None,
                        tool_calls: Vec::new(),
                        timestamp: at,
                        turn_id: group_id,
                        streaming: false,
                    });
                }
            }
            _ => {}
        }
    }

    cap_items(items, limit)
}

/// Read a discovered local transcript file with fast fingerprint short-circuit.
pub fn read_discovered_transcript(
    session_id: &str,
    discovered: &DiscoveredTranscript,
    since_fingerprint: Option<&str>,
    limit: usize,
    agent_running: bool,
    view_mode: &str,
    fallback_artifact_dir: Option<&str>,
) -> Option<SessionChatTimeline> {
    let fp = file_fingerprint(&discovered.path)?;
    let artifact_dir = discovered
        .artifact_dir
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| {
            fallback_artifact_dir
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let transcript_path = Some(discovered.path.to_string_lossy().into_owned());

    if since_fingerprint.is_some_and(|prev| prev == fp) {
        return Some(SessionChatTimeline {
            session_id: session_id.to_string(),
            source: "jsonl".to_string(),
            view_mode: view_mode.to_string(),
            fingerprint: fp,
            unchanged: true,
            items: Vec::new(),
            can_send_acp: false,
            can_cancel: false,
            agent_running,
            artifact_dir,
            transcript_path,
        });
    }

    let raw = read_tail_text(&discovered.path, MAX_TRANSCRIPT_TAIL_BYTES)?;
    let items = match discovered.format {
        TranscriptFormat::Claude => parse_claude_jsonl(&raw, limit),
        TranscriptFormat::Codex => parse_codex_jsonl(&raw, limit),
        TranscriptFormat::Antigravity => parse_antigravity_jsonl(&raw, limit),
        TranscriptFormat::Gemini => parse_gemini_json(&raw, limit),
    };

    Some(SessionChatTimeline {
        session_id: session_id.to_string(),
        source: "jsonl".to_string(),
        view_mode: view_mode.to_string(),
        fingerprint: fp,
        unchanged: false,
        items,
        can_send_acp: false,
        can_cancel: false,
        agent_running,
        artifact_dir,
        transcript_path,
    })
}

/// High-level async loader backing the `get_session_chat_timeline` Tauri command.
pub async fn load_session_chat_timeline(
    bridge: &GatoBridge,
    session_id: &str,
    since_fingerprint: Option<&str>,
    limit: Option<usize>,
) -> SessionChatTimeline {
    let eff_limit = limit
        .unwrap_or(DEFAULT_TIMELINE_LIMIT)
        .clamp(1, MAX_TIMELINE_LIMIT);

    // Resolve live session metadata from daemon, falling back to disk cache.
    let session_meta = match bridge.list_sessions(Some("all")).await {
        Ok(env) => env.sessions.into_iter().find(|s| s.id == session_id),
        Err(_) => bridge.lookup_session_from_disk(session_id),
    };

    let view_mode = session_meta
        .as_ref()
        .map(|s| s.view.clone())
        .unwrap_or_else(|| "terminal".to_string());
    let is_structured = view_mode.eq_ignore_ascii_case("structured");
    let agent_running = session_meta.as_ref().is_some_and(|s| {
        s.status.eq_ignore_ascii_case("running") || s.status.eq_ignore_ascii_case("starting")
    });
    let session_artifact_dir = session_meta
        .as_ref()
        .map(|s| s.artifact_dir.trim().to_string())
        .filter(|s| !s.is_empty());

    // 1. Structured ACP session -> fetch server-folded replay rows.
    if is_structured {
        if let Ok(replay) = bridge.get_acp_replay_rows(session_id, eff_limit).await {
            let highest_seq = replay
                .get("highest_seq")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let rows = replay
                .get("rows")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let fp = format!("acp:{highest_seq}:{}", rows.len());
            if since_fingerprint.is_some_and(|prev| prev == fp) {
                return SessionChatTimeline {
                    session_id: session_id.to_string(),
                    source: "acp".to_string(),
                    view_mode: "structured".to_string(),
                    fingerprint: fp,
                    unchanged: true,
                    items: Vec::new(),
                    can_send_acp: true,
                    can_cancel: agent_running,
                    agent_running,
                    artifact_dir: session_artifact_dir,
                    transcript_path: None,
                };
            }
            let items = fold_acp_replay_rows(&rows, eff_limit);
            return SessionChatTimeline {
                session_id: session_id.to_string(),
                source: "acp".to_string(),
                view_mode: "structured".to_string(),
                fingerprint: fp,
                unchanged: false,
                items,
                can_send_acp: true,
                can_cancel: agent_running,
                agent_running,
                artifact_dir: session_artifact_dir,
                transcript_path: None,
            };
        }
    }

    // 2. Local terminal session -> probe native on-disk JSONL transcript.
    let is_ssh = session_meta.as_ref().is_some_and(|s| s.ssh_host.is_some());
    if !is_ssh {
        let app_dir = bridge.app_dir().to_path_buf();
        let sid_owned = session_id.to_string();
        let tool = session_meta
            .as_ref()
            .map(|s| s.tool.clone())
            .unwrap_or_default();
        let project_path = session_meta
            .as_ref()
            .map(|s| s.project_path.clone())
            .unwrap_or_default();
        let acp_sid = session_meta.as_ref().and_then(|s| s.acp_session_id.clone());
        let since_owned = since_fingerprint.map(str::to_string);
        let art_owned = session_artifact_dir.clone();
        let view_owned = view_mode.clone();

        let disk_timeline = tokio::task::spawn_blocking(move || {
            let home = dirs::home_dir()?;
            let normalized_tool = tool.trim().to_ascii_lowercase();
            let is_antigravity = crate::antigravity_swarm::is_antigravity_tool(&tool)
                || normalized_tool.starts_with("antigravity");
            let live_hook_sid = if is_antigravity {
                crate::antigravity_swarm::read_live_hook_session_id(&sid_owned)
            } else {
                None
            };
            let disk_sid =
                crate::bridge::lookup_agent_session_id_from_disk(&app_dir, &sid_owned).or(acp_sid);

            let discovered = if is_antigravity {
                let agy_home = crate::antigravity_swarm::default_agy_home()
                    .unwrap_or_else(|| home.join(".gemini").join("antigravity-cli"));
                live_hook_sid
                    .as_deref()
                    .and_then(|sid| discover_antigravity_transcript_in(&agy_home, Some(sid)))
                    .or_else(|| discover_antigravity_transcript_in(&agy_home, disk_sid.as_deref()))
            } else {
                discover_local_transcript(&home, &tool, &project_path, disk_sid.as_deref())
            }?;
            read_discovered_transcript(
                &sid_owned,
                &discovered,
                since_owned.as_deref(),
                eff_limit,
                agent_running,
                &view_owned,
                art_owned.as_deref(),
            )
        })
        .await
        .ok()
        .flatten();

        if let Some(timeline) = disk_timeline {
            if timeline.unchanged || !timeline.items.is_empty() {
                return timeline;
            }
        }
    }

    // 3. Fallback: ANSI-stripped terminal output mirror.
    match bridge
        .get_session_output(session_id, Some(400), Some("text"))
        .await
    {
        Ok(out) => {
            let trimmed = out.content.trim();
            if trimmed.is_empty() {
                let fp = "empty:0".to_string();
                return SessionChatTimeline {
                    session_id: session_id.to_string(),
                    source: "empty".to_string(),
                    view_mode,
                    unchanged: since_fingerprint.is_some_and(|prev| prev == fp),
                    fingerprint: fp,
                    items: Vec::new(),
                    can_send_acp: is_structured,
                    can_cancel: is_structured && agent_running,
                    agent_running,
                    artifact_dir: session_artifact_dir,
                    transcript_path: None,
                };
            }
            let hash = fnv1a_64(trimmed.as_bytes());
            let fp = format!("term:{hash:016x}:{}", trimmed.len());
            if since_fingerprint.is_some_and(|prev| prev == fp) {
                return SessionChatTimeline {
                    session_id: session_id.to_string(),
                    source: "terminal_mirror".to_string(),
                    view_mode,
                    fingerprint: fp,
                    unchanged: true,
                    items: Vec::new(),
                    can_send_acp: is_structured,
                    can_cancel: is_structured && agent_running,
                    agent_running,
                    artifact_dir: session_artifact_dir,
                    transcript_path: None,
                };
            }
            SessionChatTimeline {
                session_id: session_id.to_string(),
                source: "terminal_mirror".to_string(),
                view_mode,
                fingerprint: fp,
                unchanged: false,
                items: vec![ChatTimelineItem {
                    id: format!("term-{hash:016x}"),
                    role: "assistant".to_string(),
                    markdown: trimmed.to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    timestamp: None,
                    turn_id: None,
                    streaming: agent_running,
                }],
                can_send_acp: is_structured,
                can_cancel: is_structured && agent_running,
                agent_running,
                artifact_dir: session_artifact_dir,
                transcript_path: None,
            }
        }
        Err(_) => {
            let fp = "empty:err".to_string();
            SessionChatTimeline {
                session_id: session_id.to_string(),
                source: "empty".to_string(),
                view_mode,
                unchanged: since_fingerprint.is_some_and(|prev| prev == fp),
                fingerprint: fp,
                items: Vec::new(),
                can_send_acp: is_structured,
                can_cancel: is_structured && agent_running,
                agent_running,
                artifact_dir: session_artifact_dir,
                transcript_path: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_claude_jsonl_with_thinking_tool_calls_and_results() {
        let jsonl = r#"
{"type":"mode","mode":"normal"}
{"type":"user","uuid":"u1","timestamp":"2026-11-29T10:00:00Z","message":{"role":"user","content":"Summarize Cargo.toml"}}
{"type":"assistant","uuid":"a1","timestamp":"2026-11-29T10:00:02Z","message":{"id":"msg_1","role":"assistant","content":[{"type":"thinking","thinking":"Inspecting Cargo.toml first."},{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"Cargo.toml"}},{"type":"text","text":"Reading `Cargo.toml` now."}]}}
{"type":"user","uuid":"u2","timestamp":"2026-11-29T10:00:03Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"[package]\nname = \"gato\""}]}}
{"type":"assistant","uuid":"a2","timestamp":"2026-11-29T10:00:05Z","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"| Field | Value |\n|---|---|\n| name | gato |"}]}}
"#;

        let items = parse_claude_jsonl(jsonl, 50);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].role, "user");
        assert_eq!(items[0].markdown, "Summarize Cargo.toml");

        assert_eq!(items[1].role, "assistant");
        assert_eq!(
            items[1].thinking.as_deref(),
            Some("Inspecting Cargo.toml first.")
        );
        assert_eq!(items[1].tool_calls.len(), 1);
        assert_eq!(items[1].tool_calls[0].name, "Read");
        assert_eq!(items[1].tool_calls[0].status, "done");
        assert_eq!(
            items[1].tool_calls[0].file_path.as_deref(),
            Some("Cargo.toml")
        );
        assert!(items[1].tool_calls[0]
            .output_preview
            .as_deref()
            .unwrap_or("")
            .contains("name = \"gato\""));
        assert!(items[1].markdown.contains("Reading `Cargo.toml` now."));
        assert!(items[1].markdown.contains("| name | gato |"));
        assert_eq!(items[1].timestamp.as_deref(), Some("2026-11-29T10:00:05Z"));
    }

    #[test]
    fn parses_antigravity_transcript_jsonl_and_strips_metadata_wrappers() {
        let jsonl = r#"
{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:00Z","content":"<USER_REQUEST>\nShow me the demo video\n</USER_REQUEST>\n<ADDITIONAL_METADATA>ignored</ADDITIONAL_METADATA>"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:01Z","thinking":"Check files first","tool_calls":[{"name":"read_file","args":{"Path":"\"/repo/demo.mp4\""}}]}
{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-29T10:00:02Z","content":"Created At: 2026-11-29\nCompleted At: 2026-11-29\nFound /repo/demo.mp4"}
{"step_index":3,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"internal noise"}
{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:03Z","content":"Here is `/repo/demo.mp4`."}
"#;

        let items = parse_antigravity_jsonl(jsonl, 50);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].role, "user");
        assert_eq!(items[0].markdown, "Show me the demo video");

        assert_eq!(items[1].role, "assistant");
        assert_eq!(items[1].thinking.as_deref(), Some("Check files first"));
        assert_eq!(items[1].tool_calls.len(), 1);
        assert_eq!(items[1].tool_calls[0].name, "read_file");
        assert_eq!(
            items[1].tool_calls[0].file_path.as_deref(),
            Some("/repo/demo.mp4")
        );
        assert_eq!(
            items[1].tool_calls[0].input_summary.as_deref(),
            Some("demo.mp4")
        );
        assert_eq!(
            items[1].tool_calls[0].output_preview.as_deref(),
            Some("Found /repo/demo.mp4")
        );
        assert_eq!(items[1].markdown, "Here is `/repo/demo.mp4`.");
        assert_eq!(items[1].timestamp.as_deref(), Some("2026-11-29T10:00:03Z"));
    }

    #[test]
    fn coalesces_multi_step_antigravity_turn_into_single_assistant_card_with_paired_outputs() {
        let jsonl = r#"
{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:00Z","content":"<USER_REQUEST>Audit transcript reader</USER_REQUEST>"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:01Z","thinking":"Step 1: inspect files","content":"","tool_calls":[{"name":"default_api:read_file","args":{"Path":"\"/repo/src/transcript_reader.rs\""}},{"name":"default_api:read_file","args":{"Path":"\"/repo/src/antigravity_swarm.rs\""}}]}
{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-29T10:00:02Z","content":"Created At: 2026-11-29\nCompleted At: 2026-11-29\nRead transcript_reader.rs"}
{"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-29T10:00:02Z","content":"Created At: 2026-11-29\nCompleted At: 2026-11-29\nRead antigravity_swarm.rs"}
{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:03Z","thinking":"Step 2: run cargo test","content":"Checking tests now.","tool_calls":[{"name":"default_api:run_command","args":{"CommandLine":"\"cargo test\"","toolSummary":"\"Unit test execution\""}}]}
{"step_index":5,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-29T10:00:04Z","content":"Created At: 2026-11-29\nCompleted At: 2026-11-29\n10 passed"}
{"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:05Z","thinking":"Step 3: check clippy","content":"","tool_calls":[{"name":"default_api:run_command","args":{"CommandLine":"\"cargo clippy\"","toolSummary":"\"Clippy lint check\""}}]}
{"step_index":7,"source":"MODEL","type":"GENERIC","status":"ERROR","created_at":"2026-11-29T10:00:06Z","content":"Created At: 2026-11-29\nCompleted At: 2026-11-29\n1 warning"}
{"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:07Z","thinking":"Step 4: summarize","content":"Audit complete — all 10 tests pass."}
{"step_index":9,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:01:00Z","content":"<USER_REQUEST>Thanks!</USER_REQUEST>"}
{"step_index":10,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:01:02Z","content":"You're welcome!"}
"#;

        let items = parse_antigravity_jsonl(jsonl, 50);
        // 2 user turns + 2 coalesced assistant turns = 4 items (not 7!)
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].role, "user");
        assert_eq!(items[0].markdown, "Audit transcript reader");

        let reply = &items[1];
        assert_eq!(reply.role, "assistant");
        assert!(!reply.streaming);
        assert_eq!(reply.timestamp.as_deref(), Some("2026-11-29T10:00:07Z"));
        assert_eq!(
            reply.thinking.as_deref(),
            Some("Step 1: inspect files\n\nStep 2: run cargo test\n\nStep 3: check clippy\n\nStep 4: summarize")
        );
        assert_eq!(
            reply.markdown,
            "Checking tests now.\n\nAudit complete — all 10 tests pass."
        );
        assert_eq!(reply.tool_calls.len(), 4);
        assert_eq!(reply.tool_calls[0].name, "read_file");
        assert_eq!(
            reply.tool_calls[0].output_preview.as_deref(),
            Some("Read transcript_reader.rs")
        );
        assert_eq!(reply.tool_calls[1].name, "read_file");
        assert_eq!(
            reply.tool_calls[1].output_preview.as_deref(),
            Some("Read antigravity_swarm.rs")
        );
        assert_eq!(reply.tool_calls[2].name, "run_command");
        assert_eq!(
            reply.tool_calls[2].input_summary.as_deref(),
            Some("Unit test execution")
        );
        assert_eq!(reply.tool_calls[2].status, "done");
        assert_eq!(
            reply.tool_calls[2].output_preview.as_deref(),
            Some("10 passed")
        );
        assert_eq!(reply.tool_calls[3].name, "run_command");
        assert_eq!(reply.tool_calls[3].status, "error");
        assert_eq!(
            reply.tool_calls[3].output_preview.as_deref(),
            Some("1 warning")
        );

        assert_eq!(items[2].role, "user");
        assert_eq!(items[2].markdown, "Thanks!");
        assert_eq!(items[3].role, "assistant");
        assert_eq!(items[3].markdown, "You're welcome!");
    }

    #[test]
    fn antigravity_user_input_handles_context_summary_system_messages_and_metadata() {
        let jsonl = r#"
{"step_index":0,"source":"SYSTEM","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:00Z","content":"The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-29T10:00:00Z sender=system content=[swarm] new board message #180\n</SYSTEM_MESSAGE>The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-29T10:00:00Z sender=59d4a3b6 content=brief\n</SYSTEM_MESSAGE>"}
{"step_index":1,"source":"SYSTEM","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:01Z","content":"[board] the latest message is #181 from @worker"}
{"step_index":2,"source":"SYSTEM","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:02Z","content":"[Message] timestamp=2026-11-29T10:00:02Z sender=59d4a3b6 priority=HIGH content=wake up"}
{"step_index":3,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:03Z","content":"<SYSTEM_MESSAGE>\ninternal wakeup\n</SYSTEM_MESSAGE>\n<USER_REQUEST>\nFix the transcript parser\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ncwd: /Users/jixing/Code/gato\n</ADDITIONAL_METADATA>"}
{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:04Z","content":"Working on it."}
{"step_index":5,"source":"SYSTEM","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:05Z","content":"<CONTEXT_SUMMARY>\n12 KB compacted conversation summary...\n</CONTEXT_SUMMARY>"}
{"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T10:00:06Z","content":"Continuing after compaction."}
{"step_index":7,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T10:00:07Z","content":"Plain follow-up prompt\n<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>\n<SYSTEM_MESSAGE>noise</SYSTEM_MESSAGE>"}
"#;

        let items = parse_antigravity_jsonl(jsonl, 50);
        assert_eq!(items.len(), 5);

        assert_eq!(items[0].role, "user");
        assert_eq!(items[0].markdown, "Fix the transcript parser");

        assert_eq!(items[1].role, "assistant");
        assert_eq!(items[1].markdown, "Working on it.");

        assert_eq!(items[2].role, "status");
        assert_eq!(items[2].markdown, "Conversation compacted");

        // Compaction status divider starts a fresh assistant turn cleanly.
        assert_eq!(items[3].role, "assistant");
        assert_eq!(items[3].markdown, "Continuing after compaction.");

        assert_eq!(items[4].role, "user");
        assert_eq!(items[4].markdown, "Plain follow-up prompt");
    }

    #[test]
    fn antigravity_worker_uuid_resolves_to_coordinator_transcript() {
        let home = tempdir().expect("tempdir");
        let agy_home = home.path().join(".gemini").join("antigravity-cli");
        let coord = "11111111-2222-3333-4444-555555555555";
        let swarm_worker = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let subagent_worker = "99999999-8888-7777-6666-555555555555";
        let solo_coord = "77777777-6666-5555-4444-333333333333";

        // 1. Coordinator with swarm/members.json + transcript.jsonl
        let coord_brain = agy_home.join("brain").join(coord);
        let coord_logs = coord_brain.join(".system_generated").join("logs");
        let coord_swarm = coord_brain.join(".system_generated").join("swarm");
        fs::create_dir_all(&coord_logs).expect("mkdir coord logs");
        fs::create_dir_all(&coord_swarm).expect("mkdir coord swarm");
        let coord_transcript = coord_logs.join("transcript.jsonl");
        fs::write(
            &coord_transcript,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Main user prompt</USER_REQUEST>\"}\n",
        )
        .expect("write coord transcript");
        fs::write(coord_swarm.join("members.json"), "{\"members\":{}}")
            .expect("write members.json");

        // Swarm worker referencing sender=<coord>
        let worker_logs = agy_home
            .join("brain")
            .join(swarm_worker)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&worker_logs).expect("mkdir worker logs");
        fs::write(
            worker_logs.join("transcript.jsonl"),
            format!(
                "{{\"step_index\":0,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] timestamp=2026-11-29T10:00:00Z sender=system content=[swarm] new board message #1\"}}\n\
                 {{\"step_index\":1,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] timestamp=2026-11-29T10:00:00Z sender={coord} content=You have just started.\"}}\n"
            ),
        )
        .expect("write worker transcript");

        let disc = discover_local_transcript(home.path(), "antigravity", "", Some(swarm_worker))
            .expect("discover swarm worker -> coordinator");
        assert_eq!(disc.format, TranscriptFormat::Antigravity);
        assert_eq!(disc.path, coord_transcript);
        assert_eq!(disc.artifact_dir.as_deref(), Some(coord_brain.as_path()));

        // 2. Subagent worker without swarm/members.json still resolves to parent coordinator
        let solo_brain = agy_home.join("brain").join(solo_coord);
        let solo_logs = solo_brain.join(".system_generated").join("logs");
        fs::create_dir_all(&solo_logs).expect("mkdir solo logs");
        let solo_transcript = solo_logs.join("transcript.jsonl");
        fs::write(
            &solo_transcript,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Solo prompt</USER_REQUEST>\"}\n",
        )
        .expect("write solo transcript");

        let sub_logs = agy_home
            .join("brain")
            .join(subagent_worker)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&sub_logs).expect("mkdir subagent logs");
        fs::write(
            sub_logs.join("transcript.jsonl"),
            format!(
                "{{\"step_index\":0,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] timestamp=2026-11-29T10:00:00Z sender={solo_coord} content=Subagent task\"}}\n"
            ),
        )
        .expect("write subagent transcript");

        let disc_sub = discover_local_transcript(home.path(), "agy", "", Some(subagent_worker))
            .expect("discover subagent -> parent");
        assert_eq!(disc_sub.path, solo_transcript);
        assert_eq!(disc_sub.artifact_dir.as_deref(), Some(solo_brain.as_path()));

        // 3. Standalone coordinator stays on its own transcript
        let disc_solo = discover_local_transcript(home.path(), "antigravity", "", Some(solo_coord))
            .expect("discover solo coordinator");
        assert_eq!(disc_solo.path, solo_transcript);
    }

    #[test]
    fn normalizes_tool_names_prefers_tool_summary_and_unescapes_antigravity_args() {
        let jsonl = r#"
{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>Check tools</USER_REQUEST>"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"default_api:run_command","args":{"CommandLine":"\"cargo test --lib\"","toolSummary":"\"Unit test execution\""}},{"name":"default_api:run_command","args":{"CommandLine":"\"echo \\\"hello\\\"\\nworld\""}},{"name":"default_api:read_file","args":{"Path":"\"/Users/jixing/Code/gato/desktop/src-tauri/src/bridge.rs\""}}]}
"#;

        let items = parse_antigravity_jsonl(jsonl, 50);
        assert_eq!(items.len(), 2);
        let calls = &items[1].tool_calls;
        assert_eq!(calls.len(), 3);

        // 1. Prefers toolSummary & strips default_api:
        assert_eq!(calls[0].name, "run_command");
        assert_eq!(
            calls[0].input_summary.as_deref(),
            Some("Unit test execution")
        );

        // 2. Falls back to CommandLine & unescapes double-quoted JSON escapes
        assert_eq!(calls[1].name, "run_command");
        assert_eq!(
            calls[1].input_summary.as_deref(),
            Some("echo \"hello\" world")
        );

        // 3. Strips default_api:, shortens long Path to basename in summary, keeps full path in file_path
        assert_eq!(calls[2].name, "read_file");
        assert_eq!(calls[2].input_summary.as_deref(), Some("bridge.rs"));
        assert_eq!(
            calls[2].file_path.as_deref(),
            Some("/Users/jixing/Code/gato/desktop/src-tauri/src/bridge.rs")
        );
    }

    #[test]
    fn parses_codex_jsonl_skipping_injected_boilerplate_and_pairing_calls() {
        let jsonl = r#"
{"timestamp":"2026-11-29T10:00:00Z","type":"response_item","payload":{"type":"message","id":"m0","role":"user","content":[{"type":"input_text","text":"<environment_context>\n<cwd>/repo</cwd>\n</environment_context>"}]}}
{"timestamp":"2026-11-29T10:00:01Z","type":"response_item","payload":{"type":"message","id":"m1","role":"user","content":[{"type":"input_text","text":"Run tests"}]}}
{"timestamp":"2026-11-29T10:00:02Z","type":"response_item","payload":{"type":"reasoning","id":"r1","summary":[{"text":"Need to run cargo test."}]}}
{"timestamp":"2026-11-29T10:00:03Z","type":"response_item","payload":{"type":"function_call","id":"fc1","call_id":"call_42","name":"shell","arguments":"{\"command\":\"cargo test\"}"}}
{"timestamp":"2026-11-29T10:00:04Z","type":"response_item","payload":{"type":"function_call_output","id":"fco1","call_id":"call_42","output":[{"type":"input_text","text":"test result: ok. 12 passed"}]}}
{"timestamp":"2026-11-29T10:00:05Z","type":"response_item","payload":{"type":"message","id":"m2","role":"assistant","status":"completed","content":[{"type":"output_text","text":"All 12 tests passed."}]}}
"#;

        let items = parse_codex_jsonl(jsonl, 50);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].role, "user");
        assert_eq!(items[0].markdown, "Run tests");

        assert_eq!(items[1].role, "assistant");
        assert_eq!(
            items[1].thinking.as_deref(),
            Some("Need to run cargo test.")
        );
        assert_eq!(items[1].tool_calls.len(), 1);
        assert_eq!(items[1].tool_calls[0].name, "shell");
        assert_eq!(
            items[1].tool_calls[0].input_summary.as_deref(),
            Some("cargo test")
        );
        assert_eq!(items[1].tool_calls[0].status, "done");
        assert_eq!(
            items[1].tool_calls[0].output_preview.as_deref(),
            Some("test result: ok. 12 passed")
        );
        assert_eq!(items[1].markdown, "All 12 tests passed.");
        assert_eq!(items[1].timestamp.as_deref(), Some("2026-11-29T10:00:05Z"));
    }

    #[test]
    fn fingerprint_short_circuits_and_tail_bound_caps_large_files() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("sess-1.jsonl");
        let mut big = String::new();
        for i in 0..30 {
            big.push_str(&format!(
                "{{\"type\":\"user\",\"uuid\":\"u{i}\",\"message\":{{\"role\":\"user\",\"content\":\"msg {i} {}\"}}}}\n",
                "x".repeat(200)
            ));
        }
        fs::write(&path, &big).expect("write jsonl");

        // Test tail-bound reading drops partial first line safely
        let tail = read_tail_text(&path, 1024).expect("tail read");
        assert!(tail.len() <= 1024);
        assert!(tail.contains("msg 29"));
        let parsed_tail = parse_claude_jsonl(&tail, 50);
        assert!(!parsed_tail.is_empty());
        assert!(parsed_tail.last().unwrap().markdown.starts_with("msg 29"));

        // Test fingerprint unchanged short-circuit
        let disc = DiscoveredTranscript {
            format: TranscriptFormat::Claude,
            path: path.clone(),
            artifact_dir: None,
        };
        let first = read_discovered_transcript("s1", &disc, None, 10, false, "terminal", None)
            .expect("first read");
        assert!(!first.unchanged);
        assert_eq!(first.items.len(), 10);
        assert!(first.items.last().unwrap().markdown.starts_with("msg 29"));

        let second = read_discovered_transcript(
            "s1",
            &disc,
            Some(&first.fingerprint),
            10,
            false,
            "terminal",
            None,
        )
        .expect("second read");
        assert!(second.unchanged);
        assert!(second.items.is_empty());
        assert_eq!(second.fingerprint, first.fingerprint);
    }

    #[test]
    fn folds_acp_replay_rows_with_grouped_messages_and_tool_lifecycle() {
        let rows: Vec<Value> = vec![
            serde_json::json!({
                "id": "user-1",
                "group_id": "g-u1",
                "kind": "user_prompt",
                "at": "2026-11-29T10:00:00Z",
                "text": "Check diff"
            }),
            serde_json::json!({
                "id": "start-t1",
                "group_id": "tool-t1",
                "kind": "tool_start",
                "at": "2026-11-29T10:00:01Z",
                "text": "",
                "tool_call_id": "t1",
                "tool": { "name": "Bash", "args_preview": "{\"command\":\"git diff\"}" }
            }),
            serde_json::json!({
                "id": "done-t1",
                "group_id": "tool-t1",
                "kind": "tool_complete",
                "at": "2026-11-29T10:00:02Z",
                "text": "diff --git a/a.rs b/a.rs",
                "tool_call_id": "t1"
            }),
            serde_json::json!({
                "id": "msg-1",
                "group_id": "g-m1",
                "kind": "message",
                "at": "2026-11-29T10:00:03Z",
                "text": "Looks "
            }),
            serde_json::json!({
                "id": "msg-2",
                "group_id": "g-m1",
                "kind": "message",
                "at": "2026-11-29T10:00:04Z",
                "text": "good!"
            }),
            serde_json::json!({
                "id": "start-t2",
                "group_id": "tool-t2",
                "kind": "tool_start",
                "at": "2026-11-29T10:00:05Z",
                "text": "",
                "tool_call_id": "t2",
                "tool": { "name": "default_api:read_file", "args_preview": "{\"Path\":\"\\\"/repo/src/a.rs\\\"\"}" }
            }),
            serde_json::json!({
                "id": "done-t2",
                "group_id": "tool-t2",
                "kind": "tool_complete",
                "at": "2026-11-29T10:00:06Z",
                "text": "fn main() {}",
                "tool_call_id": "t2"
            }),
            serde_json::json!({
                "id": "msg-3",
                "group_id": "g-m2",
                "kind": "message",
                "at": "2026-11-29T10:00:07Z",
                "text": "Verified."
            }),
        ];

        let items = fold_acp_replay_rows(&rows, 50);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].role, "user");
        assert_eq!(items[0].markdown, "Check diff");
        assert_eq!(items[1].role, "assistant");
        assert_eq!(items[1].tool_calls.len(), 2);
        assert_eq!(items[1].tool_calls[0].status, "done");
        assert_eq!(items[1].tool_calls[1].name, "read_file");
        assert_eq!(
            items[1].tool_calls[1].input_summary.as_deref(),
            Some("a.rs")
        );
        assert_eq!(items[1].tool_calls[1].status, "done");
        assert_eq!(items[1].markdown, "Looks good!\n\nVerified.");
        assert_eq!(items[1].timestamp.as_deref(), Some("2026-11-29T10:00:07Z"));
    }
}
