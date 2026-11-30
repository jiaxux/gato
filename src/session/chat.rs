//! Profile-scoped agent-to-agent chat bus, peer resolution, waiter-aware
//! delivery, and durable conversation log.
//!
//! Storage lives under `<profile_dir>/` alongside `sessions.json`:
//! - `chat.jsonl`: append-only JSONL log of [`ChatMessage`] records (monotone
//!   `seq` IDs, bounded compaction when exceeding row or byte caps).
//! - `chat_cursors.json`: per-session `last_read_seq` map for O(1) unread
//!   bookkeeping without rewriting `chat.jsonl`.
//! - `.chat.lock`: dedicated cross-process advisory `flock` (via
//!   `storage::acquire_storage_flock`). **Lock-ordering invariant**: never
//!   acquire `.chat.lock` while holding `Storage`'s `.storage.lock`, and never
//!   call `Storage::update` while holding `.chat.lock`.
//! - `chat-waiters/`: ephemeral PID-checked waiter markers so synchronous
//!   `ask`/`wait` callers wake cleanly without duplicate pane keystroke
//!   injection, while asynchronous replies still deliver to the peer's pane or
//!   ACP worker.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::storage::{acquire_storage_flock, atomic_write};
use super::{
    get_profile_dir, get_profile_dir_path, list_profiles, EnsureReadyError, EnsureReadyOutcome,
    Instance, SessionBucket, Status, Storage,
};

const CHAT_LOG_FILENAME: &str = "chat.jsonl";
const CHAT_CURSORS_FILENAME: &str = "chat_cursors.json";
const CHAT_LOCK_FILENAME: &str = ".chat.lock";
const CHAT_DELIVER_LOCK_PREFIX: &str = ".chat-deliver-";
const CHAT_WAITERS_DIR: &str = "chat-waiters";

/// Canonical sender ID used when a human invokes `gato chat` outside any
/// managed agent session.
pub const HUMAN_SENDER_ID: &str = "human";
/// Canonical display title for a human sender.
pub const HUMAN_SENDER_TITLE: &str = "user";

/// Maximum accepted body length for explicit chat messages (64 KiB).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Default timeout for synchronous `ask` / `wait` operations (seconds).
pub const DEFAULT_ASK_TIMEOUT_SECS: u64 = 180;

const MAX_STORED_MESSAGES: usize = 2_000;
const COMPACT_KEEP_MESSAGES: usize = 1_500;
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MIN_PASTE_ENTER_DELAY_MS: u64 = 150;
/// Trailing byte window read by the O(1) `latest_seq` tail scanner.
const TAIL_SEQ_SCAN_BYTES: u64 = 8 * 1024;
/// Trailing byte window scanned by the O(1) in-place `delivered` patcher.
const TAIL_DELIVERED_PATCH_BYTES: u64 = 128 * 1024;
/// Chunk size read per backwards seek step when computing session chat badges.
const BADGE_SCAN_CHUNK_BYTES: usize = 64 * 1024;
/// Conservative lower bound on one serialized `ChatMessage` JSONL line (even
/// empty-field records serialize to >= 138 bytes), allowing `append_message_in_dir`
/// to skip counting lines completely while the log is below `MAX_STORED_MESSAGES * 120`.
const MIN_JSONL_RECORD_BYTES: u64 = 120;

#[derive(Deserialize)]
struct SeqOnly {
    seq: u64,
}

/// Zero-copy deserialization view for a single `chat.jsonl` record during badge
/// computation — skips `body` (up to 64 KiB) and all display-only fields.
#[derive(Deserialize)]
struct BadgeLine<'a> {
    seq: u64,
    ts: DateTime<Utc>,
    #[serde(borrow)]
    from_id: Cow<'a, str>,
    #[serde(default, borrow)]
    to_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    to_group: Option<Cow<'a, str>>,
}

/// Minimal per-session metadata required to compute [`SessionChatBadge`]s
/// without cloning full [`Instance`] structs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatBadgeTarget {
    pub id: String,
    pub group_path: String,
    pub is_live: bool,
}

impl ChatBadgeTarget {
    /// Build a badge target from an [`Instance`], returning `None` for trashed
    /// sessions.
    pub fn from_instance(inst: &Instance) -> Option<Self> {
        let bucket = inst.effective_bucket();
        if bucket == SessionBucket::Trashed {
            return None;
        }
        Some(Self {
            id: inst.id.clone(),
            group_path: inst.group_path.clone(),
            is_live: bucket == SessionBucket::Active,
        })
    }
}

/// Lightweight filesystem metadata signature for `chat.jsonl` used by polling
/// loops (`wait_loop`, `gato chat history --follow`) to skip re-reading and
/// re-parsing when the log is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatLogSignature {
    len: u64,
    modified: Option<SystemTime>,
    ino: u64,
}

/// Capture `(len, mtime, ino)` for `path` in a single `stat()` call.
pub fn chat_log_signature(path: &Path) -> Option<ChatLogSignature> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    Some(ChatLogSignature {
        len: meta.len(),
        modified: meta.modified().ok(),
        ino,
    })
}

/// Lightweight per-session chat activity summary surfaced as sidebar badges in
/// the TUI and web `/api/sessions` response.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionChatBadge {
    pub unread: usize,
    pub recently_active: bool,
    pub latest_seq: u64,
}

/// Default rolling window (seconds) during which a session involved in chat
/// traffic (as sender or recipient) is marked `recently_active`.
pub const DEFAULT_CHAT_ACTIVE_WINDOW_SECS: i64 = 300; // 5 minutes

/// Combined `stat()`-only metadata signature for both `chat.jsonl` and
/// `chat_cursors.json`, allowing idle pollers to skip opening or parsing chat
/// storage completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatActivitySignature {
    pub log: Option<ChatLogSignature>,
    pub cursors: Option<ChatLogSignature>,
}

/// Capture `stat()`-only metadata signatures for `chat.jsonl` and
/// `chat_cursors.json` in `profile` (zero file opens, zero JSON parsing).
///
/// Returns `None` only if the profile directory path cannot be resolved.
pub fn chat_activity_signature(profile: &str) -> Option<ChatActivitySignature> {
    let dir = get_profile_dir_path(profile).ok()?;
    Some(chat_activity_signature_in_dir(&dir))
}

fn chat_activity_signature_in_dir(dir: &Path) -> ChatActivitySignature {
    let log = chat_log_signature(&chat_log_path_in(dir));
    // Skip `stat()` on `chat_cursors.json` when no `chat.jsonl` exists yet.
    let cursors = log
        .is_some()
        .then(|| chat_log_signature(&chat_cursors_path_in(dir)))
        .flatten();
    ChatActivitySignature { log, cursors }
}

/// Semantic kind of a [`ChatMessage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    Message,
    Ask,
    Reply,
    Broadcast,
}

/// One durable record in `<profile_dir>/chat.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    pub from_id: String,
    pub from_title: String,
    pub from_tool: String,
    /// `Some(session_id)` for direct messages/asks/replies; `None` for broadcasts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_id: Option<String>,
    /// Optional group scope for group broadcasts (`@group:<name>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_group: Option<String>,
    pub to_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    pub kind: ChatKind,
    pub body: String,
    #[serde(default)]
    pub delivered: bool,
}

/// Identity of the caller invoking a chat operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatActor {
    pub id: String,
    pub title: String,
    pub tool: String,
    pub is_human: bool,
}

impl ChatActor {
    /// Human caller outside any managed session (CLI/TUI/Web).
    pub fn human(source_tool: &str) -> Self {
        Self {
            id: HUMAN_SENDER_ID.to_string(),
            title: HUMAN_SENDER_TITLE.to_string(),
            tool: source_tool.to_string(),
            is_human: true,
        }
    }

    /// Actor derived from a managed [`Instance`].
    pub fn from_instance(inst: &Instance) -> Self {
        Self {
            id: inst.id.clone(),
            title: inst.title.clone(),
            tool: inst.tool.clone(),
            is_human: false,
        }
    }
}

/// Summary of a sibling session for `gato chat peers`, TUI, and HTTP API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub id: String,
    pub title: String,
    pub tool: String,
    pub status: String,
    /// `"live"`, `"archived"`, or `"trashed"`.
    pub state: String,
    pub group: String,
    pub path: String,
    pub is_self: bool,
    pub is_structured: bool,
    pub unread: usize,
}

/// Delivery policy for sending a chat message to a target session's pane/ACP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    /// Deliver to pane/ACP (auto-reviving stopped tmux sessions when `revive` is true).
    Deliver { revive: bool },
    /// Skip pane/ACP delivery if an active waiter is already blocked waiting on
    /// this message's `reply_to` or on incoming messages for the target session.
    /// Otherwise deliver to pane/ACP.
    DeliverUnlessWaiter { revive: bool },
    /// Persist to `chat.jsonl` only; never touch the target pane/ACP.
    InboxOnly,
}

/// Outcome of delivering a single direct message or reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryOutcome {
    pub delivered: bool,
    pub woke_waiter: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Result of a direct send or reply operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendChatResult {
    pub message: ChatMessage,
    pub delivery: DeliveryOutcome,
}

/// Per-recipient delivery status for a broadcast.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BroadcastRecipientResult {
    pub id: String,
    pub title: String,
    pub delivered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of broadcasting a message to sibling sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BroadcastResult {
    pub message: ChatMessage,
    pub recipients: Vec<BroadcastRecipientResult>,
}

/// Target specification for replying to a chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyTarget {
    /// Reply to a specific message sequence number (e.g. `12` or `#12`).
    Message(u64),
    /// Reply to a peer identified by ID, prefix, or title.
    Peer(String),
    /// Auto-target the latest incoming message addressed to the current actor.
    LatestIncoming,
}

/// Filter controlling which incoming message satisfies a wait operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitFilter {
    /// Wait for a reply targeting `seq` (or, if `peer_id` is provided, a
    /// direct message from `peer_id` addressed to `receiver_id`).
    ReplyTo {
        seq: u64,
        peer_id: Option<String>,
        receiver_id: String,
    },
    /// Wait for any new message from `peer_id` addressed to `receiver_id` (or
    /// a broadcast matching `receiver_group`).
    FromPeer {
        peer_id: String,
        receiver_id: String,
        receiver_group: Option<String>,
    },
    /// Wait for any new incoming message addressed to `receiver_id` (or a
    /// broadcast matching `receiver_group`).
    AnyIncoming {
        receiver_id: String,
        receiver_group: Option<String>,
    },
}

/// Query filter for [`list_messages`].
#[derive(Debug, Clone, Default)]
pub struct MessageQuery {
    /// Filter to messages involving this session ID (sender or recipient).
    pub peer_id: Option<String>,
    /// When set alongside `peer_id`, restrict to the 1-on-1 conversation
    /// between `actor_id` and `peer_id`.
    pub actor_id: Option<String>,
    /// Return only messages with `seq > since_seq`.
    pub since_seq: Option<u64>,
    /// Keep at most the most recent `limit` matching messages (still ordered
    /// chronologically by ascending `seq`).
    pub limit: Option<usize>,
    /// Include broadcasts when filtering by a single `peer_id` (ignored when
    /// both `actor_id` and `peer_id` are set for a 1-on-1 thread).
    pub include_broadcasts: bool,
}

// ============================================================================
// Profile & Self-Identity Resolution
// ============================================================================

/// How the caller's [`ChatActor`] identity was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorSource {
    /// Explicitly supplied via `--from <session>` (or `--from human`).
    Explicit,
    /// Matched `$AOE_INSTANCE_ID`.
    EnvInstanceId,
    /// Matched `$TMUX_PANE` via `tmux display-message -t <pane> -p #{session_name}`.
    TmuxPane,
    /// Matched current working directory against the unique active session's `project_path`.
    UniqueActiveCwd,
    /// No managed session matched; defaulted to a human CLI caller.
    Human,
}

/// Resolve which profile a chat command should operate on.
///
/// Precedence:
/// 1. Explicit `explicit_profile` (`-p <profile>`).
/// 2. `AGENT_OF_EMPIRES_PROFILE` or `AOE_PROFILE` environment variable.
/// 3. Auto-discovered profile owning the current `$AOE_INSTANCE_ID`,
///    `$TMUX_PANE`, or unique active `$PWD` session across all local profiles.
/// 4. Configured default profile (`config::resolve_default_profile`).
pub fn resolve_chat_profile(explicit_profile: Option<&str>) -> Result<String> {
    if let Some(p) = explicit_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(p.to_string());
    }
    for env_key in ["AGENT_OF_EMPIRES_PROFILE", "AOE_PROFILE"] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
    }
    if let Ok(Some((profile, _))) = detect_current_session_across_profiles() {
        return Ok(profile);
    }
    Ok(super::config::resolve_default_profile())
}

/// Detect the current session across all profiles using `$AOE_INSTANCE_ID`
/// first, then `$TMUX_PANE` (`tmux display-message -t $TMUX_PANE`), then an
/// exact unique `$PWD` match against active non-trashed sessions.
///
/// Reusable by both `gato chat` and `gato session current`.
pub fn detect_current_session_across_profiles() -> Result<Option<(String, Instance)>> {
    let env_instance_id = non_empty_env(crate::tmux::env::AOE_INSTANCE_ID_KEY);
    let tmux_session_name = if env_instance_id.is_none() {
        current_tmux_session_name()
    } else {
        None
    };
    let cwd = std::env::current_dir().ok();

    if env_instance_id.is_none() && tmux_session_name.is_none() && cwd.is_none() {
        return Ok(None);
    }

    let profiles = list_profiles()?;
    let mut loaded_profiles: Vec<(String, Vec<Instance>)> = Vec::new();
    for profile_name in profiles {
        if let Ok(storage) = Storage::open_unwatched(&profile_name) {
            if let Ok((instances, _)) = storage.load_with_groups() {
                loaded_profiles.push((profile_name, instances));
            }
        }
    }

    // 1. Exact `$AOE_INSTANCE_ID` match.
    if let Some(ref target_id) = env_instance_id {
        for (profile_name, instances) in &loaded_profiles {
            if let Some(inst) = instances.iter().find(|i| i.id == *target_id) {
                return Ok(Some((profile_name.clone(), inst.clone())));
            }
        }
    }

    // 2. `$TMUX_PANE` -> tmux session name match.
    let tmux_name = tmux_session_name.or_else(current_tmux_session_name);
    if let Some(ref session_name) = tmux_name {
        for (profile_name, instances) in &loaded_profiles {
            if let Some(inst) = instances
                .iter()
                .find(|i| crate::tmux::agent_session_belongs_to(session_name, &i.id))
            {
                return Ok(Some((profile_name.clone(), inst.clone())));
            }
        }
    }

    // 3. Unique exact active `$PWD` match across all profiles (never picks when ambiguous).
    if let Some(ref cwd_path) = cwd {
        let norm_cwd = normalize_path_for_match(cwd_path);
        let mut cwd_matches: Vec<(String, Instance)> = Vec::new();
        for (profile_name, instances) in &loaded_profiles {
            for inst in instances {
                if inst.effective_bucket() == SessionBucket::Active
                    && !inst.is_ssh()
                    && !inst.project_path.trim().is_empty()
                    && normalize_path_for_match(Path::new(&inst.project_path)) == norm_cwd
                {
                    cwd_matches.push((profile_name.clone(), inst.clone()));
                }
            }
        }
        if cwd_matches.len() == 1 {
            return Ok(cwd_matches.into_iter().next());
        }
    }

    Ok(None)
}

/// Detect the caller's [`ChatActor`] identity within `instances`.
///
/// Checks `$AOE_INSTANCE_ID` first, then `$TMUX_PANE`, then a unique exact
/// `$PWD` match among active non-trashed sessions, falling back to
/// [`ChatActor::human`] when invoked outside a managed session or when `$PWD`
/// is shared by multiple active sessions.
pub fn detect_current_actor(instances: &[Instance]) -> ChatActor {
    detect_current_actor_with_source(instances).0
}

/// Like [`detect_current_actor`], also returning how the identity was resolved.
pub fn detect_current_actor_with_source(instances: &[Instance]) -> (ChatActor, ActorSource) {
    let env_id = non_empty_env(crate::tmux::env::AOE_INSTANCE_ID_KEY);
    if let Some(id) = env_id.as_deref() {
        if let Some(inst) = instances.iter().find(|i| i.id == id) {
            return (ChatActor::from_instance(inst), ActorSource::EnvInstanceId);
        }
    }
    let tmux_name = current_tmux_session_name();
    let cwd = std::env::current_dir().ok();
    detect_actor_from_hints(
        instances,
        env_id.as_deref(),
        tmux_name.as_deref(),
        cwd.as_deref(),
    )
}

/// Resolve the caller's [`ChatActor`], honoring an explicit `--from <session>`
/// override (`human`/`user` forces a human CLI actor; any other identifier
/// resolves via [`resolve_peer`]) before falling back to automatic detection.
pub fn resolve_actor(
    instances: &[Instance],
    explicit_from: Option<&str>,
) -> Result<(ChatActor, ActorSource)> {
    if let Some(raw) = explicit_from.map(str::trim).filter(|s| !s.is_empty()) {
        let cleaned = raw.strip_prefix('@').unwrap_or(raw).trim();
        if cleaned.eq_ignore_ascii_case(HUMAN_SENDER_ID)
            || cleaned.eq_ignore_ascii_case(HUMAN_SENDER_TITLE)
        {
            return Ok((ChatActor::human("cli"), ActorSource::Explicit));
        }
        let inst = resolve_peer(raw, instances, None, true)
            .with_context(|| format!("Invalid --from session '{raw}'"))?;
        return Ok((ChatActor::from_instance(inst), ActorSource::Explicit));
    }
    Ok(detect_current_actor_with_source(instances))
}

fn detect_actor_from_hints(
    instances: &[Instance],
    env_instance_id: Option<&str>,
    tmux_session_name: Option<&str>,
    cwd: Option<&Path>,
) -> (ChatActor, ActorSource) {
    if let Some(id) = env_instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(inst) = instances.iter().find(|i| i.id == id) {
            return (ChatActor::from_instance(inst), ActorSource::EnvInstanceId);
        }
    }
    if let Some(name) = tmux_session_name.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(inst) = instances
            .iter()
            .find(|i| crate::tmux::agent_session_belongs_to(name, &i.id))
        {
            return (ChatActor::from_instance(inst), ActorSource::TmuxPane);
        }
    }
    if let Some(cwd_path) = cwd {
        let norm_cwd = normalize_path_for_match(cwd_path);
        let cwd_matches: Vec<&Instance> = instances
            .iter()
            .filter(|i| {
                i.effective_bucket() == SessionBucket::Active
                    && !i.is_ssh()
                    && !i.project_path.trim().is_empty()
                    && normalize_path_for_match(Path::new(&i.project_path)) == norm_cwd
            })
            .collect();
        if cwd_matches.len() == 1 {
            return (
                ChatActor::from_instance(cwd_matches[0]),
                ActorSource::UniqueActiveCwd,
            );
        }
    }
    (ChatActor::human("cli"), ActorSource::Human)
}

