//! Token totals for terminal chats, read from each agent's own files.
//!
//! - Claude Code records usage on every reply in its JSONL transcript, with
//!   each subagent in a separate transcript.
//! - Antigravity records usage per generation in the conversation's SQLite
//!   store, as a protobuf blob.
//!
//! Neither read modifies anything the agent owns.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};

use super::{antigravity_swarm, capture, Instance};

/// Token totals for one conversation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ChatUsage {
    /// Prompt size of the latest reply: how full the context was.
    pub context: u64,
    /// New input plus output over the whole chat. Cache re-reads are left out:
    /// every reply re-reads the conversation so far, which would swamp the rest.
    pub used: u64,
}

/// Detailed token & context usage returned by `GET /api/sessions/{id}/usage`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DetailedUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl DetailedUsage {
    /// Recompute `context_pct` from `context_used` and `context_limit` when both
    /// are available and `context_limit > 0`.
    pub fn refresh_context_pct(&mut self) {
        if let (Some(used), Some(limit)) = (self.context_used, self.context_limit) {
            if limit > 0 {
                let pct = (used as f64 / limit as f64) * 100.0;
                self.context_pct = Some((pct * 100.0).round() / 100.0);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens.unwrap_or(0) == 0
            && self.context_used.unwrap_or(0) == 0
            && self.cost_usd.is_none()
            && self.model.is_none()
    }
}

/// Infer a model's nominal context window size when the transcript does not
/// record `model_context_window` explicitly.
pub fn infer_context_limit(model: &str) -> Option<u64> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("1m") {
        return Some(1_000_000);
    }
    if lower.contains("gemini-2") || lower.contains("gemini-3") || lower.contains("gemini-1.5") {
        return Some(1_000_000);
    }
    if lower.contains("claude") {
        return Some(200_000);
    }
    if lower.contains("gpt-5") || lower.contains("codex") {
        return Some(400_000);
    }
    if lower.contains("gpt-4.1") {
        return Some(1_047_576);
    }
    if lower.contains("o3") || lower.contains("o4") || lower.contains("o1") {
        return Some(200_000);
    }
    if lower.contains("gpt-4o") || lower.contains("gpt-4-turbo") {
        return Some(128_000);
    }
    None
}

/// Reads usage for one chat at a time, keeping enough state that refreshing
/// the same chat only looks at what changed.
#[derive(Default)]
pub(crate) struct UsageReader {
    current: Option<(SourceKey, Source)>,
}

/// Instance ID and agent session ID. The latter changes on `/clear`.
type SourceKey = (String, String);

enum Source {
    Claude {
        transcript: PathBuf,
        totals: ClaudeTotals,
    },
    Antigravity {
        db: PathBuf,
        seen: Option<DbStamp>,
        usage: Option<ChatUsage>,
    },
    Codex {
        rollout: PathBuf,
        seen: Option<(u64, SystemTime)>,
        usage: Option<ChatUsage>,
    },
    Gemini {
        session_file: PathBuf,
        seen: Option<(u64, SystemTime)>,
        usage: Option<ChatUsage>,
    },
}

impl UsageReader {
    /// Latest totals for `inst`, or `None` when its agent is unsupported or
    /// has not recorded any usage.
    pub(crate) fn read(&mut self, inst: &Instance) -> Option<ChatUsage> {
        let key = (inst.id.clone(), inst.agent_session_id.clone()?);
        if self.current.as_ref().is_none_or(|(seen, _)| *seen != key) {
            self.current = Source::locate(inst).map(|source| (key, source));
        }
        self.current.as_mut()?.1.refresh()
    }
}

/// Where an agent keeps the conversation of a session.
pub(super) enum ConversationFile {
    /// Claude Code's JSONL transcript.
    Claude(PathBuf),
    /// Antigravity's SQLite conversation store.
    Antigravity(PathBuf),
}

impl ConversationFile {
    /// `None` when the agent is unsupported or has no conversation yet.
    pub(super) fn locate(inst: &Instance) -> Option<Self> {
        // Sandboxed and SSH agents keep these files on another filesystem.
        if inst.is_sandboxed() || inst.is_ssh() {
            return None;
        }
        let session_id = inst
            .agent_session_id
            .as_deref()
            .filter(|id| capture::is_valid_session_id(id))?;

        if inst.tool == "claude" {
            let home = capture::claude_home_for_host_environment(&inst.resolved_host_environment())
                .ok()?;
            let project = capture::canonicalize_or_raw(&inst.project_path);
            let transcript = home
                .join("projects")
                .join(capture::encode_claude_project_path(
                    &project.to_string_lossy(),
                ))
                .join(format!("{session_id}.jsonl"));
            Some(Self::Claude(transcript))
        } else if antigravity_swarm::is_antigravity_tool(&inst.tool) {
            let db = antigravity_swarm::antigravity_cli_home()?
                .join("conversations")
                .join(format!("{session_id}.db"));
            Some(Self::Antigravity(db))
        } else {
            None
        }
    }
}

impl Source {
    fn locate(inst: &Instance) -> Option<Self> {
        match ConversationFile::locate(inst) {
            Some(ConversationFile::Claude(transcript)) => {
                return Some(Self::Claude {
                    transcript,
                    totals: ClaudeTotals::default(),
                });
            }
            Some(ConversationFile::Antigravity(db)) => {
                return Some(Self::Antigravity {
                    db,
                    seen: None,
                    usage: None,
                });
            }
            None => {}
        }
        // Sandboxed and SSH agents keep these files on another filesystem.
        if inst.is_sandboxed() || inst.is_ssh() {
            return None;
        }
        let session_id = inst
            .agent_session_id
            .as_deref()
            .filter(|id| capture::is_valid_session_id(id))?;
        if inst.tool == "codex" {
            let rollout = find_codex_rollout_path(session_id)?;
            Some(Self::Codex {
                rollout,
                seen: None,
                usage: None,
            })
        } else if inst.tool == "gemini" {
            let session_file = find_gemini_session_path(&inst.project_path, session_id)?;
            Some(Self::Gemini {
                session_file,
                seen: None,
                usage: None,
            })
        } else {
            None
        }
    }

