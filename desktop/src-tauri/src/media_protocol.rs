//! Local media transport for Gato Desktop:
//! - Authenticated in-process loopback HTTP/1.1 Range media server
//!   (`http://127.0.0.1:<ephemeral>/media?token=...&path=...`) using Tokio
//!   streaming I/O (64 KiB chunks, zero RAM spikes, true `206 Partial Content`
//!   seeking for macOS WKWebView `AVPlayer` `<video>` and native PDFKit `<iframe>`)
//! - Backward-compatible `gato-media://` Tauri v2 custom URI scheme handler
//! - Confined local media resolver (`resolve_local_media`) with `modified_ms`
//! - Bounded workspace/artifact media discovery (`list_session_media`)
//!
//! Security guarantees across both transports:
//! - Strict `Host` header check (`127.0.0.1:<port>` / `localhost:<port>`)
//! - Constant-time 256-bit per-launch random token authentication
//! - Strict canonical path confinement (`root`, `artifact_dir`, `$HOME`, temp dirs)
//! - Regular files only + strict media-extension allowlist
//! - `X-Content-Type-Options: nosniff`, `Content-Disposition: inline`,
//!   `Accept-Ranges: bytes`, `Cache-Control: private, no-store, no-cache`, `ETag`, and
//!   `Content-Security-Policy: sandbox` on SVGs.

