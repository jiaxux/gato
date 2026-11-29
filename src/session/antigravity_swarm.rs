//! On-disk detection of active Antigravity CLI (`/swarm`) runs.
//!
//! When an Antigravity coordinator spawns swarm workers and parks on
//! `swarm_wait` (or answers a quick `"status"` query while workers continue
//! executing in the background), its own `Stop` hook writes `idle` and its
//! TUI drops back to the normal `? for shortcuts` composer footer. Gato uses
//! this module to detect that an Antigravity session still has an unfinished
//! swarm so premature `"Session finished"` / `Idle` notifications are
//! suppressed until the swarm actually finishes.
//!
//! # On-disk layout (verified against Antigravity CLI)
//!
//! `<agy_home>/brain/<coordinator_uuid>/.system_generated/swarm/`
//! - `members.json`: roster of members (`role`, `desired_state`, `phase`,
//!   `wake_mode`, `last_read_seq`, `last_nudged_seq`, `killed`,
//!   `conversation_id`).
//! - `board.jsonl`: append-only JSONL message log (`seq`, `agent`, `text`,
//!   `kind`).
//!
//! # Performance & caching
//!
//! - Non-Antigravity, SSH, archived, trashed, or stopped/dead sessions bail
//!   out immediately with **zero** syscalls.
//! - Non-swarm Antigravity sessions hit `stat(members.json)` (`ENOENT`) +
//!   a bounded negative `WORKER_ROOT_CACHE` lookup (~2 µs, zero opens/parses).
//! - Swarm Antigravity sessions hit a bounded `SWARM_STATUS_CACHE` keyed by
//!   `(agy_home, root_id)` and validated against `(len, mtime, ino)` of
//!   `members.json` and `board.jsonl` (zero opens/parses on unchanged polls;
//!   30 s TTL while active so staleness bounds decay naturally).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::session::{Instance, Status};

/// Maximum entries retained in each in-process cache before clearing.
const MAX_CACHE_ENTRIES: usize = 256;

/// Maximum bytes read from the head of a worker `transcript.jsonl` to resolve
/// its coordinator UUID (`sender=<uuid>` on step 0–1).
const WORKER_TRANSCRIPT_HEAD_BYTES: usize = 4 * 1024;

/// Maximum parent hops when tracing a worker-spawned helper back to the
/// coordinator's `.system_generated/swarm/members.json`.
const MAX_ROOT_RESOLVE_DEPTH: usize = 3;

/// Maximum bytes read from `members.json` (protects against corrupt huge files).
const MAX_MEMBERS_JSON_BYTES: u64 = 2 * 1024 * 1024;

/// Tail window read from `board.jsonl` via `SeekFrom::End`.
const BOARD_TAIL_BYTES: u64 = 16 * 1024;

/// Active cache entries re-evaluate staleness at least this often even if no
/// file metadata changes, so crashed/abandoned swarms decay cleanly to `false`.
const ACTIVE_CACHE_TTL: Duration = Duration::from_secs(30);

/// Staleness bound for members marked `"working"` (Rule 1 & Rule 2). Covers
/// long builds/tests while ensuring a crashed/SIGKILLed `agy` does not keep
/// notifications suppressed indefinitely.
const ACTIVE_STALE_TTL: Duration = Duration::from_secs(15 * 60);

/// Freshness bound for unread/nudged handoff gaps (Rule 2), bridging the
/// millisecond-to-second window between the last worker parking and the
/// coordinator waking up.
const HANDOFF_FRESH_TTL: Duration = Duration::from_secs(60);

/// Freshness bound for timer-parked workers (Rule 3, e.g. a worker sleeping on
/// `schedule` between checks without having posted a reply to its brief).
const TIMER_WORKER_TTL: Duration = Duration::from_secs(5 * 60);

/// Signature of a file's metadata used to skip re-reading unchanged files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileSig {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    ino: u64,
}

#[derive(Debug, Clone, Copy)]
struct CachedSwarmState {
    members_sig: FileSig,
    board_sig: Option<FileSig>,
    active: bool,
    evaluated_at: SystemTime,
    #[cfg(test)]
    parse_count: usize,
}

type WorkerRootCache = HashMap<(PathBuf, String), Option<String>>;

fn worker_root_cache() -> &'static Mutex<WorkerRootCache> {
    static CACHE: OnceLock<Mutex<WorkerRootCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn swarm_status_cache() -> &'static Mutex<HashMap<(PathBuf, String), CachedSwarmState>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), CachedSwarmState>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
