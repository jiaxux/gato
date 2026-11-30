//! Per-session last-screen ANSI snapshot persistence.
//!
//! Stores a compact (<= 32 KiB) tail of each session's most recent rendered
//! screen at `<app_dir>/snapshots/<session_id>.ansi` so stopped, rebooted, or
//! cold-starting sessions immediately show the user's last conversation screen
//! instead of a blank placeholder.

use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Maximum persisted size for a single session's ANSI snapshot (32 KiB).
pub const MAX_SNAPSHOT_BYTES: usize = 32 * 1024;

/// Maximum bytes read from disk before defensive tail-trimming (avoids unbounded
/// allocations if a snapshot file was externally corrupted or hand-edited).
const MAX_READ_BYTES: u64 = (MAX_SNAPSHOT_BYTES as u64) * 4;

/// File extension for stored ANSI snapshots.
pub const SNAPSHOT_EXTENSION: &str = "ansi";

/// Directory holding per-session ANSI screen snapshots (`<app_dir>/snapshots`).
pub fn snapshots_dir() -> Result<PathBuf> {
    Ok(super::get_app_dir()?.join("snapshots"))
}

/// Validate a session ID before using it as a snapshot filename stem.
/// Rejects empty strings, path separators, traversal segments, and control chars.
pub fn is_valid_snapshot_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && !session_id.starts_with('.')
        && !session_id.contains("..")
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn snapshot_path_in_dir(dir: &Path, session_id: &str) -> Result<PathBuf> {
    if !is_valid_snapshot_session_id(session_id) {
        bail!("invalid snapshot session id: {session_id:?}");
    }
    Ok(dir.join(format!("{session_id}.{SNAPSHOT_EXTENSION}")))
}

/// Trim `content` from the front so the returned tail is at most `max_bytes`
/// long, aligned on both a UTF-8 character boundary and (when possible) a line
/// boundary so we never split mid-character or mid-ANSI escape sequence.
pub fn trim_snapshot_tail(content: &str, max_bytes: usize) -> &str {
    if max_bytes == 0 {
        return "";
    }
    if content.len() <= max_bytes {
        return content;
    }

    let mut start = content.len() - max_bytes;
    while start < content.len() && !content.is_char_boundary(start) {
        start += 1;
    }

    // Prefer advancing to the start of the next complete line so we never begin
    // inside an ANSI escape sequence or truncated line. If the final line alone
    // exceeds `max_bytes`, keep the UTF-8 aligned tail slice so the cap holds.
    if start > 0 && content.as_bytes()[start - 1] != b'\n' {
        if let Some(rel_nl) = content[start..].find('\n') {
            let after_nl = start + rel_nl + 1;
            if after_nl < content.len() {
                start = after_nl;
            }
        }
    }

    &content[start..]
}

/// Returns `true` if `content` contains at least one non-whitespace printable
/// character outside ANSI CSI/OSC/single-char escape sequences.
///
/// Prevents a blank screen filled with per-row `\x1b[0m\n` resets from
/// overwriting a useful prior conversation snapshot when a pane clears on exit.
pub fn has_visible_content(content: &str) -> bool {
    let bytes = content.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                // CSI: ESC [ <params/intermediates> <final 0x40..=0x7e>
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                // OSC: ESC ] ... (BEL or ST ESC \)
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // DCS / SOS / PM / APC strings terminated by ST (ESC \)
                b'P' | b'X' | b'^' | b'_' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // nF sequences (e.g. VT100 charset designation ESC ( B, ESC ) 0,
                // DEC double-width ESC # 8): intermediate 0x20..=0x2f followed by
                // final byte 0x30..=0x7e.
                0x20..=0x2f => {
                    i += 1;
                    while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x30..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                }
                // Two-byte escape sequence
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        // Reject C0 controls (0x00..=0x1f), space (0x20), and DEL (0x7f).
        if b > 0x20 && b != 0x7f {
            return true;
        }
        i += 1;
    }
    false
}

/// Atomically persist `content` as the last-screen snapshot for `session_id`
/// under `<app_dir>/snapshots/<session_id>.ansi`.
///
/// Returns `Ok(true)` when a non-blank snapshot was written, or `Ok(false)` if
/// `content` had no visible text (leaving any existing snapshot intact).
pub fn save_session_snapshot(session_id: &str, content: &str) -> Result<bool> {
    let dir = snapshots_dir()?;
    save_session_snapshot_in_dir(&dir, session_id, content)
}