fn normalize_path_for_match(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved.components().collect()
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn current_tmux_session_name() -> Option<String> {
    if let Some(session) = non_empty_env(crate::mux::GATO_MUX_SESSION_ENV) {
        return Some(session);
    }
    if crate::mux::is_native() {
        return None;
    }
    let pane = non_empty_env("TMUX_PANE")?;
    // Pass `-t <pane>` explicitly so a detached pane (or a background pane
    // while another tmux client is focused elsewhere) always resolves to *its
    // own* session name instead of the active client's session.
    let output = crate::tmux::tmux_command()
        .args(["display-message", "-t", &pane, "-p", "#{session_name}"])
        .output()
        .ok()?;
    if output.status.success() {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

// ============================================================================
// Friendly Peer Resolution
// ============================================================================

/// Resolve a peer session from an ID, ID prefix, exact/case-insensitive title,
/// unique title prefix/substring, or exact project path.
///
/// Strips an optional leading `@` (so `@backend` matches `backend`). Prefers
/// live (non-archived, non-trashed) sessions over archived ones, refuses
/// trashed sessions, rejects ambiguous matches with a disambiguating list, and
/// guards against accidental self-messaging unless `allow_self` is true.
pub fn resolve_peer<'a>(
    identifier: &str,
    instances: &'a [Instance],
    self_id: Option<&str>,
    allow_self: bool,
) -> Result<&'a Instance> {
    let raw = identifier.trim();
    let needle = raw.strip_prefix('@').unwrap_or(raw).trim();
    if needle.is_empty() {
        bail!("Peer identifier cannot be empty");
    }

    // 1. Exact ID match (including checking trash explicitly for a clear error).
    if let Some(inst) = instances.iter().find(|i| i.id == needle) {
        if inst.is_trashed() {
            bail!(
                "Session '{}' ({}) is in the trash; restore it before chatting",
                inst.title,
                short_id(&inst.id)
            );
        }
        return check_self_guard(inst, self_id, allow_self);
    }

    let live: Vec<&Instance> = instances
        .iter()
        .filter(|i| i.effective_bucket() == SessionBucket::Active)
        .collect();
    let archived: Vec<&Instance> = instances
        .iter()
        .filter(|i| i.effective_bucket() == SessionBucket::Archived)
        .collect();

    // 2. Unique ID prefix match (prefer live, then archived).
    let live_id_prefix: Vec<&Instance> = live
        .iter()
        .copied()
        .filter(|i| i.id.starts_with(needle))
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &live_id_prefix)? {
        return check_self_guard(inst, self_id, allow_self);
    }
    let archived_id_prefix: Vec<&Instance> = archived
        .iter()
        .copied()
        .filter(|i| i.id.starts_with(needle))
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &archived_id_prefix)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    // 3. Exact title match among live sessions.
    let exact_live: Vec<&Instance> = live.iter().copied().filter(|i| i.title == needle).collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &exact_live)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    let needle_lower = needle.to_lowercase();

    // 4. Case-insensitive exact title match among live sessions.
    let ci_exact_live: Vec<&Instance> = live
        .iter()
        .copied()
        .filter(|i| i.title.to_lowercase() == needle_lower)
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &ci_exact_live)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    // 5. Unique case-insensitive title prefix among live sessions.
    let ci_prefix_live: Vec<&Instance> = live
        .iter()
        .copied()
        .filter(|i| i.title.to_lowercase().starts_with(&needle_lower))
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &ci_prefix_live)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    // 6. Unique case-insensitive title substring among live sessions.
    let ci_substr_live: Vec<&Instance> = live
        .iter()
        .copied()
        .filter(|i| i.title.to_lowercase().contains(&needle_lower))
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &ci_substr_live)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    // 7. Exact (case-insensitive) title match among archived sessions.
    let ci_exact_archived: Vec<&Instance> = archived
        .iter()
        .copied()
        .filter(|i| i.title.to_lowercase() == needle_lower)
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &ci_exact_archived)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    // 8. Exact project_path match among live sessions.
    let path_live: Vec<&Instance> = live
        .iter()
        .copied()
        .filter(|i| i.project_path == needle)
        .collect();
    if let Some(inst) = resolve_unique_or_bail(needle, &path_live)? {
        return check_self_guard(inst, self_id, allow_self);
    }

    // Helpful not-found error listing live sibling titles.
    let mut available: Vec<&str> = live
        .iter()
        .filter(|i| allow_self || self_id != Some(i.id.as_str()))
        .map(|i| i.title.as_str())
        .collect();
    available.sort_unstable();
    if available.is_empty() {
        bail!("Peer '{}' not found (no active sibling sessions)", raw);
    } else {
        bail!(
            "Peer '{}' not found. Active peers: {}",
            raw,
            available.join(", ")
        );
    }
}

fn resolve_unique_or_bail<'a>(
    needle: &str,
    matches: &[&'a Instance],
) -> Result<Option<&'a Instance>> {
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches[0])),
        _ => {
            let mut candidates: Vec<String> = matches
                .iter()
                .map(|i| {
                    format!(
                        "  {}  {}  ({}, {:?})",
                        short_id(&i.id),
                        i.title,
                        i.tool,
                        i.status
                    )
                })
                .collect();
            candidates.sort();
            bail!(
                "Ambiguous peer {:?} matches {} sessions:\n{}\nUse a more specific title or ID prefix.",
                needle,
                matches.len(),
                candidates.join("\n")
            );
        }
    }
}

fn check_self_guard<'a>(
    inst: &'a Instance,
    self_id: Option<&str>,
    allow_self: bool,
) -> Result<&'a Instance> {
    if !allow_self && self_id == Some(inst.id.as_str()) {
        bail!(
            "Refusing to message yourself ('{}'). Pick a sibling peer or pass --allow-self.",
            inst.title
        );
    }
    Ok(inst)
}

fn short_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

/// Parse a reply or wait target token such as `"12"`, `"#12"`, or `"backend"`.
pub fn parse_reply_target(token: Option<&str>) -> ReplyTarget {
    let Some(raw) = token.map(str::trim).filter(|s| !s.is_empty()) else {
        return ReplyTarget::LatestIncoming;
    };
    let num_candidate = raw.strip_prefix('#').unwrap_or(raw);
    if !num_candidate.is_empty() && num_candidate.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(seq) = num_candidate.parse::<u64>() {
            if seq > 0 {
                return ReplyTarget::Message(seq);
            }
        }
    }
    ReplyTarget::Peer(raw.to_string())
}

// ============================================================================
// Durable Storage (`chat.jsonl`, `chat_cursors.json`, `.chat.lock`)
// ============================================================================

/// Path to `<profile_dir>/chat.jsonl` without creating the profile directory.
pub fn chat_log_path(profile: &str) -> Result<PathBuf> {
    Ok(get_profile_dir_path(profile)?.join(CHAT_LOG_FILENAME))
}

fn chat_log_path_in(dir: &Path) -> PathBuf {
    dir.join(CHAT_LOG_FILENAME)
}

fn chat_cursors_path_in(dir: &Path) -> PathBuf {
    dir.join(CHAT_CURSORS_FILENAME)
}

fn chat_waiters_dir_in(dir: &Path) -> PathBuf {
    dir.join(CHAT_WAITERS_DIR)
}

fn is_permission_denied_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if io_err.kind() == std::io::ErrorKind::PermissionDenied {
                return true;
            }
            #[cfg(unix)]
            if matches!(io_err.raw_os_error(), Some(libc::EPERM | libc::EACCES)) {
                return true;
            }
        }
        let lower = cause.to_string().to_ascii_lowercase();
        if lower.contains("operation not permitted") || lower.contains("permission denied") {
            return true;
        }
    }
    false
}

/// Attach a crystal-clear sandbox hint whenever accessing Gato's chat or
/// profile storage fails due to OS/sandbox permissions (`EPERM` / `EACCES`).
pub(crate) fn annotate_storage_permission_error(err: anyhow::Error, path: &Path) -> anyhow::Error {
    if is_permission_denied_error(&err) {
        err.context(format!(
            "Permission denied accessing Gato chat storage at '{}'. \
             If you are running inside an agent sandbox (e.g. Antigravity or Codex), \
             re-run this single `gato chat` command outside the sandbox \
             (e.g. BypassSandbox: true / escalated permissions)",
            path.display()
        ))
    } else {
        err
    }
}

fn chat_profile_dir(profile: &str) -> Result<PathBuf> {
    let expected = get_profile_dir_path(profile)?;
    get_profile_dir(profile).map_err(|e| annotate_storage_permission_error(e, &expected))
}

fn acquire_chat_flock(dir: &Path, lock_filename: &str) -> Result<super::StorageFlock> {
    acquire_storage_flock(dir, lock_filename)
        .map_err(|e| annotate_storage_permission_error(e, &dir.join(lock_filename)))
}

fn read_messages_from_dir(dir: &Path) -> Result<Vec<ChatMessage>> {
    let path = chat_log_path_in(dir);
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", path.display())),
                &path,
            ))
        }
    };
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<ChatMessage>(trimmed) {
            Ok(msg) => out.push(msg),
            Err(err) => {
                tracing::warn!(
                    target: "session.chat",
                    error = %err,
                    "skipping malformed line in chat.jsonl"
                );
            }
        }
    }
    Ok(out)
}

fn read_cursors_from_dir(dir: &Path) -> Result<HashMap<String, u64>> {
    let path = chat_cursors_path_in(dir);
    let content = match fs::read_to_string(&path) {
        Ok(c) if c.trim().is_empty() => return Ok(HashMap::new()),
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => {
            return Err(annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", path.display())),
                &path,
            ))
        }
    };
    match serde_json::from_str::<HashMap<String, u64>>(&content) {
        Ok(map) => Ok(map),
        Err(err) => {
            tracing::warn!(
                target: "session.chat",
                error = %err,
                "corrupt chat_cursors.json; treating as empty"
            );
            Ok(HashMap::new())
        }
    }
}

fn write_cursors_to_dir(dir: &Path, cursors: &HashMap<String, u64>) -> Result<()> {
    let path = chat_cursors_path_in(dir);
    let json = serde_json::to_string_pretty(cursors)?;
    atomic_write(&path, json.as_bytes()).map_err(|e| annotate_storage_permission_error(e, &path))
}

fn serialize_jsonl(messages: &[ChatMessage]) -> Result<String> {
    let mut buf = String::new();
    for msg in messages {
        let line = serde_json::to_string(msg)?;
        buf.push_str(&line);
        buf.push('\n');
    }
    Ok(buf)
}

/// O(1) tail reader for the highest `seq` in `<dir>/chat.jsonl`.
///
/// Reads only the trailing `TAIL_SEQ_SCAN_BYTES` (8 KiB) via `SeekFrom::End`
/// and parses just the `seq` field of the last non-empty JSON line, falling
/// back to a full scan only if the last line exceeds 8 KiB or is malformed.
fn read_latest_seq_from_dir(dir: &Path) -> Result<u64> {
    let path = chat_log_path_in(dir);
    let mut file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", path.display())),
                &path,
            ))
        }
    };
    let file_len = file
        .metadata()
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &path))?
        .len();
    if file_len == 0 {
        return Ok(0);
    }

    let window_len = file_len.min(TAIL_SEQ_SCAN_BYTES) as usize;
    let window_start = file_len - window_len as u64;
    file.seek(SeekFrom::Start(window_start))
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &path))?;
    let mut buf = vec![0u8; window_len];
    file.read_exact(&mut buf)
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &path))?;

    let mut trimmed_end = buf.len();
    while trimmed_end > 0 && buf[trimmed_end - 1].is_ascii_whitespace() {
        trimmed_end -= 1;
    }
    if trimmed_end > 0 {
        let trimmed = &buf[..trimmed_end];
        let candidate = match trimmed.iter().rposition(|&b| b == b'\n') {
            Some(pos) => Some(&trimmed[pos + 1..]),
            None if window_start == 0 => Some(trimmed),
            None => None,
        };
        if let Some(line) = candidate {
            let mut start = 0;
            while start < line.len() && line[start].is_ascii_whitespace() {
                start += 1;
            }
            if let Ok(parsed) = serde_json::from_slice::<SeqOnly>(&line[start..]) {
                return Ok(parsed.seq);
            }
        }
    }

    // Fallback: last line exceeded TAIL_SEQ_SCAN_BYTES or was malformed.
    drop(file);
    let all = read_messages_from_dir(dir)?;
    Ok(all.last().map_or(0, |m| m.seq))
}

/// Count non-empty lines in `path` via buffered raw-byte streaming (zero JSON
/// parsing). Called only when the log size could plausibly hold >=
/// `MAX_STORED_MESSAGES` lines.
fn count_non_empty_lines_in_file(path: &Path) -> Result<usize> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", path.display())),
                path,
            ))
        }
    };
    let mut buf = [0u8; 64 * 1024];
    let mut count = 0usize;
    let mut line_has_content = false;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), path))?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if b == b'\n' {
                if line_has_content {
                    count += 1;
                    line_has_content = false;
                }
            } else if !b.is_ascii_whitespace() {
                line_has_content = true;
            }
        }
    }
    if line_has_content {
        count += 1;
    }
    Ok(count)
}

fn append_jsonl_line(log_path: &Path, msg: &ChatMessage) -> Result<()> {
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(log_path)
            .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?
    };
    #[cfg(not(unix))]
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?;
    file.write_all(line.as_bytes())
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?;
    file.flush()
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_message_in_dir(
    dir: &Path,
    from_id: &str,
    from_title: &str,
    from_tool: &str,
    to_id: Option<String>,
    to_group: Option<String>,
    to_title: String,
    reply_to: Option<u64>,
    kind: ChatKind,
    body: String,
    delivered: bool,
) -> Result<ChatMessage> {
    let _flock = acquire_chat_flock(dir, CHAT_LOCK_FILENAME)?;
    let log_path = chat_log_path_in(dir);
    let existing_bytes = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    // Fast path: below the conservative minimum size for MAX_STORED_MESSAGES
    // lines (and below MAX_LOG_BYTES), compaction cannot trigger, so read only
    // the trailing 8 KiB for `next_seq` and append 1 JSONL line in O(1).
    let needs_compact = if existing_bytes < (MAX_STORED_MESSAGES as u64) * MIN_JSONL_RECORD_BYTES
        && existing_bytes < MAX_LOG_BYTES
    {
        false
    } else if existing_bytes >= MAX_LOG_BYTES {
        true
    } else {
        count_non_empty_lines_in_file(&log_path)? + 1 > MAX_STORED_MESSAGES
    };

    if needs_compact {
        let mut all = read_messages_from_dir(dir)?;
        let next_seq = all.last().map_or(1, |m| m.seq.saturating_add(1));
        let msg = ChatMessage {
            seq: next_seq,
            ts: Utc::now(),
            from_id: from_id.to_string(),
            from_title: from_title.to_string(),
            from_tool: from_tool.to_string(),
            to_id,
            to_group,
            to_title,
            reply_to,
            kind,
            body,
            delivered,
        };
        all.push(msg.clone());
        if all.len() > COMPACT_KEEP_MESSAGES {
            let drain_count = all.len() - COMPACT_KEEP_MESSAGES;
            all.drain(..drain_count);
        }
        let target_bytes = (MAX_LOG_BYTES as usize) * 3 / 4;
        let mut serialized = serialize_jsonl(&all)?;
        if serialized.len() > target_bytes && all.len() > 1 {
            let line_lens: Vec<usize> = serialized.split_inclusive('\n').map(str::len).collect();
            if line_lens.len() == all.len() {
                let mut total = serialized.len();
                let mut drop_count = 0usize;
                let mut byte_offset = 0usize;
                while total > target_bytes && drop_count + 1 < all.len() {
                    let len = line_lens[drop_count];
                    total -= len;
                    byte_offset += len;
                    drop_count += 1;
                }
                if byte_offset > 0 {
                    serialized.drain(..byte_offset);
                }
            } else {
                while serialized.len() > target_bytes && all.len() > 1 {
                    all.remove(0);
                    serialized = serialize_jsonl(&all)?;
                }
            }
        }
        atomic_write(&log_path, serialized.as_bytes())
            .map_err(|e| annotate_storage_permission_error(e, &log_path))?;
        return Ok(msg);
    }

    let next_seq = read_latest_seq_from_dir(dir)?.saturating_add(1);
    let msg = ChatMessage {
        seq: next_seq,
        ts: Utc::now(),
        from_id: from_id.to_string(),
        from_title: from_title.to_string(),
        from_tool: from_tool.to_string(),
        to_id,
        to_group,
        to_title,
        reply_to,
        kind,
        body,
        delivered,
    };
    append_jsonl_line(&log_path, &msg)?;
    Ok(msg)
}

/// O(1) in-place tail patch that flips `,"delivered":false}` ->
/// `,"delivered": true}` (exact same 5-byte length: `false` -> ` true`, valid
/// RFC 8259 JSON) without reading or rewriting the full `chat.jsonl` log.
///
/// Returns `Ok(true)` if the record was patched (or already marked delivered),
/// or `Ok(false)` to fall back to a full rewrite (e.g., record outside the
/// 128 KiB tail window or non-canonical JSON formatting).
fn try_patch_delivered_in_place(log_path: &Path, seq: u64) -> Result<bool> {
    let mut file = match OpenOptions::new().read(true).write(true).open(log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => {
            return Err(annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("updating {}", log_path.display())),
                log_path,
            ))
        }
    };
    let file_len = file
        .metadata()
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?
        .len();
    if file_len == 0 {
        return Ok(true);
    }

    let window_len = file_len.min(TAIL_DELIVERED_PATCH_BYTES) as usize;
    let window_start = file_len - window_len as u64;
    file.seek(SeekFrom::Start(window_start))
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?;
    let mut buf = vec![0u8; window_len];
    file.read_exact(&mut buf)
        .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), log_path))?;

    let mut pos = buf.len();
    while pos > 0 {
        while pos > 0 && matches!(buf[pos - 1], b'\n' | b'\r') {
            pos -= 1;
        }
        if pos == 0 {
            break;
        }
        let line_end = pos;
        let prev_nl = buf[..line_end].iter().rposition(|&b| b == b'\n');
        let line_start = match prev_nl {
            Some(nl) => nl + 1,
            None if window_start == 0 => 0,
            // Partial first line at the start of a non-zero tail window.
            None => break,
        };
        pos = prev_nl.unwrap_or(0);

        let mut trimmed_start = line_start;
        while trimmed_start < line_end && buf[trimmed_start].is_ascii_whitespace() {
            trimmed_start += 1;
        }
        let mut trimmed_end = line_end;
        while trimmed_end > trimmed_start && buf[trimmed_end - 1].is_ascii_whitespace() {
            trimmed_end -= 1;
        }
        if trimmed_start >= trimmed_end {
            continue;
        }
        let line = &buf[trimmed_start..trimmed_end];
        if let Ok(parsed) = serde_json::from_slice::<SeqOnly>(line) {
            if parsed.seq == seq {
                if line.ends_with(b"\"delivered\":false}") {
                    let false_rel_start = trimmed_end - 6;
                    if &buf[false_rel_start..false_rel_start + 5] == b"false" {
                        file.seek(SeekFrom::Start(window_start + false_rel_start as u64))
                            .map_err(|e| {
                                annotate_storage_permission_error(anyhow::Error::new(e), log_path)
                            })?;
                        file.write_all(b" true").map_err(|e| {
                            annotate_storage_permission_error(anyhow::Error::new(e), log_path)
                        })?;
                        file.flush().map_err(|e| {
                            annotate_storage_permission_error(anyhow::Error::new(e), log_path)
                        })?;
                        return Ok(true);
                    }
                } else if line.ends_with(b"\"delivered\":true}")
                    || line.ends_with(b"\"delivered\": true}")
                {
                    return Ok(true);
                }
                return Ok(false);
            }
            if parsed.seq < seq {
                // Monotonic seqs: record isn't present in the log.
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn mark_message_delivered_in_dir(dir: &Path, seq: u64) -> Result<()> {
    let _flock = acquire_chat_flock(dir, CHAT_LOCK_FILENAME)?;
    let log_path = chat_log_path_in(dir);
    if try_patch_delivered_in_place(&log_path, seq)? {
        return Ok(());
    }
    let mut messages = read_messages_from_dir(dir)?;
    if let Some(msg) = messages.iter_mut().rev().find(|m| m.seq == seq) {
        if !msg.delivered {
            msg.delivered = true;
            let serialized = serialize_jsonl(&messages)?;
            atomic_write(&log_path, serialized.as_bytes())
                .map_err(|e| annotate_storage_permission_error(e, &log_path))?;
        }
    }
    Ok(())
}

fn mark_read_in_dir(dir: &Path, session_id: &str, up_to_seq: u64) -> Result<()> {
    if up_to_seq == 0 {
        return Ok(());
    }
    let _flock = acquire_chat_flock(dir, CHAT_LOCK_FILENAME)?;
    let mut cursors = read_cursors_from_dir(dir)?;
    let entry = cursors.entry(session_id.to_string()).or_insert(0);
    if up_to_seq > *entry {
        *entry = up_to_seq;
        write_cursors_to_dir(dir, &cursors)?;
    }
    Ok(())
}

/// Normalize line endings and validate explicit user/agent message body.
pub fn validate_and_normalize_body(raw: &str) -> Result<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        bail!("Message cannot be empty");
    }
    if trimmed.len() > MAX_BODY_BYTES {
        bail!(
            "Message is too large ({} bytes, max {} bytes)",
            trimmed.len(),
            MAX_BODY_BYTES
        );
    }
    Ok(trimmed.to_string())
}

// ============================================================================
// Waiter Markers (Synchronous `ask` / `wait` Coordination)
// ============================================================================

/// RAII marker file under `<profile_dir>/chat-waiters/` advertising that this
/// process is actively blocked waiting for a reply or incoming chat message.
pub(crate) struct WaiterGuard {
    path: PathBuf,
}

impl WaiterGuard {
    fn register_for_message(profile_dir: &Path, seq: u64) -> Result<Self> {
        let dir = chat_waiters_dir_in(profile_dir);
        fs::create_dir_all(&dir)
            .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &dir))?;
        let pid = std::process::id();
        let path = dir.join(format!("msg-{seq}-{pid}.wait"));
        fs::write(&path, format!("{pid}\n"))
            .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &path))?;
        Ok(Self { path })
    }

    fn register_for_receiver(profile_dir: &Path, receiver_id: &str) -> Result<Self> {
        let dir = chat_waiters_dir_in(profile_dir);
        fs::create_dir_all(&dir)
            .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &dir))?;
        let pid = std::process::id();
        let safe_id = sanitize_waiter_token(receiver_id);
        let path = dir.join(format!("recv-{safe_id}-{pid}.wait"));
        fs::write(&path, format!("{pid}\n"))
            .map_err(|e| annotate_storage_permission_error(anyhow::Error::new(e), &path))?;
        Ok(Self { path })
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn sanitize_waiter_token(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn has_active_waiter_for_message(profile_dir: &Path, seq: u64) -> bool {
    let prefix = format!("msg-{seq}-");
    has_active_waiter_with_prefix(profile_dir, &prefix)
}

fn has_active_waiter_for_receiver(profile_dir: &Path, receiver_id: &str) -> bool {
    let safe_id = sanitize_waiter_token(receiver_id);
    let prefix = format!("recv-{safe_id}-");
    has_active_waiter_with_prefix(profile_dir, &prefix)
}

fn has_active_waiter_with_prefix(profile_dir: &Path, prefix: &str) -> bool {
    let dir = chat_waiters_dir_in(profile_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    let mut found_live = false;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let Some(rest) = name.strip_prefix(prefix) else {
            continue;
        };
        let Some(pid_str) = rest.strip_suffix(".wait") else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            let _ = fs::remove_file(entry.path());
            continue;
        };
        if is_pid_alive(pid) {
            found_live = true;
        } else {
            // Opportunistically reap stale waiter markers from crashed/killed processes.
            let _ = fs::remove_file(entry.path());
        }
    }
    found_live
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid_t <= 0 {
        return false;
    }
    // SAFETY: `kill(pid_t, 0)` with `pid_t > 0` only checks existence/permissions and sends no signal.
    let rc = unsafe { libc::kill(pid_t, 0) };
    if rc == 0 {
        return true;
    }
    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    )
}

