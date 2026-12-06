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
use serde::Deserialize;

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

impl Source {
    fn locate(inst: &Instance) -> Option<Self> {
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
            Some(Self::Claude {
                transcript,
                totals: ClaudeTotals::default(),
            })
        } else if antigravity_swarm::is_antigravity_tool(&inst.tool) {
            let db = antigravity_swarm::antigravity_cli_home()?
                .join("conversations")
                .join(format!("{session_id}.db"));
            Some(Self::Antigravity {
                db,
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
    counted: HashMap<String, u64>,
    usage: ChatUsage,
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
        let used = new_input.saturating_add(usage.output_tokens.unwrap_or(0));
        let counted = self.counted.entry(id).or_default();
        self.usage.used = self
            .usage
            .used
            .saturating_add(used.saturating_sub(*counted));
        *counted = used.max(*counted);

        if is_main && !is_sidechain {
            self.usage.context =
                new_input.saturating_add(usage.cache_read_input_tokens.unwrap_or(0));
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
type DbStamp = [Option<(u64, SystemTime)>; 2];

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

fn refresh_antigravity(db: &Path, seen: &mut Option<DbStamp>, usage: &mut Option<ChatUsage>) {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    // Taken before the read, so a write that lands during it is picked up by
    // the next refresh.
    let stamp = [file_stamp(db), file_stamp(Path::new(&wal))];
    if stamp[0].is_none() {
        *usage = None;
        return;
    }
    if *seen == Some(stamp) {
        return;
    }
    let wal_has_data = stamp[1].is_some_and(|(len, _)| len > 0);
    match open_antigravity_db(db, wal_has_data).and_then(|conn| antigravity_usage(&conn)) {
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

enum ProtoValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// The first occurrence of length-delimited `field` in `message`.
fn proto_message(mut message: &[u8], field: u64) -> Option<&[u8]> {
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
fn next_proto_field<'a>(message: &mut &'a [u8]) -> Option<(u64, ProtoValue<'a>)> {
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
}