use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use tauri::http::{header, Method, Request, Response, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Semaphore;

use crate::models::{LocalMediaInfo, WorkspaceMediaEntry};

/// Maximum bytes returned in a single `gato-media://` `206 Partial Content` Range slice (4 MiB).
pub const MAX_MEDIA_RANGE_CHUNK: u64 = 4 * 1024 * 1024;
/// Maximum file size served in an un-ranged `gato-media://` `200 OK` response (64 MiB).
pub const MAX_MEDIA_FULL_BYTES: u64 = 64 * 1024 * 1024;
/// Streaming buffer chunk size for the loopback HTTP/1.1 media server (64 KiB).
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum HTTP request header block accepted by the loopback media server (16 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
/// Maximum concurrent connections handled by the loopback media server.
const MAX_MEDIA_CONNECTIONS: usize = 64;
/// Timeout for reading an HTTP request header block on loopback.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded BFS workspace media discovery limits (`list_session_media`).
const MEDIA_SCAN_MAX_DEPTH: usize = 5;
const MEDIA_SCAN_MAX_ENTRIES_VISITED: usize = 10_000;
const MEDIA_SCAN_MAX_COLLECTED: usize = 1_000;
const MEDIA_SCAN_DEFAULT_LIMIT: usize = 120;
const MEDIA_SCAN_MAX_LIMIT: usize = 300;
const MEDIA_SCAN_SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    ".next",
    "__pycache__",
    ".venv",
    "venv",
    ".cache",
    "build",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".cargo",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Pdf,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Video => "video",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaTypeSpec {
    pub kind: MediaKind,
    pub mime: &'static str,
}

/// Strict media extension allowlist matching Gato's server media endpoint.
pub fn media_type_for_extension(ext: &str) -> Option<MediaTypeSpec> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/png",
        }),
        "jpg" | "jpeg" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/jpeg",
        }),
        "webp" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/webp",
        }),
        "gif" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/gif",
        }),
        "svg" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/svg+xml",
        }),
        "bmp" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/bmp",
        }),
        "avif" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/avif",
        }),
        "tif" | "tiff" => Some(MediaTypeSpec {
            kind: MediaKind::Image,
            mime: "image/tiff",
        }),
        "pdf" => Some(MediaTypeSpec {
            kind: MediaKind::Pdf,
            mime: "application/pdf",
        }),
        "mp4" | "m4v" => Some(MediaTypeSpec {
            kind: MediaKind::Video,
            mime: "video/mp4",
        }),
        "mov" => Some(MediaTypeSpec {
            kind: MediaKind::Video,
            mime: "video/quicktime",
        }),
        "webm" => Some(MediaTypeSpec {
            kind: MediaKind::Video,
            mime: "video/webm",
        }),
        "mkv" => Some(MediaTypeSpec {
            kind: MediaKind::Video,
            mime: "video/x-matroska",
        }),
        "avi" => Some(MediaTypeSpec {
            kind: MediaKind::Video,
            mime: "video/x-msvideo",
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedMedia {
    canonical: PathBuf,
    spec: MediaTypeSpec,
    size_bytes: u64,
    modified_ms: u64,
    filename: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolveError {
    BadRequest(&'static str),
    NotFound(&'static str),
    Forbidden(&'static str),
    UnsupportedMediaType(&'static str),
}

impl ResolveError {
    fn status_and_message(self) -> (StatusCode, &'static str) {
        match self {
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
            Self::NotFound(msg) => (StatusCode::NOT_FOUND, msg),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, msg),
            Self::UnsupportedMediaType(msg) => (StatusCode::UNSUPPORTED_MEDIA_TYPE, msg),
        }
    }
}

fn metadata_modified_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn format_etag(modified_ms: u64, size_bytes: u64) -> String {
    format!("\"{modified_ms:x}-{size_bytes:x}\"")
}

/// Default extra allowed roots for production local media serving:
/// canonicalized `std::env::temp_dir()` and Unix `/tmp` (resolves to `/private/tmp` on macOS)
/// so agent-generated screenshots/plots/videos in `/tmp` or `$TMPDIR` render seamlessly.
pub fn default_extra_media_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(canon_tmp) = std::env::temp_dir().canonicalize() {
        roots.push(canon_tmp);
    }
    #[cfg(unix)]
    {
        if let Ok(canon_unix_tmp) = Path::new("/tmp").canonicalize() {
            if !roots.iter().any(|r| r == &canon_unix_tmp) {
                roots.push(canon_unix_tmp);
            }
        }
    }
    roots
}

fn expand_optional_root(path: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(s) = path.to_str() {
        if s == "~" {
            return home.and_then(|h| h.canonicalize().ok());
        }
        if let Some(rest) = s.strip_prefix("~/") {
            return home.and_then(|h| h.join(rest).canonicalize().ok());
        }
    }
    path.canonicalize().ok()
}

/// Resolve and validate a media path against allowed canonical roots (parameterized
/// with explicit `extra_allowed_roots` so unit tests stay strictly isolated).
fn resolve_confined_media_with_roots(
    raw_path: &str,
    root: Option<&Path>,
    artifact_dir: Option<&Path>,
    home: Option<&Path>,
    extra_allowed_roots: &[PathBuf],
) -> Result<ResolvedMedia, ResolveError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ResolveError::BadRequest("Invalid media path"));
    }

    let (stripped, had_file_scheme) = if let Some(rest) = trimmed.strip_prefix("file://localhost") {
        (rest, true)
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        (rest, true)
    } else {
        (trimmed, false)
    };

    // Strip any trailing #fragment or ?query embedded in a markdown/file link.
    let cleaned_raw = stripped
        .split('#')
        .next()
        .unwrap_or(stripped)
        .split('?')
        .next()
        .unwrap_or(stripped)
        .trim();

    let decoded_owned;
    let cleaned = if had_file_scheme {
        let mut unescaped = if cleaned_raw.contains('%') {
            percent_decode(cleaned_raw)
        } else {
            cleaned_raw.to_string()
        };
        // Windows file URI: file:///C:/Users/... -> C:/Users/...
        let bytes = unescaped.as_bytes();
        if bytes.len() >= 4
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && (bytes[3] == b'/' || bytes[3] == b'\\')
        {
            unescaped.remove(0);
        }
        decoded_owned = unescaped;
        decoded_owned.trim()
    } else {
        cleaned_raw
    };

    if cleaned.is_empty() || cleaned.contains('\0') {
        return Err(ResolveError::BadRequest("Invalid media path"));
    }

    let expanded = if let Some(rest) = cleaned.strip_prefix("~/") {
        let h = home.ok_or(ResolveError::BadRequest("Cannot expand home directory"))?;
        h.join(rest)
    } else if cleaned == "~" || cleaned.starts_with('~') {
        return Err(ResolveError::BadRequest("Invalid media path"));
    } else {
        PathBuf::from(cleaned)
    };

    let mut allowed_roots: Vec<PathBuf> = Vec::with_capacity(3 + extra_allowed_roots.len());
    let mut relative_bases: Vec<PathBuf> = Vec::with_capacity(2);

    if let Some(r) = root.and_then(|p| expand_optional_root(p, home)) {
        relative_bases.push(r.clone());
        allowed_roots.push(r);
    }
    if let Some(a) = artifact_dir.and_then(|p| expand_optional_root(p, home)) {
        if !relative_bases.iter().any(|existing| existing == &a) {
            relative_bases.push(a.clone());
        }
        if !allowed_roots.iter().any(|existing| existing == &a) {
            allowed_roots.push(a);
        }
    }
    if let Some(h) = home.and_then(|p| p.canonicalize().ok()) {
        if !allowed_roots.iter().any(|existing| existing == &h) {
            allowed_roots.push(h);
        }
    }
    for extra in extra_allowed_roots {
        if let Ok(canon) = extra.canonicalize() {
            if !allowed_roots.iter().any(|existing| existing == &canon) {
                allowed_roots.push(canon);
            }
        }
    }

    if allowed_roots.is_empty() {
        return Err(ResolveError::Forbidden("No allowed media roots configured"));
    }

    let candidates: Vec<PathBuf> = if expanded.is_absolute() {
        vec![expanded]
    } else {
        relative_bases.iter().map(|b| b.join(&expanded)).collect()
    };

    let canonical = candidates
        .into_iter()
        .find_map(|c| c.canonicalize().ok())
        .ok_or(ResolveError::NotFound("Media file not found"))?;

    // Check confinement BEFORE checking file type/extension so out-of-root
    // paths cannot be probed via differing error codes.
    let confined = allowed_roots.iter().any(|r| canonical.starts_with(r));
    if !confined {
        return Err(ResolveError::Forbidden(
            "Media path outside allowed workspace, home, or temp directory",
        ));
    }

    let meta = std::fs::metadata(&canonical)
        .map_err(|_| ResolveError::NotFound("Media file not found"))?;
    if !meta.is_file() {
        return Err(ResolveError::BadRequest("Target is not a regular file"));
    }

    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .ok_or(ResolveError::UnsupportedMediaType("Unsupported media type"))?;
    let spec = media_type_for_extension(ext)
        .ok_or(ResolveError::UnsupportedMediaType("Unsupported media type"))?;

    let filename = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    Ok(ResolvedMedia {
        canonical,
        spec,
        size_bytes: meta.len(),
        modified_ms: metadata_modified_ms(&meta),
        filename,
    })
}

fn fallback_filename(raw_path: &str) -> String {
    let cleaned = raw_path
        .trim()
        .split('#')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    Path::new(cleaned)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string()
}

fn resolve_local_media_impl(
    path: &str,
    root: Option<&str>,
    artifact_dir: Option<&str>,
    home: Option<&Path>,
    extra_allowed_roots: &[PathBuf],
) -> LocalMediaInfo {
    let root_path = root.map(str::trim).filter(|s| !s.is_empty()).map(Path::new);
    let art_path = artifact_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);

    match resolve_confined_media_with_roots(path, root_path, art_path, home, extra_allowed_roots) {
        Ok(resolved) => LocalMediaInfo {
            exists: true,
            kind: Some(resolved.spec.kind.as_str().to_string()),
            mime: Some(resolved.spec.mime.to_string()),
            size_bytes: resolved.size_bytes,
            resolved_path: Some(resolved.canonical.to_string_lossy().into_owned()),
            filename: resolved.filename,
            modified_ms: Some(resolved.modified_ms),
            mtime_ms: Some(resolved.modified_ms),
        },
        Err(_) => LocalMediaInfo {
            exists: false,
            kind: None,
            mime: None,
            size_bytes: 0,
            resolved_path: None,
            filename: fallback_filename(path),
            modified_ms: None,
            mtime_ms: None,
        },
    }
}

/// Resolve and stat a local media file with explicit `home` (no extra temp roots;
/// used for deterministic unit tests).
pub fn resolve_local_media_with_home(
    path: &str,
    root: Option<&str>,
    artifact_dir: Option<&str>,
    home: Option<&Path>,
) -> LocalMediaInfo {
    resolve_local_media_impl(path, root, artifact_dir, home, &[])
}

/// Production entrypoint using `dirs::home_dir()` + canonicalized temp roots (`/tmp`, `$TMPDIR`).
pub fn resolve_local_media(
    path: &str,
    root: Option<&str>,
    artifact_dir: Option<&str>,
) -> LocalMediaInfo {
    let home = dirs::home_dir();
    let extra = default_extra_media_roots();
    resolve_local_media_impl(path, root, artifact_dir, home.as_deref(), &extra)
}

// ============================================================================
// Workspace & Artifact Media Discovery (`list_session_media`)
// ============================================================================

fn scan_media_root_bfs(
    base_dir: &Path,
    source: &str,
    seen: &mut HashSet<PathBuf>,
    collected: &mut Vec<WorkspaceMediaEntry>,
) {
    let Ok(canon_base) = base_dir.canonicalize() else {
        return;
    };
    if !canon_base.is_dir() {
        return;
    }

    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((canon_base.clone(), 0));
    let mut visited = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        if visited >= MEDIA_SCAN_MAX_ENTRIES_VISITED || collected.len() >= MEDIA_SCAN_MAX_COLLECTED
        {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited >= MEDIA_SCAN_MAX_ENTRIES_VISITED
                || collected.len() >= MEDIA_SCAN_MAX_COLLECTED
            {
                break;
            }
            // `entry.file_type()` does NOT follow symlinks, avoiding loops & escapes.
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if ft.is_dir() {
                if depth < MEDIA_SCAN_MAX_DEPTH {
                    let name = entry.file_name();
                    let name_s = name.to_string_lossy();
                    if !MEDIA_SCAN_SKIP_DIRS.contains(&name_s.as_ref()) {
                        queue.push_back((path, depth + 1));
                    }
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let Some(spec) = media_type_for_extension(ext) else {
                continue;
            };
            let Ok(canon) = path.canonicalize() else {
                continue;
            };
            if !canon.starts_with(&canon_base) || !seen.insert(canon.clone()) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&canon) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let rel = canon
                .strip_prefix(&canon_base)
                .ok()
                .map(|p| {
                    p.components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    canon
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_string()
                });
            let filename = canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();

            collected.push(WorkspaceMediaEntry {
                path: canon.to_string_lossy().into_owned(),
                relative_path: rel,
                filename,
                kind: spec.kind.as_str().to_string(),
                mime: spec.mime.to_string(),
                size_bytes: meta.len(),
                modified_ms: metadata_modified_ms(&meta),
                source: source.to_string(),
            });
        }
    }
}

/// Bounded BFS discovery of media files inside `root` (and optional `artifact_dir`),
/// sorted newest `modified_ms` first, deduplicated by canonical path.
pub fn list_session_media(
    root: &str,
    artifact_dir: Option<&str>,
    limit: Option<usize>,
) -> Vec<WorkspaceMediaEntry> {
    let cap = limit
        .unwrap_or(MEDIA_SCAN_DEFAULT_LIMIT)
        .clamp(1, MEDIA_SCAN_MAX_LIMIT);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut collected: Vec<WorkspaceMediaEntry> = Vec::new();

    let trimmed_root = root.trim();
    if !trimmed_root.is_empty() {
        scan_media_root_bfs(
            Path::new(trimmed_root),
            "workspace",
            &mut seen,
            &mut collected,
        );
    }

    if let Some(art) = artifact_dir.map(str::trim).filter(|s| !s.is_empty()) {
        scan_media_root_bfs(Path::new(art), "artifact", &mut seen, &mut collected);
    }

    collected.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });
    collected.truncate(cap);
    collected
}

// ============================================================================
// HTTP Range & Query Parsing Helpers
// ============================================================================

/// Parse a single HTTP `Range: bytes=...` header value, optionally capping the
/// returned span to `max_chunk` bytes (`None` for streaming unbounded spans).
fn parse_byte_range_with_cap(
    header_val: &str,
    total_len: u64,
    max_chunk: Option<u64>,
) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?.trim();
    if spec.is_empty() || spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    let (start, end) = if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let s = total_len.saturating_sub(suffix);
        (s, total_len - 1)
    } else {
        let start: u64 = start_s.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_s.is_empty() {
            match max_chunk {
                Some(cap) => start.saturating_add(cap - 1).min(total_len - 1),
                None => total_len - 1,
            }
        } else {
            let parsed_end: u64 = end_s.parse().ok()?;
            if parsed_end < start {
                return None;
            }
            parsed_end.min(total_len - 1)
        };
        (start, end)
    };

    let final_end = match max_chunk {
        Some(cap) => end.min(start.saturating_add(cap - 1)),
        None => end,
    };
    Some((start, final_end))
}