#[cfg(not(unix))]
fn is_pid_alive(pid: u32) -> bool {
    pid > 0
}

// ============================================================================
// Envelope Formatting & Unified Delivery (tmux + ACP)
// ============================================================================

/// Format the attributed prompt delivered to a peer's terminal pane or ACP
/// worker.
pub fn format_delivery_envelope(msg: &ChatMessage) -> String {
    let header = match msg.kind {
        ChatKind::Ask => format!(
            "[gato chat #{} from \"{}\" ({}) — expects reply]",
            msg.seq, msg.from_title, msg.from_tool
        ),
        ChatKind::Message => format!(
            "[gato chat #{} from \"{}\" ({})]",
            msg.seq, msg.from_title, msg.from_tool
        ),
        ChatKind::Reply => match msg.reply_to {
            Some(parent) => format!(
                "[gato chat #{} reply to #{} from \"{}\" ({})]",
                msg.seq, parent, msg.from_title, msg.from_tool
            ),
            None => format!(
                "[gato chat #{} reply from \"{}\" ({})]",
                msg.seq, msg.from_title, msg.from_tool
            ),
        },
        ChatKind::Broadcast => {
            let scope = match msg.to_group.as_deref() {
                Some(group) if !group.is_empty() => format!("to @group:{group}"),
                _ => "to @all".to_string(),
            };
            format!(
                "[gato chat #{} broadcast {} from \"{}\" ({})]",
                msg.seq, scope, msg.from_title, msg.from_tool
            )
        }
    };

    match msg.kind {
        ChatKind::Ask => format!(
            "{header}\n{}\n(Reply by running: gato chat reply {} \"<your reply>\" — sender is waiting for this command, not your terminal output)",
            msg.body, msg.seq
        ),
        ChatKind::Message | ChatKind::Reply | ChatKind::Broadcast => format!(
            "{header}\n{}\n(Reply with: gato chat reply {} \"<your reply>\")",
            msg.body, msg.seq
        ),
    }
}

/// Format a concise instruction prompt delivered to an agent session telling it
/// to talk directly to `target` using `gato chat` and report back what it learns.
pub fn format_chat_task_prompt(target: &Instance, goal: &str) -> String {
    let target_label = if target.title.trim().is_empty() {
        short_id(&target.id)
    } else {
        target.title.as_str()
    };
    let peer_arg = if target.title.trim().is_empty() {
        shell_words::quote(&target.id)
    } else {
        shell_words::quote(&target.title)
    };
    let goal_clean = goal.replace("\r\n", "\n").replace('\r', "\n");
    let goal_trimmed = goal_clean.trim();
    format!(
        "[gato chat task — talk to \"{target_label}\" ({})]\n{goal_trimmed}\nRun `gato chat ask {peer_arg} \"<your question>\"` to ask \"{target_label}\" directly (or `gato chat send` / `gato chat history`), then summarize what you learn for the user.",
        target.tool
    )
}

/// Extract a permission/sandbox denial line from `tmux` stderr, if present.
fn classify_tmux_permission_stderr(stderr: &str) -> Option<String> {
    for line in stderr.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("operation not permitted") || lower.contains("permission denied") {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Extract the socket path from `$TMUX` (`<socket_path>,<pid>,<idx>`).
#[cfg_attr(any(test, debug_assertions), allow(dead_code))]
fn parse_tmux_env_socket_path(tmux_env: &str) -> Option<&str> {
    let path = tmux_env.split(',').next()?.trim();
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

/// Probe whether multiplexer socket access is blocked by OS/sandbox permissions
/// (e.g. macOS Seatbelt returning `Operation not permitted`).
///
/// Returns `Some(detail)` only on an actual permission denial; a genuinely
/// absent server (`no server running` / `No such file or directory`) returns
/// `None` so stopped sessions still report normally or auto-revive.
fn probe_tmux_permission_block() -> Option<String> {
    if crate::mux::is_native() {
        let sock = crate::mux::socket_path();
        return match crate::mux::client::probe_daemon(&sock) {
            Ok(_) => None,
            Err(err) => {
                for cause in err.chain() {
                    if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
                        if io_err.kind() == std::io::ErrorKind::PermissionDenied {
                            return Some(format!("mux socket {}: {io_err}", sock.display()));
                        }
                    }
                }
                let rendered = format!("{err:#}");
                classify_tmux_permission_stderr(&rendered)
                    .map(|detail| format!("mux socket {}: {detail}", sock.display()))
            }
        };
    }

    let primary = crate::tmux::tmux_command()
        .args(["list-sessions", "-F", "#{session_name}"])
        .output();
    match primary {
        Ok(out) if out.status.success() => return None,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if let Some(detail) = classify_tmux_permission_stderr(&stderr) {
                return Some(detail);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Some(e.to_string());
        }
        Err(_) => return None,
    }

    // In release builds without `AOE_TMUX_SOCKET`, `tmux_socket()` probes
    // tmux's default socket once at startup; if the sandbox blocked that probe
    // with `Operation not permitted`, `tmux_socket()` fell back to `-L aoe`,
    // whose nonexistent socket then reports `No such file or directory` above.
    // Re-probe `$TMUX`'s socket and the default socket to surface the true
    // sandbox block instead of falsely claiming the target session is stopped
    // or attempting to revive a live peer.
    #[cfg(all(not(test), not(debug_assertions)))]
    if std::env::var_os(crate::tmux::TMUX_SOCKET_ENV).is_none() {
        if let Some(tmux_env) = non_empty_env("TMUX") {
            if let Some(sock_path) = parse_tmux_env_socket_path(&tmux_env) {
                if let Ok(out) = std::process::Command::new("tmux")
                    .args(["-S", sock_path, "list-sessions", "-F", "#{session_name}"])
                    .output()
                {
                    if !out.status.success() {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        if let Some(detail) = classify_tmux_permission_stderr(&stderr) {
                            return Some(detail);
                        }
                    }
                }
            }
        }
        if let Ok(out) = std::process::Command::new("tmux")
            .env_remove("TMUX")
            .args(["list-sessions", "-F", "#{session_name}"])
            .output()
        {
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if let Some(detail) = classify_tmux_permission_stderr(&stderr) {
                    return Some(detail);
                }
            }
        }
    }

    None
}

/// Fail cleanly before mutating `chat.jsonl` or calling `ensure_pane_ready`
/// when a sandbox blocks access to the tmux socket.
fn ensure_tmux_delivery_accessible(target_title: &str) -> Result<()> {
    if let Some(detail) = probe_tmux_permission_block() {
        let label = if crate::mux::is_native() {
            "mux"
        } else {
            "tmux"
        };
        bail!(
            "Cannot deliver to session '{target_title}': {label} socket access was blocked ({detail}). \
             If you are running inside an agent sandbox (e.g. Antigravity or Codex), \
             re-run this single `gato chat` command outside the sandbox \
             (e.g. BypassSandbox: true / escalated permissions), or pass `--no-deliver` to store in inbox only."
        );
    }
    Ok(())
}

/// Deliver `text` to a target [`Instance`], supporting both tmux sessions
/// (via bracketed paste / `send_keys_with_delay`) and structured ACP sessions
/// (when built with `--features serve`).
///
/// Reusable by `gato chat` and `gato send`.
pub async fn deliver_to_instance(
    profile: &str,
    target: &Instance,
    text: &str,
    revive: bool,
) -> Result<()> {
    deliver_to_instance_checked(profile, target, text, revive, false).await
}

/// Internal delivery helper allowing callers that already ran a pre-flight
/// [`ensure_tmux_delivery_accessible`] check (`send_direct`, `ask_peer`,
/// `instruct_agent_chat`, `broadcast`) to skip re-forking `tmux list-sessions`.
async fn deliver_to_instance_checked(
    profile: &str,
    target: &Instance,
    text: &str,
    revive: bool,
    already_probed: bool,
) -> Result<()> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim().is_empty() {
        bail!("Message cannot be empty");
    }

    if target.is_structured() {
        return deliver_to_acp(target, &normalized).await;
    }

    let profile_owned = profile.to_string();
    let mut inst = target.clone();
    if inst.source_profile.is_empty() {
        inst.source_profile = profile_owned.clone();
    }
    let payload = normalized;

    tokio::task::spawn_blocking(move || -> Result<()> {
        // Verify tmux socket reachability BEFORE acquiring locks or calling
        // `ensure_pane_ready` (unless the caller already ran pre-flight): if a
        // sandbox blocks tmux with `Operation not permitted`, we must never
        // mistake a live peer for stopped or mutate `sessions.json` to `Error`.
        if !already_probed {
            ensure_tmux_delivery_accessible(&inst.title)?;
        }

        let profile_dir = chat_profile_dir(&profile_owned)?;
        let lock_name = format!(
            "{}{}.lock",
            CHAT_DELIVER_LOCK_PREFIX,
            sanitize_waiter_token(&inst.id)
        );
        let _deliver_lock = acquire_chat_flock(&profile_dir, &lock_name)?;

        let mut verified_exists = false;
        let mut freshly_started = false;
        if revive {
            match inst.ensure_pane_ready() {
                Ok(EnsureReadyOutcome::AlreadyAlive) => {
                    verified_exists = true;
                }
                Ok(EnsureReadyOutcome::Respawned | EnsureReadyOutcome::Started) => {
                    verified_exists = true;
                    freshly_started = true;
                }
                Ok(EnsureReadyOutcome::ResumeFailed { sid }) => {
                    bail!("Resume failed for sid {sid}; preserved for explicit retry");
                }
                Err(EnsureReadyError::Transient(status)) => {
                    bail!(
                        "Session '{}' is mid-lifecycle ({status:?}); try again shortly",
                        inst.title
                    );
                }
                Err(EnsureReadyError::StructuredView) => {
                    bail!("Session '{}' is an ACP structured session", inst.title);
                }
                Err(EnsureReadyError::Tmux(e)) => return Err(e),
            }
        }

        let tmux_session = crate::tmux::Session::new(&inst.id, &inst.title)?;
        if !verified_exists && !tmux_session.exists() {
            bail!(
                "Session '{}' is not running. Start it with: gato session start {}",
                inst.title,
                inst.title
            );
        }

        // Only wait for the agent's TUI boot prompt when we just started or
        // respawned the pane. Running `wait_until_ready` on an already-alive
        // pane stalls 200ms–5,000ms (~25 `capture-pane` forks) whenever the
        // peer is busy/streaming or lacks a `ready_marker`.
        if freshly_started {
            tmux_session.wait_until_ready(
                Duration::from_secs(5),
                crate::agents::ready_marker(&inst.tool),
            );
        }

        // Enforce a settle floor on the enter delay for multiline / bracketed
        // paste payloads so every agent TUI (Claude, Codex, Antigravity,
        // Gemini, OpenCode) finishes ingesting the paste before Enter lands.
        let base_delay = crate::agents::send_keys_enter_delay(&inst.tool);
        let delay = if payload.contains('\n') || payload.len() >= 16 {
            base_delay.max(MIN_PASTE_ENTER_DELAY_MS)
        } else {
            base_delay
        };
        tmux_session.send_keys_with_delay(&payload, delay)?;

        // Release delivery flock before updating Storage (lock ordering).
        drop(_deliver_lock);

        let id_for_save = inst.id.clone();
        if let Ok(storage) = Storage::open_unwatched(&profile_owned) {
            if let Err(err) = storage.update(|instances, _groups| {
                if let Some(stored) = instances.iter_mut().find(|i| i.id == id_for_save) {
                    stored.touch_last_accessed();
                    stored.status = Status::Running;
                }
                Ok(())
            }) {
                tracing::warn!(
                    target: "session.chat",
                    session_id = %inst.id,
                    ?err,
                    "deliver_to_instance: failed to persist status remap after delivery"
                );
            }
        }

        Ok(())
    })
    .await
    .context("chat delivery task panicked")?
}

#[cfg(feature = "serve")]
async fn deliver_to_acp(target: &Instance, text: &str) -> Result<()> {
    let endpoint = crate::acp::client::require_daemon().await.map_err(|e| {
        anyhow!(
            "Session '{}' is a structured (ACP) session and requires a running `gato serve` daemon: {e}",
            target.title
        )
    })?;
    let client =
        crate::acp::client::HttpClient::new(endpoint).context("failed to build ACP HTTP client")?;
    client
        .prompt(&target.id, text)
        .await
        .map_err(|e| anyhow!("ACP prompt delivery to '{}' failed: {e}", target.title))?;
    Ok(())
}

#[cfg(not(feature = "serve"))]
async fn deliver_to_acp(target: &Instance, _text: &str) -> Result<()> {
    bail!(
        "Session '{}' is a structured (ACP) session, which requires a build with `--features serve`",
        target.title
    )
}

// ============================================================================
// High-Level Chat Operations (Used by CLI, Server API, and TUI)
// ============================================================================

/// Check whether `msg` counts as an incoming message for `receiver_id`
/// (optionally belonging to `receiver_group`).
pub fn is_incoming_for(msg: &ChatMessage, receiver_id: &str, receiver_group: Option<&str>) -> bool {
    if msg.from_id == receiver_id {
        return false;
    }
    match msg.to_id.as_deref() {
        Some(to) => to == receiver_id,
        None => match msg.to_group.as_deref() {
            Some(group) if !group.is_empty() => {
                receiver_group.is_some_and(|rg| rg.eq_ignore_ascii_case(group))
            }
            _ => true,
        },
    }
}

/// Open profile storage and load sessions, attaching a clear sandbox hint on
/// OS/sandbox permission errors.
pub(crate) fn load_profile_instances(profile: &str) -> Result<Vec<Instance>> {
    let dir = get_profile_dir_path(profile)?;
    let storage =
        Storage::open_unwatched(profile).map_err(|e| annotate_storage_permission_error(e, &dir))?;
    let (instances, _) = storage
        .load_with_groups()
        .map_err(|e| annotate_storage_permission_error(e, &dir.join("sessions.json")))?;
    Ok(instances)
}

/// List sibling sessions in `profile` along with live status and unread chat
/// counts.
///
/// Returns `(resolved_profile, current_actor, peers)`. By default excludes
/// trashed and archived sessions unless `include_inactive` is true (trashed
/// sessions are always omitted from peer discovery).
pub fn list_peers(
    profile: &str,
    include_inactive: bool,
) -> Result<(String, ChatActor, Vec<PeerSummary>)> {
    list_peers_with_actor_override(profile, include_inactive, None)
}

/// Compute per-peer unread counts in a single reverse pass over `messages`
/// (`O(peers + msgs)`), stopping as soon as `msg.seq <= min_cursor`.
///
/// Exact match with `is_incoming_for(m, peer_id, peer_group)` for direct
/// messages, global `@all` broadcasts, and case-insensitive `@group:<name>`
/// broadcasts (excluding messages sent by the peer itself).
fn compute_unread_counts(
    peers: &[(&str, Option<&str>, u64)],
    messages: &[ChatMessage],
) -> Vec<usize> {
    if peers.is_empty() || messages.is_empty() {
        return vec![0; peers.len()];
    }

    let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(peers.len());
    let mut peer_groups_lower: Vec<Option<String>> = Vec::with_capacity(peers.len());
    let mut min_cursor = u64::MAX;

    for (idx, &(id, group, cursor)) in peers.iter().enumerate() {
        id_to_idx.insert(id, idx);
        peer_groups_lower.push(group.filter(|g| !g.is_empty()).map(str::to_ascii_lowercase));
        min_cursor = min_cursor.min(cursor);
    }

    let mut unreads = vec![0usize; peers.len()];
    let mut global_bc_seqs: Vec<u64> = Vec::new();
    let mut self_global_bc = vec![0usize; peers.len()];
    let mut group_bc_seqs: HashMap<String, Vec<u64>> = HashMap::new();
    let mut self_group_bc = vec![0usize; peers.len()];

    for m in messages.iter().rev() {
        if m.seq <= min_cursor {
            break;
        }
        match m.to_id.as_deref() {
            Some(to) => {
                if m.from_id != to {
                    if let Some(&idx) = id_to_idx.get(to) {
                        if m.seq > peers[idx].2 {
                            unreads[idx] += 1;
                        }
                    }
                }
            }
            None => match m.to_group.as_deref().filter(|g| !g.is_empty()) {
                Some(group) => {
                    let g_lower = group.to_ascii_lowercase();
                    if let Some(&sender_idx) = id_to_idx.get(m.from_id.as_str()) {
                        if m.seq > peers[sender_idx].2
                            && peer_groups_lower[sender_idx].as_deref() == Some(g_lower.as_str())
                        {
                            self_group_bc[sender_idx] += 1;
                        }
                    }
                    group_bc_seqs.entry(g_lower).or_default().push(m.seq);
                }
                None => {
                    if let Some(&sender_idx) = id_to_idx.get(m.from_id.as_str()) {
                        if m.seq > peers[sender_idx].2 {
                            self_global_bc[sender_idx] += 1;
                        }
                    }
                    global_bc_seqs.push(m.seq);
                }
            },
        }
    }

    global_bc_seqs.reverse();
    if global_bc_seqs.windows(2).any(|w| w[0] > w[1]) {
        global_bc_seqs.sort_unstable();
    }
    for seqs in group_bc_seqs.values_mut() {
        seqs.reverse();
        if seqs.windows(2).any(|w| w[0] > w[1]) {
            seqs.sort_unstable();
        }
    }

    for (idx, &(_, _, cursor)) in peers.iter().enumerate() {
        if !global_bc_seqs.is_empty() {
            let after = global_bc_seqs.len() - global_bc_seqs.partition_point(|&s| s <= cursor);
            unreads[idx] += after.saturating_sub(self_global_bc[idx]);
        }
        if let Some(ref g_lower) = peer_groups_lower[idx] {
            if let Some(seqs) = group_bc_seqs.get(g_lower) {
                let after = seqs.len() - seqs.partition_point(|&s| s <= cursor);
                unreads[idx] += after.saturating_sub(self_group_bc[idx]);
            }
        }
    }

    unreads
}

#[derive(Clone, Copy)]
struct BadgeTargetRef<'a> {
    id: &'a str,
    group_path: &'a str,
    is_live: bool,
}

struct TrackedBadgeSession<'a> {
    id: &'a str,
    group_lower: Option<String>,
    cursor: u64,
    is_live: bool,
}

struct BadgeAccumulator<'a> {
    tracked: Vec<TrackedBadgeSession<'a>>,
    id_to_idx: HashMap<&'a str, usize>,
    min_cursor: u64,
    min_live_cursor: u64,
    track_recent: bool,
    cutoff: DateTime<Utc>,
    unreads: Vec<usize>,
    recently_active: Vec<bool>,
    latest_seq: Vec<u64>,
    global_bc_seqs: Vec<u64>,
    global_bc_latest_seq: u64,
    global_bc_recent: bool,
    self_global_bc: Vec<usize>,
    group_bc_seqs: HashMap<String, Vec<u64>>,
    group_bc_activity: HashMap<String, (u64, bool)>,
    self_group_bc: Vec<usize>,
}

