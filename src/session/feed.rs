//! A terminal agent's conversation as a chat feed: who said what and when,
//! with tool calls folded into short activity entries.
//!
//! Read from the same files as [`super::usage`]: Claude Code's JSONL transcript
//! and Antigravity's conversation store. Neither read modifies anything the
//! agent owns. Parsed feeds are cached per session and refreshed
//! incrementally, so polling a long conversation only reads what is new.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Instant;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::usage::{
    antigravity_db_stamp, next_proto_field, open_antigravity_conversation, proto_message,
    ConversationFile, DbStamp, ProtoValue,
};
use super::Instance;

/// Longest message text sent to a client. Agents occasionally paste whole
/// files into a reply; the terminal view still has the full text.
const MAX_TEXT_CHARS: usize = 24_000;
const MAX_DETAIL_CHARS: usize = 120;
/// Sessions whose parsed feed is kept in memory.
const MAX_CACHED_FEEDS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    User,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum FeedItem {
    /// Something the user or the agent said, as Markdown.
    Message {
        role: Role,
        text: String,
        ts: Option<i64>,
    },
    /// A run of consecutive tool calls.
    Activity {
        tools: Vec<ToolUse>,
        ts: Option<i64>,
    },
    /// An event that is not part of the dialogue: an interruption, an error,
    /// a compaction.
    Notice { text: String, ts: Option<i64> },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ToolUse {
    pub name: String,
    /// What the call was about: a file name, a command's description, a query.
    pub detail: String,
    pub failed: bool,
    #[serde(skip)]
    id: String,
}

/// Which part of a feed to return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeedWindow {
    /// The newest items.
    Latest,
    /// Items starting at this index. The last item of a feed can still change
    /// (an activity gains tools), so clients re-request from the last index
    /// they hold.
    From(usize),
    /// The items just before this index, for loading older history.
    Before(usize),
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct FeedPage {
    /// The agent's own ID for this conversation. It changes when the agent
    /// starts a new one (`/clear`), and indexes restart from zero.
    pub conversation: String,
    /// Items in the whole feed.
    pub total: usize,
    /// Index of the first returned item.
    pub start: usize,
    pub items: Vec<FeedItem>,
}

/// Read part of `inst`'s chat feed. `None` when its agent has no feed: an
/// unsupported agent, a sandboxed or SSH session, or no conversation yet.
pub(crate) fn read_feed(inst: &Instance, window: FeedWindow, limit: usize) -> Option<FeedPage> {
    static FEEDS: LazyLock<Mutex<HashMap<String, CachedFeed>>> = LazyLock::new(Mutex::default);

    let conversation = inst.agent_session_id.clone()?;
    let mut feeds = FEEDS.lock().unwrap_or_else(PoisonError::into_inner);
    if feeds
        .get(&inst.id)
        .is_none_or(|cached| cached.conversation != conversation)
    {
        let source = Source::new(ConversationFile::locate(inst)?);
        feeds.insert(
            inst.id.clone(),
            CachedFeed {
                conversation: conversation.clone(),
                source,
                used: Instant::now(),
            },
        );
        if feeds.len() > MAX_CACHED_FEEDS {
            let oldest = feeds
                .iter()
                .min_by_key(|(_, cached)| cached.used)
                .map(|(id, _)| id.clone());
            if let Some(oldest) = oldest {
                feeds.remove(&oldest);
            }
        }
    }
    let cached = feeds.get_mut(&inst.id)?;
    cached.used = Instant::now();
    let items = cached.source.refresh();
    let (start, end) = window_bounds(items.len(), window, limit);
    Some(FeedPage {
        conversation,
        total: items.len(),
        start,
        items: items[start..end].to_vec(),
    })
}

fn window_bounds(total: usize, window: FeedWindow, limit: usize) -> (usize, usize) {
    match window {
        FeedWindow::Latest => (total.saturating_sub(limit), total),
        FeedWindow::From(start) => {
            let start = start.min(total);
            (start, start.saturating_add(limit).min(total))
        }
        FeedWindow::Before(end) => {
            let end = end.min(total);
            (end.saturating_sub(limit), end)
        }
    }
}

struct CachedFeed {
    conversation: String,
    source: Source,
    used: Instant,
}

enum Source {
    Claude(ClaudeFeed),
    Antigravity(AntigravityFeed),
}

impl Source {
    fn new(file: ConversationFile) -> Self {
        match file {
            ConversationFile::Claude(transcript) => Self::Claude(ClaudeFeed {
                transcript,
                offset: 0,
                feed: Feed::default(),
            }),
            ConversationFile::Antigravity(db) => Self::Antigravity(AntigravityFeed {
                db,
                seen: None,
                last_step: None,
                feed: Feed::default(),
            }),
        }
    }

    /// Bring the feed up to date and return it. A read that fails keeps what
    /// was already parsed.
    fn refresh(&mut self) -> &[FeedItem] {
        match self {
            Self::Claude(claude) => {
                if let Err(error) = claude.refresh() {
                    tracing::trace!(target: "session.feed", %error, "claude transcript unreadable");
                }
                &claude.feed.items
            }
            Self::Antigravity(antigravity) => {
                if let Err(error) = antigravity.refresh() {
                    tracing::trace!(target: "session.feed", %error, "antigravity feed unreadable");
                }
                &antigravity.feed.items
            }
        }
    }
}

/// The items parsed so far.
#[derive(Default)]
struct Feed {
    items: Vec<FeedItem>,
}

impl Feed {
    fn message(&mut self, role: Role, text: &str, ts: Option<i64>) {
        let text = text.trim();
        if !text.is_empty() {
            self.items.push(FeedItem::Message {
                role,
                text: truncate_chars(text, MAX_TEXT_CHARS).into_owned(),
                ts,
            });
        }
    }

    fn notice(&mut self, text: &str, ts: Option<i64>) {
        self.items.push(FeedItem::Notice {
            text: truncate_chars(text.trim(), MAX_TEXT_CHARS).into_owned(),
            ts,
        });
    }

    /// Record a tool call, folding it into the activity it continues.
    fn tool(&mut self, id: &str, name: &str, input: &Value, ts: Option<i64>) {
        let tool = ToolUse {
            name: name.to_string(),
            detail: tool_detail(input),
            failed: false,
            id: id.to_string(),
        };
        if let Some(FeedItem::Activity { tools, .. }) = self.items.last_mut() {
            tools.push(tool);
        } else {
            self.items.push(FeedItem::Activity {
                tools: vec![tool],
                ts,
            });
        }
    }

    /// Mark a recent tool call as failed. Results arrive before the agent's
    /// next reply, so the call is always in one of the last few items.
    fn tool_failed(&mut self, id: &str) {
        for item in self.items.iter_mut().rev().take(4) {
            if let FeedItem::Activity { tools, .. } = item {
                if let Some(tool) = tools.iter_mut().find(|tool| tool.id == id) {
                    tool.failed = true;
                    return;
                }
            }
        }
    }
}

fn truncate_chars(text: &str, max: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max) {
        Some((end, _)) => Cow::Owned(format!("{}…", &text[..end])),
        None => Cow::Borrowed(text),
    }
}

