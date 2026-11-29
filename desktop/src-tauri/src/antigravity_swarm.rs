//! Antigravity (`/swarm`) active-swarm detector for standalone Gato Desktop.
//!
//! Mirrors `src/session/antigravity_swarm.rs` so offline/disk-fallback session
//! reads (`bridge::read_sessions_from_disk`) also populate `GatoSession.swarm_active`
//! accurately without touching live terminal PTYs.
//!
//! Design highlights:
//! - Zero syscalls for non-Antigravity or Remote SSH sessions.
//! - Live `/tmp/aoe-hooks-<euid>/<session_id>/session_id` lookup with safe-ID &
//!   Unix ownership validation, falling back to persisted `agent_session_id`.
//! - Worker-UUID -> Coordinator-UUID resolution (depth <= 3 via `sender=` in
//!   the first 4 KiB of `transcript.jsonl`).
//! - Rules 0–3 on `.system_generated/swarm/{members.json, board.jsonl}` with
//!   bounded O(1) `(len, mtime_ns, ino)` stat-signature caching (cap 256,
//!   30s active TTL so stalled/crashed swarms expire cleanly).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

const WORKER_STALE_SECS: u64 = 15 * 60;
const HANDOFF_WINDOW_SECS: u64 = 60;
const UNANSWERED_BRIEF_WINDOW_SECS: u64 = 5 * 60;
const ACTIVE_CACHE_TTL_SECS: u64 = 30;
const MAX_CACHE_ENTRIES: usize = 256;
const BOARD_TAIL_BYTES: u64 = 16 * 1024;
const TRANSCRIPT_HEAD_BYTES: u64 = 4 * 1024;
const MAX_ROOT_RESOLVE_DEPTH: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileSig {
    len: u64,
    mtime_ns: u128,
    ino: u64,
}

#[derive(Debug, Clone)]
struct CachedSwarmStatus {
    members_sig: Option<FileSig>,
    board_sig: Option<FileSig>,
    active: bool,
    checked_at: SystemTime,
}

type CacheKey = (PathBuf, String);

fn worker_root_cache() -> &'static Mutex<HashMap<CacheKey, String>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn swarm_status_cache() -> &'static Mutex<HashMap<CacheKey, CachedSwarmStatus>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, CachedSwarmStatus>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear internal caches (intended for deterministic tests).
#[cfg(test)]
pub fn clear_caches() {
    if let Ok(mut map) = worker_root_cache().lock() {
        map.clear();
    }
    if let Ok(mut map) = swarm_status_cache().lock() {
        map.clear();
    }
}

/// True for Antigravity tool identifiers (`antigravity`, `agy`, `antigravity-*`).
pub fn is_antigravity_tool(tool: &str) -> bool {
    let lower = tool.trim().to_ascii_lowercase();
    lower == "antigravity" || lower == "agy" || lower.starts_with("antigravity-")
}