    fn refresh(&mut self) -> Option<ChatUsage> {
        let usage = match self {
            Self::Claude { transcript, totals } => {
                if let Err(error) = totals.refresh(transcript) {
                    tracing::trace!(target: "session.usage", %error, "claude transcript unreadable");
                }
                Some(totals.usage)
            }
            Self::Antigravity { db, seen, usage } => {
                refresh_antigravity(db, seen, usage);
                *usage
            }
            Self::Codex {
                rollout,
                seen,
                usage,
            } => {
                let stamp = file_stamp(rollout);
                if stamp.is_none() {
                    *usage = None;
                } else if *seen != stamp {
                    *usage = read_codex_rollout_detailed(rollout).map(|d| ChatUsage {
                        context: d.context_used.unwrap_or(0),
                        used: d.input_tokens.saturating_add(d.output_tokens),
                    });
                    *seen = stamp;
                }
                *usage
            }
            Self::Gemini {
                session_file,
                seen,
                usage,
            } => {
                let stamp = file_stamp(session_file);
                if stamp.is_none() {
                    *usage = None;
                } else if *seen != stamp {
                    *usage = read_gemini_session_detailed(session_file).map(|d| ChatUsage {
                        context: d.context_used.unwrap_or(0),
                        used: d.input_tokens.saturating_add(d.output_tokens),
                    });
                    *seen = stamp;
                }
                *usage
            }
        };
        usage.filter(|usage| *usage != ChatUsage::default())
    }
}

/// Running totals over a Claude transcript and its subagents' transcripts.
#[derive(Default)]
struct ClaudeTotals {
    /// Bytes already parsed per file, always ending on a line boundary.
    offsets: HashMap<PathBuf, u64>,
    /// Tokens already counted per message ID. Claude writes one line per
    /// content block and repeats the whole reply's usage on each of them.
    counted: HashMap<String, (u64, u64, u64)>,
    usage: ChatUsage,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    latest_model: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, rename = "isSidechain")]
    is_sidechain: bool,
    message: ClaudeMessage,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: String,
    model: Option<String>,
    usage: ClaudeTokens,
}

#[derive(Deserialize)]
struct ClaudeTokens {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl ClaudeTotals {
    fn refresh(&mut self, transcript: &Path) -> io::Result<()> {
        let rewritten = self.offsets.iter().any(|(path, offset)| {
            fs::metadata(path).map_or(true, |metadata| metadata.len() < *offset)
        });
        if rewritten {
            *self = Self::default();
        }
        self.read_new_lines(transcript, true)?;
        for subagent in subagent_transcripts(transcript) {
            self.read_new_lines(&subagent, false)?;
        }
        Ok(())
    }

    fn read_new_lines(&mut self, path: &Path, is_main: bool) -> io::Result<()> {
        let mut offset = self.offsets.get(path).copied().unwrap_or(0);
        let mut file = File::open(path)?;
        if file.metadata()?.len() <= offset {
            return Ok(());
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // A line without its newline is still being written; leave it for
            // the next refresh.
            if line.last() != Some(&b'\n') {
                break;
            }
            offset += read as u64;
            self.count_line(&line, is_main);
        }
        self.offsets.insert(path.to_path_buf(), offset);
        Ok(())
    }

    fn count_line(&mut self, line: &[u8], is_main: bool) {
        let Ok(line) = std::str::from_utf8(line) else {
            return;
        };
        // Skip the JSON parse for tool output, which can be megabytes long.
        if !line.contains("\"usage\"") {
            return;
        }
        let Ok(ClaudeEntry {
            kind,
            is_sidechain,
            message: ClaudeMessage { id, model, usage },
        }) = serde_json::from_str(line)
        else {
            return;
        };
        // `<synthetic>` replies are local notices, not model output.
        if kind != "assistant" || model.as_deref() == Some("<synthetic>") {
            return;
        }

        let new_input = usage
            .input_tokens
            .unwrap_or(0)
            .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0));
        let output = usage.output_tokens.unwrap_or(0);
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let used = new_input.saturating_add(output);
        let counted = self.counted.entry(id).or_default();
        let prev_used = counted.0.saturating_add(counted.1);
        self.usage.used = self
            .usage
            .used
            .saturating_add(used.saturating_sub(prev_used));
        self.input_tokens = self
            .input_tokens
            .saturating_add(new_input.saturating_sub(counted.0));
        self.output_tokens = self
            .output_tokens
            .saturating_add(output.saturating_sub(counted.1));
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(cache_read.saturating_sub(counted.2));
        counted.0 = new_input.max(counted.0);
        counted.1 = output.max(counted.1);
        counted.2 = cache_read.max(counted.2);

        if is_main && !is_sidechain {
            self.usage.context = new_input.saturating_add(cache_read);
            if let Some(m) = model.filter(|m| !m.is_empty()) {
                self.latest_model = Some(m);
            }
        }
    }
}

/// Claude keeps a chat's subagent transcripts under `<session-id>/subagents/`,
/// next to `<session-id>.jsonl`.
fn subagent_transcripts(transcript: &Path) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 3;

    let mut transcripts = Vec::new();
    let mut pending = vec![(transcript.with_extension("").join("subagents"), 0)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() && depth < MAX_DEPTH {
                pending.push((path, depth + 1));
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
                transcripts.push(path);
            }
        }
    }
    transcripts
}

/// Size and modification time of a conversation's database and its
/// write-ahead log. Any write changes at least one of them.
pub(super) type DbStamp = [Option<(u64, SystemTime)>; 2];

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