/// A one-line summary of a tool call's arguments.
fn tool_detail(input: &Value) -> String {
    /// Arguments that say what a call is about, most descriptive first.
    const SUMMARY_KEYS: [&str; 16] = [
        "description",
        "file_path",
        "notebook_path",
        "path",
        "Path",
        "AbsolutePath",
        "TargetFile",
        "pattern",
        "query",
        "Query",
        "url",
        "Url",
        "command",
        "CommandLine",
        "prompt",
        "skill",
    ];

    let Some(arguments) = input.as_object() else {
        return String::new();
    };
    let summary = SUMMARY_KEYS
        .iter()
        .find_map(|key| Some((*key, arguments.get(*key)?.as_str()?)))
        .or_else(|| {
            arguments
                .iter()
                .find_map(|(key, value)| Some((key.as_str(), value.as_str()?)))
        });
    let Some((key, value)) = summary else {
        return String::new();
    };
    let value = value.lines().next().unwrap_or_default().trim();
    let is_path = key.to_ascii_lowercase().ends_with("path") || key == "TargetFile";
    let value = if is_path {
        // The last two components identify a file without the long prefix.
        let mut tail: Vec<&str> = value
            .rsplit('/')
            .filter(|part| !part.is_empty())
            .take(2)
            .collect();
        tail.reverse();
        Cow::Owned(tail.join("/"))
    } else {
        Cow::Borrowed(value)
    };
    truncate_chars(&value, MAX_DETAIL_CHARS).into_owned()
}

