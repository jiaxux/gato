//! Native file picker & workspace file upload/staging helpers (`.aoe-uploads/`).
//!
//! Supports:
//! - Cross-platform native multi-file OS dialog (`pick_upload_files`) without adding
//!   extra Cargo dependencies (macOS `osascript`, Linux `zenity`/`kdialog`, Windows PowerShell).
//! - Local staging into `<project_path>/.aoe-uploads/<ts>-<sanitized_name>` with automatic
//!   `.git/info/exclude` registration (handles both standard `.git/` directories and git
//!   worktree `.git` pointer files).
//! - Direct local fallback for `paste_session_image` (`.aoe-pasted-images/`).
//! - Magic-byte + extension MIME inference and `is_image` classification.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use anyhow::anyhow;
use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;

#[cfg(target_os = "linux")]
use crate::env_path;
use crate::models::{PasteImageResponse, StagedFileResult};

/// Maximum size for a single uploaded/staged file (50 MiB).
pub const MAX_UPLOAD_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum decoded size for a clipboard pasted image (10 MiB).
pub const MAX_PASTE_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub const UPLOADS_DIR_NAME: &str = ".aoe-uploads";
pub const PASTED_IMAGES_DIR_NAME: &str = ".aoe-pasted-images";

static UPLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Strip optional `data:<mime>;base64,` URI prefix and return `(optional_mime, pure_base64)`.
pub fn strip_data_url_base64(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some(after_data) = trimmed.strip_prefix("data:") {
        if let Some(idx) = after_data.find(";base64,") {
            let mime = after_data[..idx].trim();
            let b64 = after_data[idx + ";base64,".len()..].trim();
            return ((!mime.is_empty()).then_some(mime), b64);
        }
    }
    if let Some(idx) = trimmed.find(";base64,") {
        return (None, trimmed[idx + ";base64,".len()..].trim());
    }
    (None, trimmed)
}

/// Sanitize an untrusted filename into a safe single-segment basename free of
/// path separators, traversal sequences, control characters, or leading dots.
pub fn sanitize_upload_filename(raw: &str) -> String {
    let base = raw.trim().rsplit(['/', '\\']).next().unwrap_or("").trim();

    let mut out = String::with_capacity(base.len().min(120));
    for ch in base.chars() {
        if out.len() >= 120 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else if ch.is_whitespace() {
            if !out.ends_with('_') {
                out.push('_');
            }
        } else if !ch.is_control() {
            out.push('_');
        }
    }

    // Collapse dangerous sequences and strip leading dots/dashes so the name can never
    // be interpreted as `.`, `..`, hidden dotfiles, or a CLI flag (`-rf`).
    while out.contains("..") {
        out = out.replace("..", ".");
    }
    let cleaned = out.trim_matches(|c| c == '.' || c == '_' || c == '-');
    if cleaned.is_empty() {
        "upload.bin".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Sniff common image/document magic bytes from the leading slice of a file.
pub fn sniff_magic_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 5 && &bytes[..5] == b"%PDF-" {
        return Some("application/pdf");
    }
    None
}

/// Infer MIME type from magic bytes, optional caller hint, and file extension.
/// Returns `(mime, is_image)`.
pub fn infer_mime_and_is_image(
    filename: &str,
    hint: Option<&str>,
    head_bytes: Option<&[u8]>,
) -> (String, bool) {
    let clean_hint = hint
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("application/octet-stream"));

    if let Some(magic) = head_bytes.and_then(sniff_magic_mime) {
        let is_img = magic.starts_with("image/");
        return (magic.to_string(), is_img);
    }

    if let Some(h) = clean_hint {
        let lower = h.to_ascii_lowercase();
        let is_img = lower.starts_with("image/");
        return (lower, is_img);
    }

    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "heic" | "heif" => "image/heic",
        "pdf" => "application/pdf",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "json" | "jsonl" => "application/json",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "ts" | "mts" | "cts" => "text/typescript",
        "tsx" | "jsx" => "text/plain",
        "rs" | "py" | "go" | "java" | "c" | "cc" | "cpp" | "h" | "hpp" | "rb" | "sh" | "zsh"
        | "bash" | "sql" | "swift" | "kt" => "text/plain",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        _ => "application/octet-stream",
    };

    (mime.to_string(), mime.starts_with("image/"))
}