/// Stamp of an Antigravity conversation. Take it before reading, so that a
/// write landing during the read is picked up by the next refresh.
pub(super) fn antigravity_db_stamp(db: &Path) -> DbStamp {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    [file_stamp(db), file_stamp(Path::new(&wal))]
}

/// Open the conversation that `stamp` was taken of, for reading.
pub(super) fn open_antigravity_conversation(
    db: &Path,
    stamp: &DbStamp,
) -> rusqlite::Result<Connection> {
    open_antigravity_db(db, stamp[1].is_some_and(|(len, _)| len > 0))
}

fn refresh_antigravity(db: &Path, seen: &mut Option<DbStamp>, usage: &mut Option<ChatUsage>) {
    let stamp = antigravity_db_stamp(db);
    if stamp[0].is_none() {
        *usage = None;
        return;
    }
    if *seen == Some(stamp) {
        return;
    }
    match open_antigravity_conversation(db, &stamp).and_then(|conn| antigravity_usage(&conn)) {
        Ok(latest) => {
            *usage = latest;
            *seen = Some(stamp);
        }
        Err(error) => {
            tracing::trace!(target: "session.usage", %error, "antigravity usage unreadable");
            // Keep the last totals while Antigravity holds the lock. Anything
            // else means they can no longer be trusted.
            if !matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            ) {
                *usage = None;
            }
        }
    }
}

/// Open a conversation without leaving files behind. Even a read-only open of
/// a WAL-mode database creates `-wal` and `-shm` files when they are missing,
/// and cannot remove them again. `immutable=1` avoids that but ignores the
/// log, so it is only used when the log holds nothing.
fn open_antigravity_db(db: &Path, wal_has_data: bool) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if wal_has_data {
        let conn = Connection::open_with_flags(db, flags)?;
        conn.busy_timeout(Duration::from_millis(100))?;
        return Ok(conn);
    }
    let path = db
        .to_str()
        .ok_or_else(|| rusqlite::Error::InvalidPath(db.to_path_buf()))?
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    Connection::open_with_flags(
        format!("file:{path}?immutable=1"),
        flags | OpenFlags::SQLITE_OPEN_URI,
    )
}

/// Total a conversation's usage. `Ok(None)` means a row did not look the way
/// we expect, so no total can be trusted.
fn antigravity_usage(conn: &Connection) -> rusqlite::Result<Option<ChatUsage>> {
    let mut statement = conn.prepare("SELECT data FROM gen_metadata ORDER BY idx")?;
    let mut rows = statement.query([])?;
    let mut total = ChatUsage::default();
    let mut previous_unreadable = false;
    while let Some(row) = rows.next()? {
        // Only the newest row may be unreadable: its reply can still be
        // streaming.
        if previous_unreadable {
            return Ok(None);
        }
        let data = row.get_ref(0)?.as_blob().unwrap_or_default();
        match antigravity_reply_usage(data) {
            Some(reply) => {
                total.used = total.used.saturating_add(reply.used);
                // Failed requests are recorded with every count at zero.
                if reply.context > 0 {
                    total.context = reply.context;
                }
            }
            None => previous_unreadable = true,
        }
    }
    Ok(Some(total))
}

/// Decode one reply's usage from a `gen_metadata` row (message 1, field 4).
///
/// The schema is undocumented. These are the field numbers of the usage
/// message embedded in the `agy` binary. Output must equal thinking plus
/// response, which rejects the row if a future version renumbers them.
fn antigravity_reply_usage(row: &[u8]) -> Option<ChatUsage> {
    let mut message = proto_message(proto_message(row, 1)?, 4)?;
    let (mut input, mut output, mut cache_write, mut cache_read) = (0, 0, 0, 0);
    let (mut thinking, mut response) = (0, 0);
    while !message.is_empty() {
        let (field, value) = next_proto_field(&mut message)?;
        let count = match field {
            2 => &mut input,
            3 => &mut output,
            4 => &mut cache_write,
            5 => &mut cache_read,
            9 => &mut thinking,
            10 => &mut response,
            _ => continue,
        };
        let ProtoValue::Varint(tokens) = value else {
            return None;
        };
        // Also rejects negative counts, which decode as huge varints.
        *count = u64::from(u32::try_from(tokens).ok()?);
    }
    (output == thinking + response).then_some(ChatUsage {
        context: input + cache_write + cache_read,
        used: input + cache_write + output,
    })
}

pub(super) enum ProtoValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// The first occurrence of length-delimited `field` in `message`.
pub(super) fn proto_message(mut message: &[u8], field: u64) -> Option<&[u8]> {
    while !message.is_empty() {
        if let (found, ProtoValue::Bytes(bytes)) = next_proto_field(&mut message)? {
            if found == field {
                return Some(bytes);
            }
        }
    }
    None
}

/// Decode the next field and advance past it. `None` means malformed input.
pub(super) fn next_proto_field<'a>(message: &mut &'a [u8]) -> Option<(u64, ProtoValue<'a>)> {
    let tag = take_varint(message)?;
    let value = match tag & 7 {
        0 => ProtoValue::Varint(take_varint(message)?),
        1 => take_bytes(message, 8).map(|_| ProtoValue::Fixed)?,
        2 => {
            let len = usize::try_from(take_varint(message)?).ok()?;
            ProtoValue::Bytes(take_bytes(message, len)?)
        }
        5 => take_bytes(message, 4).map(|_| ProtoValue::Fixed)?,
        _ => return None,
    };
    Some((tag >> 3, value))
}

fn take_bytes<'a>(message: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (bytes, rest) = message.split_at_checked(len)?;
    *message = rest;
    Some(bytes)
}

