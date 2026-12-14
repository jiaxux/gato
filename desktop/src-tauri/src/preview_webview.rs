//! Native Tauri v2 child Webview manager for `LocalhostPreviewPane`.
//!
//! Uses Tauri v2's `Window::add_child(WebviewBuilder::new(...), LogicalPosition, LogicalSize)`
//! (enabled via `tauri`'s zero-extra-dep `unstable` feature) to embed a real native
//! WKWebView / WebKitGTK / WebView2 pane directly inside the main window, bypassing
//! `X-Frame-Options: DENY` and iframe CSP restrictions cleanly.

use anyhow::{anyhow, bail, Context, Result};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewBuilder, WebviewUrl};

use crate::models::OkResponse;

const MAX_LABEL_LEN: usize = 64;
const MAX_COORD: f64 = 16_384.0;

/// Validate a child preview webview label so it cannot collide with `"main"`
/// or contain invalid / control characters.
pub fn validate_preview_label(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Preview webview label cannot be empty");
    }
    if trimmed.len() > MAX_LABEL_LEN {
        bail!("Preview webview label exceeds {MAX_LABEL_LEN} characters");
    }
    if trimmed.eq_ignore_ascii_case("main") {
        bail!("Preview webview label cannot be 'main'");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        bail!("Preview webview label may only contain ASCII letters, digits, '-' and '_'");
    }
    Ok(trimmed.to_string())
}

/// Validate a preview URL strictly to `http://` or `https://`.
pub fn validate_preview_url(raw: &str) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Preview URL cannot be empty");
    }
    let parsed = Url::parse(trimmed).with_context(|| format!("Invalid preview URL '{trimmed}'"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!(
            "Preview URL must use http:// or https:// (got '{}')",
            parsed.scheme()
        );
    }
    Ok(parsed)
}

/// Validate and clamp logical bounds for a child preview webview.
pub fn normalize_bounds(x: f64, y: f64, width: f64, height: f64) -> Result<(f64, f64, f64, f64)> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        bail!("Preview webview bounds must be finite numbers");
    }
    let nx = x.clamp(-MAX_COORD, MAX_COORD);
    let ny = y.clamp(-MAX_COORD, MAX_COORD);
    let nw = width.clamp(1.0, MAX_COORD);
    let nh = height.clamp(1.0, MAX_COORD);
    Ok((nx, ny, nw, nh))
}

