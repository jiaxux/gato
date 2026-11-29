//! Atomic, bounded desktop resume state and per-session cached chat history storage.
//!
//! All files live strictly under `<app_dir>/desktop-state/`, which is already
//! ignored by `watcher.rs` so state/history writes never trigger session reloads:
//! - `<app_dir>/desktop-state/resume-state.json`: mirrored UI resume state JSON
//!   (`<= 1 MiB`, validated JSON, atomic `0600` write via temp file + rename).
//! - `<app_dir>/desktop-state/chat-history/<sanitized_sid>.json`: bounded
//!   per-session cached [`ChatTimelineItem`] history (`<= 120` most recent items,
//!   `<= 256 KiB` serialized, atomic `0600` write, LRU-pruned to `<= 150` files,
//!   in-memory content-fingerprint deduplicated for zero repeated-poll disk churn).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::models::{ChatTimelineItem, SessionChatTimeline};
use crate::session_snapshots;

/// Top-level directory inside `<app_dir>` reserved for Desktop-local state
/// (ignored by `watcher.rs`).
pub const DESKTOP_STATE_DIR: &str = session_snapshots::DESKTOP_STATE_DIR;

/// Filename for persisted desktop workspace/resume state JSON.
pub const RESUME_STATE_FILENAME: &str = "resume-state.json";

/// Subdirectory under `<app_dir>/desktop-state/` storing per-session chat caches.
pub const CHAT_HISTORY_SUBDIR: &str = "chat-history";

/// Hard upper bound for `<app_dir>/desktop-state/resume-state.json` (1 MiB).
pub const MAX_RESUME_STATE_BYTES: usize = 1024 * 1024;

/// Maximum number of recent [`ChatTimelineItem`] entries kept per cached session.
pub const MAX_CACHED_CHAT_ITEMS: usize = 120;

/// Maximum serialized JSON payload size per cached chat history file (256 KiB).
pub const MAX_CACHED_CHAT_BYTES: usize = 256 * 1024;

/// Maximum number of cached chat history files retained on disk (LRU by mtime).
pub const MAX_CACHED_CHAT_FILES: usize = 150;

/// Maximum entries tracked in the in-memory dedup / delete-generation maps.
const MAX_DEDUP_CACHE_ENTRIES: usize = 512;

/// Bounded capacity of the background chat-history cache writer queue.
const ASYNC_QUEUE_CAPACITY: usize = 64;

const CACHE_RECORD_VERSION: u32 = 1;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_cache_version() -> u32 {
    CACHE_RECORD_VERSION
}

/// On-disk JSON format for `<app_dir>/desktop-state/chat-history/<sid>.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedChatHistoryRecord {
    #[serde(default = "default_cache_version")]
    pub version: u32,
    #[serde(default)]
    pub session_id: String,
    #[serde(alias = "savedAtMs")]
    pub saved_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub items: Vec<ChatTimelineItem>,
}

#[derive(Default)]
struct DedupTracker {
    /// Resolved cache file path -> FNV-1a 64-bit fingerprint of the last persisted content.
    hashes: HashMap<PathBuf, u64>,
    /// Resolved cache file path -> monotonic delete generation preventing stale
    /// background saves from resurrecting a deleted session's cache file.
    delete_generations: HashMap<PathBuf, u64>,
}

fn dedup_tracker() -> &'static Mutex<DedupTracker> {
    static TRACKER: OnceLock<Mutex<DedupTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(DedupTracker::default()))
}

enum ChatHistoryJob {
    Save {
        app_dir: PathBuf,
        session_id: String,
        timeline: Box<SessionChatTimeline>,
        expected_delete_gen: u64,
    },
    Barrier(mpsc::SyncSender<()>),
}

fn async_chat_history_sender() -> &'static SyncSender<ChatHistoryJob> {
    static WORKER_TX: OnceLock<SyncSender<ChatHistoryJob>> = OnceLock::new();
    WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<ChatHistoryJob>(ASYNC_QUEUE_CAPACITY);
        let _ = thread::Builder::new()
            .name("gato-chat-cache".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    match job {
                        ChatHistoryJob::Save {
                            app_dir,
                            session_id,
                            timeline,
                            expected_delete_gen,
                        } => {
                            if let Err(err) = save_cached_chat_history_with_limits(
                                &app_dir,
                                &session_id,
                                &timeline,
                                MAX_CACHED_CHAT_ITEMS,
                                MAX_CACHED_CHAT_BYTES,
                                MAX_CACHED_CHAT_FILES,
                                Some(expected_delete_gen),
                            ) {
                                tracing::debug!(
                                    session_id = %session_id,
                                    error = %err,
                                    "Background cached chat history save failed"
                                );
                            }
                        }
                        ChatHistoryJob::Barrier(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            });
        tx
    })
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    fnv1a_update(0xcbf29ce484222325, bytes)
}