impl<'a> BadgeAccumulator<'a> {
    fn new(
        targets: &[BadgeTargetRef<'a>],
        cursors: &HashMap<String, u64>,
        now: DateTime<Utc>,
        recent_window_secs: i64,
    ) -> Option<Self> {
        let mut tracked: Vec<TrackedBadgeSession<'a>> = Vec::with_capacity(targets.len());
        let mut id_to_idx: HashMap<&'a str, usize> = HashMap::with_capacity(targets.len());
        let mut min_cursor = u64::MAX;
        let mut min_live_cursor = u64::MAX;

        for target in targets {
            if id_to_idx.contains_key(target.id) {
                continue;
            }
            let cursor = cursors.get(target.id).copied().unwrap_or(0);
            let group_lower =
                (!target.group_path.is_empty()).then(|| target.group_path.to_ascii_lowercase());
            let idx = tracked.len();
            id_to_idx.insert(target.id, idx);
            min_cursor = min_cursor.min(cursor);
            if target.is_live {
                min_live_cursor = min_live_cursor.min(cursor);
            }
            tracked.push(TrackedBadgeSession {
                id: target.id,
                group_lower,
                cursor,
                is_live: target.is_live,
            });
        }

        if tracked.is_empty() {
            return None;
        }

        let n = tracked.len();
        Some(Self {
            tracked,
            id_to_idx,
            min_cursor,
            min_live_cursor,
            track_recent: recent_window_secs > 0,
            cutoff: now - chrono::Duration::seconds(recent_window_secs.max(0)),
            unreads: vec![0usize; n],
            recently_active: vec![false; n],
            latest_seq: vec![0u64; n],
            global_bc_seqs: Vec::new(),
            global_bc_latest_seq: 0,
            global_bc_recent: false,
            self_global_bc: vec![0usize; n],
            group_bc_seqs: HashMap::new(),
            group_bc_activity: HashMap::new(),
            self_group_bc: vec![0usize; n],
        })
    }

    /// Process one message in reverse chronological (`seq` descending) order.
    /// Returns `false` when both `seq <= min_cursor` and `!is_recent`, allowing
    /// callers to stop scanning `chat.jsonl` immediately.
    fn visit(
        &mut self,
        seq: u64,
        ts: DateTime<Utc>,
        from_id: &str,
        to_id: Option<&str>,
        to_group: Option<&str>,
    ) -> bool {
        let is_recent = self.track_recent && ts >= self.cutoff;
        if seq <= self.min_cursor && !is_recent {
            return false;
        }

        // Sender activity tracking (for both direct messages and broadcasts).
        if let Some(&sender_idx) = self.id_to_idx.get(from_id) {
            if seq > self.latest_seq[sender_idx] {
                self.latest_seq[sender_idx] = seq;
            }
            if is_recent {
                self.recently_active[sender_idx] = true;
            }
        }

        match to_id {
            Some(to) => {
                if let Some(&idx) = self.id_to_idx.get(to) {
                    if seq > self.latest_seq[idx] {
                        self.latest_seq[idx] = seq;
                    }
                    if is_recent {
                        self.recently_active[idx] = true;
                    }
                    if from_id != to && seq > self.tracked[idx].cursor {
                        self.unreads[idx] += 1;
                    }
                }
            }
            None => match to_group.filter(|g| !g.is_empty()) {
                Some(group) => {
                    if seq > self.min_live_cursor || is_recent {
                        let g_lower = group.to_ascii_lowercase();
                        if seq > self.min_live_cursor {
                            if let Some(&sender_idx) = self.id_to_idx.get(from_id) {
                                if self.tracked[sender_idx].is_live
                                    && seq > self.tracked[sender_idx].cursor
                                    && self.tracked[sender_idx].group_lower.as_deref()
                                        == Some(g_lower.as_str())
                                {
                                    self.self_group_bc[sender_idx] += 1;
                                }
                            }
                            if let Some(seqs) = self.group_bc_seqs.get_mut(g_lower.as_str()) {
                                seqs.push(seq);
                            } else {
                                self.group_bc_seqs.insert(g_lower.clone(), vec![seq]);
                            }
                        }
                        if let Some(entry) = self.group_bc_activity.get_mut(g_lower.as_str()) {
                            if seq > entry.0 {
                                entry.0 = seq;
                            }
                            if is_recent {
                                entry.1 = true;
                            }
                        } else {
                            self.group_bc_activity.insert(g_lower, (seq, is_recent));
                        }
                    }
                }
                None => {
                    if seq > self.min_live_cursor {
                        if let Some(&sender_idx) = self.id_to_idx.get(from_id) {
                            if self.tracked[sender_idx].is_live
                                && seq > self.tracked[sender_idx].cursor
                            {
                                self.self_global_bc[sender_idx] += 1;
                            }
                        }
                        self.global_bc_seqs.push(seq);
                    }
                    if seq > self.global_bc_latest_seq {
                        self.global_bc_latest_seq = seq;
                    }
                    if is_recent {
                        self.global_bc_recent = true;
                    }
                }
            },
        }

        true
    }

    fn finish(mut self) -> HashMap<String, SessionChatBadge> {
        self.global_bc_seqs.reverse();
        if self.global_bc_seqs.windows(2).any(|w| w[0] > w[1]) {
            self.global_bc_seqs.sort_unstable();
        }
        for seqs in self.group_bc_seqs.values_mut() {
            seqs.reverse();
            if seqs.windows(2).any(|w| w[0] > w[1]) {
                seqs.sort_unstable();
            }
        }

        let mut badges = HashMap::new();
        for (idx, session) in self.tracked.iter().enumerate() {
            if session.is_live {
                if !self.global_bc_seqs.is_empty() {
                    let after = self.global_bc_seqs.len()
                        - self
                            .global_bc_seqs
                            .partition_point(|&s| s <= session.cursor);
                    self.unreads[idx] += after.saturating_sub(self.self_global_bc[idx]);
                }
                if self.global_bc_latest_seq > self.latest_seq[idx] {
                    self.latest_seq[idx] = self.global_bc_latest_seq;
                }
                if self.global_bc_recent {
                    self.recently_active[idx] = true;
                }

                if let Some(ref g_lower) = session.group_lower {
                    if let Some(seqs) = self.group_bc_seqs.get(g_lower) {
                        let after = seqs.len() - seqs.partition_point(|&s| s <= session.cursor);
                        self.unreads[idx] += after.saturating_sub(self.self_group_bc[idx]);
                    }
                    if let Some(&(g_latest, g_recent)) = self.group_bc_activity.get(g_lower) {
                        if g_latest > self.latest_seq[idx] {
                            self.latest_seq[idx] = g_latest;
                        }
                        if g_recent {
                            self.recently_active[idx] = true;
                        }
                    }
                }
            }

            if self.unreads[idx] > 0 || self.recently_active[idx] {
                badges.insert(
                    session.id.to_string(),
                    SessionChatBadge {
                        unread: self.unreads[idx],
                        recently_active: self.recently_active[idx],
                        latest_seq: self.latest_seq[idx],
                    },
                );
            }
        }

        badges
    }
}

#[inline]
fn trim_ascii_bytes(mut slice: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = slice.split_first() {
        if first.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = slice.split_last() {
        if last.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    slice
}

fn read_chunk_at(
    file: &mut File,
    offset: u64,
    buf: &mut Vec<u8>,
    len: usize,
) -> std::io::Result<usize> {
    file.seek(SeekFrom::Start(offset))?;
    buf.resize(len, 0);
    let mut filled = 0usize;
    while filled < len {
        match file.read(&mut buf[filled..len]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    buf.truncate(filled);
    Ok(filled)
}

/// Compute compact per-session chat activity badges (`unread`,
/// `recently_active`, and `latest_seq`) for lightweight [`ChatBadgeTarget`]s
/// in `profile` without cloning full [`Instance`] structs.
///
/// Fast-path: returns an empty map immediately without opening or parsing any
/// JSON when `targets` is empty or `chat.jsonl` does not exist or is empty.
///
/// Otherwise reads `chat_cursors.json` first and streams `chat.jsonl` backwards
/// in chunks from `SeekFrom::End`, deserializing only `{seq, ts, from_id, to_id,
/// to_group}` (skipping `body` and unused fields) and stopping immediately once
/// BOTH `msg.seq <= min_cursor` AND `msg.ts < cutoff`.
pub fn compute_session_chat_badges_for_targets(
    profile: &str,
    targets: &[ChatBadgeTarget],
    recent_window_secs: i64,
) -> Result<HashMap<String, SessionChatBadge>> {
    if targets.is_empty() {
        return Ok(HashMap::new());
    }
    let dir = get_profile_dir_path(profile)?;
    let refs: Vec<BadgeTargetRef<'_>> = targets
        .iter()
        .map(|t| BadgeTargetRef {
            id: t.id.as_str(),
            group_path: t.group_path.as_str(),
            is_live: t.is_live,
        })
        .collect();
    compute_session_chat_badges_for_refs_in_dir(
        &dir,
        &refs,
        Utc::now(),
        recent_window_secs,
        BADGE_SCAN_CHUNK_BYTES,
    )
}

/// Compute compact per-session chat activity badges (`unread`,
/// `recently_active`, and `latest_seq`) for `instances` in `profile`.
///
/// Delegates to the same backwards chunked zero-copy scanner as
/// [`compute_session_chat_badges_for_targets`].
pub fn compute_session_chat_badges(
    profile: &str,
    instances: &[Instance],
    recent_window_secs: i64,
) -> Result<HashMap<String, SessionChatBadge>> {
    if instances.is_empty() {
        return Ok(HashMap::new());
    }
    let dir = get_profile_dir_path(profile)?;
    compute_session_chat_badges_in_dir(&dir, instances, Utc::now(), recent_window_secs)
}

fn instance_badge_target_refs(instances: &[Instance]) -> Vec<BadgeTargetRef<'_>> {
    instances
        .iter()
        .filter_map(|inst| {
            let bucket = inst.effective_bucket();
            if bucket == SessionBucket::Trashed {
                return None;
            }
            Some(BadgeTargetRef {
                id: inst.id.as_str(),
                group_path: inst.group_path.as_str(),
                is_live: bucket == SessionBucket::Active,
            })
        })
        .collect()
}

fn compute_session_chat_badges_in_dir(
    dir: &Path,
    instances: &[Instance],
    now: DateTime<Utc>,
    recent_window_secs: i64,
) -> Result<HashMap<String, SessionChatBadge>> {
    if instances.is_empty() {
        return Ok(HashMap::new());
    }
    let refs = instance_badge_target_refs(instances);
    compute_session_chat_badges_for_refs_in_dir(
        dir,
        &refs,
        now,
        recent_window_secs,
        BADGE_SCAN_CHUNK_BYTES,
    )
}

fn compute_session_chat_badges_for_refs_in_dir(
    dir: &Path,
    targets: &[BadgeTargetRef<'_>],
    now: DateTime<Utc>,
    recent_window_secs: i64,
    chunk_size: usize,
) -> Result<HashMap<String, SessionChatBadge>> {
    if targets.is_empty() {
        return Ok(HashMap::new());
    }
    let log_path = chat_log_path_in(dir);
    let mut file = match File::open(&log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => {
            return Err(annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", log_path.display())),
                &log_path,
            ))
        }
    };
    let file_len = file
        .metadata()
        .map_err(|e| {
            annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", log_path.display())),
                &log_path,
            )
        })?
        .len();
    if file_len == 0 {
        return Ok(HashMap::new());
    }

    // Read small `chat_cursors.json` first so `min_cursor` / `min_live_cursor`
    // are known before reading any bytes from `chat.jsonl`.
    let cursors = read_cursors_from_dir(dir)?;
    let Some(mut acc) = BadgeAccumulator::new(targets, &cursors, now, recent_window_secs) else {
        return Ok(HashMap::new());
    };

    let chunk_size = chunk_size.max(1);
    let mut offset = file_len;
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk_buf: Vec<u8> = Vec::new();

    while offset > 0 {
        let read_len = usize::try_from(offset.min(chunk_size as u64)).unwrap_or(chunk_size);
        offset -= read_len as u64;
        read_chunk_at(&mut file, offset, &mut chunk_buf, read_len).map_err(|e| {
            annotate_storage_permission_error(
                anyhow::Error::new(e).context(format!("reading {}", log_path.display())),
                &log_path,
            )
        })?;
        if !carry.is_empty() {
            chunk_buf.extend_from_slice(&carry);
            carry.clear();
        }
        if chunk_buf.is_empty() {
            continue;
        }

        let (complete_start, carry_end) = if offset == 0 {
            (0usize, 0usize)
        } else {
            match chunk_buf.iter().position(|&b| b == b'\n') {
                Some(first_nl) => (first_nl + 1, first_nl),
                None => {
                    // Entire chunk belongs to a line longer than `chunk_size`;
                    // keep it in `carry` and read the preceding chunk.
                    std::mem::swap(&mut carry, &mut chunk_buf);
                    chunk_buf.clear();
                    continue;
                }
            }
        };

        let mut end = chunk_buf.len();
        let mut stopped = false;
        while end > complete_start {
            while end > complete_start && matches!(chunk_buf[end - 1], b'\n' | b'\r') {
                end -= 1;
            }
            if end <= complete_start {
                break;
            }
            let line_start = match chunk_buf[complete_start..end]
                .iter()
                .rposition(|&b| b == b'\n')
            {
                Some(rel) => complete_start + rel + 1,
                None => complete_start,
            };
            let line = trim_ascii_bytes(&chunk_buf[line_start..end]);
            end = line_start;
            if line.is_empty() {
                continue;
            }
            match serde_json::from_slice::<BadgeLine<'_>>(line) {
                Ok(msg) => {
                    if !acc.visit(
                        msg.seq,
                        msg.ts,
                        msg.from_id.as_ref(),
                        msg.to_id.as_deref(),
                        msg.to_group.as_deref(),
                    ) {
                        stopped = true;
                        break;
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        target: "session.chat",
                        error = %err,
                        "skipping malformed line in chat.jsonl"
                    );
                }
            }
        }

        if stopped {
            break;
        }
        if offset > 0 && carry_end > 0 {
            chunk_buf.truncate(carry_end);
            std::mem::swap(&mut carry, &mut chunk_buf);
            chunk_buf.clear();
        }
    }

    Ok(acc.finish())
}

#[cfg(test)]
fn compute_session_chat_badges_from_data(
    instances: &[Instance],
    messages: &[ChatMessage],
    cursors: &HashMap<String, u64>,
    now: DateTime<Utc>,
    recent_window_secs: i64,
) -> HashMap<String, SessionChatBadge> {
    if instances.is_empty() || messages.is_empty() {
        return HashMap::new();
    }
    let refs = instance_badge_target_refs(instances);
    let Some(mut acc) = BadgeAccumulator::new(&refs, cursors, now, recent_window_secs) else {
        return HashMap::new();
    };
    for m in messages.iter().rev() {
        if !acc.visit(
            m.seq,
            m.ts,
            m.from_id.as_str(),
            m.to_id.as_deref(),
            m.to_group.as_deref(),
        ) {
            break;
        }
    }
    acc.finish()
}

/// Like [`list_peers`], optionally overriding the caller's identity via
/// `explicit_from` (used by `gato chat peers --from <session>`).
pub fn list_peers_with_actor_override(
    profile: &str,
    include_inactive: bool,
    explicit_from: Option<&str>,
) -> Result<(String, ChatActor, Vec<PeerSummary>)> {
    let (resolved, actor, peers, _messages) =
        list_peers_and_messages_inner(profile, include_inactive, explicit_from)?;
    Ok((resolved, actor, peers))
}

/// Load both live peer summaries and filtered chat messages in a single
/// `chat.jsonl` read (used by TUI `AgentChatDialog` open/refresh).
pub fn load_chat_view(
    profile: &str,
    include_inactive: bool,
    query: &MessageQuery,
) -> Result<(String, ChatActor, Vec<PeerSummary>, Vec<ChatMessage>)> {
    let (resolved, actor, peers, messages) =
        list_peers_and_messages_inner(profile, include_inactive, None)?;
    let filtered = filter_messages(messages, query);
    Ok((resolved, actor, peers, filtered))
}

fn list_peers_and_messages_inner(
    profile: &str,
    include_inactive: bool,
    explicit_from: Option<&str>,
) -> Result<(String, ChatActor, Vec<PeerSummary>, Vec<ChatMessage>)> {
    let resolved = resolve_chat_profile(Some(profile).filter(|s| !s.is_empty()))?;
    let mut instances = load_profile_instances(&resolved)?;
    for inst in &mut instances {
        inst.source_profile = resolved.clone();
    }

    let (actor, _) = resolve_actor(&instances, explicit_from)?;

    // Determine visible instances BEFORE refreshing live tmux status so
    // hidden archived sessions never pay for `update_status()` / `capture-pane`.
    let visible_indices: Vec<usize> = instances
        .iter()
        .enumerate()
        .filter_map(|(idx, inst)| {
            let bucket = inst.effective_bucket();
            if bucket == SessionBucket::Trashed {
                return None;
            }
            if !include_inactive && bucket == SessionBucket::Archived {
                return None;
            }
            Some(idx)
        })
        .collect();

    // Refresh live status for visible tmux and ACP sessions so `gato chat peers`
    // is immediately accurate without waiting on a background poller.
    if visible_indices
        .iter()
        .any(|&idx| !instances[idx].is_structured())
    {
        super::profile_config::resolve_config_or_warn(&resolved);
        crate::tmux::refresh_session_cache();
        for &idx in &visible_indices {
            if !instances[idx].is_structured() {
                instances[idx].update_status();
            }
        }
    }

    #[cfg(feature = "serve")]
    let acp_states: HashMap<String, &'static str> = if visible_indices
        .iter()
        .any(|&idx| instances[idx].is_structured())
    {
        crate::process::worker_registry::list()
            .unwrap_or_default()
            .into_iter()
            .map(|rec| {
                let live = crate::process::worker_registry::is_record_live(&rec);
                let label = crate::process::worker_registry::worker_state_label(&rec, live);
                (rec.session_id, label)
            })
            .collect()
    } else {
        HashMap::new()
    };

    let dir = get_profile_dir_path(&resolved)?;
    let messages = read_messages_from_dir(&dir)?;
    let cursors = read_cursors_from_dir(&dir)?;

    let peer_keys: Vec<(&str, Option<&str>, u64)> = visible_indices
        .iter()
        .map(|&idx| {
            let inst = &instances[idx];
            let cursor = cursors.get(&inst.id).copied().unwrap_or(0);
            let group_opt = (!inst.group_path.is_empty()).then_some(inst.group_path.as_str());
            (inst.id.as_str(), group_opt, cursor)
        })
        .collect();
    let unread_counts = compute_unread_counts(&peer_keys, &messages);

    let mut peers = Vec::with_capacity(visible_indices.len());
    for (&idx, unread) in visible_indices.iter().zip(unread_counts) {
        let inst = &instances[idx];
        let state = match inst.effective_bucket() {
            SessionBucket::Active => "live",
            SessionBucket::Archived => "archived",
            SessionBucket::Trashed => "trashed",
        };
        let status = {
            #[cfg(feature = "serve")]
            if inst.is_structured() {
                acp_states
                    .get(&inst.id)
                    .copied()
                    .unwrap_or("stopped")
                    .to_string()
            } else {
                format!("{:?}", inst.status).to_lowercase()
            }
            #[cfg(not(feature = "serve"))]
            {
                format!("{:?}", inst.status).to_lowercase()
            }
        };

        peers.push(PeerSummary {
            id: inst.id.clone(),
            title: inst.title.clone(),
            tool: inst.tool.clone(),
            status,
            state: state.to_string(),
            group: inst.group_path.clone(),
            path: inst.project_path.clone(),
            is_self: !actor.is_human && actor.id == inst.id,
            is_structured: inst.is_structured(),
            unread,
        });
    }

    peers.sort_by(|a, b| {
        peer_state_rank(&a.state)
            .cmp(&peer_state_rank(&b.state))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok((resolved, actor, peers, messages))
}

fn peer_state_rank(state: &str) -> u8 {
    match state {
        "live" => 0,
        "archived" => 1,
        _ => 2,
    }
}

/// Read persisted messages matching `query` in ascending `seq` order, along
/// with the log's current `latest_seq`, in at most one full-file read.
///
/// Fast-path: inspects the trailing 8 KiB via [`read_latest_seq_from_dir`]
/// first; when the log is empty or `query.since_seq >= Some(latest_seq)`,
/// immediately returns `(Vec::new(), latest_seq)` with zero full-file reads or
/// JSON parses.
pub fn list_messages_with_latest(
    profile: &str,
    query: &MessageQuery,
) -> Result<(Vec<ChatMessage>, u64)> {
    let dir = get_profile_dir_path(profile)?;
    list_messages_with_latest_in_dir(&dir, query)
}

fn list_messages_with_latest_in_dir(
    dir: &Path,
    query: &MessageQuery,
) -> Result<(Vec<ChatMessage>, u64)> {
    let tail_latest = read_latest_seq_from_dir(dir)?;
    if tail_latest == 0 || query.since_seq.is_some_and(|since| since >= tail_latest) {
        return Ok((Vec::new(), tail_latest));
    }
    let all = read_messages_from_dir(dir)?;
    let latest = all.last().map_or(tail_latest, |m| m.seq);
    Ok((filter_messages(all, query), latest))
}

/// Read persisted messages matching `query` in ascending `seq` order.
pub fn list_messages(profile: &str, query: &MessageQuery) -> Result<Vec<ChatMessage>> {
    list_messages_with_latest(profile, query).map(|(msgs, _)| msgs)
}

fn filter_messages(all: Vec<ChatMessage>, query: &MessageQuery) -> Vec<ChatMessage> {
    let mut filtered: Vec<ChatMessage> = all
        .into_iter()
        .filter(|m| {
            if let Some(since) = query.since_seq {
                if m.seq <= since {
                    return false;
                }
            }
            match (query.actor_id.as_deref(), query.peer_id.as_deref()) {
                (Some(actor), Some(peer)) => {
                    let a_to_p = m.from_id == actor && m.to_id.as_deref() == Some(peer);
                    let p_to_a = m.from_id == peer && m.to_id.as_deref() == Some(actor);
                    a_to_p || p_to_a
                }
                (None, Some(peer)) => {
                    m.from_id == peer
                        || m.to_id.as_deref() == Some(peer)
                        || (query.include_broadcasts && m.to_id.is_none())
                }
                (Some(actor), None) => {
                    m.from_id == actor || m.to_id.as_deref() == Some(actor) || m.to_id.is_none()
                }
                (None, None) => true,
            }
        })
        .collect();

    if let Some(limit) = query.limit {
        if filtered.len() > limit {
            let start = filtered.len() - limit;
            filtered.drain(..start);
        }
    }
    filtered
}

/// Fetch a single message by `seq`.
pub fn get_message(profile: &str, seq: u64) -> Result<Option<ChatMessage>> {
    let dir = get_profile_dir_path(profile)?;
    let all = read_messages_from_dir(&dir)?;
    Ok(all.into_iter().rev().find(|m| m.seq == seq))
}

/// Highest `seq` recorded in `chat.jsonl`, or `0` when empty.
///
/// Uses the O(1) tail scanner instead of reading and parsing the full log.
pub fn latest_seq(profile: &str) -> Result<u64> {
    let dir = get_profile_dir_path(profile)?;
    read_latest_seq_from_dir(&dir)
}

/// Read incoming messages for `receiver_id` (unread only unless `include_read`
/// is true). When `mark_read` is true, advances the receiver's cursor to the
/// highest returned `seq`.
pub fn read_inbox(
    profile: &str,
    receiver_id: &str,
    receiver_group: Option<&str>,
    include_read: bool,
    limit: Option<usize>,
    mark_read_flag: bool,
) -> Result<Vec<ChatMessage>> {
    let dir = get_profile_dir_path(profile)?;
    let all = read_messages_from_dir(&dir)?;
    let cursor = if include_read {
        0
    } else {
        read_cursors_from_dir(&dir)?
            .get(receiver_id)
            .copied()
            .unwrap_or(0)
    };

    let mut incoming: Vec<ChatMessage> = all
        .into_iter()
        .filter(|m| m.seq > cursor && is_incoming_for(m, receiver_id, receiver_group))
        .collect();

    if let Some(limit) = limit {
        if incoming.len() > limit {
            let start = incoming.len() - limit;
            incoming.drain(..start);
        }
    }

    if mark_read_flag {
        if let Some(last) = incoming.last() {
            let writable_dir = chat_profile_dir(profile)?;
            mark_read_in_dir(&writable_dir, receiver_id, last.seq)?;
        }
    }

    Ok(incoming)
}

/// Advance `session_id`'s read cursor to at least `up_to_seq`.
pub fn mark_read(profile: &str, session_id: &str, up_to_seq: u64) -> Result<()> {
    let dir = chat_profile_dir(profile)?;
    mark_read_in_dir(&dir, session_id, up_to_seq)
}

/// Offload an O(1) delivery-status patch to a blocking worker thread so async
/// callers never block a Tokio worker on `flock` or disk I/O.
async fn spawn_mark_message_delivered(dir: PathBuf, seq: u64) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = mark_message_delivered_in_dir(&dir, seq);
    })
    .await;
}

/// Send a direct attributed message (or ask/reply) from `actor` to `target`.
///
/// Always appends to `chat.jsonl` first so the message is durably stored and
/// carries its final `#seq` before live delivery. Runs a pre-flight tmux
/// permission check when live tmux delivery will be required so a sandboxed
/// caller never leaves phantom undelivered rows or mutates a peer's status.
pub async fn send_direct(
    profile: &str,
    actor: &ChatActor,
    target: &Instance,
    body: &str,
    kind: ChatKind,
    reply_to: Option<u64>,
    mode: DeliveryMode,
) -> Result<SendChatResult> {
    let body = validate_and_normalize_body(body)?;
    let profile_owned = profile.to_string();
    let actor_owned = actor.clone();
    let target_id = target.id.clone();
    let target_title = target.title.clone();
    let target_structured = target.is_structured();

    let (dir, mut msg, woke_waiter, needs_live_delivery) =
        tokio::task::spawn_blocking(move || -> Result<(PathBuf, ChatMessage, bool, bool)> {
            let dir = chat_profile_dir(&profile_owned)?;
            let woke_waiter = match mode {
                DeliveryMode::DeliverUnlessWaiter { .. } => {
                    let waiter_on_msg =
                        reply_to.is_some_and(|parent| has_active_waiter_for_message(&dir, parent));
                    let waiter_on_receiver = has_active_waiter_for_receiver(&dir, &target_id);
                    waiter_on_msg || waiter_on_receiver
                }
                DeliveryMode::Deliver { .. } | DeliveryMode::InboxOnly => false,
            };
            let needs_live_delivery = match mode {
                DeliveryMode::InboxOnly => false,
                DeliveryMode::Deliver { .. } => true,
                DeliveryMode::DeliverUnlessWaiter { .. } => !woke_waiter,
            };
            if needs_live_delivery && !target_structured {
                ensure_tmux_delivery_accessible(&target_title)?;
            }

            // When an active waiter is already present under DeliverUnlessWaiter,
            // append directly with `delivered: true` to avoid a follow-up patch.
            let msg = append_message_in_dir(
                &dir,
                &actor_owned.id,
                &actor_owned.title,
                &actor_owned.tool,
                Some(target_id),
                None,
                target_title,
                reply_to,
                kind,
                body,
                woke_waiter,
            )?;
            Ok((dir, msg, woke_waiter, needs_live_delivery))
        })
        .await
        .context("chat send prep task panicked")??;

    let delivery = if woke_waiter {
        DeliveryOutcome {
            delivered: true,
            woke_waiter: true,
            note: Some(format!("woke waiting peer '{}'", target.title)),
        }
    } else if !needs_live_delivery {
        DeliveryOutcome {
            delivered: false,
            woke_waiter: false,
            note: Some("stored in inbox only".to_string()),
        }
    } else {
        let revive = match mode {
            DeliveryMode::Deliver { revive } | DeliveryMode::DeliverUnlessWaiter { revive } => {
                revive
            }
            DeliveryMode::InboxOnly => false,
        };
        let envelope = format_delivery_envelope(&msg);
        deliver_to_instance_checked(profile, target, &envelope, revive, true).await?;
        msg.delivered = true;
        spawn_mark_message_delivered(dir, msg.seq).await;
        DeliveryOutcome {
            delivered: true,
            woke_waiter: false,
            note: None,
        }
    };

    Ok(SendChatResult {
        message: msg,
        delivery,
    })
}

/// Instruct `source` to talk directly to `target` via `gato chat` for `goal`.
///
/// Works for every agent tool (tmux and ACP) with zero memory-load requirement.
/// Persists a summary record in `chat.jsonl` addressed to `source`, delivers
/// [`format_chat_task_prompt`] to `source`, and marks the stored record
/// delivered once delivery succeeds.
pub async fn instruct_agent_chat(
    profile: &str,
    actor: &ChatActor,
    source: &Instance,
    target: &Instance,
    goal: &str,
    revive: bool,
) -> Result<SendChatResult> {
    if source.id == target.id {
        bail!(
            "Cannot ask '{}' to chat with itself; choose a different target session",
            source.title
        );
    }
    if source.is_trashed() {
        bail!(
            "Session '{}' ({}) is in the trash; restore it before chatting",
            source.title,
            short_id(&source.id)
        );
    }
    if target.is_trashed() {
        bail!(
            "Session '{}' ({}) is in the trash; restore it before chatting",
            target.title,
            short_id(&target.id)
        );
    }

    let normalized_goal = validate_and_normalize_body(goal)?;
    let prompt = format_chat_task_prompt(target, &normalized_goal);
    let stored_body = format!("[chat with {}] {}", target.title, normalized_goal);

    let profile_owned = profile.to_string();
    let actor_owned = actor.clone();
    let source_id = source.id.clone();
    let source_title = source.title.clone();
    let source_structured = source.is_structured();

    let (dir, mut msg) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, ChatMessage)> {
        let dir = chat_profile_dir(&profile_owned)?;
        if !source_structured {
            ensure_tmux_delivery_accessible(&source_title)?;
        }
        let msg = append_message_in_dir(
            &dir,
            &actor_owned.id,
            &actor_owned.title,
            &actor_owned.tool,
            Some(source_id),
            None,
            source_title,
            None,
            ChatKind::Message,
            stored_body,
            false,
        )?;
        Ok((dir, msg))
    })
    .await
    .context("chat instruct prep task panicked")??;

    deliver_to_instance_checked(profile, source, &prompt, revive, true).await?;
    msg.delivered = true;
    spawn_mark_message_delivered(dir, msg.seq).await;

    Ok(SendChatResult {
        message: msg,
        delivery: DeliveryOutcome {
            delivered: true,
            woke_waiter: false,
            note: None,
        },
    })
}