/// Resolve the effective git directory (supporting normal repos and linked worktrees)
/// and ensure `entry` (e.g. `.aoe-uploads/`) is listed in `<git_common_dir>/info/exclude`.
pub fn ensure_git_info_exclude_entry(project_dir: &Path, entry: &str) {
    let Some(git_dir) = find_git_common_dir(project_dir) else {
        return;
    };
    let info_dir = git_dir.join("info");
    if fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude_path = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    let trimmed_entry = entry.trim();
    if existing.lines().any(|line| line.trim() == trimmed_entry) {
        return;
    }
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude_path)
    {
        if !existing.is_empty() && !existing.ends_with('\n') {
            let _ = writeln!(file);
        }
        let _ = writeln!(file, "{trimmed_entry}");
    }
}

/// Locate the git common directory (where `info/exclude` lives) by walking up from `start`.
/// Handles both standard `.git/` directories and linked worktree `.git` pointer files.
fn find_git_common_dir(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        if dot_git.is_file() {
            let content = fs::read_to_string(&dot_git).ok()?;
            let raw_gitdir = content
                .lines()
                .find_map(|l| l.trim().strip_prefix("gitdir:"))
                .map(str::trim)?;
            let gitdir = if Path::new(raw_gitdir).is_absolute() {
                PathBuf::from(raw_gitdir)
            } else {
                dir.join(raw_gitdir)
            };
            // Linked worktrees store a `commondir` pointer to the main `.git` dir where
            // `info/exclude` is shared across worktrees.
            let commondir_file = gitdir.join("commondir");
            if let Ok(common_raw) = fs::read_to_string(&commondir_file) {
                let common_trimmed = common_raw.trim();
                if !common_trimmed.is_empty() {
                    let common = if Path::new(common_trimmed).is_absolute() {
                        PathBuf::from(common_trimmed)
                    } else {
                        gitdir.join(common_trimmed)
                    };
                    if common.is_dir() {
                        return Some(common);
                    }
                }
            }
            if gitdir.is_dir() {
                return Some(gitdir);
            }
            return None;
        }
        cur = dir.parent();
    }
    None
}

fn unique_upload_filename(uploads_dir: &Path, sanitized_name: &str) -> String {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let candidate = format!("{ts_ms}-{sanitized_name}");
    if !uploads_dir.join(&candidate).exists() {
        return candidate;
    }
    let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{ts_ms}-{seq}-{sanitized_name}")
}

/// Stage raw bytes directly into `<project_dir>/.aoe-uploads/<ts>-<sanitized_name>`.
pub fn stage_bytes_locally(
    project_dir: &Path,
    filename: &str,
    mime_hint: Option<&str>,
    bytes: &[u8],
) -> Result<StagedFileResult> {
    if bytes.is_empty() {
        bail!("Cannot upload an empty file");
    }
    if bytes.len() as u64 > MAX_UPLOAD_FILE_BYTES {
        bail!(
            "File '{}' exceeds the {} MiB upload limit",
            filename,
            MAX_UPLOAD_FILE_BYTES / (1024 * 1024)
        );
    }
    if !project_dir.is_dir() {
        bail!(
            "Session project directory does not exist: {}",
            project_dir.display()
        );
    }

    let uploads_dir = project_dir.join(UPLOADS_DIR_NAME);
    fs::create_dir_all(&uploads_dir).with_context(|| {
        format!(
            "failed to create uploads directory {}",
            uploads_dir.display()
        )
    })?;
    ensure_git_info_exclude_entry(project_dir, &format!("{UPLOADS_DIR_NAME}/"));

    let sanitized = sanitize_upload_filename(filename);
    let final_name = unique_upload_filename(&uploads_dir, &sanitized);
    let dest_path = uploads_dir.join(&final_name);
    fs::write(&dest_path, bytes)
        .with_context(|| format!("failed to write staged file {}", dest_path.display()))?;

    let head = &bytes[..bytes.len().min(32)];
    let (mime, is_image) = infer_mime_and_is_image(&sanitized, mime_hint, Some(head));

    Ok(StagedFileResult {
        path: dest_path.to_string_lossy().into_owned(),
        relative_path: format!("{UPLOADS_DIR_NAME}/{final_name}"),
        name: sanitized,
        size: bytes.len() as u64,
        mime,
        is_image,
    })
}