fn compute_timeline_content_hash(
    source: &str,
    timeline_fp: &str,
    items: &[ChatTimelineItem],
) -> u64 {
    const SEP: &[u8] = &[0xFF];
    let mut h: u64 = 0xcbf29ce484222325;
    h = fnv1a_update(h, source.as_bytes());
    h = fnv1a_update(h, SEP);
    h = fnv1a_update(h, timeline_fp.as_bytes());
    h = fnv1a_update(h, SEP);
    h = fnv1a_update(h, &(items.len() as u64).to_le_bytes());

    for item in items {
        h = fnv1a_update(h, SEP);
        h = fnv1a_update(h, item.id.as_bytes());
        h = fnv1a_update(h, SEP);
        h = fnv1a_update(h, item.role.as_bytes());
        h = fnv1a_update(h, SEP);
        h = fnv1a_update(h, item.markdown.as_bytes());
        h = fnv1a_update(h, SEP);
        if let Some(ref th) = item.thinking {
            h = fnv1a_update(h, th.as_bytes());
        }
        h = fnv1a_update(h, SEP);
        if let Some(ref ts) = item.timestamp {
            h = fnv1a_update(h, ts.as_bytes());
        }
        h = fnv1a_update(h, SEP);
        if let Some(ref tid) = item.turn_id {
            h = fnv1a_update(h, tid.as_bytes());
        }
        h = fnv1a_update(h, &[u8::from(item.streaming)]);
        h = fnv1a_update(h, &(item.tool_calls.len() as u64).to_le_bytes());
        for tc in &item.tool_calls {
            h = fnv1a_update(h, SEP);
            h = fnv1a_update(h, tc.id.as_bytes());
            h = fnv1a_update(h, SEP);
            h = fnv1a_update(h, tc.name.as_bytes());
            h = fnv1a_update(h, SEP);
            h = fnv1a_update(h, tc.status.as_bytes());
            h = fnv1a_update(h, SEP);
            if let Some(ref summary) = tc.input_summary {
                h = fnv1a_update(h, summary.as_bytes());
            }
            h = fnv1a_update(h, SEP);
            if let Some(ref preview) = tc.output_preview {
                h = fnv1a_update(h, preview.as_bytes());
            }
            h = fnv1a_update(h, SEP);
            if let Some(ref fp) = tc.file_path {
                h = fnv1a_update(h, fp.as_bytes());
            }
        }
    }
    h
}

/// Return `<app_dir>/desktop-state`.
pub fn desktop_state_dir(app_dir: &Path) -> PathBuf {
    app_dir.join(DESKTOP_STATE_DIR)
}

/// Return `<app_dir>/desktop-state/resume-state.json`.
pub fn resume_state_path(app_dir: &Path) -> PathBuf {
    desktop_state_dir(app_dir).join(RESUME_STATE_FILENAME)
}

/// Return `<app_dir>/desktop-state/chat-history`.
pub fn chat_history_dir(app_dir: &Path) -> PathBuf {
    desktop_state_dir(app_dir).join(CHAT_HISTORY_SUBDIR)
}

/// Strictly sanitize a session ID to ASCII `[A-Za-z0-9_-]`, blocking path
/// traversal (`..`, `/`, `\`, NUL) and empty/punctuation-only identifiers.
pub fn sanitize_session_id(session_id: &str) -> Option<String> {
    let safe = session_snapshots::sanitize_session_id(session_id)?;
    if !safe
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(safe)
}

/// Resolve the validated cached chat history path inside
/// `<app_dir>/desktop-state/chat-history/<sanitized_sid>.json`.
pub fn chat_history_path(app_dir: &Path, session_id: &str) -> Option<PathBuf> {
    let safe_sid = sanitize_session_id(session_id)?;
    let file_name = format!("{safe_sid}.json");
    if file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains('\0')
        || file_name.contains("..")
    {
        return None;
    }
    let dir = chat_history_dir(app_dir);
    let candidate = dir.join(&file_name);
    if candidate.parent() != Some(dir.as_path()) {
        return None;
    }
    Some(candidate)
}

fn ensure_private_dir(app_dir: &Path, subdir: Option<&str>) -> io::Result<PathBuf> {
    let state_dir = desktop_state_dir(app_dir);
    let target_dir = match subdir {
        Some(sub) => state_dir.join(sub),
        None => state_dir.clone(),
    };
    fs::create_dir_all(&target_dir)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));
        if subdir.is_some() {
            let _ = fs::set_permissions(&target_dir, fs::Permissions::from_mode(0o700));
        }
    }

    Ok(target_dir)
}