/// Open (or reposition & navigate an existing) native child webview inside the `"main"` window.
pub fn open(
    app: &AppHandle,
    label: &str,
    url: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<OkResponse> {
    let clean_label = validate_preview_label(label)?;
    let parsed_url = validate_preview_url(url)?;
    let (nx, ny, nw, nh) = normalize_bounds(x, y, width, height)?;

    // Idempotent reopen: reposition + resize + navigate the existing child webview.
    if let Some(existing) = app.get_webview(&clean_label) {
        let _ = existing.set_position(LogicalPosition::new(nx, ny));
        let _ = existing.set_size(LogicalSize::new(nw, nh));
        existing
            .navigate(parsed_url)
            .with_context(|| format!("Failed to navigate preview webview '{clean_label}'"))?;
        return Ok(OkResponse { ok: true });
    }

    let window = app
        .get_window("main")
        .or_else(|| {
            app.get_webview_window("main")
                .map(|ww| ww.as_ref().window())
        })
        .ok_or_else(|| anyhow!("Main window is unavailable for preview child webview"))?;

    let builder = WebviewBuilder::new(&clean_label, WebviewUrl::External(parsed_url))
        .disable_drag_drop_handler()
        .on_navigation(|target| matches!(target.scheme(), "http" | "https" | "about"));

    window
        .add_child(
            builder,
            LogicalPosition::new(nx, ny),
            LogicalSize::new(nw, nh),
        )
        .with_context(|| format!("Failed to create child preview webview '{clean_label}'"))?;

    Ok(OkResponse { ok: true })
}

/// Reposition and resize an active child preview webview.
pub fn set_bounds(
    app: &AppHandle,
    label: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<OkResponse> {
    let clean_label = validate_preview_label(label)?;
    let (nx, ny, nw, nh) = normalize_bounds(x, y, width, height)?;
    let Some(wv) = app.get_webview(&clean_label) else {
        return Ok(OkResponse { ok: false });
    };
    wv.set_position(LogicalPosition::new(nx, ny))
        .with_context(|| format!("Failed to position preview webview '{clean_label}'"))?;
    wv.set_size(LogicalSize::new(nw, nh))
        .with_context(|| format!("Failed to resize preview webview '{clean_label}'"))?;
    Ok(OkResponse { ok: true })
}

/// Navigate an active child preview webview to a new `http://` or `https://` URL.
pub fn navigate(app: &AppHandle, label: &str, url: &str) -> Result<OkResponse> {
    let clean_label = validate_preview_label(label)?;
    let parsed_url = validate_preview_url(url)?;
    let wv = app
        .get_webview(&clean_label)
        .ok_or_else(|| anyhow!("Preview webview '{clean_label}' is not open"))?;
    wv.navigate(parsed_url)
        .with_context(|| format!("Failed to navigate preview webview '{clean_label}'"))?;
    Ok(OkResponse { ok: true })
}

/// Evaluate JavaScript inside an active child preview webview (used by Design Mode & console bridge).
pub fn eval(app: &AppHandle, label: &str, script: &str) -> Result<OkResponse> {
    let clean_label = validate_preview_label(label)?;
    if script.trim().is_empty() {
        return Ok(OkResponse { ok: true });
    }
    let wv = app
        .get_webview(&clean_label)
        .ok_or_else(|| anyhow!("Preview webview '{clean_label}' is not open"))?;
    wv.eval(script)
        .with_context(|| format!("Failed to evaluate script in preview webview '{clean_label}'"))?;
    Ok(OkResponse { ok: true })
}

/// Close an active child preview webview (idempotent if already closed).
pub fn close(app: &AppHandle, label: &str) -> Result<OkResponse> {
    let clean_label = validate_preview_label(label)?;
    if let Some(wv) = app.get_webview(&clean_label) {
        wv.close()
            .with_context(|| format!("Failed to close preview webview '{clean_label}'"))?;
    }
    Ok(OkResponse { ok: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_preview_labels_strictly() {
        assert_eq!(
            validate_preview_label("preview-sess-1").unwrap(),
            "preview-sess-1"
        );
        assert_eq!(validate_preview_label("pv_01").unwrap(), "pv_01");
        assert!(validate_preview_label("").is_err());
        assert!(validate_preview_label("main").is_err());
        assert!(validate_preview_label("MAIN").is_err());
        assert!(validate_preview_label("bad/label").is_err());
        assert!(validate_preview_label("bad label").is_err());
        assert!(validate_preview_label(&"a".repeat(65)).is_err());
    }

    #[test]
    fn validates_preview_urls_to_http_and_https_only() {
        assert_eq!(
            validate_preview_url("http://127.0.0.1:3000/app")
                .unwrap()
                .scheme(),
            "http"
        );
        assert_eq!(
            validate_preview_url("https://localhost:5173")
                .unwrap()
                .scheme(),
            "https"
        );
        assert!(validate_preview_url("javascript:alert(1)").is_err());
        assert!(validate_preview_url("file:///etc/passwd").is_err());
        assert!(validate_preview_url("tauri://localhost").is_err());
        assert!(validate_preview_url("not-a-url").is_err());
    }

    #[test]
    fn normalizes_and_validates_bounds() {
        assert_eq!(
            normalize_bounds(10.0, 20.0, 800.0, 600.0).unwrap(),
            (10.0, 20.0, 800.0, 600.0)
        );
        assert_eq!(
            normalize_bounds(0.0, 0.0, 0.0, -5.0).unwrap(),
            (0.0, 0.0, 1.0, 1.0)
        );
        assert!(normalize_bounds(f64::NAN, 0.0, 100.0, 100.0).is_err());
        assert!(normalize_bounds(0.0, 0.0, f64::INFINITY, 100.0).is_err());
    }
}