/// Copy an existing local OS file into `<project_dir>/.aoe-uploads/<ts>-<sanitized_name>`.
pub fn stage_local_path_to_workspace(
    project_dir: &Path,
    src_path: &Path,
) -> Result<StagedFileResult> {
    let meta = fs::metadata(src_path)
        .with_context(|| format!("Cannot read file '{}'", src_path.display()))?;
    if !meta.is_file() {
        bail!("Path is not a regular file: {}", src_path.display());
    }
    let size = meta.len();
    if size == 0 {
        bail!("Cannot stage empty file: {}", src_path.display());
    }
    if size > MAX_UPLOAD_FILE_BYTES {
        bail!(
            "File '{}' ({size} bytes) exceeds the {} MiB upload limit",
            src_path.display(),
            MAX_UPLOAD_FILE_BYTES / (1024 * 1024)
        );
    }
    if !project_dir.is_dir() {
        bail!(
            "Session project directory does not exist: {}",
            project_dir.display()
        );
    }

    let orig_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("upload.bin");
    let sanitized = sanitize_upload_filename(orig_name);

    // Sniff magic bytes from file header without loading large files completely into memory.
    let mut head = [0u8; 32];
    let head_len = fs::File::open(src_path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let (mime, is_image) = infer_mime_and_is_image(&sanitized, None, Some(&head[..head_len]));

    let uploads_dir = project_dir.join(UPLOADS_DIR_NAME);
    fs::create_dir_all(&uploads_dir).with_context(|| {
        format!(
            "failed to create uploads directory {}",
            uploads_dir.display()
        )
    })?;
    ensure_git_info_exclude_entry(project_dir, &format!("{UPLOADS_DIR_NAME}/"));

    let final_name = unique_upload_filename(&uploads_dir, &sanitized);
    let dest_path = uploads_dir.join(&final_name);
    fs::copy(src_path, &dest_path).with_context(|| {
        format!(
            "failed to copy '{}' into '{}'",
            src_path.display(),
            dest_path.display()
        )
    })?;

    Ok(StagedFileResult {
        path: dest_path.to_string_lossy().into_owned(),
        relative_path: format!("{UPLOADS_DIR_NAME}/{final_name}"),
        name: sanitized,
        size,
        mime,
        is_image,
    })
}

/// Direct local fallback for `paste_session_image` when `gato serve` is unavailable.
pub fn stage_paste_image_locally(
    project_dir: &Path,
    data_base64: &str,
    mime_hint: &str,
) -> Result<PasteImageResponse> {
    let (data_url_mime, b64) = strip_data_url_base64(data_base64);
    if b64.is_empty() {
        bail!("Empty image data");
    }
    let bytes = BASE64.decode(b64).context("Invalid base64 image payload")?;
    if bytes.is_empty() {
        bail!("Empty decoded image payload");
    }
    if bytes.len() > MAX_PASTE_IMAGE_BYTES {
        bail!(
            "Pasted image exceeds the {} MiB limit",
            MAX_PASTE_IMAGE_BYTES / (1024 * 1024)
        );
    }
    if !project_dir.is_dir() {
        bail!(
            "Session project directory does not exist: {}",
            project_dir.display()
        );
    }

    let head = &bytes[..bytes.len().min(32)];
    let (mime, _) =
        infer_mime_and_is_image("paste.png", data_url_mime.or(Some(mime_hint)), Some(head));
    let ext = match mime.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "png",
    };

    let dir = project_dir.join(PASTED_IMAGES_DIR_NAME);
    fs::create_dir_all(&dir)?;
    ensure_git_info_exclude_entry(project_dir, &format!("{PASTED_IMAGES_DIR_NAME}/"));
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        let _ = fs::write(&gitignore, "*\n");
    }

    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let filename = format!("aoe-paste-{ts_ms}-{seq}.{ext}");
    let dest = dir.join(&filename);
    fs::write(&dest, &bytes)?;

    Ok(PasteImageResponse {
        path: dest.to_string_lossy().into_owned(),
    })
}