fn write_atomic_private(dir: &Path, final_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let final_name = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid target filename"))?;

    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = dir.join(format!(".{final_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        drop(file);
        fs::rename(&tmp_path, final_path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

// ============================================================================
// Resume State (`<app_dir>/desktop-state/resume-state.json`)
// ============================================================================

/// Read `<app_dir>/desktop-state/resume-state.json` if it exists, is `<= 1 MiB`,
/// and parses as valid UTF-8 JSON.
pub fn load_resume_state(app_dir: &Path) -> Option<String> {
    let path = resume_state_path(app_dir);
    let file = File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_RESUME_STATE_BYTES as u64 {
        return None;
    }

    let cap = (MAX_RESUME_STATE_BYTES + 1) as u64;
    let mut buf = Vec::with_capacity(meta.len().min(MAX_RESUME_STATE_BYTES as u64) as usize);
    file.take(cap).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() > MAX_RESUME_STATE_BYTES {
        return None;
    }

    let raw = String::from_utf8(buf).ok()?;
    // Validate well-formed JSON before handing to the frontend.
    serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    Some(raw)
}

/// Validate and atomically persist `<app_dir>/desktop-state/resume-state.json`
/// (`<= 1 MiB`, valid JSON, `0600` permissions on Unix, temp file + rename).
pub fn save_resume_state(app_dir: &Path, raw_json: &str) -> Result<(), String> {
    if raw_json.len() > MAX_RESUME_STATE_BYTES {
        return Err(format!(
            "Resume state exceeds maximum size of {} bytes (got {} bytes)",
            MAX_RESUME_STATE_BYTES,
            raw_json.len()
        ));
    }
    serde_json::from_str::<serde_json::Value>(raw_json)
        .map_err(|e| format!("Invalid resume state JSON: {e}"))?;

    let dir = ensure_private_dir(app_dir, None)
        .map_err(|e| format!("Failed to prepare desktop-state directory: {e}"))?;
    let final_path = resume_state_path(app_dir);
    write_atomic_private(&dir, &final_path, raw_json.as_bytes())
        .map_err(|e| format!("Failed to persist resume state: {e}"))
}

// ============================================================================
// Per-Session Cached Chat History (`desktop-state/chat-history/<sid>.json`)
// ============================================================================

fn truncate_str_head_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn truncate_str_tail_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_string()
}

fn serialize_bounded_history(
    session_id: &str,
    saved_at_ms: u64,
    source: Option<String>,
    fingerprint: Option<String>,
    items: &[ChatTimelineItem],
    max_items: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if items.is_empty() || max_items == 0 || max_bytes == 0 {
        return None;
    }

    let tail_start = items.len().saturating_sub(max_items);
    let retained = &items[tail_start..];

    let build_bytes = |slice: &[ChatTimelineItem]| -> Option<Vec<u8>> {
        let rec = CachedChatHistoryRecord {
            version: CACHE_RECORD_VERSION,
            session_id: session_id.to_string(),
            saved_at_ms,
            source: source.clone(),
            fingerprint: fingerprint.clone(),
            items: slice.to_vec(),
        };
        serde_json::to_vec(&rec).ok()
    };

    // Fast path: all retained items fit within `max_bytes`.
    let full = build_bytes(retained)?;
    if full.len() <= max_bytes {
        return Some(full);
    }

    // Binary search for the smallest number of oldest items to drop so the
    // newest suffix fits strictly within `max_bytes`.
    if retained.len() > 1 {
        let mut lo = 1usize;
        let mut hi = retained.len() - 1;
        let mut best: Option<Vec<u8>> = None;
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            if let Some(candidate) = build_bytes(&retained[mid..]) {
                if candidate.len() <= max_bytes {
                    best = Some(candidate);
                    if mid == 0 {
                        break;
                    }
                    hi = mid - 1;
                } else {
                    lo = mid + 1;
                }
            } else {
                lo = mid + 1;
            }
        }
        if let Some(buf) = best {
            return Some(buf);
        }
    }

    // Even the single newest item alone exceeds `max_bytes`: shrink its largest
    // text fields safely on UTF-8 boundaries so the latest turn is still kept.
    let mut single = retained.last()?.clone();
    if let Some(th) = single.thinking.take() {
        let budget = (max_bytes / 16).min(16 * 1024);
        if budget > 0 {
            single.thinking = Some(truncate_str_head_utf8(&th, budget));
        }
    }
    if single.tool_calls.len() > 8 {
        let keep_from = single.tool_calls.len() - 8;
        single.tool_calls.drain(0..keep_from);
    }
    for tc in &mut single.tool_calls {
        if let Some(ref prev) = tc.output_preview {
            tc.output_preview = Some(truncate_str_head_utf8(prev, 256));
        }
        if let Some(ref sum) = tc.input_summary {
            tc.input_summary = Some(truncate_str_head_utf8(sum, 128));
        }
    }

    let mut md_budget = single.markdown.len().min(max_bytes);
    loop {
        let mut trial = single.clone();
        trial.markdown = truncate_str_tail_utf8(&single.markdown, md_budget);
        if let Some(buf) = build_bytes(&[trial]) {
            if buf.len() <= max_bytes {
                return Some(buf);
            }
        }
        if md_budget == 0 {
            // Last resort: drop tool_calls/thinking if max_bytes is tiny (e.g. unit test).
            single.tool_calls.clear();
            single.thinking = None;
            single.markdown.clear();
            let buf = build_bytes(&[single])?;
            return (buf.len() <= max_bytes).then_some(buf);
        }
        md_budget /= 2;
    }
}

/// Synchronously cache a session's chat timeline to
/// `<app_dir>/desktop-state/chat-history/<sanitized_sid>.json`.
///
/// - Skips empty or unchanged timelines (never clobbers an existing cache).
/// - Skips disk writes when the in-memory content fingerprint matches and the
///   cache file still exists on disk (zero disk churn on repeated polls).
/// - Caps at 120 most recent items and `<= 256 KiB` serialized JSON.
/// - Writes atomically (`0600` on Unix) and LRU-prunes to `<= 150` files.
///
/// Returns `Ok(true)` if the file was written, `Ok(false)` if skipped.
pub fn save_cached_chat_history(
    app_dir: &Path,
    session_id: &str,
    timeline: &SessionChatTimeline,
) -> Result<bool, String> {
    save_cached_chat_history_with_limits(
        app_dir,
        session_id,
        timeline,
        MAX_CACHED_CHAT_ITEMS,
        MAX_CACHED_CHAT_BYTES,
        MAX_CACHED_CHAT_FILES,
        None,
    )
}

fn save_cached_chat_history_with_limits(
    app_dir: &Path,
    session_id: &str,
    timeline: &SessionChatTimeline,
    max_items: usize,
    max_bytes: usize,
    max_files: usize,
    expected_delete_gen: Option<u64>,
) -> Result<bool, String> {
    if timeline.unchanged || timeline.items.is_empty() {
        return Ok(false);
    }

    let Some(final_path) = chat_history_path(app_dir, session_id) else {
        return Ok(false);
    };

    let content_hash =
        compute_timeline_content_hash(&timeline.source, &timeline.fingerprint, &timeline.items);

    {
        let tracker = dedup_tracker().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(expected_gen) = expected_delete_gen {
            let current_gen = tracker
                .delete_generations
                .get(&final_path)
                .copied()
                .unwrap_or(0);
            if current_gen != expected_gen {
                return Ok(false);
            }
        }
        if tracker.hashes.get(&final_path) == Some(&content_hash) && final_path.is_file() {
            return Ok(false);
        }
    }

    let saved_at_ms = timeline.saved_at_ms.unwrap_or_else(now_epoch_ms);
    let Some(serialized) = serialize_bounded_history(
        session_id,
        saved_at_ms,
        (!timeline.source.is_empty()).then(|| timeline.source.clone()),
        (!timeline.fingerprint.is_empty()).then(|| timeline.fingerprint.clone()),
        &timeline.items,
        max_items,
        max_bytes,
    ) else {
        return Ok(false);
    };

    let dir = ensure_private_dir(app_dir, Some(CHAT_HISTORY_SUBDIR))
        .map_err(|e| format!("Failed to prepare chat-history directory: {e}"))?;

    // Re-check delete generation right before writing if triggered asynchronously.
    if let Some(expected_gen) = expected_delete_gen {
        let tracker = dedup_tracker().lock().unwrap_or_else(|e| e.into_inner());
        let current_gen = tracker
            .delete_generations
            .get(&final_path)
            .copied()
            .unwrap_or(0);
        if current_gen != expected_gen {
            return Ok(false);
        }
    }

    write_atomic_private(&dir, &final_path, &serialized)
        .map_err(|e| format!("Failed to persist cached chat history: {e}"))?;

    {
        let mut tracker = dedup_tracker().lock().unwrap_or_else(|e| e.into_inner());
        if tracker.hashes.len() >= MAX_DEDUP_CACHE_ENTRIES
            && !tracker.hashes.contains_key(&final_path)
        {
            tracker.hashes.clear();
        }
        tracker.hashes.insert(final_path, content_hash);
    }

    let _ = prune_chat_history_dir(&dir, max_files);
    Ok(true)
}

/// Enqueue a non-blocking background cache write for `timeline`.
/// Performs an in-memory fingerprint pre-check first so repeated polls do zero
/// cloning and zero queue traffic.
pub fn save_cached_chat_history_async(
    app_dir: PathBuf,
    session_id: String,
    timeline: SessionChatTimeline,
) {
    if timeline.unchanged || timeline.items.is_empty() {
        return;
    }
    let Some(final_path) = chat_history_path(&app_dir, &session_id) else {
        return;
    };
    let content_hash =
        compute_timeline_content_hash(&timeline.source, &timeline.fingerprint, &timeline.items);

    let expected_delete_gen = {
        let tracker = dedup_tracker().lock().unwrap_or_else(|e| e.into_inner());
        if tracker.hashes.get(&final_path) == Some(&content_hash) && final_path.is_file() {
            return;
        }
        tracker
            .delete_generations
            .get(&final_path)
            .copied()
            .unwrap_or(0)
    };

    let _ = async_chat_history_sender().try_send(ChatHistoryJob::Save {
        app_dir,
        session_id,
        timeline: Box::new(timeline),
        expected_delete_gen,
    });
}

/// Wait up to `timeout` for pending background cached chat history writes to
/// complete (used on clean exit and in deterministic unit tests).
pub fn flush_pending_chat_history_saves(timeout: Duration) -> bool {
    let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);
    if async_chat_history_sender()
        .send(ChatHistoryJob::Barrier(ack_tx))
        .is_err()
    {
        return false;
    }
    ack_rx.recv_timeout(timeout).is_ok()
}

/// Fast stat-only fingerprint for `<app_dir>/desktop-state/chat-history/<sid>.json`
/// so repeated polls of a stopped session short-circuit without reading or parsing JSON.
pub fn cached_chat_history_fingerprint(app_dir: &Path, session_id: &str) -> Option<(String, u64)> {
    let path = chat_history_path(app_dir, session_id)?;
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    let mtime_ns = modified.map(|d| d.as_nanos()).unwrap_or(0);
    let mtime_ms = modified.map(|d| d.as_millis() as u64).unwrap_or(0);
    let path_hash = fnv1a_64(path.to_string_lossy().as_bytes());
    Some((
        format!("cached:{path_hash:016x}:{mtime_ns}:{}", meta.len()),
        mtime_ms,
    ))
}

/// Load previously cached chat history items for `session_id`.
/// Returns `Some((saved_at_ms, items))` when a non-empty valid cache exists.
pub fn load_cached_chat_history(
    app_dir: &Path,
    session_id: &str,
) -> Option<(u64, Vec<ChatTimelineItem>)> {
    let path = chat_history_path(app_dir, session_id)?;
    let file = File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    let max_read = (MAX_CACHED_CHAT_BYTES * 2) as u64;
    if !meta.is_file() || meta.len() == 0 || meta.len() > max_read {
        return None;
    }

    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_read).read_to_end(&mut buf).ok()?;
    let mut record: CachedChatHistoryRecord = serde_json::from_slice(&buf).ok()?;
    if record.items.is_empty() {
        return None;
    }
    if record.items.len() > MAX_CACHED_CHAT_ITEMS {
        let drop_n = record.items.len() - MAX_CACHED_CHAT_ITEMS;
        record.items.drain(0..drop_n);
    }

    let saved_at_ms = if record.saved_at_ms > 0 {
        record.saved_at_ms
    } else {
        mtime_ms
    };
    Some((saved_at_ms, record.items))
}