/// Parse a single HTTP `Range: bytes=...` header value capped at
/// [`MAX_MEDIA_RANGE_CHUNK`] (4 MiB) for the in-memory `gato-media://` handler.
pub fn parse_byte_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    parse_byte_range_with_cap(header_val, total_len, Some(MAX_MEDIA_RANGE_CHUNK))
}

/// Parse a single HTTP `Range: bytes=...` header value for the streaming
/// loopback HTTP/1.1 server (no artificial 4 MiB truncation; streamed in 64 KiB chunks).
pub fn parse_streaming_byte_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    parse_byte_range_with_cap(header_val, total_len, None)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Lossless UTF-8 percent-decoder for query values (`%XX`). Does NOT rewrite
/// literal `+` so filenames containing `+` stay intact.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Default)]
struct MediaQueryParams {
    token: Option<String>,
    path: Option<String>,
    root: Option<String>,
    artifact_dir: Option<String>,
}

fn parse_query_params(query: &str) -> MediaQueryParams {
    let mut out = MediaQueryParams::default();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let decoded = percent_decode(v);
        match k {
            "token" if !decoded.trim().is_empty() => out.token = Some(decoded),
            "path" => out.path = Some(decoded),
            "root" if !decoded.trim().is_empty() => out.root = Some(decoded),
            "artifact_dir" | "artifactDir" if !decoded.trim().is_empty() => {
                out.artifact_dir = Some(decoded)
            }
            _ => {}
        }
    }
    out
}

// ============================================================================
// Authenticated Loopback HTTP/1.1 Range Media Server (Zero Extra Crates)
// ============================================================================

/// Generate a 256-bit (64 lowercase hex chars) per-launch secret token from OS CSPRNG.
pub fn generate_media_server_token() -> String {
    let mut bytes = [0u8; 32];
    let mut filled = false;

    #[cfg(unix)]
    {
        if let Ok(mut urandom) = File::open("/dev/urandom") {
            if urandom.read_exact(&mut bytes).is_ok() {
                filled = true;
            }
        }
    }

    if !filled {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        for (idx, chunk) in bytes.chunks_exact_mut(8).enumerate() {
            let state = RandomState::new();
            let mut hasher = state.build_hasher();
            let nanos = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            hasher.write_u128(nanos);
            hasher.write_u32(std::process::id());
            hasher.write_usize(idx);
            chunk.copy_from_slice(&hasher.finish().to_le_bytes());
        }
    }

    let mut hex = String::with_capacity(64);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Constant-time byte-slice equality check (prevents timing leaks on token auth).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Validate `Host` header strictly matches `127.0.0.1:<port>` or `localhost:<port>`
/// to block DNS-rebinding attacks against the loopback server.
pub fn is_valid_loopback_host(host_header: &str, expected_port: u16) -> bool {
    let trimmed = host_header.trim();
    let expected_ip = format!("127.0.0.1:{expected_port}");
    let expected_lh = format!("localhost:{expected_port}");
    trimmed.eq_ignore_ascii_case(&expected_ip) || trimmed.eq_ignore_ascii_case(&expected_lh)
}

/// Connection info exposed via `DesktopState` -> `AppBootstrapInfo`.
#[derive(Debug, Clone)]
pub struct MediaServerInfo {
    pub port: u16,
    pub base_url: String,
    pub token: String,
}

/// Runtime context shared across all loopback HTTP/1.1 media connections.
#[derive(Debug, Clone)]
pub struct MediaServerContext {
    pub port: u16,
    pub token: String,
    pub home: Option<PathBuf>,
    pub extra_allowed_roots: Vec<PathBuf>,
}

/// Synchronously bound loopback listener handed off to Tokio inside Tauri `.setup()`.
pub struct PreparedMediaServer {
    pub info: MediaServerInfo,
    listener: std::net::TcpListener,
}

/// Bind an ephemeral `127.0.0.1:0` socket synchronously before `bootstrap()` can run
/// so `media_server_url` and `media_server_token` are ALWAYS ready on frame 1.
pub fn prepare_media_server() -> std::io::Result<PreparedMediaServer> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let token = generate_media_server_token();
    let base_url = format!("http://127.0.0.1:{port}");
    Ok(PreparedMediaServer {
        info: MediaServerInfo {
            port,
            base_url,
            token,
        },
        listener,
    })
}

impl PreparedMediaServer {
    /// Start serving HTTP/1.1 Range media requests on the active Tokio runtime.
    pub fn spawn(self) {
        let info = self.info;
        let std_listener = self.listener;
        let ctx = Arc::new(MediaServerContext {
            port: info.port,
            token: info.token,
            home: dirs::home_dir(),
            extra_allowed_roots: default_extra_media_roots(),
        });

        tauri::async_runtime::spawn(async move {
            let listener = match tokio::net::TcpListener::from_std(std_listener) {
                Ok(l) => l,
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to adopt loopback media TcpListener");
                    return;
                }
            };
            tracing::info!(
                base_url = %info.base_url,
                "Started authenticated loopback media Range server"
            );

            let permits = Arc::new(Semaphore::new(MAX_MEDIA_CONNECTIONS));
            loop {
                let (mut stream, _peer) = match listener.accept().await {
                    Ok(conn) => conn,
                    Err(err) => {
                        tracing::debug!(error = %err, "Loopback media accept error");
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
                    break;
                };
                let conn_ctx = Arc::clone(&ctx);
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = stream.set_nodelay(true);
                    let _ = serve_media_connection(&mut stream, &conn_ctx).await;
                });
            }
        });
    }
}

struct ParsedHttpRequest {
    method: String,
    target: String,
    host: Option<String>,
    range: Option<String>,
    authorization: Option<String>,
    if_none_match: Option<String>,
}

enum HeaderReadResult {
    Parsed(ParsedHttpRequest),
    TooLarge,
    BadRequest,
    Eof,
}

async fn read_http_request_head<S: AsyncRead + Unpin>(stream: &mut S) -> HeaderReadResult {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let mut header_end = None;

    let read_res = tokio::time::timeout(HEADER_READ_TIMEOUT, async {
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) => return Ok::<(), ()>(()),
                Ok(n) => {
                    if buf.len() + n > MAX_HTTP_HEADER_BYTES {
                        return Err(());
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos);
                        return Ok(());
                    }
                }
                Err(_) => return Ok(()),
            }
        }
    })
    .await;

    match read_res {
        Ok(Err(())) => return HeaderReadResult::TooLarge,
        Err(_) => return HeaderReadResult::Eof,
        Ok(Ok(())) => {}
    }

    let Some(end_pos) = header_end else {
        return if buf.is_empty() {
            HeaderReadResult::Eof
        } else {
            HeaderReadResult::BadRequest
        };
    };

    let Ok(head_str) = std::str::from_utf8(&buf[..end_pos]) else {
        return HeaderReadResult::BadRequest;
    };

    let mut lines = head_str.split("\r\n");
    let Some(request_line) = lines.next() else {
        return HeaderReadResult::BadRequest;
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return HeaderReadResult::BadRequest;
    };
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return HeaderReadResult::BadRequest;
    }

    let mut host = None;
    let mut range = None;
    let mut authorization = None;
    let mut if_none_match = None;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, val)) = line.split_once(':') else {
            return HeaderReadResult::BadRequest;
        };
        let val = val.trim();
        if name.eq_ignore_ascii_case("host") {
            host = Some(val.to_string());
        } else if name.eq_ignore_ascii_case("range") {
            range = Some(val.to_string());
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(val.to_string());
        } else if name.eq_ignore_ascii_case("if-none-match") {
            if_none_match = Some(val.to_string());
        }
    }

    HeaderReadResult::Parsed(ParsedHttpRequest {
        method: method.to_string(),
        target: target.to_string(),
        host,
        range,
        authorization,
        if_none_match,
    })
}

fn status_reason(status: StatusCode) -> &'static str {
    status.canonical_reason().unwrap_or("Error")
}

async fn write_http_error<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: StatusCode,
    msg: &str,
) -> std::io::Result<()> {
    let body = msg.as_bytes();
    let head = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n\r\n",
        status.as_u16(),
        status_reason(status),
        body.len(),
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

fn is_benign_disconnect(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::UnexpectedEof
    )
}

