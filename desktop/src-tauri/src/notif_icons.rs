//! Embedded AI agent brand PNG icons and temp-file materialization helpers
//! for native OS notifications (Linux `notify-send`, macOS `UNNotificationAttachment`,
//! and macOS `alerter` / `terminal-notifier`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ICON_ANTIGRAVITY: &[u8] = include_bytes!("../../public/icons/antigravity.png");
const ICON_CLAUDE: &[u8] = include_bytes!("../../public/icons/claude.png");
const ICON_CODEX: &[u8] = include_bytes!("../../public/icons/codex.png");
const ICON_COPILOT: &[u8] = include_bytes!("../../public/icons/copilot.png");
const ICON_CURSOR: &[u8] = include_bytes!("../../public/icons/cursor.png");
const ICON_GATO: &[u8] = include_bytes!("../../public/icons/gato.png");
const ICON_GEMINI: &[u8] = include_bytes!("../../public/icons/gemini.png");
const ICON_KIMI: &[u8] = include_bytes!("../../public/icons/kimi.png");
const ICON_OPENCODE: &[u8] = include_bytes!("../../public/icons/opencode.png");
const ICON_QWEN: &[u8] = include_bytes!("../../public/icons/qwen.png");

const ICON_CACHE_SUBDIR: &str = "gato-notif-icons";
const EPHEMERAL_SUBDIR: &str = "tmp";
const EPHEMERAL_MAX_AGE: Duration = Duration::from_secs(5 * 60);

static FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Normalize an AI agent tool name or alias (case-insensitive) to one of the
/// canonical bundled brand icon names (`antigravity`, `claude`, `codex`,
/// `copilot`, `cursor`, `gemini`, `kimi`, `opencode`, `qwen`, or `gato`).
///
/// Returns `None` for agents without a bundled brand PNG (e.g. `vibe`, `shell`,
/// unknown strings).
pub fn canonical_icon_name(tool: &str) -> Option<&'static str> {
    let norm = tool.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return None;
    }
    match norm.as_str() {
        "antigravity" | "agy" => Some("antigravity"),
        "claude" | "claude-code" => Some("claude"),
        "codex" => Some("codex"),
        "copilot" | "github-copilot" => Some("copilot"),
        "cursor" | "cursor-agent" | "agent" => Some("cursor"),
        "gemini" => Some("gemini"),
        "kimi" | "kimi-code" => Some("kimi"),
        "opencode" | "open-code" => Some("opencode"),
        "qwen" => Some("qwen"),
        "gato" => Some("gato"),
        _ if norm.starts_with("antigravity") => Some("antigravity"),
        _ if norm.starts_with("claude") => Some("claude"),
        _ if norm.starts_with("codex") => Some("codex"),
        _ if norm.starts_with("copilot") => Some("copilot"),
        _ if norm.starts_with("cursor") => Some("cursor"),
        _ if norm.starts_with("gemini") => Some("gemini"),
        _ if norm.starts_with("kimi") => Some("kimi"),
        _ if norm.starts_with("opencode") => Some("opencode"),
        _ if norm.starts_with("qwen") => Some("qwen"),
        _ => None,
    }
}

/// Human-friendly brand display name for an agent tool or alias.
pub fn tool_display_name(tool: &str) -> &str {
    let trimmed = tool.trim();
    if trimmed.is_empty() {
        return "Gato";
    }
    let norm = trimmed.to_ascii_lowercase();
    match norm.as_str() {
        "antigravity" | "agy" => "Antigravity",
        "claude" | "claude-code" => "Claude",
        "codex" => "Codex",
        "gemini" => "Gemini",
        "opencode" | "open-code" => "OpenCode",
        "cursor" | "cursor-agent" | "agent" => "Cursor",
        "copilot" | "github-copilot" => "Copilot",
        "kimi" | "kimi-code" => "Kimi",
        "qwen" => "Qwen",
        "vibe" | "mistral-vibe" => "Vibe",
        "pi" => "Pi",
        "droid" | "factory-droid" => "Droid",
        "settl" | "settlers" | "catan" => "Settl",
        "hermes" => "Hermes",
        "kiro" | "kiro-cli" => "Kiro",
        "omp" => "OMP",
        "shell" => "Shell",
        "gato" => "Gato",
        _ if norm.starts_with("antigravity") => "Antigravity",
        _ if norm.starts_with("claude") => "Claude",
        _ if norm.starts_with("codex") => "Codex",
        _ if norm.starts_with("gemini") => "Gemini",
        _ if norm.starts_with("opencode") => "OpenCode",
        _ if norm.starts_with("cursor") => "Cursor",
        _ if norm.starts_with("copilot") => "Copilot",
        _ if norm.starts_with("kimi") => "Kimi",
        _ if norm.starts_with("qwen") => "Qwen",
        _ => trimmed,
    }
}