/// Delete the cached chat history file for `session_id` and invalidate any
/// in-memory fingerprint / pending background saves for it.
///
/// Returns `true` if a cache file was removed from disk.
pub fn delete_cached_chat_history(app_dir: &Path, session_id: &str) -> bool {
    let Some(path) = chat_history_path(app_dir, session_id) else {
        return false;
    };

    {
        let mut tracker = dedup_tracker().lock().unwrap_or_else(|e| e.into_inner());
        tracker.hashes.remove(&path);
        if tracker.delete_generations.len() >= MAX_DEDUP_CACHE_ENTRIES
            && !tracker.delete_generations.contains_key(&path)
        {
            tracker.delete_generations.clear();
        }
        let gen = tracker.delete_generations.entry(path.clone()).or_insert(0);
        *gen = gen.wrapping_add(1);
    }

    fs::remove_file(&path).is_ok()
}

/// Prune `.json` files in `dir` to keep at most `max_files` most recently
/// modified files. Performs zero extra `stat` calls when count `<= max_files`.
pub fn prune_chat_history_dir(dir: &Path, max_files: usize) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };

    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if !name.ends_with(".json") || name.starts_with('.') {
            continue;
        }
        candidates.push((path, name));
    }

    if candidates.len() <= max_files {
        return 0;
    }

    let mut files: Vec<(PathBuf, SystemTime, String)> = candidates
        .into_iter()
        .map(|(path, name)| {
            let mtime = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (path, mtime, name)
        })
        .collect();

    // Sort newest first (descending mtime, deterministic name tie-break).
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));

    let mut evicted = 0usize;
    let mut evicted_paths = Vec::new();
    for (path, _, _) in files.into_iter().skip(max_files) {
        if fs::remove_file(&path).is_ok() {
            evicted += 1;
            evicted_paths.push(path);
        }
    }

    if !evicted_paths.is_empty() {
        let mut tracker = dedup_tracker().lock().unwrap_or_else(|e| e.into_inner());
        for p in evicted_paths {
            tracker.hashes.remove(&p);
        }
    }

    evicted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ChatTimelineToolCall;
    use tempfile::TempDir;

    fn sample_item(idx: usize, body: &str) -> ChatTimelineItem {
        ChatTimelineItem {
            id: format!("item-{idx}"),
            role: if idx % 2 == 0 { "user" } else { "assistant" }.to_string(),
            markdown: body.to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            timestamp: Some(format!("2026-11-29T10:{:02}:00Z", idx % 60)),
            turn_id: Some(format!("turn-{idx}")),
            streaming: false,
        }
    }

    fn sample_timeline(session_id: &str, items: Vec<ChatTimelineItem>) -> SessionChatTimeline {
        SessionChatTimeline {
            session_id: session_id.to_string(),
            source: "jsonl".to_string(),
            view_mode: "terminal".to_string(),
            fingerprint: format!("jsonl:test:{}", items.len()),
            unchanged: false,
            items,
            can_send_acp: false,
            can_cancel: false,
            agent_running: false,
            artifact_dir: None,
            transcript_path: None,
            saved_at_ms: None,
        }
    }

    #[test]
    fn resume_state_atomic_roundtrip_permissions_and_no_temp_leftovers() {
        let tmp = TempDir::new().expect("tempdir");
        assert!(load_resume_state(tmp.path()).is_none());

        let payload = r#"{"version":1,"selectedSessionId":"sess-1","sessions":{"sess-1":{"primaryTab":"files","lastLeftAt":1700000000000}}}"#;
        save_resume_state(tmp.path(), payload).expect("save resume state");

        let loaded = load_resume_state(tmp.path()).expect("load resume state");
        assert_eq!(loaded, payload);

        let path = resume_state_path(tmp.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "resume-state.json must be 0600");
        }

        // Ensure no `.tmp` files remain after atomic rename.
        let leftovers: Vec<_> = fs::read_dir(desktop_state_dir(tmp.path()))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no leftover temp files expected");

        // Overwrite atomically with updated state.
        let payload2 = r#"{"version":1,"selectedSessionId":"sess-2"}"#;
        save_resume_state(tmp.path(), payload2).expect("overwrite resume state");
        assert_eq!(load_resume_state(tmp.path()).as_deref(), Some(payload2));
    }

    #[test]
    fn resume_state_rejects_oversized_and_invalid_json_without_clobbering() {
        let tmp = TempDir::new().expect("tempdir");
        let valid = r#"{"version":1,"ok":true}"#;
        save_resume_state(tmp.path(), valid).expect("initial valid save");

        // Invalid JSON rejected and existing file remains intact.
        assert!(save_resume_state(tmp.path(), "{not valid json").is_err());
        assert!(save_resume_state(tmp.path(), "").is_err());
        assert_eq!(load_resume_state(tmp.path()).as_deref(), Some(valid));

        // Payload strictly over 1 MiB rejected without clobbering.
        let oversized = format!(r#"{{"pad":"{}"}}"#, "a".repeat(MAX_RESUME_STATE_BYTES));
        assert!(oversized.len() > MAX_RESUME_STATE_BYTES);
        assert!(save_resume_state(tmp.path(), &oversized).is_err());
        assert_eq!(load_resume_state(tmp.path()).as_deref(), Some(valid));

        // Corrupted or oversized file on disk is rejected cleanly on load.
        fs::write(resume_state_path(tmp.path()), "{corrupted").unwrap();
        assert!(load_resume_state(tmp.path()).is_none());

        fs::write(resume_state_path(tmp.path()), &oversized).unwrap();
        assert!(load_resume_state(tmp.path()).is_none());
    }

    #[test]
    fn chat_history_sanitizes_path_traversal_and_rejects_empty_ids() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = chat_history_dir(tmp.path());

        let p = chat_history_path(tmp.path(), "../../etc/passwd").expect("sanitized path");
        assert_eq!(p.parent(), Some(dir.as_path()));
        let fname = p.file_name().unwrap().to_str().unwrap();
        assert!(!fname.contains('/'));
        assert!(!fname.contains('\\'));
        assert!(!fname.contains(".."));
        assert!(fname.ends_with(".json"));
        assert_eq!(
            sanitize_session_id("../../etc/passwd").as_deref(),
            Some("etc_passwd")
        );

        // Pure traversal / empty / punctuation-only IDs are rejected.
        assert!(chat_history_path(tmp.path(), "").is_none());
        assert!(chat_history_path(tmp.path(), "   ").is_none());
        assert!(chat_history_path(tmp.path(), "../../..").is_none());
        assert!(chat_history_path(tmp.path(), "___---").is_none());

        // Saving a traversal ID writes strictly inside chat-history/ and never escapes.
        let tl = sample_timeline("../../evil/sess", vec![sample_item(0, "hello")]);
        assert!(save_cached_chat_history(tmp.path(), "../../evil/sess", &tl).unwrap());
        assert!(!tmp.path().join("evil").exists());
        let (_, loaded) =
            load_cached_chat_history(tmp.path(), "../../evil/sess").expect("load sanitized");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].markdown, "hello");
    }

    #[test]
    fn chat_history_trims_to_120_most_recent_items_and_256kib_cap() {
        let tmp = TempDir::new().expect("tempdir");

        // 1. 150 items -> keeps newest 120 (indices 30..150).
        let many: Vec<ChatTimelineItem> = (0..150)
            .map(|i| sample_item(i, &format!("message #{i}")))
            .collect();
        let tl_many = sample_timeline("sess-120", many);
        assert!(save_cached_chat_history(tmp.path(), "sess-120", &tl_many).unwrap());

        let (saved_at_ms, loaded) =
            load_cached_chat_history(tmp.path(), "sess-120").expect("load 120");
        assert!(saved_at_ms > 0);
        assert_eq!(loaded.len(), MAX_CACHED_CHAT_ITEMS);
        assert_eq!(loaded.first().unwrap().id, "item-30");
        assert_eq!(loaded.last().unwrap().id, "item-149");

        // Verify 0600 permissions on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = chat_history_path(tmp.path(), "sess-120").unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cached chat history file must be 0600");
        }

        // 2. Items totaling > 256 KiB -> trims oldest items until serialized file <= 256 KiB.
        let big_body = "x".repeat(20 * 1024); // ~20 KiB per item; 30 items ~= 600 KiB > 256 KiB
        let heavy: Vec<ChatTimelineItem> = (0..30)
            .map(|i| sample_item(i, &format!("TURN-{i:02} {big_body}")))
            .collect();
        let tl_heavy = sample_timeline("sess-256k", heavy);
        assert!(save_cached_chat_history(tmp.path(), "sess-256k", &tl_heavy).unwrap());

        let heavy_path = chat_history_path(tmp.path(), "sess-256k").unwrap();
        let on_disk_len = fs::metadata(&heavy_path).unwrap().len() as usize;
        assert!(
            on_disk_len <= MAX_CACHED_CHAT_BYTES,
            "on-disk size {on_disk_len} exceeded 256 KiB"
        );

        let (_, loaded_heavy) =
            load_cached_chat_history(tmp.path(), "sess-256k").expect("load 256k");
        assert!(loaded_heavy.len() < 30 && loaded_heavy.len() >= 10);
        // Must keep the newest items (ending at TURN-29), trimming oldest first.
        assert!(loaded_heavy.last().unwrap().markdown.starts_with("TURN-29"));

        // 3. Single item alone > 256 KiB -> truncated safely on UTF-8 boundary to <= 256 KiB.
        let mut huge_item = sample_item(0, &"🐈".repeat(90_000)); // ~360 KiB of 4-byte UTF-8
        huge_item.thinking = Some("thought ".repeat(5_000));
        huge_item.tool_calls.push(ChatTimelineToolCall {
            id: "tc-1".into(),
            name: "Bash".into(),
            status: "done".into(),
            input_summary: Some("cmd".into()),
            output_preview: Some("out".repeat(500)),
            file_path: None,
        });
        let tl_huge = sample_timeline("sess-huge-single", vec![huge_item]);
        assert!(save_cached_chat_history(tmp.path(), "sess-huge-single", &tl_huge).unwrap());

        let huge_path = chat_history_path(tmp.path(), "sess-huge-single").unwrap();
        let huge_len = fs::metadata(&huge_path).unwrap().len() as usize;
        assert!(huge_len <= MAX_CACHED_CHAT_BYTES);
        let (_, loaded_huge) =
            load_cached_chat_history(tmp.path(), "sess-huge-single").expect("load huge single");
        assert_eq!(loaded_huge.len(), 1);
        assert!(!loaded_huge[0].markdown.is_empty());
    }

    #[test]
    fn chat_history_deduplicates_unchanged_saves_and_skips_empty() {
        let tmp = TempDir::new().expect("tempdir");
        let tl = sample_timeline("sess-dedup", vec![sample_item(0, "first message")]);

        // First save writes to disk.
        assert!(save_cached_chat_history(tmp.path(), "sess-dedup", &tl).unwrap());
        // Repeated identical save is skipped (zero disk churn!).
        assert!(!save_cached_chat_history(tmp.path(), "sess-dedup", &tl).unwrap());

        // Empty timeline never overwrites existing cache.
        let empty_tl = sample_timeline("sess-dedup", Vec::new());
        assert!(!save_cached_chat_history(tmp.path(), "sess-dedup", &empty_tl).unwrap());
        let (_, loaded) = load_cached_chat_history(tmp.path(), "sess-dedup").expect("still cached");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].markdown, "first message");

        // Updated content triggers rewrite.
        let tl2 = sample_timeline(
            "sess-dedup",
            vec![
                sample_item(0, "first message"),
                sample_item(1, "second reply"),
            ],
        );
        assert!(save_cached_chat_history(tmp.path(), "sess-dedup", &tl2).unwrap());
        let (_, loaded2) = load_cached_chat_history(tmp.path(), "sess-dedup").expect("updated");
        assert_eq!(loaded2.len(), 2);

        // If the file is removed externally, identical timeline writes again.
        fs::remove_file(chat_history_path(tmp.path(), "sess-dedup").unwrap()).unwrap();
        assert!(save_cached_chat_history(tmp.path(), "sess-dedup", &tl2).unwrap());
        assert!(load_cached_chat_history(tmp.path(), "sess-dedup").is_some());
    }

    #[test]
    fn chat_history_lru_prunes_to_max_150_files_keeping_newest() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = chat_history_dir(tmp.path());

        // Write 156 distinct session cache files using default 150-file cap.
        for i in 0..156usize {
            let sid = format!("lru-sess-{i:03}");
            let tl = sample_timeline(&sid, vec![sample_item(i, &format!("hi {i}"))]);
            assert!(save_cached_chat_history(tmp.path(), &sid, &tl).unwrap());
        }

        let remaining: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.ends_with(".json") && !n.starts_with('.')
            })
            .collect();
        assert_eq!(
            remaining.len(),
            MAX_CACHED_CHAT_FILES,
            "chat-history directory must be pruned to <= 150 files"
        );

        // Also test deterministic mtime ordering with a small cap: older file is
        // evicted while newer files remain.
        let tmp2 = TempDir::new().expect("tempdir2");
        for i in 0..4usize {
            let sid = format!("ordered-{i}");
            let tl = sample_timeline(&sid, vec![sample_item(i, &format!("msg {i}"))]);
            save_cached_chat_history_with_limits(
                tmp2.path(),
                &sid,
                &tl,
                MAX_CACHED_CHAT_ITEMS,
                MAX_CACHED_CHAT_BYTES,
                3,
                None,
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(12));
        }
        assert!(load_cached_chat_history(tmp2.path(), "ordered-0").is_none());
        assert!(load_cached_chat_history(tmp2.path(), "ordered-1").is_some());
        assert!(load_cached_chat_history(tmp2.path(), "ordered-2").is_some());
        assert!(load_cached_chat_history(tmp2.path(), "ordered-3").is_some());
    }

    #[test]
    fn chat_history_delete_cleans_up_exact_session_and_async_roundtrip() {
        let tmp = TempDir::new().expect("tempdir");

        // Async save roundtrip.
        let tl_a = sample_timeline("abc", vec![sample_item(0, "session abc")]);
        let tl_b = sample_timeline("abc-2", vec![sample_item(0, "session abc-2")]);
        save_cached_chat_history_async(tmp.path().to_path_buf(), "abc".to_string(), tl_a);
        save_cached_chat_history_async(tmp.path().to_path_buf(), "abc-2".to_string(), tl_b);
        assert!(flush_pending_chat_history_saves(Duration::from_secs(3)));

        assert!(load_cached_chat_history(tmp.path(), "abc").is_some());
        assert!(load_cached_chat_history(tmp.path(), "abc-2").is_some());

        // Deleting `abc` must not affect `abc-2`.
        assert!(delete_cached_chat_history(tmp.path(), "abc"));
        assert!(!delete_cached_chat_history(tmp.path(), "abc"));
        assert!(load_cached_chat_history(tmp.path(), "abc").is_none());
        assert!(load_cached_chat_history(tmp.path(), "abc-2").is_some());

        // Re-saving `abc` after delete works (dedup map was invalidated).
        let tl_a_again = sample_timeline("abc", vec![sample_item(0, "session abc")]);
        assert!(save_cached_chat_history(tmp.path(), "abc", &tl_a_again).unwrap());
        assert!(load_cached_chat_history(tmp.path(), "abc").is_some());
    }
}
