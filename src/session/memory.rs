//! Bounded, on-demand conversation memory for cross-session context sharing.
//!
//! This module performs no startup work and is never called from rendering or
//! ordinary input forwarding. The TUI invokes it only from its background
//! memory worker after the user explicitly opens a session's context.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::Instance;

const MAX_TRANSCRIPT_READ_BYTES: u64 = 256 * 1024;
const MAX_MEMORY_BYTES: usize = 24 * 1024;
const PANE_HISTORY_LINES: usize = 800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySource {
    StructuredEvents,
    ClaudeTranscript,
    CodexTranscript,
    PaneHistory,
}

impl MemorySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::StructuredEvents => "ACP transcript",
            Self::ClaudeTranscript => "Claude transcript",
            Self::CodexTranscript => "Codex transcript",
            Self::PaneHistory => "recent pane history",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMemory {
    pub session_id: String,
    pub title: String,
    pub tool: String,
    pub source: MemorySource,
    pub content: String,
    /// True when the source is intentionally bounded or may not contain the
    /// full conversation. All current providers are bounded by design.
    pub partial: bool,
}

/// Load a bounded read-only snapshot for `instance`.
pub fn load(instance: &Instance) -> Result<SessionMemory> {
    #[cfg(feature = "serve")]
    if instance.is_structured() {
        if let Some(content) = load_structured_events(&instance.id)? {
            return Ok(snapshot(instance, MemorySource::StructuredEvents, content));
        }
        anyhow::bail!(
            "No recorded conversation memory was found for '{}'.",
            instance.title
        );
    }

    if !instance.is_sandboxed() {
        if instance.tool == "claude" {
            if let Some(content) = load_claude_transcript(instance)? {
                return Ok(snapshot(instance, MemorySource::ClaudeTranscript, content));
            }
        } else if instance.tool == "codex" {
            if let Some(content) = load_codex_transcript(instance)? {
                return Ok(snapshot(instance, MemorySource::CodexTranscript, content));
            }
        }
    }

    let tmux = crate::tmux::Session::new(&instance.id, &instance.title)
        .context("resolve the session's tmux pane")?;
    let raw = tmux
        .capture_pane(PANE_HISTORY_LINES)
        .context("capture recent pane history")?;
    let content = crate::tmux::utils::strip_ansi(&raw);
    let content = content.trim().to_string();
    if content.is_empty() {
        anyhow::bail!(
            "No stored transcript or live pane history was found for '{}'.",
            instance.title
        );
    }
    Ok(snapshot(
        instance,
        MemorySource::PaneHistory,
        cap_tail(&content, MAX_MEMORY_BYTES),
    ))
}

fn snapshot(instance: &Instance, source: MemorySource, content: String) -> SessionMemory {
    SessionMemory {
        session_id: instance.id.clone(),
        title: instance.title.clone(),
        tool: instance.tool.clone(),
        source,
        content: cap_tail(content.trim(), MAX_MEMORY_BYTES),
        partial: true,
    }
}

fn load_claude_transcript(instance: &Instance) -> Result<Option<String>> {
    let Some(tail) = load_claude_transcript_tail(instance)? else {
        return Ok(None);
    };
    Ok(render_jsonl_memory(&tail, extract_claude_message))
}

fn load_claude_transcript_tail(instance: &Instance) -> Result<Option<String>> {
    let Some(session_id) = instance.agent_session_id.as_deref() else {
        return Ok(None);
    };
    let home = match super::capture::resolve_agent_home(Some("CLAUDE_CONFIG_DIR"), ".claude") {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    let canonical = super::capture::canonicalize_or_raw(&instance.project_path);
    let encoded = super::capture::encode_claude_project_path(&canonical.to_string_lossy());
    let path = home
        .join("projects")
        .join(encoded)
        .join(format!("{session_id}.jsonl"));
    if !path.is_file() {
        return Ok(None);
    }
    read_file_tail(&path, MAX_TRANSCRIPT_READ_BYTES).map(Some)
}

fn load_codex_transcript(instance: &Instance) -> Result<Option<String>> {
    let Some(tail) = load_codex_transcript_tail(instance)? else {
        return Ok(None);
    };
    Ok(render_jsonl_memory(&tail, extract_codex_message))
}

fn load_codex_transcript_tail(instance: &Instance) -> Result<Option<String>> {
    let Some(session_id) = instance.agent_session_id.as_deref() else {
        return Ok(None);
    };
    let home = match super::capture::resolve_agent_home(Some("CODEX_HOME"), ".codex") {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    let sessions = home.join("sessions");
    let Some(path) = find_codex_transcript(&sessions, session_id, 0) else {
        return Ok(None);
    };
    read_file_tail(&path, MAX_TRANSCRIPT_READ_BYTES).map(Some)
}

fn find_codex_transcript(dir: &Path, session_id: &str, depth: usize) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    for entry in super::capture::resilient_read_dir(dir).ok()? {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name();
            if name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                if let Some(found) = find_codex_transcript(&path, session_id, depth + 1) {
                    return Some(found);
                }
            }
        } else if path.extension().and_then(|v| v.to_str()) == Some("jsonl")
            && path
                .file_stem()
                .and_then(|v| v.to_str())
                .is_some_and(|stem| stem.ends_with(session_id))
        {
            return Some(path);
        }
    }
    None
}