fn take_varint(message: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = take_bytes(message, 1)?[0];
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Compact token count: `842`, `12k`, `1.25M`. Mirrors the web `formatTokens`
/// thresholds.
pub(crate) fn format_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        let precision = usize::from(n < 10_000);
        format!("{:.precision$}k", n as f64 / 1_000.0)
    } else {
        let precision = if n < 10_000_000 { 2 } else { 1 };
        format!("{:.precision$}M", n as f64 / 1_000_000.0)
    }
}

// ── Multi-agent detailed usage readers (Claude, Antigravity, Codex, Gemini) ──

/// Read detailed token and context usage for `inst` directly from the agent's
/// on-disk transcript/session store. Returns `None` if no transcript exists or
/// the agent has not recorded any usage yet.
#[cfg_attr(not(feature = "serve"), allow(dead_code))]
pub fn read_detailed_usage(inst: &Instance) -> Option<DetailedUsage> {
    if inst.is_sandboxed() || inst.is_ssh() {
        return None;
    }
    let session_id = inst
        .agent_session_id
        .as_deref()
        .filter(|id| capture::is_valid_session_id(id))?;

    let mut detailed = if inst.tool == "claude" {
        let home =
            capture::claude_home_for_host_environment(&inst.resolved_host_environment()).ok()?;
        let project = capture::canonicalize_or_raw(&inst.project_path);
        let transcript = home
            .join("projects")
            .join(capture::encode_claude_project_path(
                &project.to_string_lossy(),
            ))
            .join(format!("{session_id}.jsonl"));
        let mut totals = ClaudeTotals::default();
        totals.refresh(&transcript).ok()?;
        let mut out = DetailedUsage {
            input_tokens: totals.input_tokens,
            output_tokens: totals.output_tokens,
            cache_read_tokens: (totals.cache_read_tokens > 0).then_some(totals.cache_read_tokens),
            context_used: (totals.usage.context > 0).then_some(totals.usage.context),
            context_limit: totals.latest_model.as_deref().and_then(infer_context_limit),
            context_pct: None,
            cost_usd: None,
            model: totals.latest_model,
        };
        out.refresh_context_pct();
        out
    } else if antigravity_swarm::is_antigravity_tool(&inst.tool) {
        let db = antigravity_swarm::antigravity_cli_home()?
            .join("conversations")
            .join(format!("{session_id}.db"));
        read_antigravity_detailed(&db)?
    } else if inst.tool == "codex" {
        let rollout = find_codex_rollout_path(session_id)?;
        read_codex_rollout_detailed(&rollout)?
    } else if inst.tool == "gemini" {
        let session_file = find_gemini_session_path(&inst.project_path, session_id)?;
        read_gemini_session_detailed(&session_file)?
    } else {
        return None;
    };

    if detailed.model.is_none() {
        detailed.model = inst.agent_model.clone();
    }
    if detailed.context_limit.is_none() {
        detailed.context_limit = detailed.model.as_deref().and_then(infer_context_limit);
    }
    detailed.refresh_context_pct();

    (!detailed.is_empty()).then_some(detailed)
}

#[cfg_attr(not(feature = "serve"), allow(dead_code))]
fn read_antigravity_detailed(db: &Path) -> Option<DetailedUsage> {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    file_stamp(db)?;
    let wal_has_data = file_stamp(Path::new(&wal)).is_some_and(|(len, _)| len > 0);
    let conn = open_antigravity_db(db, wal_has_data).ok()?;
    let mut statement = conn
        .prepare("SELECT data FROM gen_metadata ORDER BY idx")
        .ok()?;
    let mut rows = statement.query([]).ok()?;

    let mut total_input = 0u64;
    let mut total_output = 0u64;
    let mut total_cache_read = 0u64;
    let mut latest_context = 0u64;
    let mut previous_unreadable = false;

    while let Ok(Some(row)) = rows.next() {
        if previous_unreadable {
            return None;
        }
        let data = row.get_ref(0).ok()?.as_blob().unwrap_or_default();
        match antigravity_reply_usage_detailed(data) {
            Some((input, output, cache_read, context)) => {
                total_input = total_input.saturating_add(input);
                total_output = total_output.saturating_add(output);
                total_cache_read = total_cache_read.saturating_add(cache_read);
                if context > 0 {
                    latest_context = context;
                }
            }
            None => previous_unreadable = true,
        }
    }

    let out = DetailedUsage {
        input_tokens: total_input,
        output_tokens: total_output,
        cache_read_tokens: (total_cache_read > 0).then_some(total_cache_read),
        context_used: (latest_context > 0).then_some(latest_context),
        context_limit: None,
        context_pct: None,
        cost_usd: None,
        model: None,
    };
    (!out.is_empty()).then_some(out)
}

#[cfg_attr(not(feature = "serve"), allow(dead_code))]
fn antigravity_reply_usage_detailed(row: &[u8]) -> Option<(u64, u64, u64, u64)> {
    let mut message = proto_message(proto_message(row, 1)?, 4)?;
    let (mut input, mut output, mut cache_write, mut cache_read) = (0, 0, 0, 0);
    let (mut thinking, mut response) = (0, 0);
    while !message.is_empty() {
        let (field, value) = next_proto_field(&mut message)?;
        let count = match field {
            2 => &mut input,
            3 => &mut output,
            4 => &mut cache_write,
            5 => &mut cache_read,
            9 => &mut thinking,
            10 => &mut response,
            _ => continue,
        };
        let ProtoValue::Varint(tokens) = value else {
            return None;
        };
        *count = u64::from(u32::try_from(tokens).ok()?);
    }
    (output == thinking + response).then_some((
        input.saturating_add(cache_write),
        output,
        cache_read,
        input.saturating_add(cache_write).saturating_add(cache_read),
    ))
}