/// Resolve `(canonical_name, png_bytes)` for a tool, falling back to `("gato", gato.png)`.
pub fn icon_bytes_for_tool(tool: Option<&str>) -> (&'static str, &'static [u8]) {
    let canonical = tool.and_then(canonical_icon_name).unwrap_or("gato");
    let bytes = match canonical {
        "antigravity" => ICON_ANTIGRAVITY,
        "claude" => ICON_CLAUDE,
        "codex" => ICON_CODEX,
        "copilot" => ICON_COPILOT,
        "cursor" => ICON_CURSOR,
        "gemini" => ICON_GEMINI,
        "kimi" => ICON_KIMI,
        "opencode" => ICON_OPENCODE,
        "qwen" => ICON_QWEN,
        _ => ICON_GATO,
    };
    (canonical, bytes)
}

fn cache_root_dir() -> PathBuf {
    std::env::temp_dir().join(ICON_CACHE_SUBDIR)
}

/// Ensure `<temp_dir>/gato-notif-icons/<canonical>.png` exists, writing it once
/// atomically via a same-directory temp file + rename.
///
/// Suitable for Linux `notify-send -i` and macOS `alerter` / `terminal-notifier -contentImage`.
pub fn ensure_cached_icon_file(tool: Option<&str>) -> Option<PathBuf> {
    ensure_cached_icon_file_in(&cache_root_dir(), tool)
}

fn ensure_cached_icon_file_in(dir: &Path, tool: Option<&str>) -> Option<PathBuf> {
    let (canonical, bytes) = icon_bytes_for_tool(tool);
    let target = dir.join(format!("{canonical}.png"));

    if let Ok(meta) = fs::metadata(&target) {
        if meta.is_file() && meta.len() == bytes.len() as u64 {
            return Some(target);
        }
    }

    fs::create_dir_all(dir).ok()?;

    let seq = FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{canonical}.{}.{seq}.tmp", std::process::id()));
    if fs::write(&tmp, bytes).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }

    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&tmp);
        // Another thread/process may have finished renaming concurrently.
        if fs::metadata(&target).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64) {
            return Some(target);
        }
        return None;
    }

    Some(target)
}