const MAX_HUGE_LINE_BACKTRACK: u64 = 8 * 1024 * 1024;

fn read_file_tail(path: &Path, max_bytes: u64) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let len = file
        .metadata()
        .with_context(|| format!("stat {}", path.display()))?
        .len();
    if len == 0 || max_bytes == 0 {
        return Ok(String::new());
    }

    let read_window = |file: &mut File, end: u64| -> Result<(u64, Vec<u8>)> {
        let start = end.saturating_sub(max_bytes);
        file.seek(SeekFrom::Start(start))
            .with_context(|| format!("seek {}", path.display()))?;
        let to_read = (end - start).min(max_bytes) as usize;
        let mut buf = Vec::with_capacity(to_read);
        file.by_ref()
            .take(to_read as u64)
            .read_to_end(&mut buf)
            .with_context(|| format!("read {}", path.display()))?;
        Ok((start, buf))
    };

    let trim_leading_partial = |start: u64, bytes: &mut Vec<u8>| {
        if start > 0 {
            if let Some(newline) = bytes.iter().position(|b| *b == b'\n') {
                bytes.drain(..=newline);
            } else {
                bytes.clear();
            }
        }
    };

    let (start, mut bytes) = read_window(&mut file, len)?;
    trim_leading_partial(start, &mut bytes);

    // If the trailing JSONL line exceeded `max_bytes` (e.g. a base64
    // screenshot), scan backward up to `MAX_HUGE_LINE_BACKTRACK` to recover
    // the nearest preceding complete lines instead of returning empty memory.
    if bytes.is_empty() && start > 0 {
        let floor = start.saturating_sub(MAX_HUGE_LINE_BACKTRACK);
        let mut cursor = start;
        while cursor > floor {
            let chunk_start = cursor.saturating_sub(max_bytes).max(floor);
            let chunk_len = (cursor - chunk_start) as usize;
            file.seek(SeekFrom::Start(chunk_start))
                .with_context(|| format!("seek {}", path.display()))?;
            let mut chunk = Vec::with_capacity(chunk_len);
            file.by_ref()
                .take(chunk_len as u64)
                .read_to_end(&mut chunk)
                .with_context(|| format!("read {}", path.display()))?;
            if let Some(pos) = chunk.iter().rposition(|b| *b == b'\n') {
                let end = chunk_start + pos as u64 + 1;
                let (earlier_start, mut earlier) = read_window(&mut file, end)?;
                trim_leading_partial(earlier_start, &mut earlier);
                if !earlier.is_empty() {
                    bytes = earlier;
                    break;
                }
                cursor = chunk_start + pos as u64;
            } else {
                cursor = chunk_start;
            }
        }
    }

    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Assistant => "Assistant",
        }
    }
}

fn render_jsonl_memory(
    jsonl: &str,
    extract: fn(&serde_json::Value) -> Option<(Role, String)>,
) -> Option<String> {
    let mut messages: Vec<(Role, String)> = Vec::new();
    for line in jsonl.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some((role, text)) = extract(&value) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() || is_command_wrapper(text) {
            continue;
        }
        if messages
            .last()
            .is_some_and(|(last_role, last)| *last_role == role && last == text)
        {
            continue;
        }
        messages.push((role, text.to_string()));
    }
    if messages.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (role, text) in messages {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push('[');
        out.push_str(role.label());
        out.push_str("]\n");
        out.push_str(&text);
        out.push('\n');
    }
    Some(cap_tail(out.trim(), MAX_MEMORY_BYTES))
}

fn extract_claude_message(value: &serde_json::Value) -> Option<(Role, String)> {
    let role = match value.get("type")?.as_str()? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return None,
    };
    let content = value.get("message")?.get("content")?;
    let text = extract_content_text(content)?;
    Some((role, text))
}