async fn stream_file_slice<S: AsyncWrite + Unpin>(
    file: &mut tokio::fs::File,
    stream: &mut S,
    mut remaining: u64,
) -> std::io::Result<()> {
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..to_read]).await?;
        if n == 0 {
            break;
        }
        if let Err(err) = stream.write_all(&buf[..n]).await {
            if is_benign_disconnect(&err) {
                return Ok(());
            }
            return Err(err);
        }
        remaining -= n as u64;
    }
    if let Err(err) = stream.flush().await {
        if !is_benign_disconnect(&err) {
            return Err(err);
        }
    }
    Ok(())
}

/// Handle a single HTTP/1.1 connection for the authenticated loopback media server.
/// Generic over `AsyncRead + AsyncWrite + Unpin` so unit tests can exercise the full
/// protocol deterministically over `tokio::io::duplex` without binding a real port.
pub async fn serve_media_connection<S>(
    stream: &mut S,
    ctx: &MediaServerContext,
) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let req = match read_http_request_head(stream).await {
        HeaderReadResult::Parsed(r) => r,
        HeaderReadResult::TooLarge => {
            return write_http_error(
                stream,
                StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
                "Request headers too large",
            )
            .await;
        }
        HeaderReadResult::BadRequest => {
            return write_http_error(stream, StatusCode::BAD_REQUEST, "Malformed HTTP request")
                .await;
        }
        HeaderReadResult::Eof => return Ok(()),
    };

    // 1. Strict Host header validation (DNS-rebinding protection)
    let Some(host_val) = req.host.as_deref() else {
        return write_http_error(stream, StatusCode::FORBIDDEN, "Missing Host header").await;
    };
    if !is_valid_loopback_host(host_val, ctx.port) {
        return write_http_error(stream, StatusCode::FORBIDDEN, "Invalid Host header").await;
    }

    // 2. CORS preflight
    if req.method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\n\
                    Access-Control-Allow-Origin: *\r\n\
                    Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                    Access-Control-Allow-Headers: Range, Content-Type, Authorization, Cache-Control, Pragma, If-None-Match\r\n\
                    Access-Control-Max-Age: 600\r\n\
                    Content-Length: 0\r\n\
                    Connection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).await?;
        return stream.flush().await;
    }

    if req.method != "GET" && req.method != "HEAD" {
        return write_http_error(stream, StatusCode::METHOD_NOT_ALLOWED, "Method not allowed")
            .await;
    }
    let is_head = req.method == "HEAD";

    // 3. Route + query parsing
    let (uri_path, query) = match req.target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (req.target.as_str(), None),
    };
    if uri_path != "/media" && uri_path != "/file" {
        return write_http_error(stream, StatusCode::NOT_FOUND, "Unknown media route").await;
    }

    let params = query.map(parse_query_params).unwrap_or_default();

    // 4. Constant-time auth token validation (query `?token=` or `Authorization: Bearer`)
    let bearer_token = req.authorization.as_deref().and_then(|v| {
        let trimmed = v.trim();
        let rest = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))?;
        let tok = rest.trim();
        if tok.is_empty() {
            None
        } else {
            Some(tok)
        }
    });
    let provided_token = params.token.as_deref().or(bearer_token);
    let authed =
        provided_token.is_some_and(|tok| constant_time_eq(tok.as_bytes(), ctx.token.as_bytes()));
    if !authed {
        return write_http_error(stream, StatusCode::FORBIDDEN, "Invalid media token").await;
    }

    let Some(raw_path) = params.path else {
        return write_http_error(
            stream,
            StatusCode::BAD_REQUEST,
            "Missing path query parameter",
        )
        .await;
    };

    // 5. Confined canonical path resolution off the Tokio worker thread
    let root_owned = params.root;
    let art_owned = params.artifact_dir;
    let home_owned = ctx.home.clone();
    let extra_owned = ctx.extra_allowed_roots.clone();
    let resolved = match tokio::task::spawn_blocking(move || {
        resolve_confined_media_with_roots(
            &raw_path,
            root_owned.as_deref().map(Path::new),
            art_owned.as_deref().map(Path::new),
            home_owned.as_deref(),
            &extra_owned,
        )
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            let (status, msg) = err.status_and_message();
            return write_http_error(stream, status, msg).await;
        }
        Err(_) => {
            return write_http_error(
                stream,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Media resolution failed",
            )
            .await;
        }
    };

    // 6. Open & stat asynchronously
    let mut file = match tokio::fs::File::open(&resolved.canonical).await {
        Ok(f) => f,
        Err(_) => {
            return write_http_error(stream, StatusCode::NOT_FOUND, "Media file not found").await;
        }
    };
    let meta = match file.metadata().await {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return write_http_error(stream, StatusCode::BAD_REQUEST, "Target is not a file").await;
        }
        Err(_) => {
            return write_http_error(
                stream,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not stat media file",
            )
            .await;
        }
    };
    let total = meta.len();
    let modified_ms = metadata_modified_ms(&meta);
    let etag = format_etag(modified_ms, total);

    // 7. Conditional ETag short-circuit when no Range header is sent
    if req.range.is_none()
        && req
            .if_none_match
            .as_deref()
            .is_some_and(|v| v.trim() == etag)
    {
        let resp = format!(
            "HTTP/1.1 304 Not Modified\r\n\
             ETag: {etag}\r\n\
             Accept-Ranges: bytes\r\n\
             Cache-Control: private, no-store, no-cache\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Connection: close\r\n\r\n"
        );
        stream.write_all(resp.as_bytes()).await?;
        return stream.flush().await;
    }

    let svg_csp = if resolved.spec.mime == "image/svg+xml" {
        "Content-Security-Policy: sandbox\r\n"
    } else {
        ""
    };

    // 8. HTTP 206 Partial Content Range streaming (supports AVPlayer scrubbing & PDF.js)
    if let Some(range_val) = req.range.as_deref() {
        let Some((start, end)) = parse_streaming_byte_range(range_val, total) else {
            let resp = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\n\
                 Content-Range: bytes */{total}\r\n\
                 Accept-Ranges: bytes\r\n\
                 X-Content-Type-Options: nosniff\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).await?;
            return stream.flush().await;
        };

        let len = end - start + 1;
        if !is_head && file.seek(SeekFrom::Start(start)).await.is_err() {
            return write_http_error(stream, StatusCode::INTERNAL_SERVER_ERROR, "Seek failed")
                .await;
        }

        let head = format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: {}\r\n\
             Content-Length: {len}\r\n\
             Content-Range: bytes {start}-{end}/{total}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Disposition: inline\r\n\
             X-Content-Type-Options: nosniff\r\n\
             Cache-Control: private, no-store, no-cache\r\n\
             ETag: {etag}\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Access-Control-Expose-Headers: Content-Range, Content-Length, Accept-Ranges, Content-Type, ETag\r\n\
             {svg_csp}\
             Connection: close\r\n\r\n",
            resolved.spec.mime,
        );
        stream.write_all(head.as_bytes()).await?;
        if is_head {
            return stream.flush().await;
        }
        return stream_file_slice(&mut file, stream, len).await;
    }

    // 9. Full 200 OK streaming response (zero 64 MiB limit; constant 64 KiB RAM)
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {}\r\n\
         Content-Length: {total}\r\n\
         Accept-Ranges: bytes\r\n\
         Content-Disposition: inline\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: private, no-store, no-cache\r\n\
         ETag: {etag}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Content-Range, Content-Length, Accept-Ranges, Content-Type, ETag\r\n\
         {svg_csp}\
         Connection: close\r\n\r\n",
        resolved.spec.mime,
    );
    stream.write_all(head.as_bytes()).await?;
    if is_head {
        return stream.flush().await;
    }
    stream_file_slice(&mut file, stream, total).await
}

// ============================================================================
// Backward-Compatible `gato-media://` Custom URI Scheme Handler
// ============================================================================