/// Read a local file for upload to a remote session, returning `(sanitized_name, mime, bytes)`.
pub fn read_local_file_for_upload(src_path: &Path) -> Result<(String, String, Vec<u8>)> {
    let meta = fs::metadata(src_path)
        .with_context(|| format!("Cannot read file '{}'", src_path.display()))?;
    if !meta.is_file() {
        bail!("Path is not a regular file: {}", src_path.display());
    }
    if meta.len() == 0 {
        bail!("Cannot upload empty file: {}", src_path.display());
    }
    if meta.len() > MAX_UPLOAD_FILE_BYTES {
        bail!(
            "File '{}' exceeds the {} MiB upload limit",
            src_path.display(),
            MAX_UPLOAD_FILE_BYTES / (1024 * 1024)
        );
    }
    let bytes =
        fs::read(src_path).with_context(|| format!("Failed to read '{}'", src_path.display()))?;
    let orig_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("upload.bin");
    let sanitized = sanitize_upload_filename(orig_name);
    let head = &bytes[..bytes.len().min(32)];
    let (mime, _) = infer_mime_and_is_image(&sanitized, None, Some(head));
    Ok((sanitized, mime, bytes))
}

/// Open a native OS multi-file picker dialog and return selected absolute file paths.
/// Returns an empty `Vec` if the user cancels the dialog.
pub fn pick_upload_files() -> Result<Vec<String>> {
    #[cfg(target_os = "macos")]
    {
        // AppleScript `choose file with multiple selections allowed` works natively
        // without adding Cargo dependencies and returns exact POSIX paths separated by LF.
        let script = r#"
try
  set chosenFiles to choose file with prompt "Select files to attach" with multiple selections allowed
  set outLines to {}
  repeat with f in chosenFiles
    set end of outLines to POSIX path of f
  end repeat
  set AppleScript's text item delimiters to linefeed
  return outLines as text
on error errMsg number errNum
  if errNum is -128 then
    return ""
  else
    error errMsg number errNum
  end if
end try
"#;
        let output = Command::new("osascript")
            .args(["-e", script])
            .stdin(Stdio::null())
            .output()
            .context("failed to launch macOS file picker (osascript)")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("-128") || stderr.to_ascii_lowercase().contains("cancel") {
                return Ok(Vec::new());
            }
            bail!("File picker failed: {}", stderr.trim());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(parse_picker_lines(&stdout))
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(zenity) = env_path::resolve_binary("zenity") {
            let output = Command::new(zenity)
                .args([
                    "--file-selection",
                    "--multiple",
                    "--separator=\n",
                    "--title=Select files to attach",
                ])
                .stdin(Stdio::null())
                .output()
                .context("failed to launch zenity file picker")?;
            if output.status.code() == Some(1) || output.status.code() == Some(5) {
                return Ok(Vec::new());
            }
            if !output.status.success() {
                bail!(
                    "zenity file picker failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            return Ok(parse_picker_lines(&String::from_utf8_lossy(&output.stdout)));
        }
        if let Some(kdialog) = env_path::resolve_binary("kdialog") {
            let output = Command::new(kdialog)
                .args(["--getopenfilename", "--multiple", "--separate-output", "."])
                .stdin(Stdio::null())
                .output()
                .context("failed to launch kdialog file picker")?;
            if output.status.code() == Some(1) {
                return Ok(Vec::new());
            }
            if !output.status.success() {
                bail!(
                    "kdialog file picker failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            return Ok(parse_picker_lines(&String::from_utf8_lossy(&output.stdout)));
        }
        Err(anyhow!(
            "No native Linux file dialog found (install `zenity` or `kdialog`)"
        ))
    }

    #[cfg(target_os = "windows")]
    {
        let ps = r#"
Add-Type -AssemblyName System.Windows.Forms
$dlg = New-Object System.Windows.Forms.OpenFileDialog
$dlg.Multiselect = $true
$dlg.Title = "Select files to attach"
if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
  $dlg.FileNames | ForEach-Object { Write-Output $_ }
}
"#;
        let output = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", ps])
            .stdin(Stdio::null())
            .output()
            .context("failed to launch Windows file picker")?;
        if !output.status.success() {
            return Ok(Vec::new());
        }
        Ok(parse_picker_lines(&String::from_utf8_lossy(&output.stdout)))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(anyhow!("Native file picker is not supported on this OS"))
    }
}

fn parse_picker_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn sanitizes_upload_filenames_against_traversal_and_flags() {
        assert_eq!(sanitize_upload_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_upload_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_upload_filename("C:\\Users\\dev\\my file (1).png"),
            "my_file__1_.png"
        );
        assert_eq!(sanitize_upload_filename("..."), "upload.bin");
        assert_eq!(sanitize_upload_filename("-rf"), "rf");
        assert_eq!(sanitize_upload_filename("   "), "upload.bin");
    }

    #[test]
    fn infers_mime_from_magic_hint_and_extension() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
        assert_eq!(
            infer_mime_and_is_image("blob.bin", Some("application/octet-stream"), Some(&png)),
            ("image/png".to_string(), true)
        );
        let pdf = b"%PDF-1.7\n";
        assert_eq!(
            infer_mime_and_is_image("doc", None, Some(pdf)),
            ("application/pdf".to_string(), false)
        );
        assert_eq!(
            infer_mime_and_is_image("data.csv", None, Some(b"a,b,c\n")),
            ("text/csv".to_string(), false)
        );
        assert_eq!(
            infer_mime_and_is_image("photo.webp", None, None),
            ("image/webp".to_string(), true)
        );
    }

    #[test]
    fn stages_local_file_and_updates_git_info_exclude_idempotently() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join(".git/info")).unwrap();

        let src = dir.path().join("notes.md");
        fs::write(&src, b"# Hello Gato\n").unwrap();

        let staged = stage_local_path_to_workspace(&repo, &src).expect("stage file");
        assert!(Path::new(&staged.path).is_file());
        assert!(staged.relative_path.starts_with(".aoe-uploads/"));
        assert!(staged.relative_path.ends_with("-notes.md"));
        assert_eq!(staged.name, "notes.md");
        assert_eq!(staged.size, 13);
        assert_eq!(staged.mime, "text/markdown");
        assert!(!staged.is_image);

        // Stage a second file to verify `.git/info/exclude` is idempotent.
        let staged2 = stage_bytes_locally(
            &repo,
            "pic.png",
            None,
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1],
        )
        .expect("stage bytes");
        assert!(staged2.is_image);
        assert_eq!(staged2.mime, "image/png");

        let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        let count = exclude
            .lines()
            .filter(|l| l.trim() == ".aoe-uploads/")
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn updates_worktree_commondir_info_exclude() {
        let dir = TempDir::new().unwrap();
        let main_git = dir.path().join("main/.git");
        let wt_git = main_git.join("worktrees/wt1");
        let wt_dir = dir.path().join("wt1");
        fs::create_dir_all(main_git.join("info")).unwrap();
        fs::create_dir_all(&wt_git).unwrap();
        fs::create_dir_all(&wt_dir).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt_dir.join(".git"),
            format!("gitdir: {}\n", wt_git.display()),
        )
        .unwrap();

        let staged = stage_bytes_locally(&wt_dir, "hello.txt", None, b"hi").unwrap();
        assert_eq!(staged.name, "hello.txt");

        let exclude = fs::read_to_string(main_git.join("info/exclude")).unwrap();
        assert!(exclude.lines().any(|l| l.trim() == ".aoe-uploads/"));
    }

    #[test]
    fn paste_image_local_fallback_decodes_data_url_and_returns_path() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".git/info")).unwrap();
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 1, 2];
        let b64 = format!("data:image/png;base64,{}", BASE64.encode(png));
        let res = stage_paste_image_locally(dir.path(), &b64, "image/png").unwrap();
        assert!(Path::new(&res.path).is_file());
        assert!(res.path.ends_with(".png"));
    }
}
