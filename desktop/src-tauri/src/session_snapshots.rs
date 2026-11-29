//! Atomic, bounded per-session terminal VT snapshot storage for Gato Desktop.
//!
//! Persists the most recent terminal output/rehydration bytes per
//! `(session_id, pane_kind)` under:
//! `<app_dir>/desktop-state/snapshots/<sanitized_session_id>-<pane_kind>.vt`
//!
//! Design & safety invariants:
//! - Hard size cap of [`MAX_SNAPSHOT_BYTES`] (128 KiB) per snapshot with
//!   UTF-8 and VT/ANSI escape-sequence-safe tail truncation so replayed
//!   snapshots never begin with torn multi-byte glyphs or partial CSI/OSC codes.
//! - Atomic write via sibling temp file + `rename` with `0600` permissions on
//!   Unix (`0700` on parent state directories) so terminal contents stay private
//!   and readers never observe partial files.
//! - Dedicated bounded single-worker background queue for [`save_snapshot_async`]
//!   so snapshot persistence NEVER blocks PTY I/O or spawns unbounded threads.
//! - Bounded LRU pruning keeping at most [`MAX_SNAPSHOT_FILES`] (100) snapshot
//!   files on disk.
//! - Strict path-component sanitization blocking `..`, path separators, and
//!   cross-session prefix collisions during [`delete_snapshots_for_session`].

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Top-level directory inside `<app_dir>` reserved for Desktop-local state
/// (ignored by `watcher.rs` so snapshot writes never trigger session reloads).
pub const DESKTOP_STATE_DIR: &str = "desktop-state";
pub const SNAPSHOTS_SUBDIR: &str = "snapshots";

/// Maximum stored raw VT payload per `(session_id, pane_kind)` snapshot (128 KiB).
pub const MAX_SNAPSHOT_BYTES: usize = 128 * 1024;

/// Maximum number of `.vt` snapshot files kept on disk (LRU by mtime).
pub const MAX_SNAPSHOT_FILES: usize = 100;

/// Maximum sanitized length of a session ID or pane kind filename segment.
const MAX_SEGMENT_LEN: usize = 128;

/// Bounded capacity of the async background snapshot writer channel.
const ASYNC_QUEUE_CAPACITY: usize = 64;

/// Lookback window (bytes) when checking if a tail cut landed inside a VT escape sequence.
const VT_LOOKBACK_BYTES: usize = 512;