fn timestamp_ms(rfc3339: Option<&str>) -> Option<i64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(rfc3339?).ok()?;
    Some(parsed.timestamp_millis())
}

struct ClaudeFeed {
    transcript: PathBuf,
    /// Bytes already parsed, always ending on a line boundary.
    offset: u64,
    feed: Feed,
}

#[derive(Deserialize)]
struct ClaudeEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, rename = "isSidechain")]
    is_sidechain: bool,
    #[serde(default, rename = "isMeta")]
    is_meta: bool,
    #[serde(default, rename = "isCompactSummary")]
    is_compact_summary: bool,
    #[serde(default, rename = "isApiErrorMessage")]
    is_api_error: bool,
    subtype: Option<String>,
    timestamp: Option<String>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    model: Option<String>,
    content: Option<ClaudeContent>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ClaudeContent {
    Text(String),
    Blocks(Vec<ClaudeBlock>),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClaudeBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        #[serde(default)]
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        is_error: Option<bool>,
    },
    Image,
    #[serde(other)]
    Other,
}

impl ClaudeFeed {
    fn refresh(&mut self) -> io::Result<()> {
        let mut file = File::open(&self.transcript)?;
        let len = file.metadata()?.len();
        if len < self.offset {
            // Rewritten in place; start over.
            self.offset = 0;
            self.feed = Feed::default();
        }
        if len == self.offset {
            return Ok(());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // A line without its newline is still being written; leave it for
            // the next refresh.
            if line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += read as u64;
            if let Ok(line) = std::str::from_utf8(&line) {
                claude_line(&mut self.feed, line);
            }
        }
    }
}