fn cached_parse_count(agy_home: &Path, root_id: &str) -> usize {
    swarm_status_cache()
        .lock()
        .ok()
        .and_then(|g| {
            g.get(&(agy_home.to_path_buf(), root_id.to_string()))
                .map(|e| e.parse_count)
        })
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct MembersFile {
    #[serde(default)]
    members: HashMap<String, MemberEntry>,
}

#[derive(Deserialize)]
struct MemberEntry {
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    desired_state: String,
    #[serde(default)]
    phase: String,
    #[serde(default)]
    wake_mode: String,
    #[serde(default)]
    last_read_seq: u64,
    #[serde(default)]
    last_nudged_seq: u64,
    #[serde(default)]
    killed: bool,
}

#[derive(Deserialize)]
struct BoardTailEntry {
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    text: String,
}

/// Returns `true` when `tool` refers to the Antigravity CLI (`antigravity`,
/// `agy`, or `antigravity-*`, case-insensitive).
pub fn is_antigravity_tool(tool: &str) -> bool {
    let trimmed = tool.trim();
    trimmed.eq_ignore_ascii_case("antigravity")
        || trimmed.eq_ignore_ascii_case("agy")
        || trimmed
            .get(..12)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("antigravity-"))
}

/// Resolve Antigravity CLI's data root (`ANTIGRAVITY_APP_DATA_DIR`,
/// `ANTIGRAVITY_GEMINI_DIR`, or `~/.gemini/antigravity-cli`).
pub fn antigravity_cli_home() -> Option<PathBuf> {
    for var in ["ANTIGRAVITY_APP_DATA_DIR", "ANTIGRAVITY_GEMINI_DIR"] {
        if let Some(dir) = std::env::var_os(var) {
            if !dir.is_empty() {
                return Some(PathBuf::from(dir));
            }
        }
    }
    dirs::home_dir().map(|h| h.join(".gemini").join("antigravity-cli"))
}