/// Locate the Codex rollout file (`*.jsonl` or `*.jsonl.zst`) for `session_id`
/// under `${CODEX_HOME:-~/.codex}/sessions/`.
fn find_codex_rollout_path(session_id: &str) -> Option<PathBuf> {
    let codex_home = capture::resolve_agent_home(Some("CODEX_HOME"), ".codex").ok()?;
    let sessions_dir = codex_home.join("sessions");
    if !sessions_dir.is_dir() {
        return None;
    }
    let mut entries = Vec::new();
    capture::collect_codex_sessions(&sessions_dir, &mut entries).ok()?;
    entries.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    entries
        .into_iter()
        .find(|(path, _)| {
            capture::extract_codex_uuid_from_filename(path).as_deref() == Some(session_id)
        })
        .map(|(path, _)| path)
}

/// Parse Codex rollout JSONL lines (plain or zstd-compressed) for token usage,
/// context window size, and model metadata.
pub(crate) fn parse_codex_rollout_reader<R: io::Read>(reader: R) -> Option<DetailedUsage> {
    let mut buf = BufReader::new(reader);
    let mut line = String::new();
    let mut out = DetailedUsage::default();
    let mut saw_cumulative = false;
    let mut sum_input = 0u64;
    let mut sum_output = 0u64;
    let mut sum_cache_read = 0u64;

    loop {
        line.clear();
        let read = buf.read_line(&mut line).ok()?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Quick filter to avoid full JSON parse on large unrelated tool events.
        if !trimmed.contains("token")
            && !trimmed.contains("usage")
            && !trimmed.contains("\"model\"")
        {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };

        // Extract model from session_meta, turn_context, or top-level fields.
        if let Some(m) = val
            .get("payload")
            .and_then(|p| p.get("model"))
            .and_then(|v| v.as_str())
            .or_else(|| val.get("model").and_then(|v| v.as_str()))
        {
            if !m.is_empty() {
                out.model = Some(m.to_string());
            }
        }

        // Standard Codex rollout format:
        // {"type":"event_msg","payload":{"type":"token_count","info":{
        //   "total_token_usage":{...}, "last_token_usage":{...}, "model_context_window":...
        // }}}
        let payload = val.get("payload");
        let is_token_count = payload.and_then(|p| p.get("type")).and_then(|v| v.as_str())
            == Some("token_count")
            || val.get("type").and_then(|v| v.as_str()) == Some("token_count");

        if is_token_count {
            let info = payload
                .and_then(|p| p.get("info"))
                .or_else(|| val.get("info"))
                .filter(|v| !v.is_null());

            if let Some(info) = info {
                if let Some(win) = info.get("model_context_window").and_then(|v| v.as_u64()) {
                    if win > 0 {
                        out.context_limit = Some(win);
                    }
                }
                if let Some(total) = info.get("total_token_usage") {
                    let inp = json_u64(total, "input_tokens");
                    let cached = json_u64(total, "cached_input_tokens");
                    let out_tok = json_u64(total, "output_tokens")
                        .saturating_add(json_u64(total, "reasoning_output_tokens"));
                    if inp > 0 || out_tok > 0 || cached > 0 {
                        saw_cumulative = true;
                        out.input_tokens = inp;
                        out.output_tokens = out_tok;
                        out.cache_read_tokens = (cached > 0).then_some(cached);
                    }
                }
                if let Some(last) = info.get("last_token_usage") {
                    let last_inp = json_u64(last, "input_tokens");
                    let last_cached = json_u64(last, "cached_input_tokens");
                    let last_total = json_u64(last, "total_tokens");
                    let ctx = if last_inp > 0 || last_cached > 0 {
                        last_inp.saturating_add(last_cached)
                    } else {
                        last_total
                    };
                    if ctx > 0 {
                        out.context_used = Some(ctx);
                    }
                }
            } else {
                // Flat token_count event without nested `info`.
                let src = payload.unwrap_or(&val);
                let inp = json_u64(src, "input_tokens");
                let cached = json_u64(src, "cached_input_tokens");
                let out_tok = json_u64(src, "output_tokens");
                if inp > 0 || out_tok > 0 {
                    sum_input = sum_input.saturating_add(inp);
                    sum_output = sum_output.saturating_add(out_tok);
                    sum_cache_read = sum_cache_read.saturating_add(cached);
                    let ctx = inp.saturating_add(cached);
                    if ctx > 0 {
                        out.context_used = Some(ctx);
                    }
                }
            }
        } else if let Some(usage) = val
            .get("usage")
            .or_else(|| payload.and_then(|p| p.get("usage")))
        {
            let inp = json_u64(usage, "input_tokens");
            let cached = json_u64(usage, "cached_input_tokens");
            let out_tok = json_u64(usage, "output_tokens");
            if inp > 0 || out_tok > 0 {
                sum_input = sum_input.saturating_add(inp);
                sum_output = sum_output.saturating_add(out_tok);
                sum_cache_read = sum_cache_read.saturating_add(cached);
                let ctx = inp.saturating_add(cached);
                if ctx > 0 {
                    out.context_used = Some(ctx);
                }
            }
        }
    }

    if !saw_cumulative && (sum_input > 0 || sum_output > 0) {
        out.input_tokens = sum_input;
        out.output_tokens = sum_output;
        out.cache_read_tokens = (sum_cache_read > 0).then_some(sum_cache_read);
    }
    if out.context_limit.is_none() {
        out.context_limit = out.model.as_deref().and_then(infer_context_limit);
    }
    out.refresh_context_pct();
    (!out.is_empty()).then_some(out)
}

fn read_codex_rollout_detailed(path: &Path) -> Option<DetailedUsage> {
    let reader = capture::open_codex_rollout(path).ok()?;
    parse_codex_rollout_reader(reader)
}