/// Ask `target` a question and optionally block until a reply arrives.
///
/// Registers the waiter marker BEFORE delivering the prompt so an immediate
/// reply can never race past waiter detection.
pub async fn ask_peer(
    profile: &str,
    actor: &ChatActor,
    target: &Instance,
    question: &str,
    timeout: Duration,
    revive: bool,
    wait: bool,
) -> Result<(SendChatResult, Option<ChatMessage>)> {
    let body = validate_and_normalize_body(question)?;
    let profile_owned = profile.to_string();
    let actor_owned = actor.clone();
    let target_id = target.id.clone();
    let target_title = target.title.clone();
    let target_structured = target.is_structured();

    let (dir, mut msg, _waiter_guard) = tokio::task::spawn_blocking(
        move || -> Result<(PathBuf, ChatMessage, Option<WaiterGuard>)> {
            let dir = chat_profile_dir(&profile_owned)?;
            if !target_structured {
                ensure_tmux_delivery_accessible(&target_title)?;
            }

            let msg = append_message_in_dir(
                &dir,
                &actor_owned.id,
                &actor_owned.title,
                &actor_owned.tool,
                Some(target_id),
                None,
                target_title,
                None,
                ChatKind::Ask,
                body,
                false,
            )?;

            // Arm the waiter BEFORE injecting the prompt so if the peer responds fast
            // it already sees an active waiter and avoids injecting a duplicate reply
            // into our pane.
            let guard = if wait {
                Some(WaiterGuard::register_for_message(&dir, msg.seq)?)
            } else {
                None
            };
            Ok((dir, msg, guard))
        },
    )
    .await
    .context("chat ask prep task panicked")??;

    let envelope = format_delivery_envelope(&msg);
    deliver_to_instance_checked(profile, target, &envelope, revive, true).await?;
    msg.delivered = true;
    spawn_mark_message_delivered(dir.clone(), msg.seq).await;

    let send_result = SendChatResult {
        message: msg.clone(),
        delivery: DeliveryOutcome {
            delivered: true,
            woke_waiter: false,
            note: None,
        },
    };

    if !wait {
        return Ok((send_result, None));
    }

    let filter = WaitFilter::ReplyTo {
        seq: msg.seq,
        peer_id: Some(target.id.clone()),
        receiver_id: actor.id.clone(),
    };
    let reply = wait_loop(&dir, &filter, msg.seq, timeout, true).await?;
    Ok((send_result, reply))
}

/// Reply to a specific `#seq`, a named peer, or the latest incoming message
/// addressed to `actor`.
///
/// Handles both peer-session recipients (tmux/ACP) and human-originated
/// messages (`from_id == "human"`): replying to a human message records the
/// reply cleanly and wakes any human `gato chat ask`/`wait` without trying to
/// send tmux keystrokes to a non-existent session.
pub async fn reply_to(
    profile: &str,
    actor: &ChatActor,
    target: ReplyTarget,
    body: &str,
    mode: DeliveryMode,
) -> Result<SendChatResult> {
    let body = validate_and_normalize_body(body)?;
    let profile_owned = profile.to_string();
    let actor_owned = actor.clone();

    enum ReplyPrep {
        HumanDone(SendChatResult),
        PeerTarget {
            target_inst: Box<Instance>,
            parent_seq: Option<u64>,
            body: String,
        },
    }

    let prep = tokio::task::spawn_blocking(move || -> Result<ReplyPrep> {
        let instances = load_profile_instances(&profile_owned)?;
        let dir = chat_profile_dir(&profile_owned)?;
        let all = read_messages_from_dir(&dir)?;

        let actor_group = instances
            .iter()
            .find(|i| i.id == actor_owned.id)
            .and_then(|i| (!i.group_path.is_empty()).then_some(i.group_path.as_str()));

        let (parent_seq, recipient_id, recipient_title) = match target {
            ReplyTarget::Message(seq) => {
                let parent = all
                    .iter()
                    .rev()
                    .find(|m| m.seq == seq)
                    .ok_or_else(|| anyhow!("Chat message #{seq} not found"))?;
                if parent.from_id == actor_owned.id {
                    // Replying to our own message? Route to its original recipient if direct.
                    if let Some(to_id) = parent.to_id.clone() {
                        (Some(seq), to_id, parent.to_title.clone())
                    } else {
                        bail!(
                            "Message #{seq} was sent by you as a broadcast; specify a peer to reply to"
                        );
                    }
                } else {
                    (Some(seq), parent.from_id.clone(), parent.from_title.clone())
                }
            }
            ReplyTarget::Peer(peer_ident) => {
                if peer_ident.eq_ignore_ascii_case(HUMAN_SENDER_ID)
                    || peer_ident.eq_ignore_ascii_case(HUMAN_SENDER_TITLE)
                {
                    let latest_from_human = all
                        .iter()
                        .rev()
                        .find(|m| {
                            m.from_id == HUMAN_SENDER_ID
                                && is_incoming_for(m, &actor_owned.id, actor_group)
                        })
                        .map(|m| m.seq);
                    (
                        latest_from_human,
                        HUMAN_SENDER_ID.to_string(),
                        HUMAN_SENDER_TITLE.to_string(),
                    )
                } else {
                    let inst = resolve_peer(&peer_ident, &instances, Some(&actor_owned.id), false)?;
                    let latest_from_peer = all
                        .iter()
                        .rev()
                        .find(|m| {
                            m.from_id == inst.id
                                && is_incoming_for(m, &actor_owned.id, actor_group)
                        })
                        .map(|m| m.seq);
                    (latest_from_peer, inst.id.clone(), inst.title.clone())
                }
            }
            ReplyTarget::LatestIncoming => {
                let latest = all
                    .iter()
                    .rev()
                    .find(|m| is_incoming_for(m, &actor_owned.id, actor_group))
                    .ok_or_else(|| {
                        anyhow!(
                            "No incoming messages found to reply to; specify a peer or #message-id"
                        )
                    })?;
                (
                    Some(latest.seq),
                    latest.from_id.clone(),
                    latest.from_title.clone(),
                )
            }
        };

        // Advance our own read cursor past the parent message we're replying to.
        if let Some(parent) = parent_seq {
            let _ = mark_read_in_dir(&dir, &actor_owned.id, parent);
        }

        // Special case: replying to a human (`from_id == "human"`). There is no
        // target tmux/ACP session to inject into; append to `chat.jsonl` (which
        // also wakes a human `gato chat ask` waiter if one is running).
        if recipient_id == HUMAN_SENDER_ID {
            let woke = parent_seq.is_some_and(|p| has_active_waiter_for_message(&dir, p))
                || has_active_waiter_for_receiver(&dir, HUMAN_SENDER_ID);
            let msg = append_message_in_dir(
                &dir,
                &actor_owned.id,
                &actor_owned.title,
                &actor_owned.tool,
                Some(HUMAN_SENDER_ID.to_string()),
                None,
                recipient_title,
                parent_seq,
                ChatKind::Reply,
                body,
                true,
            )?;
            return Ok(ReplyPrep::HumanDone(SendChatResult {
                message: msg,
                delivery: DeliveryOutcome {
                    delivered: true,
                    woke_waiter: woke,
                    note: if woke {
                        Some("woke waiting user".to_string())
                    } else {
                        Some("recorded for user in chat history".to_string())
                    },
                },
            }));
        }

        let target_inst = instances
            .into_iter()
            .find(|i| i.id == recipient_id)
            .ok_or_else(|| {
                anyhow!(
                    "Recipient '{}' ({}) no longer exists in profile '{}'",
                    recipient_title,
                    short_id(&recipient_id),
                    profile_owned
                )
            })?;

        Ok(ReplyPrep::PeerTarget {
            target_inst: Box::new(target_inst),
            parent_seq,
            body,
        })
    })
    .await
    .context("chat reply prep task panicked")??;

    match prep {
        ReplyPrep::HumanDone(res) => Ok(res),
        ReplyPrep::PeerTarget {
            target_inst,
            parent_seq,
            body,
        } => {
            send_direct(
                profile,
                actor,
                &target_inst,
                &body,
                ChatKind::Reply,
                parent_seq,
                mode,
            )
            .await
        }
    }
}