fn extract_codex_message(value: &serde_json::Value) -> Option<(Role, String)> {
    let record_type = value.get("type").and_then(|v| v.as_str());
    let payload = value.get("payload")?;

    if record_type == Some("response_item") && payload.get("type")?.as_str()? == "message" {
        let role = parse_role(payload.get("role")?.as_str()?)?;
        return Some((role, extract_content_text(payload.get("content")?)?));
    }

    if record_type == Some("event_msg") {
        let role = match payload.get("type")?.as_str()? {
            "user_message" => Role::User,
            "agent_message" => Role::Assistant,
            _ => return None,
        };
        let content = payload
            .get("message")
            .or_else(|| payload.get("text"))
            .or_else(|| payload.get("content"))?;
        return Some((role, extract_content_text(content)?));
    }

    None
}

fn parse_role(role: &str) -> Option<Role> {
    match role {
        "user" => Some(Role::User),
        "assistant" => Some(Role::Assistant),
        _ => None,
    }
}

fn extract_content_text(content: &serde_json::Value) -> Option<String> {
    match content {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(parts) => {
            let mut out = Vec::new();
            for part in parts {
                let kind = part.get("type").and_then(|v| v.as_str());
                if !matches!(kind, None | Some("text" | "input_text" | "output_text")) {
                    continue;
                }
                if let Some(text) = part
                    .get("text")
                    .or_else(|| part.get("content"))
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                {
                    out.push(text);
                }
            }
            (!out.is_empty()).then(|| out.join("\n"))
        }
        _ => None,
    }
}

pub(crate) fn is_command_wrapper(text: &str) -> bool {
    text.starts_with("<local-command-") || text.starts_with("<command-")
}

fn cap_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let tail = &text[start..];
    let tail = tail
        .find('\n')
        .map(|newline| &tail[newline + 1..])
        .unwrap_or(tail);
    format!("[Earlier memory omitted from this bounded snapshot]\n{tail}")
}

#[cfg(feature = "serve")]
fn load_structured_events(session_id: &str) -> Result<Option<String>> {
    let events = load_structured_event_rows(session_id)?;
    if events.is_empty() {
        return Ok(None);
    }

    let (summary, summarized_until) = super::conversation_summary::last_summary(&events);
    let (recent, _, _) =
        super::conversation_summary::extract_transcript_delta(&events, summarized_until);
    let mut content = String::new();
    if let Some(summary) = summary {
        content.push_str("[Summary so far]\n");
        content.push_str(summary.trim());
        content.push_str("\n\n");
    }
    if !recent.trim().is_empty() {
        content.push_str("[Recent activity]\n");
        content.push_str(recent.trim());
    }
    if content.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(cap_tail(content.trim(), MAX_MEMORY_BYTES)))
}