fn claude_line(feed: &mut Feed, line: &str) {
    // Most of a transcript is request logs and file snapshots; skip parsing
    // them.
    const DIALOGUE: [&str; 3] = [
        "\"type\":\"user\"",
        "\"type\":\"assistant\"",
        "\"type\":\"system\"",
    ];
    if !DIALOGUE.iter().any(|kind| line.contains(kind)) {
        return;
    }
    let Ok(entry) = serde_json::from_str::<ClaudeEntry>(line) else {
        return;
    };
    // Sidechain entries belong to a subagent's own conversation.
    if entry.is_sidechain {
        return;
    }
    let ts = timestamp_ms(entry.timestamp.as_deref());
    let message = entry.message;
    match entry.kind.as_str() {
        "system" if entry.subtype.as_deref() == Some("compact_boundary") => {
            feed.notice("Earlier messages were summarized to save space.", ts);
        }
        // The summary itself is context for the agent, not something the user
        // said.
        "user" if entry.is_meta || entry.is_compact_summary => {}
        "user" => match message.and_then(|message| message.content) {
            Some(ClaudeContent::Text(text)) => claude_user_text(feed, &text, ts),
            Some(ClaudeContent::Blocks(blocks)) => {
                let mut said = String::new();
                for block in blocks {
                    match block {
                        ClaudeBlock::Text { text } => {
                            said.push_str(&text);
                            said.push('\n');
                        }
                        ClaudeBlock::Image => said.push_str("*(image)*\n"),
                        ClaudeBlock::ToolResult {
                            tool_use_id,
                            is_error: Some(true),
                        } => feed.tool_failed(&tool_use_id),
                        _ => {}
                    }
                }
                claude_user_text(feed, &said, ts);
            }
            None => {}
        },
        "assistant" => {
            let Some(message) = message else {
                return;
            };
            // `<synthetic>` replies are local notices, not model output. Only
            // API errors are worth showing.
            let synthetic = message.model.as_deref() == Some("<synthetic>");
            let blocks = match message.content {
                Some(ClaudeContent::Blocks(blocks)) => blocks,
                Some(ClaudeContent::Text(text)) => vec![ClaudeBlock::Text { text }],
                None => return,
            };
            for block in blocks {
                match block {
                    ClaudeBlock::Text { text } if entry.is_api_error => feed.notice(&text, ts),
                    ClaudeBlock::Text { text } if !synthetic => {
                        feed.message(Role::Agent, &text, ts);
                    }
                    ClaudeBlock::ToolUse { id, name, input } => {
                        match tool_as_message(&name, &input) {
                            Some(text) => feed.message(Role::Agent, &text, ts),
                            None => feed.tool(&id, &name, &input, ts),
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Tool calls whose arguments are addressed to the user, and so read better
/// as something the agent said.
fn tool_as_message(name: &str, input: &Value) -> Option<String> {
    match name {
        "AskUserQuestion" => {
            let mut text = String::new();
            for question in input.get("questions")?.as_array()? {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&format!(
                    "**{}**",
                    question.get("question")?.as_str()?.trim()
                ));
                for option in question
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(label) = option.get("label").and_then(Value::as_str) else {
                        continue;
                    };
                    text.push_str(&format!("\n- {label}"));
                    if let Some(description) = option.get("description").and_then(Value::as_str) {
                        text.push_str(&format!(": {description}"));
                    }
                }
            }
            Some(text)
        }
        "ExitPlanMode" => Some(format!("**Plan**\n\n{}", input.get("plan")?.as_str()?)),
        _ => None,
    }
}

fn claude_user_text(feed: &mut Feed, text: &str, ts: Option<i64>) {
    /// Blocks the harness adds around or instead of what the user typed.
    const HARNESS_TAGS: [&str; 9] = [
        "system-reminder",
        "local-command-caveat",
        "local-command-stdout",
        "local-command-stderr",
        "command-message",
        "task-notification",
        "bash-stdout",
        "bash-stderr",
        "user-prompt-submit-hook",
    ];

    if text
        .trim_start()
        .starts_with("[Request interrupted by user")
    {
        feed.notice("You interrupted the agent.", ts);
        return;
    }
    let mut text = Cow::Borrowed(text);
    // A slash command is recorded as its name and arguments in separate tags,
    // and a `!` shell command as its input. Skip all tag scans when there is no
    // `<` in the message to avoid per-tag String allocations on normal text.
    let (command, arguments, shell) = if text.contains('<') {
        for tag in HARNESS_TAGS {
            while take_tag(&mut text, tag).is_some() {}
        }
        (
            take_tag(&mut text, "command-name"),
            take_tag(&mut text, "command-args"),
            take_tag(&mut text, "bash-input"),
        )
    } else {
        (None, None, None)
    };
    let mut said = String::new();
    if let Some(command) = command {
        said = format!(
            "{} {}\n",
            command.trim(),
            arguments.unwrap_or_default().trim()
        );
    }
    if let Some(shell) = shell {
        said.push_str(&format!("! {}\n", shell.trim()));
    }
    said.push_str(&text);
    // Removing blocks leaves runs of blank lines behind.
    let mut tidy = String::with_capacity(said.len());
    let mut blank_run = 0;
    for line in said.trim().lines() {
        blank_run = if line.trim().is_empty() {
            blank_run + 1
        } else {
            0
        };
        if blank_run < 2 {
            tidy.push_str(line);
            tidy.push('\n');
        }
    }
    feed.message(Role::User, &tidy, ts);
}

/// Remove the first `<tag>…</tag>` block from `text`, returning its contents.
fn take_tag(text: &mut Cow<'_, str>, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)?;
    let end = start + text[start..].find(&close)?;
    let contents = text[start + open.len()..end].to_string();
    text.to_mut().replace_range(start..end + close.len(), "");
    Some(contents)
}

struct AntigravityFeed {
    db: PathBuf,
    seen: Option<DbStamp>,
    /// The newest step parsed. It may still have been streaming, so the next
    /// refresh parses it again.
    last_step: Option<StepMark>,
    feed: Feed,
}

/// What the feed looked like before a step was applied.
#[derive(Clone, Copy)]
struct StepMark {
    idx: i64,
    items: usize,
    /// Length of the trailing activity, if the feed ended with one.
    trailing_tools: Option<usize>,
}

impl AntigravityFeed {
    fn refresh(&mut self) -> rusqlite::Result<()> {
        let stamp = antigravity_db_stamp(&self.db);
        if self.seen == Some(stamp) {
            return Ok(());
        }
        let conn = open_antigravity_conversation(&self.db, &stamp)?;
        self.read_steps(&conn)?;
        self.seen = Some(stamp);
        Ok(())
    }

    fn read_steps(&mut self, conn: &Connection) -> rusqlite::Result<()> {
        if let Some(mark) = self.last_step {
            let newest: Option<i64> =
                conn.query_row("SELECT MAX(idx) FROM steps", [], |row| row.get(0))?;
            if newest.is_some_and(|newest| newest >= mark.idx) {
                self.rewind(mark);
            } else {
                // The conversation was rewound past what we parsed.
                self.last_step = None;
                self.feed = Feed::default();
            }
        }
        let from = self.last_step.map_or(i64::MIN, |mark| mark.idx);
        let mut statement = conn.prepare(
            "SELECT idx, step_type, step_payload FROM steps WHERE idx >= ?1 ORDER BY idx",
        )?;
        let mut rows = statement.query([from])?;
        while let Some(row) = rows.next()? {
            let idx: i64 = row.get(0)?;
            let kind: i64 = row.get(1)?;
            self.last_step = Some(StepMark {
                idx,
                items: self.feed.items.len(),
                trailing_tools: match self.feed.items.last() {
                    Some(FeedItem::Activity { tools, .. }) => Some(tools.len()),
                    _ => None,
                },
            });
            let payload = row.get_ref(2)?.as_blob().unwrap_or_default();
            antigravity_step(&mut self.feed, kind, payload);
        }
        Ok(())
    }

    fn rewind(&mut self, mark: StepMark) {
        self.feed.items.truncate(mark.items);
        if let (Some(len), Some(FeedItem::Activity { tools, .. })) =
            (mark.trailing_tools, self.feed.items.last_mut())
        {
            tools.truncate(len);
        }
    }
}

/// Apply one row of Antigravity's `steps` table.
///
/// The schema is undocumented; these are the step types and field numbers
/// observed in its conversation stores. Anything else is skipped, so a format
/// change loses messages rather than inventing them.
fn antigravity_step(feed: &mut Feed, kind: i64, payload: &[u8]) {
    const USER_INPUT: i64 = 14;
    const AGENT_REPLY: i64 = 15;
    const ERROR: i64 = 17;
    const TOOL_CALL: i64 = 132;

    let metadata = proto_message(payload, 5);
    // Field 5.1 is the step's creation time; 5.1.1 its seconds.
    let ts = metadata
        .and_then(|metadata| proto_message(metadata, 1))
        .and_then(|created| proto_varint(created, 1))
        .and_then(|seconds| i64::try_from(seconds).ok()?.checked_mul(1000));
    match kind {
        USER_INPUT => {
            let Some(input) = proto_message(payload, 19) else {
                return;
            };
            if let Some(text) = proto_string(input, 2) {
                feed.message(Role::User, text, ts);
            }
        }
        // Field 20.3 holds the model's thinking; only 20.1 is shown to the
        // user.
        AGENT_REPLY => {
            if let Some(text) = proto_message(payload, 20).and_then(|reply| proto_string(reply, 1))
            {
                feed.message(Role::Agent, text, ts);
            }
        }
        TOOL_CALL => {
            let Some(call) = metadata.and_then(|metadata| proto_message(metadata, 4)) else {
                return;
            };
            let Some(name) = proto_string(call, 2) else {
                return;
            };
            let input = proto_string(call, 3)
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or(Value::Null);
            feed.tool(proto_string(call, 1).unwrap_or_default(), name, &input, ts);
        }
        ERROR => {
            let text = proto_message(payload, 24)
                .and_then(|error| proto_message(error, 3))
                .and_then(|details| proto_string(details, 1));
            if let Some(text) = text {
                feed.notice(text, ts);
            }
        }
        _ => {}
    }
}

fn proto_string(message: &[u8], field: u64) -> Option<&str> {
    std::str::from_utf8(proto_message(message, field)?).ok()
}

fn proto_varint(mut message: &[u8], field: u64) -> Option<u64> {
    while !message.is_empty() {
        if let (found, ProtoValue::Varint(value)) = next_proto_field(&mut message)? {
            if found == field {
                return Some(value);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn message(role: Role, text: &str) -> FeedItem {
        FeedItem::Message {
            role,
            text: text.to_string(),
            ts: None,
        }
    }

    fn notice(text: &str) -> FeedItem {
        FeedItem::Notice {
            text: text.to_string(),
            ts: None,
        }
    }

    /// Tools as `(name, detail, failed)`, without the private call ID.
    fn tools(item: &FeedItem) -> Vec<(&str, &str, bool)> {
        match item {
            FeedItem::Activity { tools, .. } => tools
                .iter()
                .map(|tool| (tool.name.as_str(), tool.detail.as_str(), tool.failed))
                .collect(),
            other => panic!("not an activity: {other:?}"),
        }
    }

    fn claude_feed(entries: &[Value]) -> Vec<FeedItem> {
        let mut feed = Feed::default();
        for entry in entries {
            claude_line(&mut feed, &entry.to_string());
        }
        feed.items
    }

    fn user(content: Value) -> Value {
        json!({"type": "user", "message": {"role": "user", "content": content}})
    }

    fn assistant(content: Value) -> Value {
        json!({"type": "assistant", "message": {"model": "claude-opus", "content": content}})
    }

    #[test]
    fn claude_dialogue_becomes_messages_and_folded_tool_activity() {
        let mut first = user(json!("fix the flaky test"));
        first["timestamp"] = json!("2026-12-01T10:00:00.500Z");
        let items = claude_feed(&[
            first,
            assistant(json!([{"type": "thinking", "thinking": "hmm"}])),
            assistant(json!([{"type": "text", "text": "Looking into it."}])),
            assistant(json!([{"type": "tool_use", "id": "t1", "name": "Read",
                "input": {"file_path": "/repo/src/tests/flaky.rs"}}])),
            assistant(json!([{"type": "tool_use", "id": "t2", "name": "Bash",
                "input": {"command": "cargo test\n--all", "description": "Run the tests"}}])),
            user(json!([{"type": "tool_result", "tool_use_id": "t1", "content": "fn main() {}"}])),
            user(
                json!([{"type": "tool_result", "tool_use_id": "t2", "is_error": true,
                "content": "exit 101"}]),
            ),
            assistant(json!([{"type": "text", "text": "  Fixed.  "}])),
        ]);

        assert_eq!(
            items[0],
            FeedItem::Message {
                role: Role::User,
                text: "fix the flaky test".to_string(),
                ts: Some(1796119200500),
            }
        );
        assert_eq!(items[1], message(Role::Agent, "Looking into it."));
        assert_eq!(
            tools(&items[2]),
            [
                ("Read", "tests/flaky.rs", false),
                ("Bash", "Run the tests", true)
            ]
        );
        assert_eq!(items[3], message(Role::Agent, "Fixed."));
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn claude_harness_text_is_not_shown_as_something_the_user_said() {
        let mut meta = user(json!("Caveat: generated by a local command"));
        meta["isMeta"] = json!(true);
        let mut sidechain = user(json!("subagent prompt"));
        sidechain["isSidechain"] = json!(true);
        let mut summary = user(json!("This session is being continued…"));
        summary["isCompactSummary"] = json!(true);
        let mut synthetic = assistant(json!([{"type": "text", "text": "No response requested."}]));
        synthetic["message"]["model"] = json!("<synthetic>");
        let mut api_error = synthetic.clone();
        api_error["isApiErrorMessage"] = json!(true);
        api_error["message"]["content"][0]["text"] = json!("API Error: overloaded");

        let items = claude_feed(&[
            meta,
            sidechain,
            summary,
            json!({"type": "system", "subtype": "compact_boundary"}),
            json!({"type": "system", "subtype": "turn_duration"}),
            user(json!("<system-reminder>be nice</system-reminder>")),
            user(json!(
                "<local-command-caveat>ignore</local-command-caveat>\n\
                 <command-name>/model</command-name>\n\
                 <command-message>model</command-message>\n\
                 <command-args>opus</command-args>\n\
                 <local-command-stdout>Set model</local-command-stdout>\nthanks"
            )),
            user(json!(
                "<bash-input>ls</bash-input><bash-stdout>a\nb</bash-stdout>"
            )),
            user(json!([
                {"type": "text", "text": "look at this"},
                {"type": "image", "source": {"type": "base64", "data": "AAAA"}},
                {"type": "text", "text": "<system-reminder>x</system-reminder>"},
            ])),
            user(json!([{"type": "text", "text": "[Request interrupted by user for tool use]"}])),
            synthetic,
            api_error,
            json!({"type": "api-request-blob", "message": {"content": "\"type\":\"user\""}}),
        ]);

        assert_eq!(
            items,
            [
                notice("Earlier messages were summarized to save space."),
                message(Role::User, "/model opus\n\nthanks"),
                message(Role::User, "! ls"),
                message(Role::User, "look at this\n*(image)*"),
                notice("You interrupted the agent."),
                notice("API Error: overloaded"),
            ]
        );
    }

    #[test]
    fn claude_questions_and_plans_read_as_messages() {
        let items = claude_feed(&[
            assistant(
                json!([{"type": "tool_use", "id": "q", "name": "AskUserQuestion", "input": {
                    "questions": [{"question": "Which one? ", "options": [
                        {"label": "Fast", "description": "less safe"},
                        {"label": "Safe"},
                    ]}],
                }}]),
            ),
            assistant(
                json!([{"type": "tool_use", "id": "p", "name": "ExitPlanMode",
                "input": {"plan": "1. Do it"}}]),
            ),
        ]);
        assert_eq!(
            items,
            [
                message(Role::Agent, "**Which one?**\n- Fast: less safe\n- Safe"),
                message(Role::Agent, "**Plan**\n\n1. Do it"),
            ]
        );
    }

    #[test]
    fn claude_refresh_reads_only_complete_new_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join("chat.jsonl");
        let append = |text: &str| {
            let mut file = File::options()
                .create(true)
                .append(true)
                .open(&transcript)
                .unwrap();
            file.write_all(text.as_bytes()).unwrap();
        };
        let mut source = Source::new(ConversationFile::Claude(transcript.clone()));
        assert_eq!(source.refresh(), [], "no transcript yet");

        let reply = format!(
            "{}\n",
            assistant(json!([{"type": "text", "text": "hello"}]))
        );
        let (head, tail) = reply.split_at(reply.len() / 2);
        append(&format!("{}\n{head}", user(json!("hi"))));
        assert_eq!(source.refresh(), [message(Role::User, "hi")]);

        append(tail);
        let both = [message(Role::User, "hi"), message(Role::Agent, "hello")];
        assert_eq!(source.refresh(), both);
        assert_eq!(source.refresh(), both, "nothing new must not repeat items");

        std::fs::write(&transcript, format!("{}\n", user(json!("again")))).unwrap();
        assert_eq!(source.refresh(), [message(Role::User, "again")]);
    }

    #[test]
    fn tool_details_prefer_descriptions_and_shorten_paths() {
        for (input, detail) in [
            (
                json!({"command": "rm -rf target", "description": "Clean"}),
                "Clean",
            ),
            (json!({"command": "ls\n-la"}), "ls"),
            (
                json!({"AbsolutePath": "/home/me/project/src/main.rs"}),
                "src/main.rs",
            ),
            (json!({"file_path": "notes.md"}), "notes.md"),
            (json!({"since": 3, "topic": "status"}), "status"),
            (json!({"since": 3}), ""),
            (json!(null), ""),
        ] {
            assert_eq!(tool_detail(&input), detail, "{input}");
        }
        let long = tool_detail(&json!({"query": "x".repeat(500)}));
        assert_eq!(long.chars().count(), MAX_DETAIL_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn windows_page_through_a_feed() {
        use FeedWindow::*;
        for (window, limit, expected) in [
            (Latest, 3, (7, 10)),
            (Latest, 50, (0, 10)),
            (From(9), 3, (9, 10)),
            (From(4), 3, (4, 7)),
            (From(99), 3, (10, 10)),
            (Before(7), 3, (4, 7)),
            (Before(2), 3, (0, 2)),
            (Before(99), 3, (7, 10)),
        ] {
            assert_eq!(window_bounds(10, window, limit), expected, "{window:?}");
        }
    }

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push(value as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn field(number: u64, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint(number << 3 | 2, &mut out);
        varint(body.len() as u64, &mut out);
        out.extend_from_slice(body);
        out
    }

    /// A step payload: metadata (field 5) with a creation time and an optional
    /// tool call, then the type-specific body.
    fn step(seconds: u64, tool_call: Option<(&str, &str, &str)>, body: Vec<u8>) -> Vec<u8> {
        let mut created = vec![1 << 3];
        varint(seconds, &mut created);
        let mut metadata = field(1, &created);
        if let Some((id, name, arguments)) = tool_call {
            let call = [
                field(1, id.as_bytes()),
                field(2, name.as_bytes()),
                field(3, arguments.as_bytes()),
            ];
            metadata.extend(field(4, &call.concat()));
        }
        [field(5, &metadata), body].concat()
    }

    fn steps_db(path: &std::path::Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB);",
        )
        .unwrap();
        conn
    }

    fn put(conn: &Connection, idx: i64, kind: i64, payload: &[u8]) {
        conn.execute(
            "INSERT OR REPLACE INTO steps VALUES (?1, ?2, ?3)",
            rusqlite::params![idx, kind, payload],
        )
        .unwrap();
    }

    #[test]
    fn antigravity_steps_become_a_feed_and_streaming_steps_are_reread() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("chat.db");
        let conn = steps_db(&db);
        let reply = |text: &str| {
            let body = [field(3, b"private thinking"), field(1, text.as_bytes())].concat();
            step(20, None, field(20, &body))
        };
        put(
            &conn,
            0,
            101,
            &step(1, None, field(114, &field(1, b"[Message] sender=system"))),
        );
        put(
            &conn,
            1,
            14,
            &step(10, None, field(19, &field(2, b"hi there"))),
        );
        put(
            &conn,
            2,
            15,
            &step(20, None, field(20, &field(3, b"only thinking"))),
        );
        put(
            &conn,
            3,
            132,
            &step(
                21,
                Some(("c1", "read_file", r#"{"Path":"/a/b/c.rs"}"#)),
                vec![],
            ),
        );
        put(
            &conn,
            4,
            132,
            &step(22, Some(("c2", "run", "not json")), vec![]),
        );
        put(&conn, 5, 15, &reply("Half a rep"));

        let mut source = Source::new(ConversationFile::Antigravity(db.clone()));
        let items = source.refresh().to_vec();
        assert_eq!(
            items[0],
            FeedItem::Message {
                role: Role::User,
                text: "hi there".to_string(),
                ts: Some(10_000),
            }
        );
        assert_eq!(
            tools(&items[1]),
            [("read_file", "b/c.rs", false), ("run", "", false)]
        );
        assert_eq!(
            items[2],
            FeedItem::Message {
                role: Role::Agent,
                text: "Half a rep".to_string(),
                ts: Some(20_000),
            }
        );
        assert_eq!(items.len(), 3);

        // The newest step finishes streaming, then more arrive: a tool call
        // that extends nothing, an error, and tools that share one activity.
        put(&conn, 5, 15, &reply("Half a reply, finished."));
        put(
            &conn,
            6,
            132,
            &step(30, Some(("c3", "grep", r#"{"Query":"todo"}"#)), vec![]),
        );
        let items = source.refresh().to_vec();
        assert_eq!(items.len(), 4);
        assert!(
            matches!(&items[2], FeedItem::Message { text, .. } if text == "Half a reply, finished.")
        );
        assert_eq!(tools(&items[3]), [("grep", "todo", false)]);

        put(
            &conn,
            7,
            132,
            &step(31, Some(("c4", "grep", r#"{"Query":"fixme"}"#)), vec![]),
        );
        let error = field(24, &field(3, &field(1, b"Quota reached.")));
        put(&conn, 8, 17, &step(32, None, error));
        let items = source.refresh().to_vec();
        assert_eq!(
            tools(&items[3]),
            [("grep", "todo", false), ("grep", "fixme", false)]
        );
        assert_eq!(
            items[4],
            FeedItem::Notice {
                text: "Quota reached.".to_string(),
                ts: Some(32_000),
            }
        );
        assert_eq!(items.len(), 5);
        assert_eq!(source.refresh().len(), 5, "an unchanged store adds nothing");

        // Rewinding the conversation drops what came after.
        conn.execute("DELETE FROM steps WHERE idx > 1", []).unwrap();
        assert_eq!(source.refresh().len(), 1);
    }

    #[test]
    fn feed_items_serialize_for_the_web_client() {
        let mut feed = Feed::default();
        feed.message(Role::Agent, "hello", Some(5));
        feed.tool("secret-id", "Bash", &json!({"description": "List"}), None);
        assert_eq!(
            serde_json::to_value(&feed.items).unwrap(),
            json!([
                {"kind": "message", "role": "agent", "text": "hello", "ts": 5},
                {"kind": "activity", "ts": null,
                 "tools": [{"name": "Bash", "detail": "List", "failed": false}]},
            ])
        );
    }
}