fn build_error_response(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(msg.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn apply_common_headers(
    mut builder: tauri::http::response::Builder,
    mime: &'static str,
    etag: &str,
) -> tauri::http::response::Builder {
    builder = builder
        .header(header::CONTENT_TYPE, mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-store, no-cache")
        .header(header::ETAG, etag)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Range, Content-Length, Accept-Ranges, Content-Type, ETag",
        );
    if mime == "image/svg+xml" {
        builder = builder.header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    builder
}

fn handle_request_impl(
    request: Request<Vec<u8>>,
    home: Option<&Path>,
    extra_allowed_roots: &[PathBuf],
) -> Response<Vec<u8>> {
    let method = request.method().clone();

    if method == Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "Range, Content-Type")
            .header(header::ACCESS_CONTROL_MAX_AGE, "600")
            .body(Vec::new())
            .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    if method != Method::GET && method != Method::HEAD {
        return build_error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed");
    }

    let uri = request.uri();
    let uri_path = uri.path();
    if uri_path != "/file" && uri_path != "/" {
        return build_error_response(StatusCode::NOT_FOUND, "Unknown media route");
    }

    let query = match uri.query() {
        Some(q) if !q.is_empty() => q,
        _ => return build_error_response(StatusCode::BAD_REQUEST, "Missing media query"),
    };
    let params = parse_query_params(query);
    let Some(raw_path) = params.path else {
        return build_error_response(StatusCode::BAD_REQUEST, "Missing path query parameter");
    };

    let resolved = match resolve_confined_media_with_roots(
        &raw_path,
        params.root.as_deref().map(Path::new),
        params.artifact_dir.as_deref().map(Path::new),
        home,
        extra_allowed_roots,
    ) {
        Ok(r) => r,
        Err(err) => {
            let (status, msg) = err.status_and_message();
            return build_error_response(status, msg);
        }
    };

    let mut file = match File::open(&resolved.canonical) {
        Ok(f) => f,
        Err(_) => return build_error_response(StatusCode::NOT_FOUND, "Media file not found"),
    };
    let meta = match file.metadata() {
        Ok(m) if m.is_file() => m,
        Ok(_) => return build_error_response(StatusCode::BAD_REQUEST, "Target is not a file"),
        Err(_) => {
            return build_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not stat media file",
            )
        }
    };
    let total = meta.len();
    let etag = format_etag(metadata_modified_ms(&meta), total);
    let is_head = method == Method::HEAD;

    if let Some(range_val) = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
    {
        let Some((start, end)) = parse_byte_range(range_val, total) else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body(Vec::new())
                .unwrap_or_else(|_| Response::new(Vec::new()));
        };

        let len = end - start + 1;
        let body = if is_head {
            Vec::new()
        } else {
            if file.seek(SeekFrom::Start(start)).is_err() {
                return build_error_response(StatusCode::INTERNAL_SERVER_ERROR, "Seek failed");
            }
            let mut buf = Vec::with_capacity(len as usize);
            if file.take(len).read_to_end(&mut buf).is_err() {
                return build_error_response(StatusCode::INTERNAL_SERVER_ERROR, "Read failed");
            }
            buf
        };

        let actual_len = if is_head { len } else { body.len() as u64 };
        let actual_end = if is_head {
            end
        } else {
            start.saturating_add(actual_len.saturating_sub(1))
        };

        return apply_common_headers(
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{actual_end}/{total}"),
                )
                .header(header::CONTENT_LENGTH, actual_len.to_string()),
            resolved.spec.mime,
            &etag,
        )
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    if is_head {
        return apply_common_headers(
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_LENGTH, total.to_string()),
            resolved.spec.mime,
            &etag,
        )
        .body(Vec::new())
        .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    if total > MAX_MEDIA_FULL_BYTES {
        return Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .body(b"Media file exceeds 64 MiB non-ranged limit; send an HTTP Range header".to_vec())
            .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    let mut buf = Vec::with_capacity(total as usize);
    if file
        .take(MAX_MEDIA_FULL_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        return build_error_response(StatusCode::INTERNAL_SERVER_ERROR, "Read failed");
    }

    apply_common_headers(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_LENGTH, buf.len().to_string()),
        resolved.spec.mime,
        &etag,
    )
    .body(buf)
    .unwrap_or_else(|_| Response::new(Vec::new()))
}

/// Core protocol handler parameterized by `home` (strictly isolated, no extra temp roots)
/// for deterministic unit tests.
pub fn handle_request_with_home(
    request: Request<Vec<u8>>,
    home: Option<&Path>,
) -> Response<Vec<u8>> {
    handle_request_impl(request, home, &[])
}