/// Locate the Gemini CLI session file (`session-*.json` or `.jsonl`) matching
/// `session_id` under `${GEMINI_CLI_HOME:-~/.gemini}/tmp/*/chats/`.
fn find_gemini_session_path(project_path: &str, session_id: &str) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};

    let gemini_home = capture::resolve_agent_home(Some("GEMINI_CLI_HOME"), ".gemini").ok()?;
    let tmp_dir = gemini_home.join("tmp");
    if !tmp_dir.is_dir() {
        return None;
    }

    let canonical_project = capture::canonicalize_or_raw(project_path);
    let digest = Sha256::digest(canonical_project.to_string_lossy().as_bytes());
    let expected_hash: String = digest.iter().map(|b| format!("{:02x}", b)).collect();

    let mut project_dirs = Vec::new();
    let exact = tmp_dir.join(&expected_hash);
    if exact.is_dir() {
        project_dirs.push(exact);
    }
    if let Ok(entries) = fs::read_dir(&tmp_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && !project_dirs.contains(&p) {
                project_dirs.push(p);
            }
        }
    }

    for dir in project_dirs {
        let chats_dir = dir.join("chats");
        let Ok(entries) = fs::read_dir(&chats_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if !matches!(ext, Some("json") | Some("jsonl")) {
                continue;
            }
            if !path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("session-"))
            {
                continue;
            }
            if let Some((Some(found_id), _)) = capture::extract_gemini_fields(&path) {
                if found_id == session_id {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Parse Gemini CLI session content (either single JSON document with a
/// `messages` array or JSONL lines) for token & context usage metadata.
pub(crate) fn parse_gemini_session_str(content: &str) -> Option<DetailedUsage> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut out = DetailedUsage::default();
    let mut cache_read_total = 0u64;

    let accumulate_msg = |msg: &serde_json::Value,
                          out: &mut DetailedUsage,
                          cache_read_total: &mut u64| {
        if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
            if !m.is_empty() {
                out.model = Some(m.to_string());
            }
        }
        if let Some(tokens) = msg.get("tokens") {
            let inp = json_u64(tokens, "input");
            let out_tok = json_u64(tokens, "output").saturating_add(json_u64(tokens, "thoughts"));
            let cached = json_u64(tokens, "cached");
            if inp > 0 || out_tok > 0 || cached > 0 {
                out.input_tokens = out.input_tokens.saturating_add(inp);
                out.output_tokens = out.output_tokens.saturating_add(out_tok);
                *cache_read_total = cache_read_total.saturating_add(cached);
                let ctx = inp.saturating_add(cached);
                if ctx > 0 {
                    out.context_used = Some(ctx);
                }
            }
        } else if let Some(um) = msg
            .get("usageMetadata")
            .or_else(|| msg.get("usage_metadata"))
        {
            let inp = json_u64(um, "promptTokenCount");
            let out_tok = json_u64(um, "candidatesTokenCount")
                .saturating_add(json_u64(um, "thoughtsTokenCount"));
            let cached = json_u64(um, "cachedContentTokenCount");
            if inp > 0 || out_tok > 0 || cached > 0 {
                out.input_tokens = out.input_tokens.saturating_add(inp);
                out.output_tokens = out.output_tokens.saturating_add(out_tok);
                *cache_read_total = cache_read_total.saturating_add(cached);
                if inp > 0 {
                    out.context_used = Some(inp);
                }
            }
        }
    };

    if let Ok(doc) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(m) = doc.get("model").and_then(|v| v.as_str()) {
            if !m.is_empty() {
                out.model = Some(m.to_string());
            }
        }
        if let Some(messages) = doc.get("messages").and_then(|v| v.as_array()) {
            for msg in messages {
                accumulate_msg(msg, &mut out, &mut cache_read_total);
            }
        } else {
            accumulate_msg(&doc, &mut out, &mut cache_read_total);
        }
    } else {
        // JSONL format (gemini-cli >= 0.40)
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(l) {
                accumulate_msg(&val, &mut out, &mut cache_read_total);
            }
        }
    }

    if cache_read_total > 0 {
        out.cache_read_tokens = Some(cache_read_total);
    }
    if out.context_limit.is_none() {
        out.context_limit = out.model.as_deref().and_then(infer_context_limit);
    }
    out.refresh_context_pct();
    (!out.is_empty()).then_some(out)
}

fn read_gemini_session_detailed(path: &Path) -> Option<DetailedUsage> {
    let content = fs::read_to_string(path).ok()?;
    parse_gemini_session_str(&content)
}