/// Broadcast a message to all live sibling sessions (excluding `actor`),
/// optionally filtered by `group_filter` or `tool_filter`.
///
/// Broadcasts NEVER auto-revive stopped sessions: only currently running tmux
/// panes and live ACP sessions receive live delivery, while all matching peers
/// can still read the message in `gato chat inbox` / `history`.
pub async fn broadcast(
    profile: &str,
    actor: &ChatActor,
    body: &str,
    group_filter: Option<&str>,
    tool_filter: Option<&str>,
    deliver: bool,
) -> Result<BroadcastResult> {
    let body = validate_and_normalize_body(body)?;
    let profile_owned = profile.to_string();
    let actor_owned = actor.clone();
    let group_clean = group_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tool_clean = tool_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    enum BroadcastTargetPlan {
        WokeWaiter { id: String, title: String },
        Stopped { id: String, title: String },
        Deliver(Box<Instance>),
        InboxOnly { id: String, title: String },
    }

    let (dir, mut msg, plans) = tokio::task::spawn_blocking(
        move || -> Result<(PathBuf, ChatMessage, Vec<BroadcastTargetPlan>)> {
            let instances = load_profile_instances(&profile_owned)?;
            let dir = chat_profile_dir(&profile_owned)?;

            let to_title = match group_clean.as_deref() {
                Some(g) => format!("@group:{g}"),
                None => "@all".to_string(),
            };

            let targets: Vec<Instance> = instances
                .into_iter()
                .filter(|inst| {
                    inst.effective_bucket() == SessionBucket::Active
                        && inst.id != actor_owned.id
                        && group_clean
                            .as_deref()
                            .is_none_or(|g| inst.group_path.eq_ignore_ascii_case(g))
                        && tool_clean
                            .as_deref()
                            .is_none_or(|t| inst.tool.eq_ignore_ascii_case(t))
                })
                .collect();

            let waiter_flags: Vec<bool> = if deliver {
                targets
                    .iter()
                    .map(|t| has_active_waiter_for_receiver(&dir, &t.id))
                    .collect()
            } else {
                vec![false; targets.len()]
            };

            let needs_tmux = deliver
                && targets
                    .iter()
                    .zip(waiter_flags.iter())
                    .any(|(t, &has_waiter)| !t.is_structured() && !has_waiter);
            if needs_tmux {
                ensure_tmux_delivery_accessible(&to_title)?;
            }

            let initial_delivered = deliver && waiter_flags.iter().any(|&w| w);
            let msg = append_message_in_dir(
                &dir,
                &actor_owned.id,
                &actor_owned.title,
                &actor_owned.tool,
                None,
                group_clean,
                to_title,
                None,
                ChatKind::Broadcast,
                body,
                initial_delivered,
            )?;

            if !deliver {
                let plans = targets
                    .into_iter()
                    .map(|t| BroadcastTargetPlan::InboxOnly {
                        id: t.id,
                        title: t.title,
                    })
                    .collect();
                return Ok((dir, msg, plans));
            }

            if needs_tmux {
                crate::tmux::refresh_session_cache();
            }
            let mut plans = Vec::with_capacity(targets.len());
            for (target, has_waiter) in targets.into_iter().zip(waiter_flags) {
                if has_waiter {
                    plans.push(BroadcastTargetPlan::WokeWaiter {
                        id: target.id,
                        title: target.title,
                    });
                    continue;
                }
                if !target.is_structured() {
                    let alive = crate::tmux::Session::new(&target.id, &target.title)
                        .map(|s| s.exists())
                        .unwrap_or(false);
                    if !alive {
                        plans.push(BroadcastTargetPlan::Stopped {
                            id: target.id,
                            title: target.title,
                        });
                        continue;
                    }
                }
                plans.push(BroadcastTargetPlan::Deliver(Box::new(target)));
            }
            Ok((dir, msg, plans))
        },
    )
    .await
    .context("chat broadcast prep task panicked")??;

    let mut recipients = Vec::with_capacity(plans.len());
    let mut any_delivered = msg.delivered;
    let envelope = deliver.then(|| format_delivery_envelope(&msg));

    for plan in plans {
        match plan {
            BroadcastTargetPlan::WokeWaiter { id, title } => {
                any_delivered = true;
                recipients.push(BroadcastRecipientResult {
                    id,
                    title,
                    delivered: true,
                    error: None,
                });
            }
            BroadcastTargetPlan::Stopped { id, title } => {
                recipients.push(BroadcastRecipientResult {
                    id,
                    title,
                    delivered: false,
                    error: Some("stopped (stored in inbox)".to_string()),
                });
            }
            BroadcastTargetPlan::InboxOnly { id, title } => {
                recipients.push(BroadcastRecipientResult {
                    id,
                    title,
                    delivered: false,
                    error: None,
                });
            }
            BroadcastTargetPlan::Deliver(target) => {
                let env_str = envelope.as_deref().unwrap_or("");
                match deliver_to_instance_checked(profile, &target, env_str, false, true).await {
                    Ok(()) => {
                        any_delivered = true;
                        recipients.push(BroadcastRecipientResult {
                            id: target.id,
                            title: target.title,
                            delivered: true,
                            error: None,
                        });
                    }
                    Err(e) => {
                        recipients.push(BroadcastRecipientResult {
                            id: target.id,
                            title: target.title,
                            delivered: false,
                            error: Some(e.to_string()),
                        });
                    }
                }
            }
        }
    }

    if any_delivered && !msg.delivered {
        msg.delivered = true;
        spawn_mark_message_delivered(dir, msg.seq).await;
    }

    Ok(BroadcastResult {
        message: msg,
        recipients,
    })
}

/// Block until a message matching `filter` with `seq > after_seq` arrives, or
/// until `timeout` elapses (returning `Ok(None)` on timeout).
pub async fn wait_for_message(
    profile: &str,
    filter: WaitFilter,
    after_seq: u64,
    timeout: Duration,
    mark_read_flag: bool,
) -> Result<Option<ChatMessage>> {
    let profile_owned = profile.to_string();
    let filter_for_reg = filter.clone();
    let (dir, _guard) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, WaiterGuard)> {
        let dir = chat_profile_dir(&profile_owned)?;
        let guard = match &filter_for_reg {
            WaitFilter::ReplyTo { seq, .. } => WaiterGuard::register_for_message(&dir, *seq)?,
            WaitFilter::FromPeer { receiver_id, .. }
            | WaitFilter::AnyIncoming { receiver_id, .. } => {
                WaiterGuard::register_for_receiver(&dir, receiver_id)?
            }
        };
        Ok((dir, guard))
    })
    .await
    .context("chat wait registration task panicked")??;
    wait_loop(&dir, &filter, after_seq, timeout, mark_read_flag).await
}