/// Strict safe identifier validation (prevents path traversal via `/`, `\`, `..`, NUL).
fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn default_agy_home() -> Option<PathBuf> {
    for var in ["ANTIGRAVITY_APP_DATA_DIR", "ANTIGRAVITY_GEMINI_DIR"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    dirs::home_dir().map(|h| h.join(".gemini").join("antigravity-cli"))
}

#[cfg(unix)]
pub(crate) fn read_live_hook_session_id(session_id: &str) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    if !is_safe_id(session_id) {
        return None;
    }
    let euid = unsafe { libc::geteuid() };
    let inst_dir = PathBuf::from(format!("/tmp/aoe-hooks-{euid}")).join(session_id);
    let dir_meta = fs::symlink_metadata(&inst_dir).ok()?;
    if !dir_meta.file_type().is_dir() || dir_meta.uid() != euid {
        return None;
    }
    let file_path = inst_dir.join("session_id");
    let file_meta = fs::symlink_metadata(&file_path).ok()?;
    if !file_meta.file_type().is_file() || file_meta.uid() != euid {
        return None;
    }
    let mut file = File::open(&file_path).ok()?;
    let mut buf = Vec::with_capacity(64);
    file.by_ref().take(256).read_to_end(&mut buf).ok()?;
    let trimmed = std::str::from_utf8(&buf).ok()?.trim();
    if is_safe_id(trimmed) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[cfg(not(unix))]
pub(crate) fn read_live_hook_session_id(_session_id: &str) -> Option<String> {
    None
}

fn stat_file_sig_and_mtime(path: &Path) -> Option<(FileSig, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
    let mtime_ns = mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;

    Some((
        FileSig {
            len: meta.len(),
            mtime_ns,
            ino,
        },
        mtime,
    ))
}

pub(crate) fn extract_sender_id_from_transcript_head(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(TRANSCRIPT_HEAD_BYTES as usize);
    file.take(TRANSCRIPT_HEAD_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8_lossy(&buf);

    let mut search_from = 0;
    while let Some(rel_idx) = text[search_from..].find("sender=") {
        let val_start = search_from + rel_idx + "sender=".len();
        let rest = &text[val_start..];
        let val_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        let candidate = &rest[..val_len];
        search_from = val_start + val_len;
        if candidate.is_empty() || candidate.eq_ignore_ascii_case("system") {
            continue;
        }
        if is_safe_id(candidate) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Resolve a coordinator or worker conversation ID to the root swarm
/// coordinator UUID (the directory that owns `.system_generated/swarm/members.json`).
/// Follows `sender=<uuid>` in the first 4 KiB of `transcript.jsonl` up to
/// [`MAX_ROOT_RESOLVE_DEPTH`] hops.
pub fn resolve_swarm_root_id(agy_home: &Path, sid: &str) -> Option<String> {
    let sid = sid.trim();
    if !is_safe_id(sid) {
        return None;
    }

    let brain_root = agy_home.join("brain");
    let direct_members = brain_root
        .join(sid)
        .join(".system_generated")
        .join("swarm")
        .join("members.json");
    if direct_members.is_file() {
        return Some(sid.to_string());
    }

    let cache_key = (agy_home.to_path_buf(), sid.to_string());
    if let Ok(map) = worker_root_cache().lock() {
        if let Some(root) = map.get(&cache_key) {
            return Some(root.clone());
        }
    }

    let mut current = sid.to_string();
    for _ in 0..MAX_ROOT_RESOLVE_DEPTH {
        let transcript = brain_root
            .join(&current)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let parent = extract_sender_id_from_transcript_head(&transcript)?;
        if parent == current {
            return None;
        }
        let candidate_members = brain_root
            .join(&parent)
            .join(".system_generated")
            .join("swarm")
            .join("members.json");
        if candidate_members.is_file() {
            if let Ok(mut map) = worker_root_cache().lock() {
                if map.len() >= MAX_CACHE_ENTRIES {
                    map.clear();
                }
                map.insert(cache_key, parent.clone());
            }
            return Some(parent);
        }
        current = parent;
    }

    None
}

#[derive(Debug, Deserialize)]
struct MembersFile {
    #[serde(default)]
    members: HashMap<String, SwarmMember>,
}

#[derive(Debug, Deserialize)]
struct SwarmMember {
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

impl SwarmMember {
    fn is_live(&self) -> bool {
        !self.killed
            && !self.phase.eq_ignore_ascii_case("KILLED")
            && !self.phase.eq_ignore_ascii_case("STOPPED")
            && !self.desired_state.eq_ignore_ascii_case("KILLED")
    }
}

#[derive(Debug, Deserialize)]
struct BoardPost {
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    kind: Option<String>,
}

fn read_board_tail_posts(board_path: &Path) -> Vec<BoardPost> {
    let Ok(mut file) = File::open(board_path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let len = meta.len();
    let truncated = len > BOARD_TAIL_BYTES;
    if truncated
        && file
            .seek(SeekFrom::End(-(BOARD_TAIL_BYTES as i64)))
            .is_err()
    {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(len.min(BOARD_TAIL_BYTES) as usize);
    if file.take(BOARD_TAIL_BYTES).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&buf);
    let slice = if truncated {
        match raw.find('\n') {
            Some(idx) => &raw[idx + 1..],
            None => "",
        }
    } else {
        raw.as_ref()
    };

    let mut posts = Vec::new();
    for line in slice.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(post) = serde_json::from_str::<BoardPost>(trimmed) {
            posts.push(post);
        }
    }
    posts
}

fn age_since(now: SystemTime, then: SystemTime) -> Duration {
    now.duration_since(then).unwrap_or(Duration::ZERO)
}

fn is_mention_boundary(ch: Option<u8>) -> bool {
    match ch {
        None => true,
        Some(b) => !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
    }
}

fn text_mentions_agent(text: &str, name: &str) -> bool {
    let needle = format!("@{name}");
    let bytes = text.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(pos) = text[start..].find(&needle) {
        let abs = start + pos;
        let before = abs.checked_sub(1).and_then(|i| bytes.get(i).copied());
        let after = bytes.get(abs + nlen).copied();
        if is_mention_boundary(before) && is_mention_boundary(after) {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn is_coordinator_done_post(post: &BoardPost) -> bool {
    post.agent.eq_ignore_ascii_case("coordinator")
        && post
            .text
            .trim_start()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("[done]"))
}

fn evaluate_swarm_active_uncached(
    agy_home: &Path,
    members_path: &Path,
    members_mtime: SystemTime,
    board_path: &Path,
    board_mtime: Option<SystemTime>,
    now: SystemTime,
) -> bool {
    let Ok(raw) = fs::read_to_string(members_path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<MembersFile>(&raw) else {
        return false;
    };

    let mut coordinator: Option<&SwarmMember> = None;
    let mut real_workers: Vec<(&str, &SwarmMember)> = Vec::new();

    for (name, member) in &parsed.members {
        if !member.is_live() {
            continue;
        }
        if member.role.eq_ignore_ascii_case("coordinator")
            || name.eq_ignore_ascii_case("coordinator")
        {
            coordinator = Some(member);
            continue;
        }
        if name.eq_ignore_ascii_case("monitor") || name.eq_ignore_ascii_case("narrator") {
            continue;
        }
        real_workers.push((name.as_str(), member));
    }

    // Rule 0: no live non-monitor/non-narrator workers -> not an active swarm.
    if real_workers.is_empty() {
        return false;
    }

    let latest_swarm_mtime = match board_mtime {
        Some(bt) if bt > members_mtime => bt,
        _ => members_mtime,
    };
    let swarm_fresh_15m =
        age_since(now, latest_swarm_mtime) <= Duration::from_secs(WORKER_STALE_SECS);

    // Rule 1: any live real worker in `wake_mode == "working"` (with 15m
    // staleness check on members/board OR worker's own transcript.jsonl).
    for (_, worker) in &real_workers {
        if worker.wake_mode.eq_ignore_ascii_case("working") {
            if swarm_fresh_15m {
                return true;
            }
            if is_safe_id(&worker.conversation_id) {
                let worker_transcript = agy_home
                    .join("brain")
                    .join(&worker.conversation_id)
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if let Some((_, wt)) = stat_file_sig_and_mtime(&worker_transcript) {
                    if age_since(now, wt) <= Duration::from_secs(WORKER_STALE_SECS) {
                        return true;
                    }
                }
            }
        }
    }

    let posts = read_board_tail_posts(board_path);
    let board_head_seq = posts.last().map(|p| p.seq).unwrap_or(0);

    // Rule 2: coordinator actively working (within 15m), OR fresh board (<60s)
    // with an unread/nudged handoff gap on coordinator or any live real worker.
    if let Some(coord) = coordinator {
        if coord.wake_mode.eq_ignore_ascii_case("working") && swarm_fresh_15m {
            return true;
        }
    }
    if let Some(bt) = board_mtime {
        if age_since(now, bt) <= Duration::from_secs(HANDOFF_WINDOW_SECS) {
            if let Some(coord) = coordinator {
                if board_head_seq > coord.last_read_seq
                    || coord.last_nudged_seq > coord.last_read_seq
                {
                    return true;
                }
            }
            if real_workers
                .iter()
                .any(|(_, w)| w.last_nudged_seq > w.last_read_seq)
            {
                return true;
            }
        }
    }

    // Rule 3: board tail check — explicit coordinator `[done]` closes the wave;
    // otherwise an unanswered brief/mention to a live real worker within 5m
    // keeps the swarm active.
    if let Some(last_post) = posts.last() {
        if is_coordinator_done_post(last_post) {
            return false;
        }
    }

    if let Some(bt) = board_mtime {
        if age_since(now, bt) <= Duration::from_secs(UNANSWERED_BRIEF_WINDOW_SECS) {
            let last_coord_done_seq = posts
                .iter()
                .rev()
                .find(|p| is_coordinator_done_post(p))
                .map(|p| p.seq)
                .unwrap_or(0);

            for (worker_name, _) in &real_workers {
                let mut latest_assignment_seq: Option<u64> = None;
                let mut latest_worker_post_seq: u64 = 0;

                for post in &posts {
                    if post.seq <= last_coord_done_seq {
                        continue;
                    }
                    if post.agent.eq_ignore_ascii_case(worker_name) {
                        if post.seq > latest_worker_post_seq {
                            latest_worker_post_seq = post.seq;
                        }
                    } else {
                        let is_brief = post
                            .kind
                            .as_deref()
                            .is_some_and(|k| k.eq_ignore_ascii_case("brief"));
                        if (is_brief && text_mentions_agent(&post.text, worker_name))
                            || text_mentions_agent(&post.text, worker_name)
                            || text_mentions_agent(&post.text, "all")
                        {
                            latest_assignment_seq = Some(post.seq);
                        }
                    }
                }

                if let Some(assigned_seq) = latest_assignment_seq {
                    if latest_worker_post_seq <= assigned_seq {
                        return true;
                    }
                }
            }
        }
    }

    false
}

/// Testable core detector with explicit `agy_home` and `now`.
pub fn is_antigravity_swarm_active_at(agy_home: &Path, sid: &str, now: SystemTime) -> bool {
    let Some(root_id) = resolve_swarm_root_id(agy_home, sid) else {
        return false;
    };

    let swarm_dir = agy_home
        .join("brain")
        .join(&root_id)
        .join(".system_generated")
        .join("swarm");
    let members_path = swarm_dir.join("members.json");
    let board_path = swarm_dir.join("board.jsonl");

    let Some((members_sig, members_mtime)) = stat_file_sig_and_mtime(&members_path) else {
        return false;
    };
    let (board_sig, board_mtime) = match stat_file_sig_and_mtime(&board_path) {
        Some((sig, mt)) => (Some(sig), Some(mt)),
        None => (None, None),
    };

    let cache_key = (agy_home.to_path_buf(), root_id);
    if let Ok(map) = swarm_status_cache().lock() {
        if let Some(cached) = map.get(&cache_key) {
            if cached.members_sig == Some(members_sig)
                && cached.board_sig == board_sig
                && (!cached.active
                    || age_since(now, cached.checked_at)
                        <= Duration::from_secs(ACTIVE_CACHE_TTL_SECS))
            {
                return cached.active;
            }
        }
    }

    let active = evaluate_swarm_active_uncached(
        agy_home,
        &members_path,
        members_mtime,
        &board_path,
        board_mtime,
        now,
    );

    if let Ok(mut map) = swarm_status_cache().lock() {
        if map.len() >= MAX_CACHE_ENTRIES {
            map.clear();
        }
        map.insert(
            cache_key,
            CachedSwarmStatus {
                members_sig: Some(members_sig),
                board_sig,
                active,
                checked_at: now,
            },
        );
    }

    active
}

/// Production entrypoint for standalone Desktop disk-fallback session reads.
pub fn is_antigravity_swarm_active_for_session(
    session_id: &str,
    tool: &str,
    ssh_host: Option<&str>,
    agent_session_id: Option<&str>,
) -> bool {
    if !is_antigravity_tool(tool) || ssh_host.is_some() {
        return false;
    }
    let Some(sid) = read_live_hook_session_id(session_id).or_else(|| {
        agent_session_id
            .map(str::trim)
            .filter(|s| is_safe_id(s))
            .map(str::to_string)
    }) else {
        return false;
    };
    let Some(agy_home) = default_agy_home() else {
        return false;
    };
    is_antigravity_swarm_active_at(&agy_home, &sid, SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_swarm(
        agy_home: &Path,
        coord_id: &str,
        members_json: serde_json::Value,
        board_lines: &[serde_json::Value],
    ) -> (PathBuf, PathBuf) {
        let swarm_dir = agy_home
            .join("brain")
            .join(coord_id)
            .join(".system_generated")
            .join("swarm");
        fs::create_dir_all(&swarm_dir).expect("mkdir swarm");
        let members_path = swarm_dir.join("members.json");
        let board_path = swarm_dir.join("board.jsonl");
        fs::write(&members_path, members_json.to_string()).expect("write members.json");
        let board_body = board_lines
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&board_path, board_body).expect("write board.jsonl");
        (members_path, board_path)
    }

    #[test]
    fn active_working_worker_returns_true() {
        clear_caches();
        let home = tempdir().expect("tempdir");
        let coord = "11111111-1111-1111-1111-111111111111";
        write_swarm(
            home.path(),
            coord,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 5,
                        "last_nudged_seq": 5,
                        "killed": false
                    },
                    "worker-a": {
                        "conversation_id": "22222222-2222-2222-2222-222222222222",
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "working",
                        "last_read_seq": 5,
                        "last_nudged_seq": 5,
                        "killed": false
                    }
                }
            }),
            &[
                serde_json::json!({"seq": 5, "agent": "coordinator", "text": "@worker-a go", "kind": "brief"}),
            ],
        );

        assert!(is_antigravity_swarm_active_at(
            home.path(),
            coord,
            SystemTime::now()
        ));
    }

    #[test]
    fn killed_worker_with_working_wake_mode_and_monitor_narrator_are_ignored() {
        clear_caches();
        let home = tempdir().expect("tempdir");
        let coord = "33333333-3333-3333-3333-333333333333";
        write_swarm(
            home.path(),
            coord,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 10,
                        "last_nudged_seq": 10,
                        "killed": false
                    },
                    "worker-killed": {
                        "conversation_id": "44444444-4444-4444-4444-444444444444",
                        "role": "worker",
                        "phase": "KILLED",
                        "desired_state": "KILLED",
                        "wake_mode": "working",
                        "last_read_seq": 10,
                        "last_nudged_seq": 10,
                        "killed": true
                    },
                    "monitor": {
                        "conversation_id": "55555555-5555-5555-5555-555555555555",
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "working",
                        "killed": false
                    },
                    "narrator": {
                        "conversation_id": "66666666-6666-6666-6666-666666666666",
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "working",
                        "killed": false
                    }
                }
            }),
            &[serde_json::json!({"seq": 10, "agent": "coordinator", "text": "[done] all set"})],
        );

        assert!(!is_antigravity_swarm_active_at(
            home.path(),
            coord,
            SystemTime::now()
        ));
    }

    #[test]
    fn finished_unkilled_workers_with_coordinator_done_returns_false() {
        clear_caches();
        let home = tempdir().expect("tempdir");
        let coord = "77777777-7777-7777-7777-777777777777";
        write_swarm(
            home.path(),
            coord,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 12,
                        "last_nudged_seq": 12,
                        "killed": false
                    },
                    "worker-live": {
                        "conversation_id": "88888888-8888-8888-8888-888888888888",
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 12,
                        "last_nudged_seq": 12,
                        "killed": false
                    }
                }
            }),
            &[
                serde_json::json!({"seq": 10, "agent": "coordinator", "text": "@worker-live do x", "kind": "brief"}),
                serde_json::json!({"seq": 11, "agent": "worker-live", "text": "@coordinator [done] finished x"}),
                serde_json::json!({"seq": 12, "agent": "coordinator", "text": "[done] All work complete"}),
            ],
        );

        assert!(!is_antigravity_swarm_active_at(
            home.path(),
            coord,
            SystemTime::now()
        ));
    }

    #[test]
    fn stale_working_swarm_over_15_minutes_returns_false() {
        clear_caches();
        let home = tempdir().expect("tempdir");
        let coord = "99999999-9999-9999-9999-999999999999";
        write_swarm(
            home.path(),
            coord,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 1,
                        "last_nudged_seq": 1,
                        "killed": false
                    },
                    "crashed-worker": {
                        "conversation_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "working",
                        "last_read_seq": 1,
                        "last_nudged_seq": 1,
                        "killed": false
                    }
                }
            }),
            &[
                serde_json::json!({"seq": 1, "agent": "coordinator", "text": "@crashed-worker go", "kind": "brief"}),
            ],
        );

        let future = SystemTime::now() + Duration::from_secs(16 * 60);
        assert!(!is_antigravity_swarm_active_at(home.path(), coord, future));
    }

    #[test]
    fn resolves_worker_uuid_to_coordinator_and_rejects_path_traversal() {
        clear_caches();
        let home = tempdir().expect("tempdir");
        let coord = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let worker = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        write_swarm(
            home.path(),
            coord,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 2,
                        "last_nudged_seq": 2,
                        "killed": false
                    },
                    "scout": {
                        "conversation_id": worker,
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "working",
                        "last_read_seq": 2,
                        "last_nudged_seq": 2,
                        "killed": false
                    }
                }
            }),
            &[
                serde_json::json!({"seq": 2, "agent": "coordinator", "text": "@scout check", "kind": "brief"}),
            ],
        );

        let worker_logs = home
            .path()
            .join("brain")
            .join(worker)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&worker_logs).expect("mkdir worker logs");
        fs::write(
            worker_logs.join("transcript.jsonl"),
            format!(
                "{{\"content\":\"sender=system content=[swarm] new board message #2\"}}\n\
                 {{\"content\":\"sender={coord} priority=HIGH content=You have just started.\"}}\n"
            ),
        )
        .expect("write worker transcript");

        assert_eq!(
            resolve_swarm_root_id(home.path(), worker).as_deref(),
            Some(coord)
        );
        assert!(is_antigravity_swarm_active_at(
            home.path(),
            worker,
            SystemTime::now()
        ));

        // Path traversal / invalid IDs rejected safely
        for bad in ["../etc", "a/b", "a\\b", "foo\0bar", "", ".."] {
            assert!(resolve_swarm_root_id(home.path(), bad).is_none());
            assert!(!is_antigravity_swarm_active_at(
                home.path(),
                bad,
                SystemTime::now()
            ));
        }
    }

    #[test]
    fn cache_hits_and_invalidates_when_members_change() {
        clear_caches();
        let home = tempdir().expect("tempdir");
        let coord = "dddddddd-dddd-dddd-dddd-dddddddddddd";
        let (members_path, board_path) = write_swarm(
            home.path(),
            coord,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 1,
                        "last_nudged_seq": 1,
                        "killed": false
                    },
                    "worker-1": {
                        "conversation_id": "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee",
                        "role": "worker",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "working",
                        "last_read_seq": 1,
                        "last_nudged_seq": 1,
                        "killed": false
                    }
                }
            }),
            &[
                serde_json::json!({"seq": 1, "agent": "coordinator", "text": "@worker-1 start", "kind": "brief"}),
            ],
        );

        let now = SystemTime::now();
        assert!(is_antigravity_swarm_active_at(home.path(), coord, now));
        // Second call within 30s hits cache
        assert!(is_antigravity_swarm_active_at(
            home.path(),
            coord,
            now + Duration::from_secs(5)
        ));

        // Mutate members.json (changes len/mtime) -> cache invalidates immediately
        fs::write(
            &members_path,
            serde_json::json!({
                "members": {
                    "coordinator": {
                        "conversation_id": coord,
                        "role": "coordinator",
                        "phase": "RUNNING",
                        "desired_state": "RUNNING",
                        "wake_mode": "mentions",
                        "last_read_seq": 2,
                        "last_nudged_seq": 2,
                        "killed": false
                    },
                    "worker-1": {
                        "conversation_id": "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee",
                        "role": "worker",
                        "phase": "KILLED",
                        "desired_state": "KILLED",
                        "wake_mode": "working",
                        "last_read_seq": 2,
                        "last_nudged_seq": 2,
                        "killed": true
                    }
                }
            })
            .to_string(),
        )
        .expect("rewrite members.json");
        fs::write(
            &board_path,
            serde_json::json!({"seq": 2, "agent": "coordinator", "text": "[done] finished"})
                .to_string(),
        )
        .expect("rewrite board.jsonl");

        assert!(!is_antigravity_swarm_active_at(
            home.path(),
            coord,
            now + Duration::from_secs(6)
        ));
    }
}