/// Forward scan cap (bytes) when skipping an unterminated OSC/DCS/APC string fragment.
const VT_STRING_SKIP_CAP: usize = 4096;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Serialized terminal snapshot payload returned to the frontend by `pty_get_snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalSnapshot {
    /// Base64-encoded raw VT/ANSI terminal output bytes.
    pub data: String,
    /// Unix epoch timestamp in milliseconds when the snapshot was last written.
    pub saved_at_ms: u64,
    /// Raw (unencoded) byte length of the terminal output snapshot.
    pub byte_len: usize,
}

enum SnapshotJob {
    Save {
        app_dir: PathBuf,
        session_id: String,
        pane_kind: String,
        bytes: Vec<u8>,
    },
    DeleteSession {
        app_dir: PathBuf,
        session_id: String,
    },
    Barrier(mpsc::SyncSender<()>),
}

fn async_worker_sender() -> &'static SyncSender<SnapshotJob> {
    static WORKER_TX: OnceLock<SyncSender<SnapshotJob>> = OnceLock::new();
    WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<SnapshotJob>(ASYNC_QUEUE_CAPACITY);
        let _ = thread::Builder::new()
            .name("gato-snap-writer".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    match job {
                        SnapshotJob::Save {
                            app_dir,
                            session_id,
                            pane_kind,
                            bytes,
                        } => {
                            if let Err(err) =
                                save_snapshot_sync(&app_dir, &session_id, &pane_kind, &bytes)
                            {
                                tracing::debug!(
                                    session_id = %session_id,
                                    pane_kind = %pane_kind,
                                    error = %err,
                                    "Background terminal snapshot save failed"
                                );
                            }
                        }
                        SnapshotJob::DeleteSession {
                            app_dir,
                            session_id,
                        } => {
                            let _ = delete_snapshots_for_session(&app_dir, &session_id);
                        }
                        SnapshotJob::Barrier(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            });
        tx
    })
}

/// Return `<app_dir>/desktop-state/snapshots`.
pub fn snapshots_dir(app_dir: &Path) -> PathBuf {
    app_dir.join(DESKTOP_STATE_DIR).join(SNAPSHOTS_SUBDIR)
}

/// Sanitize a filename segment to ASCII `[A-Za-z0-9_]` (plus `-` when `allow_hyphen`
/// is true), neutralizing path traversal (`..`, `/`, `\`, NUL) and collapsing
/// repeated `_`. Returns `None` if no alphanumeric character remains.
fn sanitize_segment(raw: &str, allow_hyphen: bool, lowercase: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(trimmed.len().min(MAX_SEGMENT_LEN));
    let mut prev_underscore = false;
    let mut has_alnum = false;

    for ch in trimmed.chars() {
        let ch = if lowercase {
            ch.to_ascii_lowercase()
        } else {
            ch
        };
        let allowed = ch.is_ascii_alphanumeric() || ch == '_' || (allow_hyphen && ch == '-');
        if allowed {
            if ch == '_' {
                if !prev_underscore && !out.is_empty() {
                    out.push('_');
                    prev_underscore = true;
                }
            } else {
                if ch.is_ascii_alphanumeric() {
                    has_alnum = true;
                }
                out.push(ch);
                prev_underscore = false;
            }
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
        if out.len() >= MAX_SEGMENT_LEN {
            break;
        }
    }

    while out.ends_with('_') {
        out.pop();
    }
    let cleaned = out.trim_matches('-').to_string();
    if cleaned.is_empty() || !has_alnum || cleaned == "." || cleaned == ".." {
        return None;
    }
    Some(cleaned)
}

/// Sanitize a Gato session ID into a path-safe filename prefix.
pub fn sanitize_session_id(session_id: &str) -> Option<String> {
    sanitize_segment(session_id, true, false)
}

/// Sanitize a pane kind (`"agent"`, `"terminal"`, `"container_terminal"`, `"lazygit"`)
/// into a lowercase hyphen-free filename suffix so `<session_id>-<pane_kind>.vt`
/// splits unambiguously via `rsplit_once('-')`.
pub fn sanitize_pane_kind(pane_kind: &str) -> Option<String> {
    sanitize_segment(pane_kind, false, true)
}

/// Resolve the validated snapshot file path inside `<app_dir>/desktop-state/snapshots/`.
/// Returns `None` if either component is empty or unsafe.
pub fn snapshot_path(app_dir: &Path, session_id: &str, pane_kind: &str) -> Option<PathBuf> {
    let safe_sid = sanitize_session_id(session_id)?;
    let safe_kind = sanitize_pane_kind(pane_kind)?;
    let file_name = format!("{safe_sid}-{safe_kind}.vt");
    if file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains('\0')
        || file_name.contains("..")
    {
        return None;
    }
    let dir = snapshots_dir(app_dir);
    let candidate = dir.join(&file_name);
    if candidate.parent() != Some(dir.as_path()) {
        return None;
    }
    Some(candidate)
}

/// Truncate `bytes` to at most `max_bytes` from the tail while preserving clean
/// UTF-8 character boundaries and skipping any VT/ANSI escape sequence that was
/// cut mid-sequence at the leading boundary.
pub fn truncate_vt_tail(bytes: &[u8], max_bytes: usize) -> &[u8] {
    if bytes.is_empty() || max_bytes == 0 {
        return &[];
    }

    let mut start = if bytes.len() > max_bytes {
        let raw_start = bytes.len() - max_bytes;
        skip_torn_vt_prefix(bytes, raw_start)
    } else {
        0
    };

    start = skip_leading_utf8_continuations(bytes, start);
    &bytes[start..]
}

fn skip_leading_utf8_continuations(bytes: &[u8], mut idx: usize) -> usize {
    // At most 3 continuation bytes can trail a sliced 4-byte UTF-8 sequence.
    let mut skipped = 0usize;
    while idx < bytes.len() && skipped < 3 && (bytes[idx] & 0xC0) == 0x80 {
        idx += 1;
        skipped += 1;
    }
    idx
}

/// If `cut` landed inside an escape sequence that began in `bytes[..cut]`,
/// advance past the remainder of that broken sequence so xterm never renders
/// stray CSI parameter digits or OSC title text.
fn skip_torn_vt_prefix(bytes: &[u8], cut: usize) -> usize {
    if cut == 0 || cut >= bytes.len() {
        return cut;
    }

    let lookback_start = cut.saturating_sub(VT_LOOKBACK_BYTES);
    let Some(rel_esc) = bytes[lookback_start..cut].iter().rposition(|&b| b == 0x1B) else {
        return cut;
    };
    let esc_idx = lookback_start + rel_esc;

    // Case 1: cut landed immediately after ESC (`0x1B`).
    if esc_idx + 1 == cut {
        return skip_after_esc(bytes, cut);
    }

    let intro = bytes[esc_idx + 1];
    match intro {
        // CSI: ESC '[' <params 0x30..=0x3F>* <intermediates 0x20..=0x2F>* <final 0x40..=0x7E>
        b'[' => {
            let still_in_csi = bytes[esc_idx + 2..cut]
                .iter()
                .all(|&b| (0x20..=0x3F).contains(&b));
            if still_in_csi {
                return skip_csi_remainder(bytes, cut);
            }
            cut
        }
        // String sequences: OSC (`]`), DCS (`P`), SOS (`X`), PM (`^`), APC (`_`)
        b']' | b'P' | b'X' | b'^' | b'_' => {
            // Because `esc_idx` is the LAST 0x1B before `cut`, ST (`ESC \`) cannot have
            // appeared in `esc_idx+2..cut`. Only BEL (for OSC) or CAN/SUB can terminate early.
            let allow_bel = intro == b']';
            let already_terminated = bytes[esc_idx + 2..cut]
                .iter()
                .any(|&b| (allow_bel && b == 0x07) || b == 0x18 || b == 0x1A);
            if !already_terminated {
                return skip_string_seq_remainder(bytes, cut, allow_bel);
            }
            cut
        }
        // nF escape sequences: ESC <intermediates 0x20..=0x2F>+ <final 0x30..=0x7E>
        0x20..=0x2F => {
            let still_in_nf = bytes[esc_idx + 1..cut]
                .iter()
                .all(|&b| (0x20..=0x2F).contains(&b));
            if still_in_nf {
                let mut i = cut;
                while i < bytes.len() && (0x20..=0x2F).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() && (0x30..=0x7E).contains(&bytes[i]) {
                    i += 1;
                }
                return i;
            }
            cut
        }
        // Standard 2-byte ESC sequence already ended at `esc_idx + 2 <= cut`.
        _ => cut,
    }
}

fn skip_after_esc(bytes: &[u8], idx: usize) -> usize {
    if idx >= bytes.len() {
        return idx;
    }
    match bytes[idx] {
        b'[' => skip_csi_remainder(bytes, idx + 1),
        b']' => skip_string_seq_remainder(bytes, idx + 1, true),
        b'P' | b'X' | b'^' | b'_' => skip_string_seq_remainder(bytes, idx + 1, false),
        0x20..=0x2F => {
            let mut i = idx + 1;
            while i < bytes.len() && (0x20..=0x2F).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() && (0x30..=0x7E).contains(&bytes[i]) {
                i += 1;
            }
            i
        }
        // Single-character ESC sequence (e.g. ESC 7, ESC =, ESC M)
        0x30..=0x7E => idx + 1,
        _ => idx,
    }
}

fn skip_csi_remainder(bytes: &[u8], mut i: usize) -> usize {
    let limit = (i + 256).min(bytes.len());
    while i < limit && (0x20..=0x3F).contains(&bytes[i]) {
        i += 1;
    }
    if i < bytes.len() && (0x40..=0x7E).contains(&bytes[i]) {
        i += 1;
    }
    i
}

fn skip_string_seq_remainder(bytes: &[u8], start: usize, allow_bel: bool) -> usize {
    let limit = (start + VT_STRING_SKIP_CAP).min(bytes.len());
    let mut i = start;
    while i < limit {
        let b = bytes[i];
        if (allow_bel && b == 0x07) || b == 0x18 || b == 0x1A {
            return i + 1;
        }
        if b == 0x1B {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                return i + 2;
            }
            // Another ESC started a new sequence before this string closed; keep it.
            return i;
        }
        if b == b'\n' {
            return i + 1;
        }
        i += 1;
    }
    start
}

fn ensure_private_snapshots_dir(app_dir: &Path) -> io::Result<PathBuf> {
    let state_dir = app_dir.join(DESKTOP_STATE_DIR);
    let dir = state_dir.join(SNAPSHOTS_SUBDIR);
    fs::create_dir_all(&dir)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }

    Ok(dir)
}

fn create_private_temp_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Synchronously save a bounded, UTF-8/VT-safe terminal snapshot to disk with
/// atomic rename (`0600` on Unix) and LRU pruning (`<= MAX_SNAPSHOT_FILES`).
///
/// Returns `Ok(true)` when a non-empty snapshot was written, `Ok(false)` when
/// skipped (empty payload or invalid session/pane identifier).
pub fn save_snapshot_sync(
    app_dir: &Path,
    session_id: &str,
    pane_kind: &str,
    bytes: &[u8],
) -> io::Result<bool> {
    save_snapshot_with_limits(
        app_dir,
        session_id,
        pane_kind,
        bytes,
        MAX_SNAPSHOT_BYTES,
        MAX_SNAPSHOT_FILES,
    )
}

/// Internal parameterized helper used by [`save_snapshot_sync`] and unit tests.
fn save_snapshot_with_limits(
    app_dir: &Path,
    session_id: &str,
    pane_kind: &str,
    bytes: &[u8],
    max_bytes: usize,
    max_files: usize,
) -> io::Result<bool> {
    if bytes.is_empty() {
        return Ok(false);
    }
    let truncated = truncate_vt_tail(bytes, max_bytes);
    if truncated.is_empty() {
        return Ok(false);
    }

    let Some(final_path) = snapshot_path(app_dir, session_id, pane_kind) else {
        return Ok(false);
    };
    let dir = ensure_private_snapshots_dir(app_dir)?;
    let final_name = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid snapshot filename"))?;

    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = dir.join(format!(".{final_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> io::Result<()> {
        let mut file = create_private_temp_file(&tmp_path)?;
        file.write_all(truncated)?;
        file.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        drop(file);
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let _ = prune_snapshots_in_dir(&dir, max_files);
    Ok(true)
}

/// Enqueue a non-blocking background snapshot save. Never stalls PTY I/O or
/// blocks the caller even under heavy burst load.
pub fn save_snapshot_async(app_dir: PathBuf, session_id: String, pane_kind: &str, bytes: Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    let _ = async_worker_sender().try_send(SnapshotJob::Save {
        app_dir,
        session_id,
        pane_kind: pane_kind.to_string(),
        bytes,
    });
}

/// Enqueue a non-blocking background cleanup of all snapshots for `session_id`.
pub fn delete_snapshots_for_session_async(app_dir: PathBuf, session_id: String) {
    let _ = async_worker_sender().try_send(SnapshotJob::DeleteSession {
        app_dir,
        session_id,
    });
}

/// Wait up to `timeout` for previously enqueued async snapshot jobs to complete.
/// Useful on clean app exit or in deterministic tests.
pub fn flush_pending_async_saves(timeout: Duration) -> bool {
    let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);
    if async_worker_sender()
        .send(SnapshotJob::Barrier(ack_tx))
        .is_err()
    {
        return false;
    }
    ack_rx.recv_timeout(timeout).is_ok()
}

/// Load a previously saved terminal snapshot for `(session_id, pane_kind)`.
/// Returns `None` if no snapshot exists, the file is empty, or identifiers are invalid.
pub fn load_snapshot(
    app_dir: &Path,
    session_id: &str,
    pane_kind: &str,
) -> Option<TerminalSnapshot> {
    let path = snapshot_path(app_dir, session_id, pane_kind)?;
    let mut file = File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }

    let saved_at_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    // Guard against manually corrupted oversized files on disk.
    let read_cap = (MAX_SNAPSHOT_BYTES * 2) as u64;
    let mut raw = Vec::with_capacity((meta.len().min(read_cap)) as usize);
    if meta.len() > read_cap {
        use std::io::Seek;
        let _ = file.seek(io::SeekFrom::End(-(MAX_SNAPSHOT_BYTES as i64)));
    }
    file.take(read_cap).read_to_end(&mut raw).ok()?;

    let clean = truncate_vt_tail(&raw, MAX_SNAPSHOT_BYTES);
    if clean.is_empty() {
        return None;
    }

    Some(TerminalSnapshot {
        data: BASE64.encode(clean),
        saved_at_ms,
        byte_len: clean.len(),
    })
}

/// Delete all saved `.vt` snapshot files belonging to `session_id` (across all
/// pane kinds) without affecting any other session whose ID shares a prefix.
///
/// Returns the number of snapshot files deleted.
pub fn delete_snapshots_for_session(app_dir: &Path, session_id: &str) -> usize {
    let Some(safe_sid) = sanitize_session_id(session_id) else {
        return 0;
    };
    let dir = snapshots_dir(app_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };

    let mut deleted = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".vt") else {
            continue;
        };
        // Because pane_kind is hyphen-free, `rsplit_once('-')` uniquely recovers
        // `(sanitized_session_id, pane_kind)` even when session IDs contain `-`.
        let Some((file_sid, _pane_kind)) = stem.rsplit_once('-') else {
            continue;
        };
        if file_sid == safe_sid && fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// Prune `.vt` files inside `dir` so at most `max_files` most-recently-modified
/// files remain. Returns the number of evicted files.
pub fn prune_snapshots_in_dir(dir: &Path, max_files: usize) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };

    let mut files: Vec<(PathBuf, SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if !name.ends_with(".vt") || name.starts_with('.') {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        files.push((path, mtime, name));
    }

    if files.len() <= max_files {
        return 0;
    }

    // Sort newest first (descending mtime, deterministic name tie-break).
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));

    let mut evicted = 0usize;
    for (path, _, _) in files.into_iter().skip(max_files) {
        if fs::remove_file(&path).is_ok() {
            evicted += 1;
        }
    }
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn save_and_load_roundtrip_preserves_vt_bytes_and_metadata() {
        let tmp = TempDir::new().expect("tempdir");
        let payload = b"\x1b[32mclaude>\x1b[0m Fixed the bug! \xF0\x9F\x90\x88\r\n";

        let wrote = save_snapshot_sync(tmp.path(), "sess-abc12345", "agent", payload)
            .expect("save snapshot");
        assert!(wrote);

        let snap = load_snapshot(tmp.path(), "sess-abc12345", "agent").expect("load snapshot");
        assert_eq!(snap.byte_len, payload.len());
        assert!(snap.saved_at_ms > 0);
        let decoded = BASE64.decode(&snap.data).expect("valid base64");
        assert_eq!(decoded, payload);

        // Missing pane kind returns None.
        assert!(load_snapshot(tmp.path(), "sess-abc12345", "terminal").is_none());

        // Verify 0600 permissions on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = snapshot_path(tmp.path(), "sess-abc12345", "agent").unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "snapshot file must be 0600");
        }
    }

    #[test]
    fn empty_payload_never_overwrites_existing_snapshot() {
        let tmp = TempDir::new().expect("tempdir");
        let original = b"important previous output\r\n";
        assert!(save_snapshot_sync(tmp.path(), "s1", "agent", original).unwrap());
        assert!(!save_snapshot_sync(tmp.path(), "s1", "agent", b"").unwrap());

        let snap = load_snapshot(tmp.path(), "s1", "agent").expect("snapshot preserved");
        assert_eq!(BASE64.decode(&snap.data).unwrap(), original);
    }

    #[test]
    fn async_save_persists_without_blocking() {
        let tmp = TempDir::new().expect("tempdir");
        let payload = b"async snapshot line 1\r\nline 2\r\n".to_vec();

        save_snapshot_async(
            tmp.path().to_path_buf(),
            "async-sess-1".to_string(),
            "agent",
            payload.clone(),
        );
        assert!(flush_pending_async_saves(Duration::from_secs(3)));

        let snap = load_snapshot(tmp.path(), "async-sess-1", "agent").expect("async loaded");
        assert_eq!(BASE64.decode(&snap.data).unwrap(), payload);
    }

    #[test]
    fn tail_cap_128kib_truncates_on_clean_utf8_and_vt_boundaries() {
        let tmp = TempDir::new().expect("tempdir");

        // Build > 128 KiB payload where the exact 128 KiB tail boundary lands inside
        // a 4-byte emoji AND followed by a CSI sequence.
        let mut big = Vec::with_capacity(MAX_SNAPSHOT_BYTES + 4096);
        // Pad prefix so that an emoji `🐈` (4 bytes: F0 9F 90 88) straddles the cut.
        let prefix_len = 1024;
        big.resize(prefix_len - 2, b'A');
        big.extend_from_slice("🐈".as_bytes()); // bytes [prefix_len-2 .. prefix_len+2]
                                                // Fill remaining bytes so total len = prefix_len + MAX_SNAPSHOT_BYTES
        let tail_marker = b"\x1b[38;5;111mTAIL_OK\x1b[0m\r\n";
        let middle_len = MAX_SNAPSHOT_BYTES - 2 - tail_marker.len();
        big.resize(big.len() + middle_len, b'B');
        big.extend_from_slice(tail_marker);
        assert_eq!(big.len(), prefix_len + MAX_SNAPSHOT_BYTES);

        save_snapshot_sync(tmp.path(), "big-utf8", "agent", &big).expect("save big");
        let snap = load_snapshot(tmp.path(), "big-utf8", "agent").expect("load big");
        assert!(snap.byte_len <= MAX_SNAPSHOT_BYTES);
        let decoded = BASE64.decode(&snap.data).unwrap();
        // Decoded bytes must be valid UTF-8 with no orphaned continuation bytes at start.
        let text = std::str::from_utf8(&decoded).expect("truncated tail must be valid UTF-8");
        assert!(text.starts_with('B'));
        assert!(text.ends_with("\x1b[38;5;111mTAIL_OK\x1b[0m\r\n"));

        // Direct test: cut landing inside a CSI sequence `\x1b[38;2;255;128;0mHello`
        let csi_input = b"XXXXX\x1b[38;2;255;128;0mHello";
        // max_bytes = 14 puts raw cut at "2;255;128;0mHello" -> should skip to "Hello"
        let trimmed_csi = truncate_vt_tail(csi_input, 14);
        assert_eq!(trimmed_csi, b"Hello");

        // Direct test: cut landing inside an OSC sequence `\x1b]0;Window Title\x07Prompt$ `
        let osc_input = b"ZZZZZ\x1b]0;Window Title\x07Prompt$ ";
        // max_bytes = 18 puts raw cut inside "Window Title\x07Prompt$ " -> skips to "Prompt$ "
        let trimmed_osc = truncate_vt_tail(osc_input, 18);
        assert_eq!(trimmed_osc, b"Prompt$ ");

        // Direct test: cut landing inside ST-terminated OSC `\x1b]52;c;YWJj\x1b\\After`
        let st_input = b"12345\x1b]52;c;YWJj\x1b\\After";
        let trimmed_st = truncate_vt_tail(st_input, 12);
        assert_eq!(trimmed_st, b"After");

        // Direct test: cut landing right after ESC before `[31mRed`
        let esc_cut = b"12345\x1b[31mRed";
        let trimmed_esc = truncate_vt_tail(esc_cut, 7);
        assert_eq!(trimmed_esc, b"Red");

        // Direct test: ring-buffer wrap with orphaned leading UTF-8 continuation bytes
        // even when total length <= max_bytes.
        let mut torn_ring = vec![0x9F, 0x90, 0x88]; // trailing 3 bytes of 🐈
        torn_ring.extend_from_slice(b"clean line\r\n");
        assert_eq!(
            truncate_vt_tail(&torn_ring, MAX_SNAPSHOT_BYTES),
            b"clean line\r\n"
        );
    }

    #[test]
    fn load_snapshot_caps_oversized_files_on_disk() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = ensure_private_snapshots_dir(tmp.path()).unwrap();
        let path = dir.join("oversized-agent.vt");

        let mut huge = vec![b'X'; MAX_SNAPSHOT_BYTES * 3];
        huge.extend_from_slice(b"END_MARKER\r\n");
        fs::write(&path, &huge).unwrap();

        let snap = load_snapshot(tmp.path(), "oversized", "agent").expect("load capped");
        assert!(snap.byte_len <= MAX_SNAPSHOT_BYTES);
        let decoded = BASE64.decode(&snap.data).unwrap();
        assert!(decoded.ends_with(b"END_MARKER\r\n"));
    }

    #[test]
    fn sanitizes_path_traversal_and_rejects_empty_ids() {
        let tmp = TempDir::new().expect("tempdir");
        let snap_dir = snapshots_dir(tmp.path());

        // Path traversal strings stay strictly inside `snapshots_dir`.
        let p = snapshot_path(tmp.path(), "../../etc/passwd", "../agent").expect("sanitized");
        assert_eq!(p.parent(), Some(snap_dir.as_path()));
        let fname = p.file_name().unwrap().to_str().unwrap();
        assert!(!fname.contains('/'));
        assert!(!fname.contains('\\'));
        assert!(!fname.contains(".."));
        assert!(fname.ends_with("-agent.vt"));

        // Pure traversal / empty inputs are rejected cleanly.
        assert!(snapshot_path(tmp.path(), "", "agent").is_none());
        assert!(snapshot_path(tmp.path(), "../../..", "agent").is_none());
        assert!(snapshot_path(tmp.path(), "valid-id", "").is_none());
        assert!(snapshot_path(tmp.path(), "valid-id", "../..").is_none());

        // Saving a traversal ID writes only inside `snapshots_dir` and roundtrips.
        assert!(save_snapshot_sync(tmp.path(), "../../evil/sess", "agent", b"ok").unwrap());
        assert!(load_snapshot(tmp.path(), "../../evil/sess", "agent").is_some());
        assert!(!tmp.path().join("evil").exists());
    }

    #[test]
    fn lru_pruning_enforces_max_snapshot_files() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = snapshots_dir(tmp.path());

        // Save 105 distinct snapshots using default 100-file cap.
        for i in 0..105usize {
            let sid = format!("session-{i:03}");
            save_snapshot_sync(tmp.path(), &sid, "agent", format!("out {i}\n").as_bytes())
                .expect("save");
        }

        let remaining: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".vt"))
            .collect();
        assert_eq!(remaining.len(), MAX_SNAPSHOT_FILES);

        // Also test deterministic oldest-eviction with explicit small cap and distinct mtimes.
        let tmp2 = TempDir::new().expect("tempdir2");
        let dir2 = ensure_private_snapshots_dir(tmp2.path()).unwrap();
        for i in 0..5usize {
            let path = dir2.join(format!("s{i}-agent.vt"));
            fs::write(&path, format!("data {i}")).unwrap();
            // Sleep briefly or vary timestamps so mtime ordering is distinct across FS resolutions.
            thread::sleep(Duration::from_millis(12));
        }
        let evicted = prune_snapshots_in_dir(&dir2, 3);
        assert_eq!(evicted, 2);
        assert!(!dir2.join("s0-agent.vt").exists());
        assert!(!dir2.join("s1-agent.vt").exists());
        assert!(dir2.join("s2-agent.vt").exists());
        assert!(dir2.join("s3-agent.vt").exists());
        assert!(dir2.join("s4-agent.vt").exists());
    }

    #[test]
    fn delete_snapshots_for_session_removes_all_panes_without_prefix_collision() {
        let tmp = TempDir::new().expect("tempdir");

        // Save multiple panes for `abc` AND for `abc-1` (prefix-similar!).
        save_snapshot_sync(tmp.path(), "abc", "agent", b"abc agent").unwrap();
        save_snapshot_sync(tmp.path(), "abc", "terminal", b"abc shell").unwrap();
        save_snapshot_sync(tmp.path(), "abc", "container_terminal", b"abc cterm").unwrap();
        save_snapshot_sync(tmp.path(), "abc", "lazygit", b"abc lazygit").unwrap();
        save_snapshot_sync(tmp.path(), "abc-1", "agent", b"abc-1 agent").unwrap();
        save_snapshot_sync(tmp.path(), "other", "agent", b"other agent").unwrap();

        let deleted = delete_snapshots_for_session(tmp.path(), "abc");
        assert_eq!(deleted, 4);

        assert!(load_snapshot(tmp.path(), "abc", "agent").is_none());
        assert!(load_snapshot(tmp.path(), "abc", "terminal").is_none());
        assert!(load_snapshot(tmp.path(), "abc", "container_terminal").is_none());
        assert!(load_snapshot(tmp.path(), "abc", "lazygit").is_none());

        // Prefix-similar `abc-1` and unrelated `other` MUST stay intact!
        assert!(load_snapshot(tmp.path(), "abc-1", "agent").is_some());
        assert!(load_snapshot(tmp.path(), "other", "agent").is_some());
    }
}