async fn wait_loop(
    dir: &Path,
    filter: &WaitFilter,
    after_seq: u64,
    timeout: Duration,
    mark_read_flag: bool,
) -> Result<Option<ChatMessage>> {
    let deadline = Instant::now() + timeout;
    let log_path = chat_log_path_in(dir);
    let mut last_sig: Option<ChatLogSignature> = None;
    let mut checked_once = false;

    loop {
        let sig = chat_log_signature(&log_path);
        if !checked_once || sig != last_sig {
            checked_once = true;
            last_sig = sig;
            if sig.is_some() {
                let dir_owned = dir.to_path_buf();
                let filter_owned = filter.clone();
                let found = tokio::task::spawn_blocking(move || -> Result<Option<ChatMessage>> {
                    let messages = read_messages_from_dir(&dir_owned)?;
                    let found = messages
                        .into_iter()
                        .find(|m| m.seq > after_seq && matches_wait_filter(m, &filter_owned));
                    if let Some(ref msg) = found {
                        if mark_read_flag {
                            let receiver = match &filter_owned {
                                WaitFilter::ReplyTo { receiver_id, .. }
                                | WaitFilter::FromPeer { receiver_id, .. }
                                | WaitFilter::AnyIncoming { receiver_id, .. } => receiver_id,
                            };
                            let _ = mark_read_in_dir(&dir_owned, receiver, msg.seq);
                        }
                    }
                    Ok(found)
                })
                .await
                .context("chat wait poll task panicked")??;
                if found.is_some() {
                    return Ok(found);
                }
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        let sleep_for = WAIT_POLL_INTERVAL.min(deadline - now);
        tokio::time::sleep(sleep_for).await;
    }
}

fn matches_wait_filter(msg: &ChatMessage, filter: &WaitFilter) -> bool {
    match filter {
        WaitFilter::ReplyTo {
            seq,
            peer_id,
            receiver_id,
        } => {
            if msg.from_id == *receiver_id {
                return false;
            }
            if msg.reply_to == Some(*seq) {
                return true;
            }
            // Fallback: if the asked peer sent a direct message back to us
            // without specifying `reply_to` (e.g. `gato chat send` instead of
            // `gato chat reply`), accept it as the response too.
            peer_id.as_deref() == Some(msg.from_id.as_str())
                && msg.to_id.as_deref() == Some(receiver_id.as_str())
        }
        WaitFilter::FromPeer {
            peer_id,
            receiver_id,
            receiver_group,
        } => {
            msg.from_id == *peer_id && is_incoming_for(msg, receiver_id, receiver_group.as_deref())
        }
        WaitFilter::AnyIncoming {
            receiver_id,
            receiver_group,
        } => is_incoming_for(msg, receiver_id, receiver_group.as_deref()),
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::test_support::{isolate_app_dir, EnvGuard};

    fn make_instance(id: &str, title: &str, tool: &str, path: &str) -> Instance {
        let mut inst = Instance::new(title, path);
        inst.id = id.to_string();
        inst.tool = tool.to_string();
        inst
    }

    #[test]
    fn resolve_peer_prefers_exact_then_ci_then_prefix_then_substring() {
        let a = make_instance("aaaa1111aaaa1111", "Backend-API", "claude", "/repo/api");
        let b = make_instance("bbbb2222bbbb2222", "frontend-web", "codex", "/repo/web");
        let c = make_instance(
            "cccc3333cccc3333",
            "worker-jobs",
            "antigravity",
            "/repo/jobs",
        );
        let instances = vec![a, b, c];

        // Exact ID and ID prefix.
        assert_eq!(
            resolve_peer("bbbb2222bbbb2222", &instances, None, false)
                .unwrap()
                .title,
            "frontend-web"
        );
        assert_eq!(
            resolve_peer("cccc3333", &instances, None, false)
                .unwrap()
                .title,
            "worker-jobs"
        );
        // Optional leading `@` and case-insensitive exact match.
        assert_eq!(
            resolve_peer("@backend-api", &instances, None, false)
                .unwrap()
                .id,
            "aaaa1111aaaa1111"
        );
        // Case-insensitive prefix match.
        assert_eq!(
            resolve_peer("front", &instances, None, false).unwrap().id,
            "bbbb2222bbbb2222"
        );
        // Unique substring match.
        assert_eq!(
            resolve_peer("jobs", &instances, None, false).unwrap().id,
            "cccc3333cccc3333"
        );
        // Path match.
        assert_eq!(
            resolve_peer("/repo/api", &instances, None, false)
                .unwrap()
                .id,
            "aaaa1111aaaa1111"
        );
    }

    #[test]
    fn resolve_peer_prefers_live_over_archived_and_rejects_trashed_or_ambiguous_or_self() {
        let live = make_instance("1111aaaa", "api", "claude", "/repo/a");
        let mut archived = make_instance("2222bbbb", "api", "claude", "/repo/b");
        archived.archive();
        let mut trashed = make_instance("3333cccc", "old", "claude", "/repo/c");
        trashed.trash();
        let dup1 = make_instance("4444dddd", "svc-auth", "claude", "/repo/d");
        let dup2 = make_instance("5555eeee", "svc-billing", "codex", "/repo/e");
        let instances = vec![live, archived, trashed, dup1, dup2];

        // Live wins over archived sharing the same title.
        assert_eq!(
            resolve_peer("api", &instances, None, false).unwrap().id,
            "1111aaaa"
        );
        // Exact ID of trashed session is rejected clearly.
        let trash_err = resolve_peer("3333cccc", &instances, None, false).unwrap_err();
        assert!(trash_err.to_string().contains("trash"), "{trash_err}");

        // Ambiguous prefix fails loudly listing candidates.
        let ambig_err = resolve_peer("svc", &instances, None, false).unwrap_err();
        assert!(ambig_err.to_string().contains("Ambiguous"), "{ambig_err}");
        assert!(ambig_err.to_string().contains("svc-auth"), "{ambig_err}");
        assert!(ambig_err.to_string().contains("svc-billing"), "{ambig_err}");

        // Self-send guard blocks unless allow_self is true.
        let self_err = resolve_peer("api", &instances, Some("1111aaaa"), false).unwrap_err();
        assert!(self_err.to_string().contains("yourself"), "{self_err}");
        assert_eq!(
            resolve_peer("api", &instances, Some("1111aaaa"), true)
                .unwrap()
                .id,
            "1111aaaa"
        );
    }

    #[test]
    fn parse_reply_target_handles_seq_hash_peer_and_empty() {
        assert_eq!(parse_reply_target(None), ReplyTarget::LatestIncoming);
        assert_eq!(parse_reply_target(Some("  ")), ReplyTarget::LatestIncoming);
        assert_eq!(parse_reply_target(Some("42")), ReplyTarget::Message(42));
        assert_eq!(parse_reply_target(Some("#42")), ReplyTarget::Message(42));
        assert_eq!(
            parse_reply_target(Some("backend")),
            ReplyTarget::Peer("backend".to_string())
        );
        assert_eq!(
            parse_reply_target(Some("0")),
            ReplyTarget::Peer("0".to_string())
        );
    }

    #[test]
    fn detect_actor_uses_env_then_tmux_then_unique_cwd_then_human() {
        let a = make_instance("1111222233334444", "alpha", "claude", "/repo/a");
        let b = make_instance("5555666677778888", "beta", "antigravity", "/repo/b");
        let shared1 = make_instance(
            "9999000011112222",
            "shared-1",
            "antigravity",
            "/repo/shared",
        );
        let shared2 = make_instance(
            "9999000033334444",
            "shared-2",
            "antigravity",
            "/repo/shared",
        );
        let mut archived = make_instance("aaaa0000bbbb1111", "arch", "codex", "/repo/arch");
        archived.archive();
        let instances = vec![a, b, shared1, shared2, archived];

        let (by_env, src) = detect_actor_from_hints(
            &instances,
            Some("5555666677778888"),
            None,
            Some(Path::new("/repo/a")),
        );
        assert_eq!(by_env.id, "5555666677778888");
        assert_eq!(by_env.title, "beta");
        assert!(!by_env.is_human);
        assert_eq!(src, ActorSource::EnvInstanceId);

        let tmux_name = crate::tmux::Session::generate_name("1111222233334444", "alpha");
        let (by_tmux, src) = detect_actor_from_hints(
            &instances,
            None,
            Some(&tmux_name),
            Some(Path::new("/repo/b")),
        );
        assert_eq!(by_tmux.id, "1111222233334444");
        assert_eq!(by_tmux.title, "alpha");
        assert_eq!(src, ActorSource::TmuxPane);

        // Unique active `$PWD` (even with trailing slash) resolves cleanly.
        let (by_cwd, src) =
            detect_actor_from_hints(&instances, None, None, Some(Path::new("/repo/b/")));
        assert_eq!(by_cwd.id, "5555666677778888");
        assert_eq!(by_cwd.title, "beta");
        assert_eq!(src, ActorSource::UniqueActiveCwd);

        // Ambiguous `$PWD` shared by 2 active sessions falls back cleanly to human.
        let (ambig, src) =
            detect_actor_from_hints(&instances, None, None, Some(Path::new("/repo/shared")));
        assert!(ambig.is_human);
        assert_eq!(ambig.id, HUMAN_SENDER_ID);
        assert_eq!(src, ActorSource::Human);

        // Archived session's path is NOT auto-matched by `$PWD`.
        let (arch_cwd, src) =
            detect_actor_from_hints(&instances, None, None, Some(Path::new("/repo/arch")));
        assert!(arch_cwd.is_human);
        assert_eq!(src, ActorSource::Human);

        // Remote SSH session's path is NOT auto-matched by local `$PWD`.
        let mut ssh_inst = make_instance("cccc0000dddd1111", "remote", "claude", "/repo/remote");
        ssh_inst.ssh_info =
            Some(crate::session::SshInfo::from_input("gpu-box", None, None, None, false).unwrap());
        let with_ssh = vec![ssh_inst];
        let (ssh_cwd, src) =
            detect_actor_from_hints(&with_ssh, None, None, Some(Path::new("/repo/remote")));
        assert!(ssh_cwd.is_human);
        assert_eq!(src, ActorSource::Human);

        // No hints at all -> human.
        let (fallback, src) = detect_actor_from_hints(&instances, None, None, None);
        assert!(fallback.is_human);
        assert_eq!(fallback.id, HUMAN_SENDER_ID);
        assert_eq!(src, ActorSource::Human);
    }

    #[test]
    fn resolve_actor_supports_explicit_peer_and_human_override() {
        let a = make_instance("1111222233334444", "alpha", "claude", "/repo/a");
        let b = make_instance("5555666677778888", "beta", "antigravity", "/repo/b");
        let instances = vec![a, b];

        let (explicit_peer, src) = resolve_actor(&instances, Some("beta")).unwrap();
        assert_eq!(explicit_peer.id, "5555666677778888");
        assert_eq!(src, ActorSource::Explicit);

        let (explicit_human, src) = resolve_actor(&instances, Some("human")).unwrap();
        assert!(explicit_human.is_human);
        assert_eq!(src, ActorSource::Explicit);

        let (explicit_user, src) = resolve_actor(&instances, Some("@user")).unwrap();
        assert!(explicit_user.is_human);
        assert_eq!(src, ActorSource::Explicit);

        let err = resolve_actor(&instances, Some("nonexistent")).unwrap_err();
        assert!(err.to_string().contains("--from"), "{err}");
    }

    #[test]
    fn sandbox_permission_classifiers_detect_tmux_and_storage_blocks() {
        let eperm_stderr =
            "error connecting to /private/tmp/tmux-501/default (Operation not permitted)\n";
        assert_eq!(
            classify_tmux_permission_stderr(eperm_stderr).as_deref(),
            Some("error connecting to /private/tmp/tmux-501/default (Operation not permitted)")
        );
        let eacces_stderr = "error connecting to /private/tmp/tmux-501/aoe (Permission denied)\n";
        assert!(classify_tmux_permission_stderr(eacces_stderr).is_some());
        let enoent_stderr =
            "error connecting to /private/tmp/tmux-501/aoe (No such file or directory)\n";
        assert!(classify_tmux_permission_stderr(enoent_stderr).is_none());
        assert!(classify_tmux_permission_stderr("no server running on /tmp/tmux\n").is_none());

        assert_eq!(
            parse_tmux_env_socket_path("/private/tmp/tmux-501/default,27590,14"),
            Some("/private/tmp/tmux-501/default")
        );
        assert_eq!(parse_tmux_env_socket_path(""), None);

        let perm_err = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Operation not permitted",
        ));
        let annotated =
            annotate_storage_permission_error(perm_err, Path::new("/home/u/.agent-of-empires"));
        let rendered = format!("{annotated:#}");
        assert!(rendered.contains("BypassSandbox"), "{rendered}");
        assert!(rendered.contains(".agent-of-empires"), "{rendered}");

        let not_found = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ));
        let untouched =
            annotate_storage_permission_error(not_found, Path::new("/home/u/.agent-of-empires"));
        assert!(!format!("{untouched:#}").contains("BypassSandbox"));
    }

    #[test]
    fn append_read_inbox_cursors_and_history_filter() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        let m1 = append_message_in_dir(
            dir,
            "sess-a",
            "frontend",
            "claude",
            Some("sess-b".into()),
            None,
            "backend".into(),
            None,
            ChatKind::Ask,
            "What port?".into(),
            true,
        )
        .unwrap();
        assert_eq!(m1.seq, 1);

        let m2 = append_message_in_dir(
            dir,
            "sess-b",
            "backend",
            "codex",
            Some("sess-a".into()),
            None,
            "frontend".into(),
            Some(1),
            ChatKind::Reply,
            "Port 8081".into(),
            true,
        )
        .unwrap();
        assert_eq!(m2.seq, 2);

        let m3 = append_message_in_dir(
            dir,
            "sess-c",
            "ops",
            "antigravity",
            None,
            None,
            "@all".into(),
            None,
            ChatKind::Broadcast,
            "Deploy finished".into(),
            true,
        )
        .unwrap();
        assert_eq!(m3.seq, 3);

        // Unread for sess-b: #1 and #3 (not #2 which sess-b sent).
        let all = read_messages_from_dir(dir).unwrap();
        let b_in: Vec<u64> = all
            .iter()
            .filter(|m| is_incoming_for(m, "sess-b", None))
            .map(|m| m.seq)
            .collect();
        assert_eq!(b_in, vec![1, 3]);

        // Cursor advances and persists cleanly.
        mark_read_in_dir(dir, "sess-b", 1).unwrap();
        let cursors = read_cursors_from_dir(dir).unwrap();
        assert_eq!(cursors.get("sess-b"), Some(&1));

        // 1-on-1 filter excludes broadcast #3.
        let thread = filter_messages(
            all.clone(),
            &MessageQuery {
                actor_id: Some("sess-a".into()),
                peer_id: Some("sess-b".into()),
                ..Default::default()
            },
        );
        assert_eq!(thread.len(), 2);
        assert_eq!(thread[0].seq, 1);
        assert_eq!(thread[1].seq, 2);

        // Single-peer filter with include_broadcasts includes #3.
        let with_bc = filter_messages(
            all,
            &MessageQuery {
                peer_id: Some("sess-b".into()),
                include_broadcasts: true,
                limit: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(
            with_bc.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![2, 3]
        );
    }

    #[test]
    fn compaction_keeps_newest_messages_and_preserves_monotonic_seq() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        // Seed MAX_STORED_MESSAGES rows directly, then append one more to trigger compaction.
        let mut seed = Vec::with_capacity(MAX_STORED_MESSAGES);
        for seq in 1..=(MAX_STORED_MESSAGES as u64) {
            seed.push(ChatMessage {
                seq,
                ts: Utc::now(),
                from_id: "a".into(),
                from_title: "A".into(),
                from_tool: "claude".into(),
                to_id: Some("b".into()),
                to_group: None,
                to_title: "B".into(),
                reply_to: None,
                kind: ChatKind::Message,
                body: format!("msg-{seq}"),
                delivered: true,
            });
        }
        atomic_write(
            &chat_log_path_in(dir),
            serialize_jsonl(&seed).unwrap().as_bytes(),
        )
        .unwrap();

        let next = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("b".into()),
            None,
            "B".into(),
            None,
            ChatKind::Message,
            "trigger-compact".into(),
            true,
        )
        .unwrap();
        assert_eq!(next.seq, (MAX_STORED_MESSAGES as u64) + 1);

        let after = read_messages_from_dir(dir).unwrap();
        assert_eq!(after.len(), COMPACT_KEEP_MESSAGES);
        assert_eq!(after.last().unwrap().seq, (MAX_STORED_MESSAGES as u64) + 1);
        assert_eq!(
            after.first().unwrap().seq,
            (MAX_STORED_MESSAGES + 1 - COMPACT_KEEP_MESSAGES + 1) as u64
        );
    }

    #[test]
    fn waiter_guard_registers_detects_live_pid_and_cleans_stale_and_on_drop() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        assert!(!has_active_waiter_for_message(dir, 77));
        {
            let _guard = WaiterGuard::register_for_message(dir, 77).unwrap();
            assert!(has_active_waiter_for_message(dir, 77));
            assert!(!has_active_waiter_for_message(dir, 78));
        }
        assert!(!has_active_waiter_for_message(dir, 77));

        // Stale non-existent PID marker gets reaped.
        let waiters = chat_waiters_dir_in(dir);
        fs::create_dir_all(&waiters).unwrap();
        let stale = waiters.join("msg-99-99999999.wait");
        fs::write(&stale, "99999999\n").unwrap();
        assert!(!has_active_waiter_for_message(dir, 99));
        assert!(!stale.exists());
    }

    #[test]
    fn delivery_envelope_formats_cleanly_for_all_kinds() {
        let ask = ChatMessage {
            seq: 12,
            ts: Utc::now(),
            from_id: "a".into(),
            from_title: "frontend".into(),
            from_tool: "claude".into(),
            to_id: Some("b".into()),
            to_group: None,
            to_title: "backend".into(),
            reply_to: None,
            kind: ChatKind::Ask,
            body: "Line 1\nLine 2".into(),
            delivered: false,
        };
        let rendered = format_delivery_envelope(&ask);
        assert_eq!(
            rendered,
            "[gato chat #12 from \"frontend\" (claude) — expects reply]\nLine 1\nLine 2\n(Reply by running: gato chat reply 12 \"<your reply>\" — sender is waiting for this command, not your terminal output)"
        );

        let reply = ChatMessage {
            seq: 13,
            reply_to: Some(12),
            kind: ChatKind::Reply,
            body: "Answer".into(),
            ..ask.clone()
        };
        assert!(format_delivery_envelope(&reply)
            .starts_with("[gato chat #13 reply to #12 from \"frontend\" (claude)]\nAnswer\n"));

        let bc = ChatMessage {
            seq: 14,
            to_id: None,
            to_group: Some("infra".into()),
            to_title: "@group:infra".into(),
            kind: ChatKind::Broadcast,
            body: "Heads up".into(),
            ..ask
        };
        assert!(format_delivery_envelope(&bc)
            .starts_with("[gato chat #14 broadcast to @group:infra from \"frontend\" (claude)]"));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn waiter_aware_reply_wakes_wait_loop_and_marks_read() {
        let _app = isolate_app_dir();
        let _env = EnvGuard::set(&[
            ("AOE_INSTANCE_ID", ""),
            ("AOE_PROFILE", ""),
            ("AGENT_OF_EMPIRES_PROFILE", ""),
            ("TMUX_PANE", ""),
            (crate::mux::GATO_MUX_SESSION_ENV, ""),
        ]);

        let profile = "chat-wait-test";
        let storage = Storage::new_unwatched(profile).unwrap();
        let mut a = make_instance("sess-a", "frontend", "claude", "/repo/a");
        let mut b = make_instance("sess-b", "backend", "codex", "/repo/b");
        a.source_profile = profile.into();
        b.source_profile = profile.into();
        storage
            .update(|instances, _| {
                instances.push(a.clone());
                instances.push(b.clone());
                Ok(())
            })
            .unwrap();

        let dir = get_profile_dir(profile).unwrap();
        let ask_msg = append_message_in_dir(
            &dir,
            &a.id,
            &a.title,
            &a.tool,
            Some(b.id.clone()),
            None,
            b.title.clone(),
            None,
            ChatKind::Ask,
            "Ready?".into(),
            true,
        )
        .unwrap();

        // Spawn a background waiter on #1.
        let profile_wait = profile.to_string();
        let filter = WaitFilter::ReplyTo {
            seq: ask_msg.seq,
            peer_id: Some(b.id.clone()),
            receiver_id: a.id.clone(),
        };
        let waiter_task = tokio::spawn(async move {
            wait_for_message(
                &profile_wait,
                filter,
                ask_msg.seq,
                Duration::from_secs(5),
                true,
            )
            .await
        });

        // Wait briefly until the waiter marker file appears.
        for _ in 0..50 {
            if has_active_waiter_for_message(&dir, ask_msg.seq) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(has_active_waiter_for_message(&dir, ask_msg.seq));

        // Reply from B with DeliverUnlessWaiter: should detect active waiter and
        // succeed WITHOUT touching tmux!
        let actor_b = ChatActor::from_instance(&b);
        let res = reply_to(
            profile,
            &actor_b,
            ReplyTarget::Message(ask_msg.seq),
            "Yes, ready!",
            DeliveryMode::DeliverUnlessWaiter { revive: false },
        )
        .await
        .unwrap();
        assert!(res.delivery.delivered);
        assert!(res.delivery.woke_waiter);
        assert_eq!(res.message.reply_to, Some(ask_msg.seq));

        let received = waiter_task
            .await
            .unwrap()
            .unwrap()
            .expect("waiter should receive reply");
        assert_eq!(received.seq, res.message.seq);
        assert_eq!(received.body, "Yes, ready!");

        // Read cursor for A should now include the reply.
        let unread_a = read_inbox(profile, &a.id, None, false, None, false).unwrap();
        assert!(unread_a.is_empty());
    }

    #[test]
    #[serial_test::serial]
    fn resolve_chat_profile_honors_explicit_env_and_instance_discovery() {
        let _app = isolate_app_dir();
        let storage = Storage::new_unwatched("main").unwrap();
        let inst = make_instance("inst-main-1", "aoe-smooth", "antigravity", "/repo");
        storage
            .update(|instances, _| {
                instances.push(inst);
                Ok(())
            })
            .unwrap();

        // Explicit beats env.
        {
            let _env = EnvGuard::set(&[("AOE_PROFILE", "other")]);
            assert_eq!(resolve_chat_profile(Some("explicit")).unwrap(), "explicit");
            assert_eq!(resolve_chat_profile(None).unwrap(), "other");
        }

        // Without profile env, discovers owning profile from AOE_INSTANCE_ID.
        {
            let _env = EnvGuard::set(&[
                ("AGENT_OF_EMPIRES_PROFILE", ""),
                ("AOE_PROFILE", ""),
                ("AOE_INSTANCE_ID", "inst-main-1"),
                ("TMUX_PANE", ""),
                (crate::mux::GATO_MUX_SESSION_ENV, ""),
            ]);
            assert_eq!(resolve_chat_profile(None).unwrap(), "main");
        }
    }

    #[test]
    fn group_broadcast_matches_case_insensitively_in_inbox_and_wait_filter() {
        let msg = ChatMessage {
            seq: 5,
            ts: Utc::now(),
            from_id: "sender".into(),
            from_title: "ops".into(),
            from_tool: "claude".into(),
            to_id: None,
            to_group: Some("api".into()),
            to_title: "@group:api".into(),
            reply_to: None,
            kind: ChatKind::Broadcast,
            body: "API deploy".into(),
            delivered: false,
        };

        assert!(is_incoming_for(&msg, "backend", Some("API")));
        assert!(!is_incoming_for(&msg, "frontend", Some("WEB")));
        assert!(!is_incoming_for(&msg, "ungrouped", None));

        // Wait filters honor group scoping on broadcasts.
        assert!(matches_wait_filter(
            &msg,
            &WaitFilter::AnyIncoming {
                receiver_id: "backend".into(),
                receiver_group: Some("API".into()),
            }
        ));
        assert!(!matches_wait_filter(
            &msg,
            &WaitFilter::AnyIncoming {
                receiver_id: "frontend".into(),
                receiver_group: Some("web".into()),
            }
        ));
        assert!(matches_wait_filter(
            &msg,
            &WaitFilter::FromPeer {
                peer_id: "sender".into(),
                receiver_id: "backend".into(),
                receiver_group: Some("Api".into()),
            }
        ));
        assert!(!matches_wait_filter(
            &msg,
            &WaitFilter::FromPeer {
                peer_id: "sender".into(),
                receiver_id: "frontend".into(),
                receiver_group: None,
            }
        ));
    }

    #[test]
    #[serial_test::serial]
    fn list_peers_sorts_live_sessions_before_archived() {
        let _app = isolate_app_dir();
        let _env = EnvGuard::set(&[
            ("AOE_INSTANCE_ID", ""),
            ("AOE_PROFILE", ""),
            ("AGENT_OF_EMPIRES_PROFILE", ""),
            ("TMUX_PANE", ""),
            (crate::mux::GATO_MUX_SESSION_ENV, ""),
        ]);

        let profile = "peer-sort-test";
        let storage = Storage::new_unwatched(profile).unwrap();
        let live_z = make_instance("live-z", "zeta", "claude", "/repo/z");
        let mut archived_a = make_instance("arch-a", "alpha", "codex", "/repo/a");
        archived_a.archive();
        storage
            .update(|instances, _| {
                instances.push(archived_a);
                instances.push(live_z);
                Ok(())
            })
            .unwrap();

        let (_, _, peers) = list_peers(profile, true).unwrap();
        let states_and_titles: Vec<(&str, &str)> = peers
            .iter()
            .map(|p| (p.state.as_str(), p.title.as_str()))
            .collect();
        assert_eq!(
            states_and_titles,
            vec![("live", "zeta"), ("archived", "alpha")]
        );
    }

    #[test]
    fn format_chat_task_prompt_quotes_peer_title_safely_and_normalizes_goal() {
        let simple = make_instance("aaaa1111", "backend", "claude", "/repo/api");
        let p1 = format_chat_task_prompt(&simple, "  learn how auth works\r\nplease  ");
        assert_eq!(
            p1,
            "[gato chat task — talk to \"backend\" (claude)]\nlearn how auth works\nplease\nRun `gato chat ask backend \"<your question>\"` to ask \"backend\" directly (or `gato chat send` / `gato chat history`), then summarize what you learn for the user."
        );

        let spaced = make_instance("bbbb2222", "my backend", "antigravity", "/repo/api");
        let p2 = format_chat_task_prompt(&spaced, "check deploy config");
        assert!(
            p2.contains("gato chat ask 'my backend' \"<your question>\""),
            "{p2}"
        );
        assert!(
            p2.starts_with("[gato chat task — talk to \"my backend\" (antigravity)]\n"),
            "{p2}"
        );

        let special = make_instance("cccc3333", "bob's \"$app\"", "codex", "/repo/app");
        let p3 = format_chat_task_prompt(&special, "inspect routes");
        let expected_quoted = shell_words::quote("bob's \"$app\"");
        assert!(
            p3.contains(&format!(
                "gato chat ask {expected_quoted} \"<your question>\""
            )),
            "{p3}"
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn instruct_agent_chat_validates_inputs_and_persists_entry() {
        let _app = isolate_app_dir();
        let profile = "instruct-chat-test";
        let _ = get_profile_dir(profile).unwrap();

        let actor = ChatActor::human("tui");
        let src = make_instance(
            "nonexistent-src-99990001",
            "frontend",
            "antigravity",
            "/repo/fe",
        );
        let dst = make_instance("nonexistent-dst-99990002", "backend", "claude", "/repo/be");

        // Same-session rejected without writing to chat.jsonl.
        let same_err = instruct_agent_chat(profile, &actor, &src, &src, "learn x", false)
            .await
            .unwrap_err();
        assert!(same_err.to_string().contains("itself"), "{same_err}");

        // Empty goal rejected without writing to chat.jsonl.
        let empty_err = instruct_agent_chat(profile, &actor, &src, &dst, "   \n ", false)
            .await
            .unwrap_err();
        assert!(empty_err.to_string().contains("empty"), "{empty_err}");

        // Trashed session rejected cleanly.
        let mut trashed = dst.clone();
        trashed.trash();
        let trash_err = instruct_agent_chat(profile, &actor, &src, &trashed, "learn x", false)
            .await
            .unwrap_err();
        assert!(trash_err.to_string().contains("trash"), "{trash_err}");

        assert!(list_messages(profile, &MessageQuery::default())
            .unwrap()
            .is_empty());

        // Valid request persists entry to chat.jsonl even if tmux session is stopped
        // (with revive=false, delivery returns an error while preserving the entry).
        let res = instruct_agent_chat(
            profile,
            &actor,
            &src,
            &dst,
            "ask this chat to learn how routing works",
            false,
        )
        .await;
        assert!(res.is_err(), "expected error for nonexistent tmux session");

        let msgs = list_messages(profile, &MessageQuery::default()).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].from_id, HUMAN_SENDER_ID);
        assert_eq!(msgs[0].from_tool, "tui");
        assert_eq!(msgs[0].to_id.as_deref(), Some(src.id.as_str()));
        assert_eq!(msgs[0].to_title, "frontend");
        assert_eq!(msgs[0].kind, ChatKind::Message);
        assert_eq!(
            msgs[0].body,
            "[chat with backend] ask this chat to learn how routing works"
        );
        assert!(!msgs[0].delivered);
    }

    #[test]
    fn tail_seq_reader_handles_empty_normal_large_body_and_malformed_tail() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        // Missing file -> 0.
        assert_eq!(read_latest_seq_from_dir(dir).unwrap(), 0);

        // Empty file -> 0.
        let log_path = chat_log_path_in(dir);
        fs::write(&log_path, "").unwrap();
        assert_eq!(read_latest_seq_from_dir(dir).unwrap(), 0);

        // Normal appends -> exact seq via 8 KiB tail scan.
        let m1 = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("b".into()),
            None,
            "B".into(),
            None,
            ChatKind::Message,
            "hello".into(),
            false,
        )
        .unwrap();
        assert_eq!(m1.seq, 1);
        assert_eq!(read_latest_seq_from_dir(dir).unwrap(), 1);

        // Message body > TAIL_SEQ_SCAN_BYTES (20 KiB) -> safe fallback returns exact seq.
        let big_body = "x".repeat((TAIL_SEQ_SCAN_BYTES as usize) * 2 + 512);
        let m2 = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("b".into()),
            None,
            "B".into(),
            None,
            ChatKind::Message,
            big_body,
            false,
        )
        .unwrap();
        assert_eq!(m2.seq, 2);
        assert_eq!(read_latest_seq_from_dir(dir).unwrap(), 2);

        // Malformed trailing line -> safe fallback returns last valid seq (2).
        let mut file = OpenOptions::new().append(true).open(&log_path).unwrap();
        writeln!(file, "{{not valid json").unwrap();
        assert_eq!(read_latest_seq_from_dir(dir).unwrap(), 2);
    }

    #[test]
    fn list_messages_with_latest_short_circuits_when_since_seq_up_to_date() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        // Empty dir short-circuits cleanly.
        let (empty, latest) =
            list_messages_with_latest_in_dir(dir, &MessageQuery::default()).unwrap();
        assert!(empty.is_empty());
        assert_eq!(latest, 0);

        let m1 = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("b".into()),
            None,
            "B".into(),
            None,
            ChatKind::Message,
            "first".into(),
            true,
        )
        .unwrap();
        let m2 = append_message_in_dir(
            dir,
            "b",
            "B",
            "codex",
            Some("a".into()),
            None,
            "A".into(),
            Some(m1.seq),
            ChatKind::Reply,
            "second".into(),
            true,
        )
        .unwrap();
        assert_eq!(m2.seq, 2);

        // `since_seq >= latest` returns empty with exact latest_seq via tail fast-path.
        let (none, latest_eq) = list_messages_with_latest_in_dir(
            dir,
            &MessageQuery {
                since_seq: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(none.is_empty());
        assert_eq!(latest_eq, 2);

        let (none_gt, latest_gt) = list_messages_with_latest_in_dir(
            dir,
            &MessageQuery {
                since_seq: Some(99),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(none_gt.is_empty());
        assert_eq!(latest_gt, 2);

        // `since_seq < latest` returns only newer records plus exact latest_seq.
        let (newer, latest_dirty) = list_messages_with_latest_in_dir(
            dir,
            &MessageQuery {
                since_seq: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0].seq, 2);
        assert_eq!(latest_dirty, 2);
    }

    #[test]
    fn mark_message_delivered_patches_in_place_without_full_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        let m1 = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("b".into()),
            None,
            "B".into(),
            None,
            ChatKind::Message,
            "first".into(),
            false,
        )
        .unwrap();
        let m2 = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("c".into()),
            None,
            "C".into(),
            None,
            ChatKind::Message,
            "second".into(),
            false,
        )
        .unwrap();
        let m3 = append_message_in_dir(
            dir,
            "a",
            "A",
            "claude",
            Some("d".into()),
            None,
            "D".into(),
            None,
            ChatKind::Message,
            "third".into(),
            false,
        )
        .unwrap();

        let log_path = chat_log_path_in(dir);
        let sig_before = chat_log_signature(&log_path).unwrap();

        // Patch last message (#3) and an earlier message (#1) in place.
        mark_message_delivered_in_dir(dir, m3.seq).unwrap();
        mark_message_delivered_in_dir(dir, m1.seq).unwrap();
        // Idempotent re-mark on an already-patched record.
        mark_message_delivered_in_dir(dir, m3.seq).unwrap();

        let sig_after = chat_log_signature(&log_path).unwrap();
        // Same byte length and inode proves O(1) in-place 5-byte patch (no atomic_write rewrite).
        assert_eq!(sig_before.len, sig_after.len);
        assert_eq!(sig_before.ino, sig_after.ino);

        let msgs = read_messages_from_dir(dir).unwrap();
        assert_eq!(msgs.len(), 3);
        assert!(msgs[0].delivered);
        assert!(!msgs[1].delivered);
        assert!(msgs[2].delivered);
        assert_eq!(msgs[1].seq, m2.seq);
    }

    #[test]
    fn compute_unread_counts_matches_oracle_across_direct_group_and_global_broadcasts() {
        let mk = |seq: u64, from: &str, to: Option<&str>, group: Option<&str>| ChatMessage {
            seq,
            ts: Utc::now(),
            from_id: from.into(),
            from_title: from.into(),
            from_tool: "claude".into(),
            to_id: to.map(str::to_string),
            to_group: group.map(str::to_string),
            to_title: to.unwrap_or("@all").into(),
            reply_to: None,
            kind: if to.is_none() {
                ChatKind::Broadcast
            } else {
                ChatKind::Message
            },
            body: format!("m{seq}"),
            delivered: true,
        };

        let messages = vec![
            mk(1, "p1", Some("p2"), None),     // direct p1 -> p2
            mk(2, "p2", Some("p2"), None),     // self-send p2 -> p2 (ignored)
            mk(3, "p1", None, None),           // global broadcast by p1
            mk(4, "p2", None, Some("API")),    // group broadcast API by p2
            mk(5, "p3", Some("p1"), None),     // direct p3 -> p1
            mk(6, "human", None, Some("api")), // group broadcast api by human
            mk(7, "p3", None, None),           // global broadcast by p3
            mk(8, "p1", None, Some("web")),    // group broadcast web by p1
            mk(9, "human", Some("p4"), None),  // direct human -> p4
            mk(10, "p4", None, Some("")),      // empty group treated as global @all
        ];

        let peers: Vec<(&str, Option<&str>, u64)> = vec![
            ("p1", Some("api"), 0),
            ("p2", Some("API"), 3),
            ("p3", Some("web"), 6),
            ("p4", None, 10),
            ("p5", Some("ops"), 2),
        ];

        let fast = compute_unread_counts(&peers, &messages);
        let oracle: Vec<usize> = peers
            .iter()
            .map(|&(id, group, cursor)| {
                messages
                    .iter()
                    .filter(|m| m.seq > cursor && is_incoming_for(m, id, group))
                    .count()
            })
            .collect();

        assert_eq!(fast, oracle);
    }

    #[test]
    fn compute_session_chat_badges_returns_empty_on_missing_or_empty_log() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let instances = vec![
            make_instance("p1", "backend", "claude", "/repo/be"),
            make_instance("p2", "frontend", "codex", "/repo/fe"),
        ];

        // Missing chat.jsonl -> empty map without error.
        let missing = compute_session_chat_badges_in_dir(
            dir,
            &instances,
            Utc::now(),
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        )
        .unwrap();
        assert!(missing.is_empty());

        // Empty (0-byte) chat.jsonl -> empty map without error.
        fs::write(chat_log_path_in(dir), "").unwrap();
        let empty = compute_session_chat_badges_in_dir(
            dir,
            &instances,
            Utc::now(),
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        )
        .unwrap();
        assert!(empty.is_empty());

        // Empty instances -> empty map even with a log file present.
        let no_insts = compute_session_chat_badges_in_dir(
            dir,
            &[],
            Utc::now(),
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        )
        .unwrap();
        assert!(no_insts.is_empty());
    }

    #[test]
    fn compute_session_chat_badges_counts_direct_group_and_global_messages() {
        let now = Utc::now();
        let recent = now - chrono::Duration::seconds(30);

        let mk =
            |seq: u64, ts: DateTime<Utc>, from: &str, to: Option<&str>, group: Option<&str>| {
                ChatMessage {
                    seq,
                    ts,
                    from_id: from.into(),
                    from_title: from.into(),
                    from_tool: "claude".into(),
                    to_id: to.map(str::to_string),
                    to_group: group.map(str::to_string),
                    to_title: to.unwrap_or("@all").into(),
                    reply_to: None,
                    kind: if to.is_none() {
                        ChatKind::Broadcast
                    } else {
                        ChatKind::Message
                    },
                    body: format!("m{seq}"),
                    delivered: true,
                }
            };

        let mut p1 = make_instance("p1", "api-1", "claude", "/repo/a");
        p1.group_path = "api".into();
        let mut p2 = make_instance("p2", "api-2", "codex", "/repo/b");
        p2.group_path = "API".into();
        let mut p3 = make_instance("p3", "web-1", "claude", "/repo/c");
        p3.group_path = "web".into();
        let p4 = make_instance("p4", "idle", "claude", "/repo/d");
        let mut archived = make_instance("arch", "old-api", "claude", "/repo/e");
        archived.group_path = "api".into();
        archived.archive();
        let mut trashed = make_instance("trash", "gone", "claude", "/repo/f");
        trashed.group_path = "api".into();
        trashed.trash();

        let instances = vec![p1, p2, p3, p4, archived, trashed];

        // 1. Direct + group broadcast (no global broadcast yet so p3/p4 stay compactly absent).
        let msgs_direct_and_group = vec![
            mk(1, recent, "p1", Some("p2"), None),       // direct p1 -> p2
            mk(2, recent, "human", None, Some("api")),   // group broadcast to api (p1 & p2)
            mk(3, recent, "p1", Some("p1"), None),       // self-send ignored for unread
            mk(4, recent, "human", Some("trash"), None), // trashed ignored
        ];
        let badges = compute_session_chat_badges_from_data(
            &instances,
            &msgs_direct_and_group,
            &HashMap::new(),
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        );
        assert_eq!(
            badges.get("p1"),
            Some(&SessionChatBadge {
                unread: 1, // #2 group broadcast (not #1/#3 self-sent)
                recently_active: true,
                latest_seq: 3,
            })
        );
        assert_eq!(
            badges.get("p2"),
            Some(&SessionChatBadge {
                unread: 2, // #1 direct + #2 group broadcast
                recently_active: true,
                latest_seq: 2,
            })
        );
        // Unrelated live peers, archived peer (not live for group broadcast), and trashed peer omitted.
        assert!(!badges.contains_key("p3"));
        assert!(!badges.contains_key("p4"));
        assert!(!badges.contains_key("arch"));
        assert!(!badges.contains_key("trash"));

        // 2. Global broadcast lights up all live peers (excluding sender for unread), not archived/trashed.
        let mut msgs_with_global = msgs_direct_and_group;
        msgs_with_global.push(mk(5, recent, "p3", None, None)); // global @all by p3
        let mut cursors = HashMap::new();
        cursors.insert("p2".to_string(), 2); // p2 already read #1 and #2

        let badges_global = compute_session_chat_badges_from_data(
            &instances,
            &msgs_with_global,
            &cursors,
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        );
        assert_eq!(
            badges_global.get("p1"),
            Some(&SessionChatBadge {
                unread: 2, // #2 + #5
                recently_active: true,
                latest_seq: 5,
            })
        );
        assert_eq!(
            badges_global.get("p2"),
            Some(&SessionChatBadge {
                unread: 1, // only #5 (cursor = 2)
                recently_active: true,
                latest_seq: 5,
            })
        );
        assert_eq!(
            badges_global.get("p3"),
            Some(&SessionChatBadge {
                unread: 0, // sent #5 itself
                recently_active: true,
                latest_seq: 5,
            })
        );
        assert_eq!(
            badges_global.get("p4"),
            Some(&SessionChatBadge {
                unread: 1, // #5 global broadcast
                recently_active: true,
                latest_seq: 5,
            })
        );
        assert!(!badges_global.contains_key("arch"));
        assert!(!badges_global.contains_key("trash"));
    }

    #[test]
    fn compute_session_chat_badges_marks_stale_messages_inactive_and_keeps_recent_read_active() {
        let now = Utc::now();
        let stale = now - chrono::Duration::seconds(DEFAULT_CHAT_ACTIVE_WINDOW_SECS + 60);
        let recent = now - chrono::Duration::seconds(10);

        let mk = |seq: u64, ts: DateTime<Utc>, from: &str, to: &str| ChatMessage {
            seq,
            ts,
            from_id: from.into(),
            from_title: from.into(),
            from_tool: "claude".into(),
            to_id: Some(to.into()),
            to_group: None,
            to_title: to.into(),
            reply_to: None,
            kind: ChatKind::Message,
            body: format!("m{seq}"),
            delivered: true,
        };

        let instances = vec![
            make_instance("p1", "p1", "claude", "/repo/1"),
            make_instance("p2", "p2", "claude", "/repo/2"),
            make_instance("p3", "p3", "claude", "/repo/3"),
            make_instance("p4", "p4", "claude", "/repo/4"),
        ];

        let messages = vec![
            // Stale message p1 -> p2: p2 hasn't read it (unread=1, recently_active=false),
            // p1 is sender with 0 unread and stale -> omitted from compact map.
            mk(1, stale, "p1", "p2"),
            // Stale message p3 -> p4: p4 HAS read it -> both p3 and p4 omitted.
            mk(2, stale, "p3", "p4"),
        ];
        let mut cursors = HashMap::new();
        cursors.insert("p4".to_string(), 2);

        let badges = compute_session_chat_badges_from_data(
            &instances,
            &messages,
            &cursors,
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        );
        assert!(!badges.contains_key("p1"));
        assert_eq!(
            badges.get("p2"),
            Some(&SessionChatBadge {
                unread: 1,
                recently_active: false,
                latest_seq: 1,
            })
        );
        assert!(!badges.contains_key("p3"));
        assert!(!badges.contains_key("p4"));

        // Recent message already read by every peer (seq <= min_cursor) MUST still
        // mark both sender and recipient `recently_active = true`.
        let recent_msgs = vec![mk(1, stale, "p1", "p2"), mk(2, recent, "p3", "p4")];
        let all_read: HashMap<String, u64> = ["p1", "p2", "p3", "p4"]
            .into_iter()
            .map(|id| (id.to_string(), 2))
            .collect();
        let badges_recent_read = compute_session_chat_badges_from_data(
            &instances,
            &recent_msgs,
            &all_read,
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        );
        assert!(!badges_recent_read.contains_key("p1"));
        assert!(!badges_recent_read.contains_key("p2"));
        assert_eq!(
            badges_recent_read.get("p3"),
            Some(&SessionChatBadge {
                unread: 0,
                recently_active: true,
                latest_seq: 2,
            })
        );
        assert_eq!(
            badges_recent_read.get("p4"),
            Some(&SessionChatBadge {
                unread: 0,
                recently_active: true,
                latest_seq: 2,
            })
        );
    }

    #[test]
    #[serial_test::serial]
    fn chat_activity_signature_changes_on_append_and_cursor_update() {
        let _app = isolate_app_dir();
        let profile = "chat-sig-test";
        let dir = get_profile_dir(profile).unwrap();

        let p1 = make_instance("sig-p1", "backend", "claude", "/repo/be");
        let p2 = make_instance("sig-p2", "frontend", "codex", "/repo/fe");
        let instances = vec![p1, p2];

        // Before any files exist: signature is valid with both entries None, badges empty.
        let sig0 = chat_activity_signature(profile).expect("profile dir should resolve");
        assert!(sig0.log.is_none());
        assert!(sig0.cursors.is_none());
        assert!(
            compute_session_chat_badges(profile, &instances, DEFAULT_CHAT_ACTIVE_WINDOW_SECS)
                .unwrap()
                .is_empty()
        );

        // First append changes `log` signature while `cursors` remains None.
        let m1 = append_message_in_dir(
            &dir,
            "sig-p1",
            "backend",
            "claude",
            Some("sig-p2".into()),
            None,
            "frontend".into(),
            None,
            ChatKind::Message,
            "hello".into(),
            true,
        )
        .unwrap();
        let sig1 = chat_activity_signature(profile).unwrap();
        assert_ne!(sig0, sig1);
        assert!(sig1.log.is_some());
        assert!(sig1.cursors.is_none());

        let badges1 =
            compute_session_chat_badges(profile, &instances, DEFAULT_CHAT_ACTIVE_WINDOW_SECS)
                .unwrap();
        assert_eq!(badges1.get("sig-p2").map(|b| b.unread), Some(1));
        assert_eq!(badges1.get("sig-p1").map(|b| b.recently_active), Some(true));

        // Second append changes `log` signature again.
        let m2 = append_message_in_dir(
            &dir,
            "sig-p1",
            "backend",
            "claude",
            Some("sig-p2".into()),
            None,
            "frontend".into(),
            None,
            ChatKind::Message,
            "follow up".into(),
            true,
        )
        .unwrap();
        let sig2 = chat_activity_signature(profile).unwrap();
        assert_ne!(sig1, sig2);
        assert_ne!(sig1.log, sig2.log);

        // Cursor update changes `cursors` signature while leaving `log` signature unchanged.
        mark_read(profile, "sig-p2", m1.seq).unwrap();
        let sig3 = chat_activity_signature(profile).unwrap();
        assert_ne!(sig2, sig3);
        assert_eq!(sig2.log, sig3.log);
        assert!(sig3.cursors.is_some());

        // Subsequent cursor update changes `cursors` signature again (atomic_write swaps inode).
        mark_read(profile, "sig-p2", m2.seq).unwrap();
        let sig4 = chat_activity_signature(profile).unwrap();
        assert_ne!(sig3, sig4);
        assert_eq!(sig3.log, sig4.log);
        assert_ne!(sig3.cursors, sig4.cursors);

        let badges_after_read =
            compute_session_chat_badges(profile, &instances, DEFAULT_CHAT_ACTIVE_WINDOW_SECS)
                .unwrap();
        assert_eq!(badges_after_read.get("sig-p2").map(|b| b.unread), Some(0));
        assert_eq!(
            badges_after_read.get("sig-p2").map(|b| b.recently_active),
            Some(true)
        );
    }

    #[test]
    fn reverse_chunked_badge_scan_handles_chunk_boundaries_large_bodies_and_min_live_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let now = Utc::now();
        let stale = now - chrono::Duration::seconds(DEFAULT_CHAT_ACTIVE_WINDOW_SECS + 120);
        let recent = now - chrono::Duration::seconds(20);

        let mut p1 = make_instance("p1", "api-1", "claude", "/repo/1");
        p1.group_path = "team \"alpha\"".into();
        let mut p2 = make_instance("p2", "api-2", "codex", "/repo/2");
        p2.group_path = "TEAM \"ALPHA\"".into();
        let mut archived = make_instance("arch", "old-api", "claude", "/repo/3");
        archived.group_path = "team \"alpha\"".into();
        archived.archive();
        let mut trashed = make_instance("trash", "gone", "claude", "/repo/4");
        trashed.trash();
        let instances = vec![p1, p2, archived, trashed];

        let big_body = "x".repeat(20_000);
        let messages = vec![
            // Stale global broadcast + stale group broadcast (should be ignored for caught-up live peers
            // even though `arch` has cursor 0 -> tests `min_live_cursor` separation).
            ChatMessage {
                seq: 1,
                ts: stale,
                from_id: "human".into(),
                from_title: "user".into(),
                from_tool: "tui".into(),
                to_id: None,
                to_group: None,
                to_title: "@all".into(),
                reply_to: None,
                kind: ChatKind::Broadcast,
                body: big_body.clone(),
                delivered: true,
            },
            ChatMessage {
                seq: 2,
                ts: stale,
                from_id: "human".into(),
                from_title: "user".into(),
                from_tool: "tui".into(),
                to_id: None,
                to_group: Some("team \"alpha\"".into()),
                to_title: "@group:team".into(),
                reply_to: None,
                kind: ChatKind::Broadcast,
                body: "stale group bc".into(),
                delivered: true,
            },
            // Stale direct message to archived session (cursor 0 -> still counted as unread).
            ChatMessage {
                seq: 3,
                ts: stale,
                from_id: "p1".into(),
                from_title: "api-1".into(),
                from_tool: "claude".into(),
                to_id: Some("arch".into()),
                to_group: None,
                to_title: "old-api".into(),
                reply_to: None,
                kind: ChatKind::Message,
                body: "for archived".into(),
                delivered: true,
            },
            // Recent oversized message from p1 -> p2 (> chunk size when chunk_size = 128).
            ChatMessage {
                seq: 4,
                ts: recent,
                from_id: "p1".into(),
                from_title: "api-1".into(),
                from_tool: "claude".into(),
                to_id: Some("p2".into()),
                to_group: None,
                to_title: "api-2".into(),
                reply_to: None,
                kind: ChatKind::Ask,
                body: big_body,
                delivered: true,
            },
            // Recent group broadcast with escaped quotes in `to_group`.
            ChatMessage {
                seq: 5,
                ts: recent,
                from_id: "p2".into(),
                from_title: "api-2".into(),
                from_tool: "codex".into(),
                to_id: None,
                to_group: Some("team \"alpha\"".into()),
                to_title: "@group".into(),
                reply_to: None,
                kind: ChatKind::Broadcast,
                body: "recent group ping".into(),
                delivered: true,
            },
        ];

        // Write without trailing newline on last line and mix CRLF to exercise boundary splitting.
        let mut raw = String::new();
        for (idx, m) in messages.iter().enumerate() {
            raw.push_str(&serde_json::to_string(m).unwrap());
            if idx == 1 {
                raw.push_str("\r\n");
            } else if idx + 1 < messages.len() {
                raw.push('\n');
            }
        }
        fs::write(chat_log_path_in(dir), raw).unwrap();

        let mut cursors = HashMap::new();
        cursors.insert("p1".to_string(), 3);
        cursors.insert("p2".to_string(), 3);
        write_cursors_to_dir(dir, &cursors).unwrap();

        let expected = compute_session_chat_badges_from_data(
            &instances,
            &messages,
            &cursors,
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
        );
        // Verify exact expectations:
        // - p1: unread 1 (#5 group bc; #1/#2 <= cursor 3), recently_active true, latest_seq 5
        // - p2: unread 1 (#4 direct; #5 self-sent, #1/#2 <= cursor 3), recently_active true, latest_seq 5
        // - arch: unread 1 (#3 direct; broadcasts ignored for archived), recently_active false, latest_seq 3
        assert_eq!(
            expected.get("p1"),
            Some(&SessionChatBadge {
                unread: 1,
                recently_active: true,
                latest_seq: 5,
            })
        );
        assert_eq!(
            expected.get("p2"),
            Some(&SessionChatBadge {
                unread: 1,
                recently_active: true,
                latest_seq: 5,
            })
        );
        assert_eq!(
            expected.get("arch"),
            Some(&SessionChatBadge {
                unread: 1,
                recently_active: false,
                latest_seq: 3,
            })
        );
        assert!(!expected.contains_key("trash"));

        let refs = instance_badge_target_refs(&instances);
        for chunk_size in [37usize, 128, 512, 4096, BADGE_SCAN_CHUNK_BYTES] {
            let got = compute_session_chat_badges_for_refs_in_dir(
                dir,
                &refs,
                now,
                DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
                chunk_size,
            )
            .unwrap();
            assert_eq!(got, expected, "mismatch for chunk_size={chunk_size}");
        }

        // Verify `ChatBadgeTarget::from_instance` skips trashed sessions and matches.
        let targets: Vec<ChatBadgeTarget> = instances
            .iter()
            .filter_map(ChatBadgeTarget::from_instance)
            .collect();
        assert_eq!(targets.len(), 3);
        let target_refs: Vec<BadgeTargetRef<'_>> = targets
            .iter()
            .map(|t| BadgeTargetRef {
                id: t.id.as_str(),
                group_path: t.group_path.as_str(),
                is_live: t.is_live,
            })
            .collect();
        let via_targets = compute_session_chat_badges_for_refs_in_dir(
            dir,
            &target_refs,
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
            128,
        )
        .unwrap();
        assert_eq!(via_targets, expected);
    }

    #[test]
    fn reverse_chunked_badge_scan_stops_early_when_all_peers_caught_up() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let now = Utc::now();
        let stale = now - chrono::Duration::seconds(DEFAULT_CHAT_ACTIVE_WINDOW_SECS + 300);
        let recent = now - chrono::Duration::seconds(5);

        let p1 = make_instance("p1", "be", "claude", "/repo/1");
        let p2 = make_instance("p2", "fe", "codex", "/repo/2");
        let instances = vec![p1, p2];

        // Put an older stale message #1 (with large body), a stale barrier #2 at cursor,
        // and a single recent #3 at the tail.
        let mut raw = String::new();
        for (seq, ts, from, to, body) in [
            (1u64, stale, "p1", "p2", "old ".repeat(2_000)),
            (2u64, stale, "p2", "p1", "barrier".to_string()),
            (3u64, recent, "p1", "p2", "fresh".to_string()),
        ] {
            let m = ChatMessage {
                seq,
                ts,
                from_id: from.into(),
                from_title: from.into(),
                from_tool: "claude".into(),
                to_id: Some(to.into()),
                to_group: None,
                to_title: to.into(),
                reply_to: None,
                kind: ChatKind::Message,
                body,
                delivered: true,
            };
            raw.push_str(&serde_json::to_string(&m).unwrap());
            raw.push('\n');
        }
        fs::write(chat_log_path_in(dir), raw).unwrap();

        let mut cursors = HashMap::new();
        cursors.insert("p1".to_string(), 2);
        cursors.insert("p2".to_string(), 2);
        write_cursors_to_dir(dir, &cursors).unwrap();

        let refs = instance_badge_target_refs(&instances);
        let badges = compute_session_chat_badges_for_refs_in_dir(
            dir,
            &refs,
            now,
            DEFAULT_CHAT_ACTIVE_WINDOW_SECS,
            512,
        )
        .unwrap();
        assert_eq!(
            badges.get("p2"),
            Some(&SessionChatBadge {
                unread: 1,
                recently_active: true,
                latest_seq: 3,
            })
        );
        assert_eq!(
            badges.get("p1"),
            Some(&SessionChatBadge {
                unread: 0,
                recently_active: true,
                latest_seq: 3,
            })
        );
    }

    #[test]
    #[serial_test::serial]
    fn current_tmux_session_name_reads_gato_mux_session_env_first() {
        let _env = EnvGuard::set(&[
            (crate::mux::GATO_MUX_SESSION_ENV, "aoe_native_12345678"),
            ("TMUX_PANE", ""),
        ]);
        assert_eq!(
            current_tmux_session_name().as_deref(),
            Some("aoe_native_12345678")
        );

        let _empty = EnvGuard::set(&[
            (crate::mux::GATO_MUX_SESSION_ENV, ""),
            (crate::mux::GATO_MUX_ENV, "native"),
            ("TMUX_PANE", "%99"),
        ]);
        assert_eq!(current_tmux_session_name(), None);
    }

    #[test]
    fn compaction_shrinks_log_when_bytes_exceed_cap_with_few_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // ~60 KiB body -> ~40 messages exceeds 2 MiB MAX_LOG_BYTES while staying
        // far below COMPACT_KEEP_MESSAGES (1500).
        let big_body = "x".repeat(60 * 1024);
        for i in 0..42 {
            append_message_in_dir(
                dir,
                "sender-1",
                "Sender",
                "claude",
                Some("recv-1".to_string()),
                None,
                "Recv".to_string(),
                None,
                ChatKind::Message,
                format!("{i}:{big_body}"),
                true,
            )
            .unwrap();
        }
        let log_path = chat_log_path_in(dir);
        let size = fs::metadata(&log_path).unwrap().len();
        assert!(
            size <= MAX_LOG_BYTES,
            "compaction must shrink chat.jsonl below MAX_LOG_BYTES even with <1500 messages (got {size} bytes)"
        );
        let remaining = read_messages_from_dir(dir).unwrap();
        assert!(!remaining.is_empty());
        assert_eq!(remaining.last().unwrap().seq, 42);
    }

    #[test]
    fn is_pid_alive_rejects_zero_and_overflow_pid() {
        assert!(!is_pid_alive(0));
        assert!(!is_pid_alive(u32::MAX));
        assert!(!is_pid_alive((i32::MAX as u32) + 1));
        assert!(is_pid_alive(std::process::id()));
    }
}