/// Strict single-component identifier check preventing path traversal (`/`,
/// `\`, `..`, leading `.`, NUL, or control/whitespace characters).
fn is_valid_swarm_session_id(sid: &str) -> bool {
    !sid.is_empty()
        && sid.len() <= 128
        && !sid.starts_with('.')
        && !sid.contains("..")
        && sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Return `true` when `inst` is a local, live Antigravity session with an
/// unfinished `/swarm` currently active on disk.
///
/// Costs zero syscalls for non-Antigravity, SSH, archived, trashed, stopped,
/// deleting, or dead-pane sessions.
pub fn is_antigravity_swarm_active_for_instance(inst: &Instance) -> bool {
    if !instance_eligible_for_swarm_check(inst) {
        return false;
    }
    let Some(agy_home) = antigravity_cli_home() else {
        return false;
    };
    is_antigravity_swarm_active_for_instance_at(inst, &agy_home, SystemTime::now())
}

fn instance_eligible_for_swarm_check(inst: &Instance) -> bool {
    is_antigravity_tool(&inst.tool)
        && !inst.is_ssh()
        && !inst.is_archived()
        && !inst.is_trashed()
        && !inst.pane_dead_observed
        && !matches!(
            inst.status,
            Status::Stopped | Status::Deleting | Status::Error
        )
}

pub(crate) fn is_antigravity_swarm_active_for_instance_at(
    inst: &Instance,
    agy_home: &Path,
    now: SystemTime,
) -> bool {
    if !instance_eligible_for_swarm_check(inst) {
        return false;
    }
    let hook_sid = crate::hooks::read_hook_session_id(&inst.id);
    let sid = hook_sid
        .as_deref()
        .or(inst.agent_session_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(sid) = sid else {
        return false;
    };
    is_antigravity_swarm_active_at(agy_home, sid, now)
}

/// Path- and clock-injectable swarm activity check under `agy_home`.
pub fn is_antigravity_swarm_active_at(agy_home: &Path, session_id: &str, now: SystemTime) -> bool {
    let sid = session_id.trim();
    if !is_valid_swarm_session_id(sid) {
        return false;
    }
    let Some((root_id, members_path, members_sig)) = resolve_swarm_root_id(agy_home, sid) else {
        return false;
    };
    evaluate_swarm_dir(agy_home, &root_id, &members_path, members_sig, now)
}

fn stat_sig(path: &Path) -> Option<FileSig> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok()?;
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    Some(FileSig {
        len: meta.len(),
        modified,
        #[cfg(unix)]
        ino,
    })
}

fn swarm_members_path(agy_home: &Path, root_id: &str) -> PathBuf {
    agy_home
        .join("brain")
        .join(root_id)
        .join(".system_generated")
        .join("swarm")
        .join("members.json")
}

fn swarm_board_path(agy_home: &Path, root_id: &str) -> PathBuf {
    agy_home
        .join("brain")
        .join(root_id)
        .join(".system_generated")
        .join("swarm")
        .join("board.jsonl")
}

fn transcript_path(agy_home: &Path, conv_id: &str) -> PathBuf {
    agy_home
        .join("brain")
        .join(conv_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

/// Resolve `sid` to the coordinator UUID owning `.system_generated/swarm/members.json`.
///
/// Fast path: `sid` itself is the coordinator (1 `stat()`).
/// Fallback: `sid` is a swarm worker UUID (e.g. written by a legacy hook);
/// inspect the first 4 KiB of its `transcript.jsonl` to follow `sender=<uuid>`
/// up to `MAX_ROOT_RESOLVE_DEPTH` hops and cache the mapping.
fn resolve_swarm_root_id(agy_home: &Path, sid: &str) -> Option<(String, PathBuf, FileSig)> {
    let direct_path = swarm_members_path(agy_home, sid);
    if let Some(sig) = stat_sig(&direct_path) {
        return Some((sid.to_string(), direct_path, sig));
    }

    let cache_key = (agy_home.to_path_buf(), sid.to_string());
    if let Ok(guard) = worker_root_cache().lock() {
        if let Some(cached) = guard.get(&cache_key) {
            return match cached {
                Some(root_id) => {
                    let path = swarm_members_path(agy_home, root_id);
                    let sig = stat_sig(&path)?;
                    Some((root_id.clone(), path, sig))
                }
                None => None,
            };
        }
    }

    let mut current = sid.to_string();
    let mut visited: Vec<String> = vec![current.clone()];
    let mut saw_non_swarm_transcript = false;

    for hop in 0..MAX_ROOT_RESOLVE_DEPTH {
        let Some((parent_opt, settled_non_swarm)) =
            read_worker_parent_from_transcript(agy_home, &current)
        else {
            break;
        };
        if hop == 0 && settled_non_swarm {
            saw_non_swarm_transcript = true;
        }
        let Some(parent_id) = parent_opt else {
            break;
        };
        if !is_valid_swarm_session_id(&parent_id) || visited.contains(&parent_id) {
            break;
        }
        let candidate_path = swarm_members_path(agy_home, &parent_id);
        if let Some(sig) = stat_sig(&candidate_path) {
            insert_bounded(worker_root_cache(), cache_key, Some(parent_id.clone()));
            return Some((parent_id, candidate_path, sig));
        }
        visited.push(parent_id.clone());
        current = parent_id;
    }

    if saw_non_swarm_transcript {
        insert_bounded(worker_root_cache(), cache_key, None);
    }
    None
}

/// Inspect the first `WORKER_TRANSCRIPT_HEAD_BYTES` of `<conv_id>'s`
/// `transcript.jsonl` to see whether it was bootstrapped as a swarm worker.
///
/// Returns `None` if `transcript.jsonl` does not exist or is empty (so the
/// caller does not negatively cache a brand-new session yet). Otherwise
/// returns `Some((parent_uuid_opt, settled_non_swarm))`.
fn read_worker_parent_from_transcript(
    agy_home: &Path,
    conv_id: &str,
) -> Option<(Option<String>, bool)> {
    let path = transcript_path(agy_home, conv_id);
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; WORKER_TRANSCRIPT_HEAD_BYTES];
    let n = file.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    buf.truncate(n);
    let head = String::from_utf8_lossy(&buf);

    let looks_like_swarm_worker = head.contains("[swarm] new board message #")
        || head.contains("recorded on the board as #")
        || head.contains("Your assignment (recorded on the board");

    if looks_like_swarm_worker {
        if let Some(parent) = extract_valid_uuid_after(&head, "sender=", conv_id)
            .or_else(|| extract_valid_uuid_after(&head, "\"rootConversationId\":\"", conv_id))
            .or_else(|| extract_valid_uuid_after(&head, "\"rootConversationId\": \"", conv_id))
        {
            return Some((Some(parent), false));
        }
    }

    let newline_count = head.bytes().filter(|&b| b == b'\n').count();
    let settled_non_swarm = !looks_like_swarm_worker && (newline_count >= 2 || n >= 256);
    Some((None, settled_non_swarm))
}

fn extract_valid_uuid_after(haystack: &str, marker: &str, exclude_id: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(rel) = haystack[search_from..].find(marker) {
        let start = search_from + rel + marker.len();
        let rest = &haystack[start..];
        let cand: String = rest
            .chars()
            .take(36)
            .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
            .collect();
        if cand.len() == 36 && cand != exclude_id && uuid::Uuid::parse_str(&cand).is_ok() {
            return Some(cand);
        }
        search_from = start;
    }
    None
}

fn insert_bounded<K: Eq + std::hash::Hash, V>(cache: &Mutex<HashMap<K, V>>, key: K, val: V) {
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(key, val);
    }
}

fn evaluate_swarm_dir(
    agy_home: &Path,
    root_id: &str,
    members_path: &Path,
    members_sig: FileSig,
    now: SystemTime,
) -> bool {
    let board_path = swarm_board_path(agy_home, root_id);
    let board_sig = stat_sig(&board_path);
    let cache_key = (agy_home.to_path_buf(), root_id.to_string());

    if let Ok(guard) = swarm_status_cache().lock() {
        if let Some(entry) = guard.get(&cache_key) {
            let sigs_match = entry.members_sig == members_sig && entry.board_sig == board_sig;
            let ttl_ok = !entry.active
                || now
                    .duration_since(entry.evaluated_at)
                    .is_ok_and(|age| age < ACTIVE_CACHE_TTL);
            if sigs_match && ttl_ok {
                return entry.active;
            }
        }
    }

    #[cfg(test)]
    let prev_parse_count = cached_parse_count(agy_home, root_id);

    let active = evaluate_swarm_uncached(
        agy_home,
        members_path,
        members_sig,
        &board_path,
        board_sig,
        now,
    );

    insert_bounded(
        swarm_status_cache(),
        cache_key,
        CachedSwarmState {
            members_sig,
            board_sig,
            active,
            evaluated_at: now,
            #[cfg(test)]
            parse_count: prev_parse_count + 1,
        },
    );
    active
}

fn evaluate_swarm_uncached(
    agy_home: &Path,
    members_path: &Path,
    members_sig: FileSig,
    board_path: &Path,
    board_sig: Option<FileSig>,
    now: SystemTime,
) -> bool {
    let Some(members_file) = read_members_file(members_path) else {
        return false;
    };

    let mut coordinator: Option<(&str, &MemberEntry)> = None;
    let mut real_workers: Vec<(&str, &MemberEntry)> = Vec::new();

    for (name, entry) in &members_file.members {
        if !is_live_member(entry) {
            continue;
        }
        if is_coordinator(name, entry) {
            coordinator = Some((name.as_str(), entry));
        } else if !is_background_helper(name) {
            real_workers.push((name.as_str(), entry));
        }
    }

    // Rule 0: No live real workers remain (only coordinator + optional monitor/narrator).
    if real_workers.is_empty() {
        return false;
    }

    let latest_swarm_mtime = match board_sig {
        Some(b) if b.modified > members_sig.modified => b.modified,
        _ => members_sig.modified,
    };

    // Rule 1: At least one live real worker has `wake_mode == "working"`.
    let working_workers: Vec<(&str, &MemberEntry)> = real_workers
        .iter()
        .copied()
        .filter(|(_, m)| m.wake_mode.eq_ignore_ascii_case("working"))
        .collect();
    if !working_workers.is_empty() {
        if is_fresh(latest_swarm_mtime, now, ACTIVE_STALE_TTL) {
            return true;
        }
        return working_workers.iter().any(|(_, m)| {
            transcript_is_fresh(agy_home, &m.conversation_id, now, ACTIVE_STALE_TTL)
        });
    }

    // Rule 2: Coordinator is actively working while real workers are live, OR
    // a recent (<= 60s) board message / nudge handoff is in flight.
    let mut board_tail_cache: Option<Vec<BoardTailEntry>> = None;
    if let Some((_, coord)) = coordinator {
        if coord.wake_mode.eq_ignore_ascii_case("working") {
            if is_fresh(latest_swarm_mtime, now, ACTIVE_STALE_TTL)
                || transcript_is_fresh(agy_home, &coord.conversation_id, now, ACTIVE_STALE_TTL)
            {
                return true;
            }
            return false;
        }
    }

    if let Some(b_sig) = board_sig {
        if is_fresh(b_sig.modified, now, HANDOFF_FRESH_TTL) {
            if let Some((_, coord)) = coordinator {
                if coord.last_nudged_seq > coord.last_read_seq {
                    return true;
                }
            }
            if real_workers
                .iter()
                .any(|(_, w)| w.last_nudged_seq > w.last_read_seq)
            {
                return true;
            }

            let tail = read_board_tail(board_path);
            if let (Some((_, coord)), Some(last)) = (coordinator, tail.last()) {
                if last.seq > coord.last_read_seq && !is_coordinator_done_post(last) {
                    return true;
                }
            }
            board_tail_cache = Some(tail);
        }
    }

    // Rule 3: Timer-parked worker (e.g. sleeping on `schedule` without having
    // posted any reply since its brief/mention in the current wave).
    if board_sig.is_none() {
        return false;
    }
    let tail = board_tail_cache.unwrap_or_else(|| read_board_tail(board_path));
    let Some(latest_post) = tail.last() else {
        return false;
    };
    if is_coordinator_done_post(latest_post) {
        return false;
    }

    let wave_start_seq = tail
        .iter()
        .rev()
        .find(|entry| is_coordinator_done_post(entry))
        .map(|entry| entry.seq)
        .unwrap_or(0);

    for (name, member) in &real_workers {
        let mut last_assigned_seq = 0u64;
        let mut last_worker_post_seq = 0u64;

        for entry in tail.iter().filter(|e| e.seq > wave_start_seq) {
            if entry.agent.eq_ignore_ascii_case(name) {
                last_worker_post_seq = last_worker_post_seq.max(entry.seq);
            } else if !is_background_helper(&entry.agent)
                && !is_done_prefixed(&entry.text)
                && mentions_member(&entry.text, name)
            {
                last_assigned_seq = last_assigned_seq.max(entry.seq);
            }
        }

        if last_assigned_seq > 0 && last_worker_post_seq < last_assigned_seq {
            let worker_fresh = match transcript_sig(agy_home, &member.conversation_id) {
                Some(sig) => is_fresh(sig.modified, now, TIMER_WORKER_TTL),
                None => is_fresh(latest_swarm_mtime, now, TIMER_WORKER_TTL),
            };
            if worker_fresh {
                return true;
            }
        }
    }

    false
}

fn is_live_member(m: &MemberEntry) -> bool {
    !m.killed
        && !m.phase.eq_ignore_ascii_case("KILLED")
        && !m.phase.eq_ignore_ascii_case("STOPPED")
        && !m.desired_state.eq_ignore_ascii_case("KILLED")
        && !m.desired_state.eq_ignore_ascii_case("STOPPED")
}

fn is_coordinator(name: &str, m: &MemberEntry) -> bool {
    m.role.eq_ignore_ascii_case("coordinator") || name.eq_ignore_ascii_case("coordinator")
}

fn is_background_helper(name: &str) -> bool {
    name.eq_ignore_ascii_case("monitor") || name.eq_ignore_ascii_case("narrator")
}

fn is_done_prefixed(text: &str) -> bool {
    text.trim_start()
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[done]"))
}

fn is_coordinator_done_post(entry: &BoardTailEntry) -> bool {
    entry.agent.eq_ignore_ascii_case("coordinator") && is_done_prefixed(&entry.text)
}

fn is_fresh(ts: SystemTime, now: SystemTime, max_age: Duration) -> bool {
    now.duration_since(ts)
        .map(|age| age <= max_age)
        .unwrap_or(true)
}

fn transcript_sig(agy_home: &Path, conv_id: &str) -> Option<FileSig> {
    if !is_valid_swarm_session_id(conv_id) {
        return None;
    }
    stat_sig(&transcript_path(agy_home, conv_id))
}

fn transcript_is_fresh(agy_home: &Path, conv_id: &str, now: SystemTime, max_age: Duration) -> bool {
    transcript_sig(agy_home, conv_id).is_some_and(|sig| is_fresh(sig.modified, now, max_age))
}

fn read_members_file(path: &Path) -> Option<MembersFile> {
    let file = File::open(path).ok()?;
    let mut raw = String::new();
    file.take(MAX_MEMBERS_JSON_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    serde_json::from_str(&raw).ok()
}

/// Read the last `BOARD_TAIL_BYTES` of `board.jsonl` via `SeekFrom::End`,
/// discarding any partial leading line and parsing complete JSONL objects.
fn read_board_tail(path: &Path) -> Vec<BoardTailEntry> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 {
        return Vec::new();
    }

    let start = len.saturating_sub(BOARD_TAIL_BYTES);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let slice = if start > 0 {
        match text.find('\n') {
            Some(pos) => &text[pos + 1..],
            // Single massive final line exceeding BOARD_TAIL_BYTES: fall back to
            // attempting a parse of the whole buffer if it starts with '{'.
            None => text.as_ref(),
        }
    } else {
        text.as_ref()
    };

    let mut entries = Vec::new();
    for line in slice.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<BoardTailEntry>(trimmed) {
            entries.push(entry);
        }
    }
    entries
}