/// Write a unique per-notification `.png` file inside `<temp_dir>/gato-notif-icons/tmp/`
/// for macOS `UNNotificationAttachment` (which moves the file into its internal store
/// when scheduled), opportunistically sweeping stale `.png` files older than 5 minutes.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn write_ephemeral_icon_file(tool: Option<&str>) -> Option<PathBuf> {
    let dir = cache_root_dir().join(EPHEMERAL_SUBDIR);
    write_ephemeral_icon_file_in(&dir, tool, EPHEMERAL_MAX_AGE)
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn write_ephemeral_icon_file_in(
    dir: &Path,
    tool: Option<&str>,
    max_age: Duration,
) -> Option<PathBuf> {
    fs::create_dir_all(dir).ok()?;
    sweep_stale_ephemeral_files(dir, max_age);

    let (canonical, bytes) = icon_bytes_for_tool(tool);
    let seq = FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!(
        "{canonical}-{}-{nanos}-{seq}.png",
        std::process::id()
    ));

    fs::write(&path, bytes).ok()?;
    Some(path)
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn sweep_stale_ephemeral_files(dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age > max_age) {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    #[test]
    fn normalizes_aliases_case_insensitively() {
        assert_eq!(canonical_icon_name("agy"), Some("antigravity"));
        assert_eq!(canonical_icon_name("AGY"), Some("antigravity"));
        assert_eq!(canonical_icon_name("  Antigravity "), Some("antigravity"));
        assert_eq!(canonical_icon_name("claude-code"), Some("claude"));
        assert_eq!(canonical_icon_name("CLAUDE"), Some("claude"));
        assert_eq!(canonical_icon_name("codex"), Some("codex"));
        assert_eq!(canonical_icon_name("open-code"), Some("opencode"));
        assert_eq!(canonical_icon_name("OpenCode"), Some("opencode"));
        assert_eq!(canonical_icon_name("github-copilot"), Some("copilot"));
        assert_eq!(canonical_icon_name("cursor-agent"), Some("cursor"));
        assert_eq!(canonical_icon_name("agent"), Some("cursor"));
        assert_eq!(canonical_icon_name("gemini"), Some("gemini"));
        assert_eq!(canonical_icon_name("kimi-code"), Some("kimi"));
        assert_eq!(canonical_icon_name("qwen"), Some("qwen"));
        assert_eq!(canonical_icon_name("gato"), Some("gato"));

        assert_eq!(canonical_icon_name("vibe"), None);
        assert_eq!(canonical_icon_name("shell"), None);
        assert_eq!(canonical_icon_name(""), None);
        assert_eq!(canonical_icon_name("   "), None);
    }

    #[test]
    fn returns_brand_display_names_for_known_tools_and_aliases() {
        assert_eq!(tool_display_name("agy"), "Antigravity");
        assert_eq!(tool_display_name("antigravity"), "Antigravity");
        assert_eq!(tool_display_name("claude-code"), "Claude");
        assert_eq!(tool_display_name("codex"), "Codex");
        assert_eq!(tool_display_name("gemini"), "Gemini");
        assert_eq!(tool_display_name("open-code"), "OpenCode");
        assert_eq!(tool_display_name("cursor-agent"), "Cursor");
        assert_eq!(tool_display_name("agent"), "Cursor");
        assert_eq!(tool_display_name("github-copilot"), "Copilot");
        assert_eq!(tool_display_name("kimi-code"), "Kimi");
        assert_eq!(tool_display_name("qwen"), "Qwen");
        assert_eq!(tool_display_name("mistral-vibe"), "Vibe");
        assert_eq!(tool_display_name("factory-droid"), "Droid");
        assert_eq!(tool_display_name("custom-agent"), "custom-agent");
        assert_eq!(tool_display_name("   "), "Gato");
    }

    #[test]
    fn all_ten_embedded_icons_have_valid_png_magic_headers() {
        let all = [
            ("antigravity", ICON_ANTIGRAVITY),
            ("claude", ICON_CLAUDE),
            ("codex", ICON_CODEX),
            ("copilot", ICON_COPILOT),
            ("cursor", ICON_CURSOR),
            ("gato", ICON_GATO),
            ("gemini", ICON_GEMINI),
            ("kimi", ICON_KIMI),
            ("opencode", ICON_OPENCODE),
            ("qwen", ICON_QWEN),
        ];
        assert_eq!(all.len(), 10);
        for (name, bytes) in all {
            assert!(
                bytes.len() > PNG_MAGIC.len(),
                "embedded icon '{name}' should be non-empty"
            );
            assert_eq!(
                &bytes[..8],
                &PNG_MAGIC,
                "embedded icon '{name}' must have valid PNG magic header"
            );
            let (resolved_name, resolved_bytes) = icon_bytes_for_tool(Some(name));
            assert_eq!(resolved_name, name);
            assert_eq!(resolved_bytes, bytes);
        }

        // Unknown / None tools fall back to Gato PNG.
        assert_eq!(icon_bytes_for_tool(None), ("gato", ICON_GATO));
        assert_eq!(icon_bytes_for_tool(Some("vibe")), ("gato", ICON_GATO));
    }

    #[test]
    fn ensure_cached_icon_file_writes_once_and_matches_bytes() {
        let dir = TempDir::new().unwrap();
        let first = ensure_cached_icon_file_in(dir.path(), Some("claude-code"))
            .expect("cached icon should be created");
        assert_eq!(first, dir.path().join("claude.png"));
        assert_eq!(fs::read(&first).unwrap(), ICON_CLAUDE);

        // Calling again reuses the existing file cleanly.
        let second = ensure_cached_icon_file_in(dir.path(), Some("CLAUDE"))
            .expect("cached icon should be reused");
        assert_eq!(first, second);

        // Fallback to gato.png for None or unbranded tools.
        let fallback =
            ensure_cached_icon_file_in(dir.path(), None).expect("fallback icon should be created");
        assert_eq!(fallback, dir.path().join("gato.png"));
        assert_eq!(fs::read(&fallback).unwrap(), ICON_GATO);

        // Public wrapper also works against temp_dir().
        let public_path = ensure_cached_icon_file(Some("agy")).expect("public cached icon");
        assert!(public_path.ends_with("gato-notif-icons/antigravity.png"));
        assert_eq!(fs::read(&public_path).unwrap(), ICON_ANTIGRAVITY);
    }

    #[test]
    fn write_ephemeral_icon_file_creates_unique_pngs_and_sweeps_stale_ones() {
        let dir = TempDir::new().unwrap();
        let p1 = write_ephemeral_icon_file_in(dir.path(), Some("agy"), EPHEMERAL_MAX_AGE)
            .expect("first ephemeral icon");
        let p2 = write_ephemeral_icon_file_in(dir.path(), Some("agy"), EPHEMERAL_MAX_AGE)
            .expect("second ephemeral icon");

        assert_ne!(p1, p2, "consecutive ephemeral files must have unique paths");
        assert_eq!(p1.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(p2.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(fs::read(&p1).unwrap(), ICON_ANTIGRAVITY);
        assert_eq!(fs::read(&p2).unwrap(), ICON_ANTIGRAVITY);

        // Sleep briefly and invoke with a tiny max_age to verify stale files are swept.
        std::thread::sleep(Duration::from_millis(25));
        let p3 = write_ephemeral_icon_file_in(dir.path(), Some("gemini"), Duration::from_millis(5))
            .expect("third ephemeral icon");
        assert!(!p1.exists(), "stale ephemeral file p1 should be swept");
        assert!(!p2.exists(), "stale ephemeral file p2 should be swept");
        assert!(p3.exists(), "newly written ephemeral file p3 must remain");
        assert_eq!(fs::read(&p3).unwrap(), ICON_GEMINI);

        // Verify public wrapper writes unique files and clean up after test.
        let pub1 = write_ephemeral_icon_file(Some("codex")).expect("pub ephemeral 1");
        let pub2 = write_ephemeral_icon_file(Some("codex")).expect("pub ephemeral 2");
        assert_ne!(pub1, pub2);
        assert_eq!(fs::read(&pub1).unwrap(), ICON_CODEX);
        let _ = fs::remove_file(&pub1);
        let _ = fs::remove_file(&pub2);
    }
}