fn json_u64(val: &serde_json::Value, key: &str) -> u64 {
    val.get(key).and_then(|v| v.as_u64()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::test_support::EnvGuard;
    use std::io::Write;

    const SID: &str = "11111111-1111-4111-8111-111111111111";

    fn reply(id: &str, model: &str, tokens: [u64; 4]) -> String {
        let [input, cache_write, cache_read, output] = tokens;
        let entry = serde_json::json!({
            "type": "assistant",
            "message": {
                "id": id,
                "model": model,
                "usage": {
                    "input_tokens": input,
                    "cache_creation_input_tokens": cache_write,
                    "cache_read_input_tokens": cache_read,
                    "output_tokens": output,
                },
            },
        });
        format!("{entry}\n")
    }

    fn append(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn usage(context: u64, used: u64) -> ChatUsage {
        ChatUsage { context, used }
    }

    #[test]
    fn claude_counts_each_reply_once_and_leaves_out_cache_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join(format!("{SID}.jsonl"));
        let first = reply("msg_1", "claude-opus", [10, 200, 3_000, 40]);
        append(&transcript, &first);
        append(&transcript, &first);
        append(&transcript, "{\"type\":\"user\",\"message\":\"usage\"}\n");
        append(&transcript, "not json, but mentions \"usage\"\n");
        append(
            &transcript,
            &reply("msg_2", "claude-opus", [1, 20, 3_200, 5]),
        );
        append(&transcript, &reply("msg_3", "<synthetic>", [0, 0, 0, 0]));

        let mut totals = ClaudeTotals::default();
        totals.refresh(&transcript).unwrap();
        assert_eq!(totals.usage, usage(3_221, 276));

        // Nothing new: refreshing again must not count anything twice.
        totals.refresh(&transcript).unwrap();
        assert_eq!(totals.usage, usage(3_221, 276));
    }

    #[test]
    fn claude_subagents_add_to_used_but_not_to_context() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join(format!("{SID}.jsonl"));
        let subagents = tmp.path().join(SID).join("subagents");
        append(&transcript, &reply("msg_1", "claude-opus", [10, 0, 90, 1]));
        append(
            &subagents.join("agent-a.jsonl"),
            &reply("msg_a", "claude-haiku", [500, 0, 0, 50]),
        );
        append(
            &subagents.join("nested/agent-b.jsonl"),
            &reply("msg_b", "claude-haiku", [700, 0, 0, 70]),
        );

        let mut totals = ClaudeTotals::default();
        totals.refresh(&transcript).unwrap();
        assert_eq!(totals.usage, usage(100, 11 + 550 + 770));
    }

    #[test]
    fn claude_waits_for_unfinished_lines_and_restarts_after_a_rewrite() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join(format!("{SID}.jsonl"));
        let second = reply("msg_2", "claude-opus", [5, 0, 100, 5]);
        let (head, tail) = second.split_at(second.len() / 2);
        append(&transcript, &reply("msg_1", "claude-opus", [50, 0, 50, 50]));
        append(&transcript, head);

        let mut totals = ClaudeTotals::default();
        totals.refresh(&transcript).unwrap();
        assert_eq!(totals.usage, usage(100, 100));

        append(&transcript, tail);
        totals.refresh(&transcript).unwrap();
        assert_eq!(totals.usage, usage(105, 110));

        fs::write(&transcript, reply("msg_9", "claude-opus", [1, 0, 1, 1])).unwrap();
        totals.refresh(&transcript).unwrap();
        assert_eq!(totals.usage, usage(2, 2));
    }

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push(value as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn message(field: u64, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint(field << 3 | 2, &mut out);
        varint(body.len() as u64, &mut out);
        out.extend_from_slice(body);
        out
    }

    /// A `gen_metadata` row holding the given usage fields, surrounded by
    /// unrelated fields of every wire type.
    fn generation(counts: &[(u64, u64)]) -> Vec<u8> {
        let mut tokens = Vec::new();
        for &(field, count) in counts {
            varint(field << 3, &mut tokens);
            varint(count, &mut tokens);
        }
        let mut inner = vec![7 << 3 | 1, 0, 0, 0, 0, 0, 0, 0, 0];
        inner.extend([6 << 3 | 5, 0, 0, 0, 0]);
        inner.extend(message(2, b"unrelated"));
        inner.extend(message(4, &tokens));
        message(1, &inner)
    }

    fn insert(conn: &Connection, idx: i64, data: &[u8]) {
        conn.execute(
            "INSERT OR REPLACE INTO gen_metadata (idx, data) VALUES (?1, ?2)",
            rusqlite::params![idx, data],
        )
        .unwrap();
    }

    fn antigravity_db(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER);",
        )
        .unwrap();
        conn
    }

    const FIRST: &[(u64, u64)] = &[(1, 900), (2, 1_000), (3, 50), (9, 30), (10, 20)];
    const SECOND: &[(u64, u64)] = &[(2, 200), (3, 10), (4, 5), (5, 1_000), (10, 10)];
    /// Thinking plus response does not add up to output.
    const INCONSISTENT: &[(u64, u64)] = &[(2, 200), (3, 10), (9, 1), (10, 1)];

    #[test]
    fn antigravity_totals_replies_and_ignores_failed_requests() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = antigravity_db(&tmp.path().join("chat.db"));
        assert_eq!(antigravity_usage(&conn).unwrap(), Some(usage(0, 0)));

        insert(&conn, 0, &generation(FIRST));
        insert(&conn, 1, &generation(SECOND));
        insert(&conn, 2, &generation(&[]));
        assert_eq!(
            antigravity_usage(&conn).unwrap(),
            Some(usage(1_205, 1_050 + 215))
        );
    }

    #[test]
    fn antigravity_shows_nothing_when_the_format_looks_wrong() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = antigravity_db(&tmp.path().join("chat.db"));
        let negative = generation(&[(2, u64::MAX)]);
        let truncated = &generation(FIRST)[..20];
        for bad in [&generation(INCONSISTENT)[..], &negative, truncated, b""] {
            insert(&conn, 0, &generation(FIRST));
            insert(&conn, 1, bad);
            conn.execute("DELETE FROM gen_metadata WHERE idx > 1", [])
                .unwrap();
            assert_eq!(
                antigravity_usage(&conn).unwrap(),
                Some(usage(1_000, 1_050)),
                "the newest row may still be streaming"
            );

            insert(&conn, 2, &generation(SECOND));
            assert_eq!(
                antigravity_usage(&conn).unwrap(),
                None,
                "an unreadable older row makes every total wrong"
            );
        }
    }

    #[test]
    fn antigravity_refresh_sees_unflushed_writes_and_leaves_no_files_behind() {
        let tmp = tempfile::tempdir().unwrap();
        // Characters that are special in an SQLite URI.
        let dir = tmp.path().join("odd #dir? 100%");
        fs::create_dir(&dir).unwrap();
        let db = dir.join("chat.db");
        let (mut seen, mut totals) = (None, None);

        let conn = antigravity_db(&db);
        insert(&conn, 0, &generation(FIRST));
        refresh_antigravity(&db, &mut seen, &mut totals);
        assert_eq!(totals, Some(usage(1_000, 1_050)), "row is only in the WAL");

        insert(&conn, 1, &generation(SECOND));
        refresh_antigravity(&db, &mut seen, &mut totals);
        assert_eq!(totals, Some(usage(1_205, 1_265)));

        // Closing the last connection flushes the log and removes it.
        drop(conn);
        (seen, totals) = (None, None);
        refresh_antigravity(&db, &mut seen, &mut totals);
        assert_eq!(totals, Some(usage(1_205, 1_265)));
        let files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, ["chat.db"]);

        fs::remove_file(&db).unwrap();
        refresh_antigravity(&db, &mut seen, &mut totals);
        assert_eq!(totals, None);
    }

    #[test]
    #[serial_test::serial]
    fn reader_finds_each_agents_files_and_follows_session_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = EnvGuard::set(&[
            ("CLAUDE_CONFIG_DIR", tmp.path()),
            ("ANTIGRAVITY_APP_DATA_DIR", tmp.path()),
        ]);
        let project = tmp.path().join("my project");
        fs::create_dir(&project).unwrap();
        let encoded = capture::encode_claude_project_path(
            &capture::canonicalize_or_raw(&project.to_string_lossy()).to_string_lossy(),
        );
        append(
            &tmp.path()
                .join("projects")
                .join(encoded)
                .join(format!("{SID}.jsonl")),
            &reply("msg_1", "claude-opus", [10, 0, 90, 1]),
        );
        fs::create_dir(tmp.path().join("conversations")).unwrap();
        let conn = antigravity_db(&tmp.path().join(format!("conversations/{SID}.db")));
        insert(&conn, 0, &generation(FIRST));

        let mut reader = UsageReader::default();
        let mut inst = Instance::new("chat", &project.to_string_lossy());
        inst.tool = "claude".to_string();
        assert_eq!(reader.read(&inst), None, "no conversation yet");
        inst.agent_session_id = Some(SID.to_string());
        assert_eq!(reader.read(&inst), Some(usage(100, 11)));
        inst.agent_session_id = Some("22222222-2222-4222-8222-222222222222".to_string());
        assert_eq!(reader.read(&inst), None, "a cleared chat starts from zero");

        let mut inst = Instance::new("chat", &project.to_string_lossy());
        inst.agent_session_id = Some(SID.to_string());
        inst.tool = "antigravity".to_string();
        assert_eq!(reader.read(&inst), Some(usage(1_000, 1_050)));

        let mut inst = Instance::new("chat", &project.to_string_lossy());
        inst.agent_session_id = Some(SID.to_string());
        inst.tool = "codex".to_string();
        assert_eq!(reader.read(&inst), None, "unsupported agent");
    }

    #[test]
    fn codex_rollout_parses_token_count_and_context_window() {
        let rollout = concat!(
            r#"{"type":"session_meta","payload":{"id":"11111111-1111-4111-8111-111111111111","cwd":"/tmp/p"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"gpt-5-codex"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":12000,"cached_input_tokens":8000,"output_tokens":1500,"reasoning_output_tokens":300,"total_tokens":21800},"last_token_usage":{"input_tokens":4000,"cached_input_tokens":6000,"output_tokens":400,"total_tokens":10400},"model_context_window":200000}}}"#,
            "\n"
        );
        let parsed = parse_codex_rollout_reader(rollout.as_bytes()).expect("codex usage");
        assert_eq!(parsed.input_tokens, 12_000);
        assert_eq!(parsed.output_tokens, 1_800);
        assert_eq!(parsed.cache_read_tokens, Some(8_000));
        assert_eq!(parsed.context_used, Some(10_000));
        assert_eq!(parsed.context_limit, Some(200_000));
        assert_eq!(parsed.context_pct, Some(5.0));
        assert_eq!(parsed.model.as_deref(), Some("gpt-5-codex"));
    }

    #[test]
    fn gemini_session_parses_json_and_jsonl_usage() {
        let json_doc = serde_json::json!({
            "sessionId": SID,
            "messages": [
                {
                    "type": "user",
                    "content": "hello"
                },
                {
                    "type": "gemini",
                    "model": "gemini-2.5-pro",
                    "tokens": { "input": 1000, "output": 200, "cached": 500, "thoughts": 50 }
                },
                {
                    "type": "gemini",
                    "model": "gemini-2.5-pro",
                    "tokens": { "input": 2000, "output": 300, "cached": 1000, "thoughts": 100 }
                }
            ]
        })
        .to_string();
        let parsed = parse_gemini_session_str(&json_doc).expect("gemini json usage");
        assert_eq!(parsed.input_tokens, 3_000);
        assert_eq!(parsed.output_tokens, 650);
        assert_eq!(parsed.cache_read_tokens, Some(1_500));
        assert_eq!(parsed.context_used, Some(3_000));
        assert_eq!(parsed.context_limit, Some(1_000_000));
        assert_eq!(parsed.model.as_deref(), Some("gemini-2.5-pro"));

        let jsonl_doc = concat!(
            r#"{"sessionId":"11111111-1111-4111-8111-111111111111","projectHash":"abc"}"#,
            "\n",
            r#"{"type":"gemini","model":"gemini-2.5-flash","usageMetadata":{"promptTokenCount":4000,"candidatesTokenCount":250,"cachedContentTokenCount":1200,"thoughtsTokenCount":50}}"#,
            "\n"
        );
        let parsed_jsonl = parse_gemini_session_str(jsonl_doc).expect("gemini jsonl usage");
        assert_eq!(parsed_jsonl.input_tokens, 4_000);
        assert_eq!(parsed_jsonl.output_tokens, 300);
        assert_eq!(parsed_jsonl.cache_read_tokens, Some(1_200));
        assert_eq!(parsed_jsonl.context_used, Some(4_000));
        assert_eq!(parsed_jsonl.model.as_deref(), Some("gemini-2.5-flash"));
    }
}