/// Match `@<name>` as a standalone mention token (case-insensitive on `name`),
/// ignoring email addresses (`foo@name`) and longer prefixes (`@name-2`).
fn mentions_member(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let needle = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let boundary_before = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || matches!(bytes[i - 1], b'_' | b'-' | b'.'));
            let end = i + 1 + needle.len();
            if boundary_before && end <= bytes.len() {
                let candidate = &bytes[i + 1..end];
                let boundary_after = end == bytes.len()
                    || !(bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-'));
                if boundary_after && candidate.eq_ignore_ascii_case(needle) {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    const COORD_UUID: &str = "59d4a3b6-29a4-42ff-9acb-2e0119e4338c";
    const WORKER_A_UUID: &str = "11726f8e-12e5-4137-a266-59ff44ea75ca";
    const WORKER_B_UUID: &str = "bf102cf3-43c2-4461-9d00-9687614cee6d";
    const HELPER_UUID: &str = "64b0b129-65c2-4a22-8c84-7c311c0c88d7";

    fn write_swarm_files(
        root: &Path,
        coord_id: &str,
        members_json: &serde_json::Value,
        board_lines: &[serde_json::Value],
    ) {
        let swarm_dir = root
            .join("brain")
            .join(coord_id)
            .join(".system_generated")
            .join("swarm");
        fs::create_dir_all(&swarm_dir).unwrap();
        fs::write(
            swarm_dir.join("members.json"),
            serde_json::to_string_pretty(members_json).unwrap(),
        )
        .unwrap();
        if !board_lines.is_empty() {
            let mut body = String::new();
            for line in board_lines {
                body.push_str(&serde_json::to_string(line).unwrap());
                body.push('\n');
            }
            fs::write(swarm_dir.join("board.jsonl"), body).unwrap();
        }
    }

    fn write_transcript(root: &Path, conv_id: &str, content: &str) {
        let logs_dir = root
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        fs::write(logs_dir.join("transcript.jsonl"), content).unwrap();
    }

    fn member_obj(
        conv_id: &str,
        role: &str,
        phase: &str,
        wake_mode: &str,
        killed: bool,
        last_read_seq: u64,
        last_nudged_seq: u64,
    ) -> serde_json::Value {
        json!({
            "conversation_id": conv_id,
            "role": role,
            "desired_state": if killed { "KILLED" } else { "RUNNING" },
            "phase": phase,
            "wake_mode": wake_mode,
            "wait_since": last_read_seq,
            "last_read_seq": last_read_seq,
            "last_nudged_seq": last_nudged_seq,
            "killed": killed
        })
    }

    #[test]
    fn is_antigravity_tool_recognizes_aliases() {
        assert!(is_antigravity_tool("antigravity"));
        assert!(is_antigravity_tool("Antigravity"));
        assert!(is_antigravity_tool("agy"));
        assert!(is_antigravity_tool(" AGY "));
        assert!(is_antigravity_tool("antigravity-pro"));
        assert!(!is_antigravity_tool("claude"));
        assert!(!is_antigravity_tool("codex"));
        assert!(!is_antigravity_tool("gemini"));
        assert!(!is_antigravity_tool(""));
    }

    #[test]
    fn active_working_worker_returns_true_even_when_coordinator_parked() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 10, 10),
                "worker-a": member_obj(WORKER_A_UUID, "worker", "RUNNING", "working", false, 10, 10),
                "monitor": member_obj(HELPER_UUID, "worker", "RUNNING", "mentions", false, 10, 10),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &members, &[]);
        assert!(is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            SystemTime::now()
        ));
    }

    #[test]
    fn killed_worker_retaining_working_wake_mode_returns_false() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 12, 12),
                // Antigravity leaves `"wake_mode": "working"` on killed workers.
                "old-worker": member_obj(WORKER_A_UUID, "worker", "KILLED", "working", true, 12, 12),
                "monitor": member_obj(HELPER_UUID, "worker", "RUNNING", "anything", false, 12, 12),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &members, &[]);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            SystemTime::now()
        ));
    }

    #[test]
    fn finished_swarm_with_unkilled_workers_and_coordinator_done_returns_false() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 69, 69),
                "rebrander": member_obj(WORKER_A_UUID, "worker", "RUNNING", "mentions", false, 64, 64),
                "verifier": member_obj(WORKER_B_UUID, "worker", "RUNNING", "mentions", false, 68, 68),
                "monitor": member_obj(HELPER_UUID, "worker", "RUNNING", "anything", false, 69, 69),
            }
        });
        let board = vec![
            json!({"seq": 67, "agent": "rebrander", "text": "@verifier [done] done"}),
            json!({"seq": 68, "agent": "verifier", "text": "@coordinator [done] verified"}),
            json!({"seq": 69, "agent": "coordinator", "text": "[done] All verified and shipped."}),
        ];
        write_swarm_files(tmp.path(), COORD_UUID, &members, &board);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            SystemTime::now()
        ));
    }

    #[test]
    fn finished_swarm_without_coordinator_done_when_all_workers_replied_returns_false() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 22, 22),
                "scout": member_obj(WORKER_A_UUID, "worker", "RUNNING", "mentions", false, 21, 21),
            }
        });
        let board = vec![
            json!({"seq": 21, "agent": "coordinator", "kind": "brief", "text": "@scout investigate foo"}),
            // Worker answered without a literal `[done]` marker, and coordinator read #22 & parked.
            json!({"seq": 22, "agent": "scout", "text": "@coordinator Here are my findings."}),
        ];
        write_swarm_files(tmp.path(), COORD_UUID, &members, &board);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            SystemTime::now()
        ));
    }

    #[test]
    fn handoff_unread_nudge_between_worker_parking_and_coordinator_waking_returns_true() {
        let tmp = TempDir::new().unwrap();
        // Worker posted #50 and parked, coordinator hasn't read #50 yet (`last_read_seq = 49`).
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 49, 49),
                "worker-a": member_obj(WORKER_A_UUID, "worker", "RUNNING", "mentions", false, 50, 50),
            }
        });
        let board = vec![
            json!({"seq": 49, "agent": "coordinator", "kind": "brief", "text": "@worker-a do task"}),
            json!({"seq": 50, "agent": "worker-a", "text": "@coordinator [done] finished task"}),
        ];
        write_swarm_files(tmp.path(), COORD_UUID, &members, &board);
        assert!(is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            SystemTime::now()
        ));
        // Once >60s pass without coordinator waking, handoff gap expires cleanly.
        let later = SystemTime::now() + Duration::from_secs(90);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            later
        ));
    }

    #[test]
    fn timer_parked_worker_with_unanswered_brief_returns_true_while_fresh_and_decays_when_stale() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 121, 121),
                "peer-watcher": member_obj(WORKER_A_UUID, "worker", "RUNNING", "mentions", false, 121, 121),
            }
        });
        let board = vec![
            json!({"seq": 120, "agent": "coordinator", "text": "[done] Earlier wave complete."}),
            json!({"seq": 121, "agent": "coordinator", "kind": "brief", "text": "@peer-watcher wait on schedule timer"}),
        ];
        write_swarm_files(tmp.path(), COORD_UUID, &members, &board);
        write_transcript(tmp.path(), WORKER_A_UUID, "{\"step_index\":0}\n");

        let now = SystemTime::now();
        assert!(is_antigravity_swarm_active_at(tmp.path(), COORD_UUID, now));

        // After >5 minutes without any transcript or board update, expires cleanly.
        let stale = now + Duration::from_secs(6 * 60);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            stale
        ));
    }

    #[test]
    fn monitor_and_narrator_working_alone_are_ignored() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 30, 30),
                "monitor": member_obj(HELPER_UUID, "worker", "RUNNING", "working", false, 30, 30),
                "narrator": member_obj(WORKER_B_UUID, "worker", "RUNNING", "working", false, 30, 30),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &members, &[]);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            SystemTime::now()
        ));
    }

    #[test]
    fn stale_crashed_swarm_over_15_minutes_returns_false() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 10, 10),
                "crashed-worker": member_obj(WORKER_A_UUID, "worker", "RUNNING", "working", false, 10, 10),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &members, &[]);
        write_transcript(tmp.path(), WORKER_A_UUID, "{\"step_index\":0}\n");

        // Fresh at t=0
        let now = SystemTime::now();
        assert!(is_antigravity_swarm_active_at(tmp.path(), COORD_UUID, now));

        // Stale after >15 minutes with no members.json / board.jsonl / transcript updates
        let crashed_future = now + Duration::from_secs(16 * 60);
        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            crashed_future
        ));
    }

    #[test]
    fn worker_uuid_resolves_to_coordinator_swarm_and_rejects_path_traversal() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 153, 153),
                "agy-swarm-notif": member_obj(WORKER_A_UUID, "worker", "RUNNING", "working", false, 153, 153),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &members, &[]);

        // Worker brain dir has no swarm/ subdir, only transcript.jsonl referencing coordinator UUID.
        let worker_transcript = format!(
            "{{\"step_index\":0,\"content\":\"[swarm] new board message #153\"}}\n\
             {{\"step_index\":1,\"content\":\"[Message] sender={COORD_UUID} priority=HIGH content=You have just started. Your assignment (recorded on the board as #153 for @agy-swarm-notif):\"}}\n"
        );
        write_transcript(tmp.path(), WORKER_A_UUID, &worker_transcript);

        let now = SystemTime::now();
        assert!(
            is_antigravity_swarm_active_at(tmp.path(), WORKER_A_UUID, now),
            "worker UUID must resolve back to coordinator's active swarm"
        );

        // Path traversal / invalid session IDs must fail closed immediately.
        for bad in [
            "",
            "../etc/passwd",
            "foo/bar",
            "foo\\bar",
            ".hidden",
            "a\0b",
            "id with spaces",
        ] {
            assert!(
                !is_antigravity_swarm_active_at(tmp.path(), bad, now),
                "must reject unsafe session id {bad:?}"
            );
        }
    }

    #[test]
    fn cache_hits_on_unchanged_stat_and_invalidates_on_file_update() {
        let tmp = TempDir::new().unwrap();
        let active_members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 5, 5),
                "worker-a": member_obj(WORKER_A_UUID, "worker", "RUNNING", "working", false, 5, 5),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &active_members, &[]);

        let now = SystemTime::now();
        assert!(is_antigravity_swarm_active_at(tmp.path(), COORD_UUID, now));
        assert_eq!(cached_parse_count(tmp.path(), COORD_UUID), 1);

        // Repeat poll with identical stat signature within 30s TTL must hit cache.
        assert!(is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            now + Duration::from_secs(5)
        ));
        assert_eq!(
            cached_parse_count(tmp.path(), COORD_UUID),
            1,
            "unchanged stat within TTL must not re-parse members.json"
        );

        // Updating members.json (distinct length/mtime) invalidates the cache immediately.
        let finished_members = json!({
            "title": "finished swarm wave",
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 6, 6),
                "worker-a": member_obj(WORKER_A_UUID, "worker", "KILLED", "working", true, 6, 6),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &finished_members, &[]);

        assert!(!is_antigravity_swarm_active_at(
            tmp.path(),
            COORD_UUID,
            now + Duration::from_secs(6)
        ));
        assert_eq!(
            cached_parse_count(tmp.path(), COORD_UUID),
            2,
            "modified members.json must invalidate cache"
        );
    }

    #[test]
    fn instance_gate_filters_non_antigravity_ssh_and_inactive_sessions() {
        let tmp = TempDir::new().unwrap();
        let members = json!({
            "members": {
                "coordinator": member_obj(COORD_UUID, "coordinator", "RUNNING", "mentions", false, 10, 10),
                "worker-a": member_obj(WORKER_A_UUID, "worker", "RUNNING", "working", false, 10, 10),
            }
        });
        write_swarm_files(tmp.path(), COORD_UUID, &members, &[]);
        let now = SystemTime::now();

        let mut inst = Instance::new("agy-session", "/tmp/project");
        inst.tool = "antigravity".to_string();
        inst.status = Status::Idle;
        inst.agent_session_id = Some(COORD_UUID.to_string());
        assert!(is_antigravity_swarm_active_for_instance_at(
            &inst,
            tmp.path(),
            now
        ));

        // Non-Antigravity tool returns false immediately.
        let mut claude = inst.clone();
        claude.tool = "claude".to_string();
        assert!(!is_antigravity_swarm_active_for_instance_at(
            &claude,
            tmp.path(),
            now
        ));

        // Stopped / Error / Dead pane / Archived / Trashed return false immediately.
        let mut errored = inst.clone();
        errored.status = Status::Error;
        assert!(!is_antigravity_swarm_active_for_instance_at(
            &errored,
            tmp.path(),
            now
        ));

        let mut stopped = inst.clone();
        stopped.status = Status::Stopped;
        assert!(!is_antigravity_swarm_active_for_instance_at(
            &stopped,
            tmp.path(),
            now
        ));

        let mut archived = inst.clone();
        archived.archive();
        assert!(!is_antigravity_swarm_active_for_instance_at(
            &archived,
            tmp.path(),
            now
        ));

        let mut trashed = inst.clone();
        trashed.trash();
        assert!(!is_antigravity_swarm_active_for_instance_at(
            &trashed,
            tmp.path(),
            now
        ));
    }

    #[test]
    fn mentions_member_enforces_token_boundaries() {
        assert!(mentions_member("@worker-a please do X", "worker-a"));
        assert!(mentions_member("ping @WORKER-A!", "worker-a"));
        assert!(!mentions_member("email user@worker-a.com", "worker-a"));
        assert!(!mentions_member("ping @worker-a-2 please", "worker-a"));
    }
}