/// Atomically persist `content` as `<dir>/<session_id>.ansi`, tail-trimmed to
/// [`MAX_SNAPSHOT_BYTES`].
pub fn save_session_snapshot_in_dir(dir: &Path, session_id: &str, content: &str) -> Result<bool> {
    let target = snapshot_path_in_dir(dir, session_id)?;
    if !has_visible_content(content) {
        return Ok(false);
    }

    let trimmed = trim_snapshot_tail(content, MAX_SNAPSHOT_BYTES);
    if !has_visible_content(trimmed) {
        return Ok(false);
    }

    if !dir.exists() {
        fs::create_dir_all(dir)
            .with_context(|| format!("create snapshots directory {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }

    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("create temp snapshot in {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tmp
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600));
    }
    tmp.write_all(trimmed.as_bytes())
        .with_context(|| format!("write temp snapshot for {session_id}"))?;
    tmp.persist(&target)
        .map_err(|e| e.error)
        .with_context(|| format!("persist snapshot {}", target.display()))?;
    Ok(true)
}

/// Load the persisted last-screen ANSI snapshot for `session_id`, if present
/// and non-empty.
pub fn load_session_snapshot(session_id: &str) -> Option<String> {
    let dir = snapshots_dir().ok()?;
    load_session_snapshot_in_dir(&dir, session_id)
}

/// Load `<dir>/<session_id>.ansi`, returning `None` if absent, invalid, or
/// blank.
pub fn load_session_snapshot_in_dir(dir: &Path, session_id: &str) -> Option<String> {
    let path = snapshot_path_in_dir(dir, session_id).ok()?;
    let mut file = fs::File::open(&path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let start = file_len.saturating_sub(MAX_READ_BYTES);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::new();
    file.take(MAX_READ_BYTES).read_to_end(&mut buf).ok()?;
    let mut offset = 0;
    if start > 0 {
        // Seeking into the middle of a multi-byte UTF-8 character leaves up to
        // 3 leading continuation bytes (0b10xx_xxxx). Skip them so valid
        // oversized UTF-8 snapshots are never discarded as invalid UTF-8.
        while offset < buf.len() && offset < 3 && (buf[offset] & 0b1100_0000) == 0b1000_0000 {
            offset += 1;
        }
    }
    let raw = std::str::from_utf8(&buf[offset..]).ok()?;
    let trimmed = trim_snapshot_tail(raw, MAX_SNAPSHOT_BYTES);
    if !has_visible_content(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Delete the persisted snapshot for `session_id`. Returns `Ok(true)` if a file
/// was removed or `Ok(false)` if none existed.
pub fn delete_session_snapshot(session_id: &str) -> Result<bool> {
    let dir = snapshots_dir()?;
    delete_session_snapshot_in_dir(&dir, session_id)
}

/// Delete `<dir>/<session_id>.ansi`. Returns `Ok(true)` if removed, `Ok(false)`
/// if it did not exist.
pub fn delete_session_snapshot_in_dir(dir: &Path, session_id: &str) -> Result<bool> {
    let path = snapshot_path_in_dir(dir, session_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("remove snapshot {}", path.display())),
    }
}

/// Remove snapshot files in `<app_dir>/snapshots` whose session ID is no longer
/// present in `live_session_ids`. Returns the number of deleted snapshot files.
pub fn gc_stale_snapshots(live_session_ids: &HashSet<String>) -> Result<usize> {
    let dir = snapshots_dir()?;
    gc_stale_snapshots_in_dir(&dir, live_session_ids)
}

/// Remove `*.ansi` files in `dir` whose filename stem is not in
/// `live_session_ids`. Returns the number of deleted files.
pub fn gc_stale_snapshots_in_dir(dir: &Path, live_session_ids: &HashSet<String>) -> Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }

    let mut removed = 0usize;
    for entry in
        fs::read_dir(dir).with_context(|| format!("read snapshots directory {}", dir.display()))?
    {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_snapshot = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext == SNAPSHOT_EXTENSION);
        if !is_snapshot {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !live_session_ids.contains(stem) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let content = "\x1b[32mAssistant:\x1b[0m Ready to continue.\n> ";

        assert!(save_session_snapshot_in_dir(dir.path(), "sess-abc_123", content).unwrap());
        let loaded = load_session_snapshot_in_dir(dir.path(), "sess-abc_123").unwrap();
        assert_eq!(loaded, content);
    }

    #[test]
    fn blank_and_ansi_only_content_do_not_overwrite_existing_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let original = "\x1b[1mConversation line\x1b[0m\n";
        assert!(save_session_snapshot_in_dir(dir.path(), "sess1", original).unwrap());

        // Plain whitespace and ANSI-reset-only blank frames must not clobber.
        assert!(!save_session_snapshot_in_dir(dir.path(), "sess1", "   \n\n  ").unwrap());
        assert!(
            !save_session_snapshot_in_dir(dir.path(), "sess1", "\x1b[0m\n\x1b[0m\n\x1b[2J")
                .unwrap()
        );
        assert!(
            !save_session_snapshot_in_dir(dir.path(), "sess1", "\x1b]0;title\x07\n   ").unwrap()
        );

        assert_eq!(
            load_session_snapshot_in_dir(dir.path(), "sess1").as_deref(),
            Some(original)
        );
    }

    #[test]
    fn trim_snapshot_tail_respects_cap_utf8_and_line_boundaries() {
        // Multi-line content with ANSI SGR and multi-byte UTF-8 characters.
        let mut big = String::new();
        for i in 0..800 {
            big.push_str(&format!(
                "\x1b[36mline-{i:04}\x1b[0m 日本語 🚀 payload-abcdef0123456789\n"
            ));
        }
        assert!(big.len() > MAX_SNAPSHOT_BYTES);

        let trimmed = trim_snapshot_tail(&big, MAX_SNAPSHOT_BYTES);
        assert!(trimmed.len() <= MAX_SNAPSHOT_BYTES);
        assert!(
            trimmed.starts_with("\x1b[36mline-"),
            "trimmed tail should align cleanly to a line start, got: {:?}",
            &trimmed[..trimmed.len().min(40)]
        );
        assert!(trimmed.ends_with("line-0799\x1b[0m 日本語 🚀 payload-abcdef0123456789\n"));

        // Huge single line without newlines must still respect max_bytes and UTF-8.
        let single_line = "🔥".repeat(10_000); // 40,000 bytes
        let single_trimmed = trim_snapshot_tail(&single_line, MAX_SNAPSHOT_BYTES);
        assert!(single_trimmed.len() <= MAX_SNAPSHOT_BYTES);
        assert!(single_trimmed.starts_with('🔥'));
    }

    #[test]
    fn save_truncates_oversized_content_to_32kib_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let line = "\x1b[33mhistory row with text\x1b[0m\n";
        let big = line.repeat(2000); // > 50 KiB
        assert!(save_session_snapshot_in_dir(dir.path(), "bigsess", &big).unwrap());

        let path = dir.path().join("bigsess.ansi");
        let meta = fs::metadata(&path).unwrap();
        assert!(meta.len() as usize <= MAX_SNAPSHOT_BYTES);

        let loaded = load_session_snapshot_in_dir(dir.path(), "bigsess").unwrap();
        assert!(loaded.len() <= MAX_SNAPSHOT_BYTES);
        assert!(loaded.starts_with(line));
    }

    #[test]
    fn rejects_path_traversal_and_invalid_ids() {
        let dir = tempfile::tempdir().unwrap();
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            ".hidden",
            "id with space",
        ] {
            assert!(!is_valid_snapshot_session_id(bad), "should reject {bad:?}");
            assert!(save_session_snapshot_in_dir(dir.path(), bad, "hi").is_err());
            assert!(load_session_snapshot_in_dir(dir.path(), bad).is_none());
            assert!(delete_session_snapshot_in_dir(dir.path(), bad).is_err());
        }
    }

    #[test]
    fn delete_and_gc_stale_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        save_session_snapshot_in_dir(dir.path(), "keep-1", "live 1\n").unwrap();
        save_session_snapshot_in_dir(dir.path(), "keep-2", "live 2\n").unwrap();
        save_session_snapshot_in_dir(dir.path(), "stale-1", "old 1\n").unwrap();
        save_session_snapshot_in_dir(dir.path(), "stale-2", "old 2\n").unwrap();
        // Non-.ansi file must not be touched by GC.
        fs::write(dir.path().join("README.txt"), "keep me").unwrap();

        assert!(delete_session_snapshot_in_dir(dir.path(), "stale-1").unwrap());
        assert!(!delete_session_snapshot_in_dir(dir.path(), "stale-1").unwrap());

        let live: HashSet<String> = ["keep-1".to_string(), "keep-2".to_string()]
            .into_iter()
            .collect();
        let removed = gc_stale_snapshots_in_dir(dir.path(), &live).unwrap();
        assert_eq!(removed, 1);

        assert!(load_session_snapshot_in_dir(dir.path(), "keep-1").is_some());
        assert!(load_session_snapshot_in_dir(dir.path(), "keep-2").is_some());
        assert!(load_session_snapshot_in_dir(dir.path(), "stale-2").is_none());
        assert!(dir.path().join("README.txt").exists());
    }

    #[test]
    fn has_visible_content_ignores_vt100_charset_and_c0_controls() {
        assert!(!has_visible_content("\x1b(B\x1b[m"));
        assert!(!has_visible_content(
            "\x1b)0\x1b#8\x1b[2J\x07\x00\x08\x7f  \n"
        ));
        assert!(has_visible_content("\x1b(B\x1b[mhello"));
        assert!(has_visible_content("\x1b(B日本語"));
    }

    #[test]
    fn load_reads_tail_and_handles_utf8_boundary_across_max_read_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.ansi");
        // Write > 128 KiB where the offset `len - MAX_READ_BYTES` lands inside a
        // 4-byte emoji, followed by distinct marker text at the very tail.
        let mut content = String::from("HEAD_SHOULD_NOT_WIN\n");
        while content.len() < (MAX_READ_BYTES as usize) + 129 {
            content.push('🚀'); // 4 bytes each
        }
        content.push_str("\nTAIL_MARKER_VISIBLE\n");
        // Offset by 1 byte so `len - MAX_READ_BYTES` splits a 4-byte char.
        let content = format!("x{content}");
        fs::write(&path, &content).unwrap();

        let loaded = load_session_snapshot_in_dir(dir.path(), "oversized")
            .expect("oversized UTF-8 snapshot must load its tail cleanly");
        assert!(loaded.len() <= MAX_SNAPSHOT_BYTES);
        assert!(
            loaded.contains("TAIL_MARKER_VISIBLE"),
            "loader must return the file tail, not the head"
        );
        assert!(!loaded.contains("HEAD_SHOULD_NOT_WIN"));
    }
}