/// Tauri v2 custom URI scheme handler for `gato-media://` (fallback transport).
pub fn handle_request<R: tauri::Runtime>(
    _ctx: tauri::UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    let home = dirs::home_dir();
    let extra = default_extra_media_roots();
    handle_request_impl(request, home.as_deref(), &extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn encode_query(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for b in input.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char)
                }
                _ => out.push_str(&format!("%{:02X}", b)),
            }
        }
        out
    }

    fn build_get(url: &str, range: Option<&str>) -> Request<Vec<u8>> {
        let mut req = Request::builder().method(Method::GET).uri(url);
        if let Some(r) = range {
            req = req.header(header::RANGE, r);
        }
        req.body(Vec::new()).expect("build request")
    }

    /// Execute a single HTTP/1.1 request against `serve_media_connection` over an
    /// in-memory `tokio::io::duplex` stream (zero TCP port binding needed in sandbox).
    async fn run_duplex_http(raw_request: &str, ctx: &MediaServerContext) -> (String, Vec<u8>) {
        let (mut client, mut server) = tokio::io::duplex(256 * 1024);
        let ctx_cloned = ctx.clone();
        let server_task = tokio::spawn(async move {
            serve_media_connection(&mut server, &ctx_cloned)
                .await
                .expect("serve_media_connection");
            let _ = server.shutdown().await;
        });

        client
            .write_all(raw_request.as_bytes())
            .await
            .expect("write request");
        client.flush().await.expect("flush request");

        let mut raw_resp = Vec::new();
        client
            .read_to_end(&mut raw_resp)
            .await
            .expect("read response");
        server_task.await.expect("join server task");

        let split = raw_resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response header separator");
        let head = String::from_utf8_lossy(&raw_resp[..split]).into_owned();
        let body = raw_resp[split + 4..].to_vec();
        (head, body)
    }

    #[test]
    fn rejects_traversal_and_outside_root_paths() {
        let workspace = tempdir().expect("workspace");
        let outside = tempdir().expect("outside");
        let secret_png = outside.path().join("secret.png");
        fs::write(&secret_png, b"fake-png").expect("write outside png");

        // Absolute path outside both workspace and home
        let url_abs = format!(
            "gato-media://localhost/file?path={}&root={}",
            encode_query(&secret_png.to_string_lossy()),
            encode_query(&workspace.path().to_string_lossy()),
        );
        let resp = handle_request_with_home(build_get(&url_abs, None), Some(workspace.path()));
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Relative traversal escaping workspace
        let rel_escape = format!(
            "../{}/secret.png",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        let url_rel = format!(
            "gato-media://localhost/file?path={}&root={}",
            encode_query(&rel_escape),
            encode_query(&workspace.path().to_string_lossy()),
        );
        let resp_rel = handle_request_with_home(build_get(&url_rel, None), Some(workspace.path()));
        assert_eq!(resp_rel.status(), StatusCode::FORBIDDEN);

        // resolve_local_media must return exists=false without leaking
        let info = resolve_local_media_with_home(
            &secret_png.to_string_lossy(),
            Some(&workspace.path().to_string_lossy()),
            None,
            Some(workspace.path()),
        );
        assert!(!info.exists);
        assert!(info.resolved_path.is_none());
        assert!(info.modified_ms.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escaping_allowed_roots() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().expect("workspace");
        let outside = tempdir().expect("outside");
        let outside_pdf = outside.path().join("private.pdf");
        fs::write(&outside_pdf, b"%PDF-1.4\n").expect("write outside pdf");

        let link_inside = workspace.path().join("escape.pdf");
        symlink(&outside_pdf, &link_inside).expect("create symlink");

        let url = format!(
            "gato-media://localhost/file?path={}&root={}",
            encode_query("escape.pdf"),
            encode_query(&workspace.path().to_string_lossy()),
        );
        let resp = handle_request_with_home(build_get(&url, None), Some(workspace.path()));
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        let info = resolve_local_media_with_home(
            "escape.pdf",
            Some(&workspace.path().to_string_lossy()),
            None,
            Some(workspace.path()),
        );
        assert!(!info.exists);
    }

    #[test]
    fn enforces_extension_allowlist_and_regular_files() {
        let workspace = tempdir().expect("workspace");
        fs::write(workspace.path().join("notes.txt"), b"hello").expect("write txt");
        fs::write(workspace.path().join("index.html"), b"<script>1</script>").expect("write html");
        fs::create_dir(workspace.path().join("dir.png")).expect("create dir");

        for (name, expected_status) in [
            ("notes.txt", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            ("index.html", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            ("dir.png", StatusCode::BAD_REQUEST),
        ] {
            let url = format!(
                "gato-media://localhost/file?path={}&root={}",
                encode_query(name),
                encode_query(&workspace.path().to_string_lossy()),
            );
            let resp = handle_request_with_home(build_get(&url, None), Some(workspace.path()));
            assert_eq!(resp.status(), expected_status, "failed for {name}");
        }
    }

    #[test]
    fn sets_sandbox_csp_on_svg_and_inline_security_headers() {
        let workspace = tempdir().expect("workspace");
        let svg_bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        fs::write(workspace.path().join("diagram.svg"), svg_bytes).expect("write svg");

        let url = format!(
            "gato-media://localhost/file?path=diagram.svg&root={}",
            encode_query(&workspace.path().to_string_lossy()),
        );
        let resp = handle_request_with_home(build_get(&url, None), Some(workspace.path()));
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/svg+xml")
        );
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("sandbox")
        );
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store, no-cache")
        );
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok()),
            Some("inline")
        );
        assert_eq!(
            resp.headers()
                .get(header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert!(resp.headers().get(header::ETAG).is_some());
        assert_eq!(resp.body().as_slice(), svg_bytes);
    }

    #[test]
    fn handles_http_range_bounded_open_suffix_416_and_4mib_cap() {
        let workspace = tempdir().expect("workspace");
        let sample = b"0123456789abcdefghijklmnopqrstuvwxyz"; // 36 bytes
        fs::write(workspace.path().join("clip.mp4"), sample).expect("write mp4");
        let url = format!(
            "gato-media://localhost/file?path=clip.mp4&root={}",
            encode_query(&workspace.path().to_string_lossy()),
        );

        // Bounded range: bytes=2-7
        let r1 =
            handle_request_with_home(build_get(&url, Some("bytes=2-7")), Some(workspace.path()));
        assert_eq!(r1.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            r1.headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()),
            Some("bytes 2-7/36")
        );
        assert_eq!(r1.body().as_slice(), b"234567");

        // Open-ended range: bytes=30-
        let r2 =
            handle_request_with_home(build_get(&url, Some("bytes=30-")), Some(workspace.path()));
        assert_eq!(r2.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            r2.headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()),
            Some("bytes 30-35/36")
        );
        assert_eq!(r2.body().as_slice(), b"uvwxyz");

        // Suffix range: bytes=-4
        let r3 =
            handle_request_with_home(build_get(&url, Some("bytes=-4")), Some(workspace.path()));
        assert_eq!(r3.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            r3.headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()),
            Some("bytes 32-35/36")
        );
        assert_eq!(r3.body().as_slice(), b"wxyz");

        // Out-of-bounds & malformed -> 416 Range Not Satisfiable
        for bad in [
            "bytes=999-1000",
            "bytes=10-5",
            "bytes=0-1,2-3",
            "bytes=-0",
            "items=0-5",
        ] {
            let r_bad =
                handle_request_with_home(build_get(&url, Some(bad)), Some(workspace.path()));
            assert_eq!(
                r_bad.status(),
                StatusCode::RANGE_NOT_SATISFIABLE,
                "bad={bad}"
            );
            assert_eq!(
                r_bad
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok()),
                Some("bytes */36")
            );
        }

        // 4 MiB range cap verification (gato-media://) vs unbounded streaming range (loopback)
        let total_big = MAX_MEDIA_RANGE_CHUNK * 3;
        let (s, e) = parse_byte_range("bytes=0-", total_big).expect("open range on big file");
        assert_eq!(s, 0);
        assert_eq!(e, MAX_MEDIA_RANGE_CHUNK - 1);
        let (s2, e2) = parse_byte_range(&format!("bytes=100-{}", total_big - 1), total_big)
            .expect("wide range");
        assert_eq!(s2, 100);
        assert_eq!(e2, 100 + MAX_MEDIA_RANGE_CHUNK - 1);

        let (ss, se) =
            parse_streaming_byte_range("bytes=0-", total_big).expect("streaming open range");
        assert_eq!(ss, 0);
        assert_eq!(se, total_big - 1);
    }

    #[test]
    fn handles_head_options_and_resolve_local_media_for_pdf_and_artifacts() {
        let workspace = tempdir().expect("workspace");
        let artifacts = tempdir().expect("artifacts");
        let pdf = artifacts.path().join("report+v1.pdf");
        fs::write(&pdf, b"%PDF-1.7\nhello").expect("write pdf");

        let info = resolve_local_media_with_home(
            "report+v1.pdf",
            Some(&workspace.path().to_string_lossy()),
            Some(&artifacts.path().to_string_lossy()),
            Some(workspace.path()),
        );
        assert!(info.exists);
        assert_eq!(info.kind.as_deref(), Some("pdf"));
        assert_eq!(info.mime.as_deref(), Some("application/pdf"));
        assert_eq!(info.size_bytes, 14);
        assert_eq!(info.filename, "report+v1.pdf");
        assert!(info.modified_ms.is_some());

        // Defensively percent-decodes file:// URI with spaces and strips #page=4
        let spaced = workspace.path().join("my report.pdf");
        fs::write(&spaced, b"%PDF-1.7\n").expect("write spaced pdf");
        let file_uri = format!(
            "file://{}#page=4",
            spaced.to_string_lossy().replace(' ', "%20")
        );
        let info_spaced = resolve_local_media_with_home(
            &file_uri,
            Some(&workspace.path().to_string_lossy()),
            None,
            Some(workspace.path()),
        );
        assert!(info_spaced.exists);
        assert_eq!(info_spaced.filename, "my report.pdf");
        assert!(info_spaced.modified_ms.is_some());

        let url = format!(
            "http://gato-media.localhost/file?path={}&root={}&artifact_dir={}",
            encode_query("report+v1.pdf"),
            encode_query(&workspace.path().to_string_lossy()),
            encode_query(&artifacts.path().to_string_lossy()),
        );

        let head_req = Request::builder()
            .method(Method::HEAD)
            .uri(&url)
            .body(Vec::new())
            .unwrap();
        let head_resp = handle_request_with_home(head_req, Some(workspace.path()));
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert_eq!(
            head_resp
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some("14")
        );
        assert!(head_resp.body().is_empty());

        let opt_req = Request::builder()
            .method(Method::OPTIONS)
            .uri(&url)
            .body(Vec::new())
            .unwrap();
        let opt_resp = handle_request_with_home(opt_req, Some(workspace.path()));
        assert_eq!(opt_resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            opt_resp
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
    }

    #[test]
    fn allows_temp_dir_media_while_enforcing_extension_and_confinement() {
        let workspace = tempdir().expect("workspace");
        let temp_media_dir = tempdir().expect("temp media dir");
        let outside_dir = tempdir().expect("outside dir");

        let tmp_mp4 = temp_media_dir.path().join("demo.mp4");
        let tmp_txt = temp_media_dir.path().join("secret.txt");
        let outside_png = outside_dir.path().join("private.png");
        fs::write(&tmp_mp4, b"ftypmp42").expect("write mp4");
        fs::write(&tmp_txt, b"secret").expect("write txt");
        fs::write(&outside_png, b"png").expect("write outside png");

        let extra = vec![temp_media_dir.path().to_path_buf()];

        // Media inside allowed temp dir resolves with modified_ms
        let ok = resolve_local_media_impl(
            &tmp_mp4.to_string_lossy(),
            Some(&workspace.path().to_string_lossy()),
            None,
            Some(workspace.path()),
            &extra,
        );
        assert!(ok.exists);
        assert_eq!(ok.kind.as_deref(), Some("video"));
        assert_eq!(ok.mime.as_deref(), Some("video/mp4"));
        assert!(ok.modified_ms.is_some());

        // Non-media inside temp dir is still blocked (415)
        let txt_err = resolve_confined_media_with_roots(
            &tmp_txt.to_string_lossy(),
            Some(workspace.path()),
            None,
            Some(workspace.path()),
            &extra,
        )
        .unwrap_err();
        assert_eq!(
            txt_err.status_and_message().0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        // Media outside workspace/home/temp is still forbidden (403)
        let out_err = resolve_confined_media_with_roots(
            &outside_png.to_string_lossy(),
            Some(workspace.path()),
            None,
            Some(workspace.path()),
            &extra,
        )
        .unwrap_err();
        assert_eq!(out_err.status_and_message().0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn token_generation_constant_time_eq_and_host_validation() {
        let t1 = generate_media_server_token();
        let t2 = generate_media_server_token();
        assert_eq!(t1.len(), 64);
        assert!(t1
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(t1, t2);

        assert!(constant_time_eq(t1.as_bytes(), t1.as_bytes()));
        assert!(!constant_time_eq(t1.as_bytes(), t2.as_bytes()));
        assert!(!constant_time_eq(b"short", b"longer"));

        assert!(is_valid_loopback_host("127.0.0.1:45678", 45678));
        assert!(is_valid_loopback_host("localhost:45678", 45678));
        assert!(is_valid_loopback_host("LOCALHOST:45678", 45678));
        assert!(!is_valid_loopback_host("127.0.0.1:9999", 45678));
        assert!(!is_valid_loopback_host("evil.example:45678", 45678));
        assert!(!is_valid_loopback_host("localhost", 45678));
    }

    #[tokio::test]
    async fn loopback_http_server_validates_host_token_streams_200_206_416_head_etag_and_svg_csp() {
        let workspace = tempdir().expect("workspace");
        let temp_extra = tempdir().expect("temp extra");

        // Create >128 KiB video payload to verify multi-chunk 64 KiB streaming!
        let video_bytes: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
        let video_path = temp_extra.path().join("rollout.mp4");
        fs::write(&video_path, &video_bytes).expect("write video");

        let svg_bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"4\"/></svg>";
        fs::write(workspace.path().join("chart.svg"), svg_bytes).expect("write svg");

        let token = generate_media_server_token();
        let ctx = MediaServerContext {
            port: 54321,
            token: token.clone(),
            home: Some(workspace.path().to_path_buf()),
            extra_allowed_roots: vec![temp_extra.path().to_path_buf()],
        };

        let enc_video = encode_query(&video_path.to_string_lossy());
        let enc_root = encode_query(&workspace.path().to_string_lossy());

        // 1. DNS-rebinding Host rejected with 403
        let (head, _) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={enc_video} HTTP/1.1\r\nHost: attacker.com:54321\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 403 "), "head={head}");

        // 2. Missing / wrong token rejected with 403
        let (head, _) = run_duplex_http(
            &format!(
                "GET /media?token=wrong&path={enc_video} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 403 "), "head={head}");

        // 3. Full streaming 200 OK (>128 KiB across multiple 64 KiB chunks) via query token
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={enc_video}&v=12345 HTTP/1.1\r\nHost: 127.0.0.1:54321\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "head={head}");
        assert!(head.contains("Content-Type: video/mp4"));
        assert!(head.contains("Accept-Ranges: bytes"));
        assert!(head.contains("Cache-Control: private, no-store, no-cache"));
        assert!(head.contains("X-Content-Type-Options: nosniff"));
        assert!(head.contains("Content-Disposition: inline"));
        assert_eq!(body.len(), video_bytes.len());
        assert_eq!(body, video_bytes);

        // Extract ETag and verify 304 Not Modified on If-None-Match
        let etag = head
            .lines()
            .find_map(|l| l.strip_prefix("ETag: "))
            .expect("ETag header")
            .trim()
            .to_string();
        let (head_304, body_304) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={enc_video} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\nIf-None-Match: {etag}\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head_304.starts_with("HTTP/1.1 304 "), "head={head_304}");
        assert!(body_304.is_empty());

        // 4. AVPlayer-style 2-byte probe Range: bytes=0-1
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={enc_video} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\nRange: bytes=0-1\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(
            head.starts_with("HTTP/1.1 206 Partial Content"),
            "head={head}"
        );
        assert!(head.contains(&format!("Content-Range: bytes 0-1/{}", video_bytes.len())));
        assert!(head.contains("Content-Length: 2"));
        assert_eq!(body, &video_bytes[0..2]);

        // 5. Open-ended streaming Range (>64 KiB) via Authorization: Bearer header
        let offset = 70 * 1024;
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?path={enc_video} HTTP/1.1\r\nHost: localhost:54321\r\nAuthorization: Bearer {token}\r\nRange: bytes={offset}-\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(
            head.starts_with("HTTP/1.1 206 Partial Content"),
            "head={head}"
        );
        assert_eq!(body, &video_bytes[offset..]);

        // 6. Suffix Range: bytes=-16
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={enc_video} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\nRange: bytes=-16\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 206 "), "head={head}");
        assert_eq!(body, &video_bytes[video_bytes.len() - 16..]);

        // 7. Invalid Range -> 416 Range Not Satisfiable
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={enc_video} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\nRange: bytes=99999999-\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 416 "), "head={head}");
        assert!(head.contains(&format!("Content-Range: bytes */{}", video_bytes.len())));
        assert!(body.is_empty());

        // 8. HEAD returns headers & Content-Length without body
        let (head, body) = run_duplex_http(
            &format!(
                "HEAD /media?token={token}&path={enc_video} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "head={head}");
        assert!(head.contains(&format!("Content-Length: {}", video_bytes.len())));
        assert!(body.is_empty());

        // 9. SVG sets Content-Security-Policy: sandbox
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path=chart.svg&root={enc_root} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "head={head}");
        assert!(head.contains("Content-Type: image/svg+xml"));
        assert!(head.contains("Content-Security-Policy: sandbox"));
        assert_eq!(body, svg_bytes);

        // 10. OPTIONS preflight & disallowed method (405)
        let (head_opt, _) = run_duplex_http(
            "OPTIONS /media HTTP/1.1\r\nHost: 127.0.0.1:54321\r\n\r\n",
            &ctx,
        )
        .await;
        assert!(head_opt.starts_with("HTTP/1.1 204 "), "head={head_opt}");

        let (head_post, _) = run_duplex_http(
            &format!(
                "POST /media?token={token}&path=chart.svg&root={enc_root} HTTP/1.1\r\nHost: 127.0.0.1:54321\r\n\r\n"
            ),
            &ctx,
        )
        .await;
        assert!(head_post.starts_with("HTTP/1.1 405 "), "head={head_post}");
    }

    #[test]
    fn list_session_media_scans_workspace_and_artifacts_skips_ignored_dirs_and_respects_depth_and_limit(
    ) {
        let workspace = tempdir().expect("workspace");
        let artifacts = tempdir().expect("artifacts");

        // Valid workspace media
        fs::create_dir_all(workspace.path().join("figures")).unwrap();
        fs::write(workspace.path().join("figures/loss.png"), b"png").unwrap();
        fs::write(workspace.path().join("paper.pdf"), b"%PDF-1.4").unwrap();
        fs::write(workspace.path().join("README.md"), b"# ignore me").unwrap();

        // Ignored directories must be skipped
        for ignored in [
            ".git",
            "node_modules",
            "target",
            "dist",
            ".next",
            "__pycache__",
            ".venv",
            ".cache",
        ] {
            let dir = workspace.path().join(ignored);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("hidden.png"), b"should-skip").unwrap();
        }

        // Depth > 5 must be skipped (depth 0 = root, depth 5 = d1/d2/d3/d4/d5 -> file at d6 skipped)
        let too_deep = workspace.path().join("d1/d2/d3/d4/d5/d6");
        fs::create_dir_all(&too_deep).unwrap();
        fs::write(too_deep.join("deep.png"), b"too-deep").unwrap();

        // Artifact media
        fs::write(artifacts.path().join("rollout.mp4"), b"mp4").unwrap();

        let entries = list_session_media(
            &workspace.path().to_string_lossy(),
            Some(&artifacts.path().to_string_lossy()),
            Some(10),
        );

        let names: Vec<&str> = entries.iter().map(|e| e.filename.as_str()).collect();
        assert_eq!(entries.len(), 3, "entries={entries:?}");
        assert!(names.contains(&"loss.png"));
        assert!(names.contains(&"paper.pdf"));
        assert!(names.contains(&"rollout.mp4"));
        assert!(!names.contains(&"hidden.png"));
        assert!(!names.contains(&"deep.png"));

        let loss = entries.iter().find(|e| e.filename == "loss.png").unwrap();
        assert_eq!(loss.relative_path, "figures/loss.png");
        assert_eq!(loss.kind, "image");
        assert_eq!(loss.mime, "image/png");
        assert_eq!(loss.source, "workspace");

        let rollout = entries
            .iter()
            .find(|e| e.filename == "rollout.mp4")
            .unwrap();
        assert_eq!(rollout.relative_path, "rollout.mp4");
        assert_eq!(rollout.kind, "video");
        assert_eq!(rollout.source, "artifact");

        // Limit capping
        let capped = list_session_media(
            &workspace.path().to_string_lossy(),
            Some(&artifacts.path().to_string_lossy()),
            Some(2),
        );
        assert_eq!(capped.len(), 2);
    }

    #[tokio::test]
    async fn resolves_and_serves_tilde_home_media_even_outside_session_project_root() {
        let home = tempdir().expect("home");
        let other_workspace = tempdir().expect("other workspace");
        let outside = tempdir().expect("outside");

        let assets_dir = home.path().join("Code/gato/desktop/assets");
        fs::create_dir_all(&assets_dir).expect("mkdir assets");
        let png_bytes = b"\x89PNG\r\n\x1a\nrico-2d-icon-payload";
        let icon_path = assets_dir.join("rico-icon.png");
        fs::write(&icon_path, png_bytes).expect("write rico-icon.png");
        fs::write(assets_dir.join("notes.txt"), b"not-media").expect("write txt");
        let outside_png = outside.path().join("outside.png");
        fs::write(&outside_png, b"outside").expect("write outside");

        let tilde_path = "~/Code/gato/desktop/assets/rico-icon.png";
        let other_root = other_workspace.path().to_string_lossy().into_owned();

        // 1. resolve_local_media_with_home expands ~/ cleanly even when session root differs
        let info =
            resolve_local_media_with_home(tilde_path, Some(&other_root), None, Some(home.path()));
        assert!(info.exists);
        assert_eq!(info.kind.as_deref(), Some("image"));
        assert_eq!(info.mime.as_deref(), Some("image/png"));
        assert_eq!(info.filename, "rico-icon.png");
        assert_eq!(info.size_bytes, png_bytes.len() as u64);
        assert_eq!(
            info.resolved_path.as_deref(),
            Some(
                icon_path
                    .canonicalize()
                    .expect("canon icon")
                    .to_string_lossy()
                    .as_ref()
            )
        );

        // 2. gato-media:// custom scheme serves ~/... cleanly
        let scheme_url = format!(
            "gato-media://localhost/file?path={}&root={}",
            encode_query(tilde_path),
            encode_query(&other_root),
        );
        let resp = handle_request_with_home(build_get(&scheme_url, None), Some(home.path()));
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(resp.body().as_slice(), png_bytes);

        // 3. Authenticated loopback HTTP/1.1 server serves ~/... cleanly
        let token = generate_media_server_token();
        let ctx = MediaServerContext {
            port: 54322,
            token: token.clone(),
            home: Some(home.path().to_path_buf()),
            extra_allowed_roots: Vec::new(),
        };
        let (head, body) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path={}&root={} HTTP/1.1\r\nHost: 127.0.0.1:54322\r\n\r\n",
                encode_query(tilde_path),
                encode_query(&other_root),
            ),
            &ctx,
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "head={head}");
        assert!(head.contains("Content-Type: image/png"));
        assert_eq!(body, png_bytes);

        // 4. Security boundaries: ~otheruser rejected (400), non-media ~/... rejected (415),
        //    and ~/../ traversal escaping $HOME rejected (403)
        let bad_user = resolve_confined_media_with_roots(
            "~otheruser/rico-icon.png",
            Some(other_workspace.path()),
            None,
            Some(home.path()),
            &[],
        )
        .unwrap_err();
        assert_eq!(bad_user.status_and_message().0, StatusCode::BAD_REQUEST);

        let non_media = resolve_confined_media_with_roots(
            "~/Code/gato/desktop/assets/notes.txt",
            Some(other_workspace.path()),
            None,
            Some(home.path()),
            &[],
        )
        .unwrap_err();
        assert_eq!(
            non_media.status_and_message().0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let rel_escape = format!(
            "~/../{}/outside.png",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        let escaped = resolve_confined_media_with_roots(
            &rel_escape,
            Some(other_workspace.path()),
            None,
            Some(home.path()),
            &[],
        )
        .unwrap_err();
        assert_eq!(escaped.status_and_message().0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn pdf_response_includes_no_store_etag_and_resolve_reports_updated_mtime_ms() {
        let workspace = tempdir().expect("workspace");
        let pdf_path = workspace.path().join("fig1_overview.pdf");
        let v1_bytes = b"%PDF-1.7\n% version 1\n";
        fs::write(&pdf_path, v1_bytes).expect("write v1 pdf");

        let root_str = workspace.path().to_string_lossy().into_owned();
        let info1 = resolve_local_media_with_home(
            "fig1_overview.pdf",
            Some(&root_str),
            None,
            Some(workspace.path()),
        );
        assert!(info1.exists);
        assert_eq!(info1.kind.as_deref(), Some("pdf"));
        assert_eq!(info1.mime.as_deref(), Some("application/pdf"));
        assert!(info1.mtime_ms.is_some());
        assert_eq!(info1.mtime_ms, info1.modified_ms);
        assert_eq!(info1.size_bytes, v1_bytes.len() as u64);

        // 1. Custom scheme `gato-media://` returns Cache-Control with no-store and ETag
        let scheme_url = format!(
            "gato-media://localhost/file?path=fig1_overview.pdf&root={}",
            encode_query(&root_str),
        );
        let scheme_resp =
            handle_request_with_home(build_get(&scheme_url, None), Some(workspace.path()));
        assert_eq!(scheme_resp.status(), StatusCode::OK);
        let scheme_cc = scheme_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .expect("Cache-Control header");
        assert!(scheme_cc.contains("no-store"), "scheme_cc={scheme_cc}");
        assert!(scheme_resp.headers().get(header::ETAG).is_some());
        assert_eq!(scheme_resp.body().as_slice(), v1_bytes);

        // 2. Loopback HTTP/1.1 Range server returns Cache-Control with no-store + ETag
        let token = generate_media_server_token();
        let ctx = MediaServerContext {
            port: 54323,
            token: token.clone(),
            home: Some(workspace.path().to_path_buf()),
            extra_allowed_roots: Vec::new(),
        };
        let (head1, body1) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path=fig1_overview.pdf&root={}&v={} HTTP/1.1\r\nHost: 127.0.0.1:54323\r\n\r\n",
                encode_query(&root_str),
                info1.mtime_ms.unwrap_or(0),
            ),
            &ctx,
        )
        .await;
        assert!(head1.starts_with("HTTP/1.1 200 OK"), "head1={head1}");
        assert!(
            head1.contains("Content-Type: application/pdf"),
            "head1={head1}"
        );
        assert!(head1.contains("no-store"), "head1={head1}");
        let etag1 = head1
            .lines()
            .find_map(|l| l.strip_prefix("ETag: "))
            .expect("ETag v1")
            .trim()
            .to_string();
        assert_eq!(body1, v1_bytes);

        // 3. Simulate `latexmk` recompiling the PDF on disk with new content/size
        let v2_bytes = b"%PDF-1.7\n% version 2 recompiled by latexmk with extra bytes\n";
        fs::write(&pdf_path, v2_bytes).expect("write v2 pdf");

        let info2 = resolve_local_media_with_home(
            "fig1_overview.pdf",
            Some(&root_str),
            None,
            Some(workspace.path()),
        );
        assert!(info2.exists);
        assert!(info2.mtime_ms.is_some());
        assert_eq!(info2.mtime_ms, info2.modified_ms);
        assert_eq!(info2.size_bytes, v2_bytes.len() as u64);
        assert!(info2.mtime_ms >= info1.mtime_ms);

        let (head2, body2) = run_duplex_http(
            &format!(
                "GET /media?token={token}&path=fig1_overview.pdf&root={}&v={} HTTP/1.1\r\nHost: 127.0.0.1:54323\r\n\r\n",
                encode_query(&root_str),
                info2.mtime_ms.unwrap_or(0),
            ),
            &ctx,
        )
        .await;
        assert!(head2.starts_with("HTTP/1.1 200 OK"), "head2={head2}");
        assert!(head2.contains("no-store"), "head2={head2}");
        let etag2 = head2
            .lines()
            .find_map(|l| l.strip_prefix("ETag: "))
            .expect("ETag v2")
            .trim()
            .to_string();
        assert_ne!(etag1, etag2);
        assert_eq!(body2, v2_bytes);
    }
}