#[cfg(feature = "serve")]
fn load_structured_event_rows(session_id: &str) -> Result<Vec<(u64, crate::acp::state::Event)>> {
    use rusqlite::{params, Connection, OpenFlags};

    const EVENT_LIMIT: usize = 800;
    let db_path = super::get_app_dir()?.join("acp_events.db");
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open read-only ACP memory at {}", db_path.display()))?;
    conn.busy_timeout(std::time::Duration::from_millis(250))?;
    let mut stmt = match conn.prepare(
        "SELECT seq, event_json FROM acp_events
         WHERE session_id = ?1 ORDER BY seq DESC LIMIT ?2",
    ) {
        Ok(stmt) => stmt,
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if message.contains("no such table") =>
        {
            return Ok(Vec::new())
        }
        Err(error) => return Err(error.into()),
    };
    let rows = stmt.query_map(params![session_id, EVENT_LIMIT as i64], |row| {
        let seq = row.get::<_, i64>(0)?.max(0) as u64;
        Ok((seq, row.get::<_, String>(1)?))
    })?;
    let mut events = Vec::new();
    for row in rows {
        let (seq, json) = row?;
        if let Ok(event) = serde_json::from_str::<crate::acp::state::Event>(&json) {
            events.push((seq, event));
        }
    }
    events.reverse();
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_extractors_keep_conversation_text_and_drop_noise() {
        let claude = concat!(
            "{\"type\":\"user\",\"message\":{\"content\":\"Fix it\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Done\"},{\"type\":\"tool_use\",\"text\":\"noise\"}]}}\n"
        );
        let rendered = render_jsonl_memory(claude, extract_claude_message).unwrap();
        assert_eq!(rendered, "[User]\nFix it\n\n[Assistant]\nDone");

        let codex = concat!(
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Check tests\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"All pass\"}]}}\n"
        );
        let rendered = render_jsonl_memory(codex, extract_codex_message).unwrap();
        assert_eq!(rendered, "[User]\nCheck tests\n\n[Assistant]\nAll pass");
    }

    #[test]
    fn bounded_memory_keeps_valid_utf8_tail() {
        let text = format!("old\n{}new", "é".repeat(64));
        let capped = cap_tail(&text, 17);
        assert!(capped.starts_with("[Earlier memory omitted"));
        assert!(capped.ends_with("new"));
    }

    #[test]
    fn load_prefers_claude_native_transcript() {
        let temp = tempfile::TempDir::new().unwrap();
        let _env =
            crate::session::test_support::EnvGuard::set(&[("CLAUDE_CONFIG_DIR", temp.path())]);
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let canonical =
            super::super::capture::canonicalize_or_raw(project.to_string_lossy().as_ref());
        let encoded =
            super::super::capture::encode_claude_project_path(&canonical.to_string_lossy());
        let session_id = "memory-claude-session";
        let transcript_dir = temp.path().join("projects").join(encoded);
        std::fs::create_dir_all(&transcript_dir).unwrap();
        std::fs::write(
            transcript_dir.join(format!("{session_id}.jsonl")),
            "{\"type\":\"user\",\"message\":{\"content\":\"Native context\"}}\n",
        )
        .unwrap();

        let mut instance = Instance::new("source", project.to_string_lossy().as_ref());
        instance.tool = "claude".to_string();
        instance.agent_session_id = Some(session_id.to_string());
        let memory = load(&instance).unwrap();
        assert_eq!(memory.source, MemorySource::ClaudeTranscript);
        assert_eq!(memory.content, "[User]\nNative context");
    }

    #[test]
    fn load_finds_codex_transcript_in_date_tree() {
        let temp = tempfile::TempDir::new().unwrap();
        let _env = crate::session::test_support::EnvGuard::set(&[("CODEX_HOME", temp.path())]);
        let session_id = "memory-codex-session";
        let transcript_dir = temp.path().join("sessions/2026/08/14");
        std::fs::create_dir_all(&transcript_dir).unwrap();
        std::fs::write(
            transcript_dir.join(format!("rollout-{session_id}.jsonl")),
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"Codex context\"}}\n",
        )
        .unwrap();

        let mut instance = Instance::new("source", temp.path().to_string_lossy().as_ref());
        instance.tool = "codex".to_string();
        instance.agent_session_id = Some(session_id.to_string());
        let memory = load(&instance).unwrap();
        assert_eq!(memory.source, MemorySource::CodexTranscript);
        assert_eq!(memory.content, "[Assistant]\nCodex context");
    }

    #[test]
    fn read_file_tail_recovers_earlier_lines_when_last_line_exceeds_window() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("transcript.jsonl");
        let early = "{\"type\":\"user\",\"message\":{\"content\":\"Remember this\"}}\n";
        let giant_line = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":\"{}\"}}}}\n",
            "A".repeat(400 * 1024)
        );
        std::fs::write(&file, format!("{early}{giant_line}")).unwrap();

        let tail = read_file_tail(&file, MAX_TRANSCRIPT_READ_BYTES).unwrap();
        let rendered = render_jsonl_memory(&tail, extract_claude_message)
            .expect("earlier conversation lines must survive a huge trailing JSONL line");
        assert!(rendered.contains("Remember this"));
    }

    #[cfg(feature = "serve")]
    #[test]
    #[serial_test::serial]
    fn load_structured_event_rows_opens_db_under_uri_special_chars_path() {
        let temp = tempfile::TempDir::new().unwrap();
        let special_dir = temp.path().join("app#1?x%20dir");
        std::fs::create_dir_all(&special_dir).unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(&special_dir);

        let db_path = crate::session::get_app_dir().unwrap().join("acp_events.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE acp_events (session_id TEXT NOT NULL, seq INTEGER NOT NULL, event_json TEXT NOT NULL)",
            [],
        )
        .unwrap();
        let event = crate::acp::state::Event::UserPromptSent {
            prompt_id: None,
            text: "hello from special path".to_string(),
            attachments: vec![],
        };
        conn.execute(
            "INSERT INTO acp_events (session_id, seq, event_json) VALUES (?1, ?2, ?3)",
            rusqlite::params!["sess-special", 1i64, serde_json::to_string(&event).unwrap()],
        )
        .unwrap();
        drop(conn);

        let rows = load_structured_event_rows("sess-special")
            .expect("SQLite open must not interpret #/?/% as URI syntax");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 1);
    }
}
