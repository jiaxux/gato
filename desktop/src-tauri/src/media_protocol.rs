//! Secure `gato-media://` custom Tauri v2 URI scheme protocol & local media
//! metadata resolver.
//!
//! Serves local workspace/home images, PDFs, and videos directly to the
//! WebView with:
//! - Strict canonical path confinement (`root`, `artifact_dir`, `$HOME`)
//! - Strict regular-file + media-extension allowlist
//! - `X-Content-Type-Options: nosniff`, `Content-Disposition: inline`,
//!   `Accept-Ranges: bytes`, and `Content-Security-Policy: sandbox` for SVGs
//! - Streaming HTTP `Range` (`206 Partial Content`, capped at 4 MiB chunks via
//!   `File::seek` + `Read::take`) so `<video>` scrubbing and progressive PDF
//!   rendering in WKWebView/WebKitGTK work smoothly without buffering whole
//!   media files into RAM.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use tauri::http::{header, Method, Request, Response, StatusCode};

use crate::models::LocalMediaInfo;

/// Maximum bytes returned in a single `206 Partial Content` Range slice (4 MiB).
pub const MAX_MEDIA_RANGE_CHUNK: u64 = 4 * 1024 * 1024;
/// Maximum file size served in an un-ranged `200 OK` response (64 MiB).
pub const MAX_MEDIA_FULL_BYTES: u64 = 64 * 1024 * 1024;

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

/// Resolve and validate a media path against allowed canonical roots.
fn resolve_confined_media(
    raw_path: &str,
    root: Option<&Path>,
    artifact_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<ResolvedMedia, ResolveError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ResolveError::BadRequest("Invalid media path"));
    }

    let stripped = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed);

    // Strip any trailing #fragment or ?query embedded in a markdown/file link.
    let cleaned = stripped
        .split('#')
        .next()
        .unwrap_or(stripped)
        .split('?')
        .next()
        .unwrap_or(stripped)
        .trim();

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

    let mut allowed_roots: Vec<PathBuf> = Vec::with_capacity(3);
    let mut relative_bases: Vec<PathBuf> = Vec::with_capacity(2);

    if let Some(r) = root.and_then(|p| p.canonicalize().ok()) {
        relative_bases.push(r.clone());
        allowed_roots.push(r);
    }
    if let Some(a) = artifact_dir.and_then(|p| p.canonicalize().ok()) {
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
            "Media path outside allowed workspace or home directory",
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

/// Resolve and stat a local media file for the frontend (`resolve_local_media`
/// IPC command). Returns `{ exists: false, ... }` cleanly for missing or
/// disallowed paths so callers never leak out-of-root existence.
pub fn resolve_local_media_with_home(
    path: &str,
    root: Option<&str>,
    artifact_dir: Option<&str>,
    home: Option<&Path>,
) -> LocalMediaInfo {
    let root_path = root.map(str::trim).filter(|s| !s.is_empty()).map(Path::new);
    let art_path = artifact_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);

    match resolve_confined_media(path, root_path, art_path, home) {
        Ok(resolved) => LocalMediaInfo {
            exists: true,
            kind: Some(resolved.spec.kind.as_str().to_string()),
            mime: Some(resolved.spec.mime.to_string()),
            size_bytes: resolved.size_bytes,
            resolved_path: Some(resolved.canonical.to_string_lossy().into_owned()),
            filename: resolved.filename,
        },
        Err(_) => LocalMediaInfo {
            exists: false,
            kind: None,
            mime: None,
            size_bytes: 0,
            resolved_path: None,
            filename: fallback_filename(path),
        },
    }
}

/// Production entrypoint using `dirs::home_dir()`.
pub fn resolve_local_media(
    path: &str,
    root: Option<&str>,
    artifact_dir: Option<&str>,
) -> LocalMediaInfo {
    let home = dirs::home_dir();
    resolve_local_media_with_home(path, root, artifact_dir, home.as_deref())
}

/// Parse a single HTTP `Range: bytes=...` header value, capping the slice at
/// [`MAX_MEDIA_RANGE_CHUNK`] (4 MiB).
///
/// Supports:
/// - `bytes=start-end`
/// - `bytes=start-`
/// - `bytes=-suffix`
pub fn parse_byte_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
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
            start
                .saturating_add(MAX_MEDIA_RANGE_CHUNK - 1)
                .min(total_len - 1)
        } else {
            let parsed_end: u64 = end_s.parse().ok()?;
            if parsed_end < start {
                return None;
            }
            parsed_end.min(total_len - 1)
        };
        (start, end)
    };

    let capped_end = end.min(start.saturating_add(MAX_MEDIA_RANGE_CHUNK - 1));
    Some((start, capped_end))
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
) -> tauri::http::response::Builder {
    builder = builder
        .header(header::CONTENT_TYPE, mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, max-age=60")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Range, Content-Length, Accept-Ranges, Content-Type",
        );
    if mime == "image/svg+xml" {
        builder = builder.header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    builder
}

/// Core protocol handler parameterized by `home` for deterministic unit tests.
pub fn handle_request_with_home(
    request: Request<Vec<u8>>,
    home: Option<&Path>,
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

    let resolved = match resolve_confined_media(
        &raw_path,
        params.root.as_deref().map(Path::new),
        params.artifact_dir.as_deref().map(Path::new),
        home,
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
    let total = match file.metadata() {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return build_error_response(StatusCode::BAD_REQUEST, "Target is not a file"),
        Err(_) => {
            return build_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not stat media file",
            )
        }
    };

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
    )
    .body(buf)
    .unwrap_or_else(|_| Response::new(Vec::new()))
}

/// Tauri v2 custom URI scheme handler for `gato-media://`.
pub fn handle_request<R: tauri::Runtime>(
    _ctx: tauri::UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    let home = dirs::home_dir();
    handle_request_with_home(request, home.as_deref())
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

        // 4 MiB range cap verification
        let total_big = MAX_MEDIA_RANGE_CHUNK * 3;
        let (s, e) = parse_byte_range("bytes=0-", total_big).expect("open range on big file");
        assert_eq!(s, 0);
        assert_eq!(e, MAX_MEDIA_RANGE_CHUNK - 1);
        let (s2, e2) = parse_byte_range(&format!("bytes=100-{}", total_big - 1), total_big)
            .expect("wide range");
        assert_eq!(s2, 100);
        assert_eq!(e2, 100 + MAX_MEDIA_RANGE_CHUNK - 1);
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
}
