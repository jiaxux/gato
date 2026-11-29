//! Native cross-platform OS font discovery & WKWebView `FontFace` loader.
//!
//! Why this exists:
//! On macOS (14+/15+/26+/27+), `WKWebView` blocks CSS and Canvas 2D access to
//! user-installed fonts in `~/Library/Fonts` and `/Library/Fonts`, exposing only
//! `/System/Library/Fonts` (like `Menlo` and `Monaco`). As a result:
//! 1. Canvas width-probe detection (`detectInstalledFonts`) misses every user-installed
//!    coding font (`JetBrains Mono`, `Maple Mono`, `Cascadia Code`, `Iosevka Nerd Font`, …).
//! 2. Even when the user selects one of those fonts, `WKWebView` silently falls back to
//!    `ui-monospace` unless its font bytes are registered via the W3C CSS Font Loading API
//!    (`new FontFace(family, arrayBuffer, { weight, style })` + `document.fonts.add(face)`).
//!
//! This module provides:
//! - Pure-Rust, zero-dependency, bounded-read SFNT / TTC (`name`, `OS/2`, `post`, `head`,
//!   `fvar`) metadata scanning across OS font directories (sub-30ms, cached by directory
//!   `mtime` so newly installed fonts appear immediately without restarting Gato).
//! - Smart face selection (prefers variable `fvar` `wght` faces when present; caps large
//!   static Nerd Font families to essential weights).
//! - Opaque `face_id`-addressed raw byte loading strictly confined to canonicalized OS font
//!   directories (zero arbitrary-file-read surface, zero base64/JSON overhead via
//!   `tauri::ipc::Response`).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::SystemTime;

use serde::Serialize;

const MAX_SCAN_DEPTH: usize = 4;
const MAX_TTC_FACES: usize = 64;
const MAX_SFNT_TABLES: usize = 128;
const MAX_NAME_TABLE_BYTES: usize = 512 * 1024;
const MAX_FVAR_TABLE_BYTES: usize = 4096;
const MAX_FONT_FILE_READ_BYTES: u64 = 64 * 1024 * 1024;
const LARGE_STATIC_FACE_THRESHOLD: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FontSource {
    User,
    Local,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledFontFamily {
    pub family: String,
    pub monospace: bool,
    pub source: FontSource,
    /// True when the WebView restricts direct CSS access to this family (macOS WKWebView
    /// blocks `~/Library/Fonts` and `/Library/Fonts`), so the frontend should register
    /// its faces via `FontFace` (`load_font_family_faces` + `load_font_face_bytes`).
    pub needs_font_face: bool,
    /// True for symbol/emoji-only fallback families (e.g. `Symbols Nerd Font Mono`).
    pub symbol_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FontFaceDescriptor {
    /// Opaque deterministic catalog ID (never a raw filesystem path).
    pub id: String,
    pub family: String,
    /// CSS `font-weight` descriptor (`"400"`, `"300"`, or variable `"100 800"`).
    pub weight: String,
    /// CSS `font-style` descriptor (`"normal"`, `"italic"`, or `"oblique"`).
    pub style: String,
    pub variable: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaceStyle {
    Normal,
    Italic,
    Oblique,
}

impl FaceStyle {
    fn as_css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Italic => "italic",
            Self::Oblique => "oblique",
        }
    }
}

#[derive(Debug, Clone)]
struct ScannedFace {
    id: String,
    family: String,
    path: PathBuf,
    source: FontSource,
    monospace: bool,
    weight: u16,
    weight_range: Option<(u16, u16)>,
    style: FaceStyle,
    size_bytes: u64,
    /// Standalone `.ttf`/`.otf`/`.woff`/`.woff2` suitable for `new FontFace(family, bytes)`.
    loadable_font_face: bool,
}

#[derive(Debug, Clone)]
struct FontDirSpec {
    path: PathBuf,
    source: FontSource,
}

#[derive(Debug)]
struct FontCatalog {
    /// Canonicalized root directories permitted for byte reads.
    allowed_roots: Vec<PathBuf>,
    /// Sorted list of installed families exposed to the frontend.
    families: Vec<InstalledFontFamily>,
    /// Lowercase family name -> selected prioritized `FontFaceDescriptor`s.
    family_faces: HashMap<String, Vec<FontFaceDescriptor>>,
    /// Opaque `face_id` -> canonical path & verified size.
    face_paths: HashMap<String, PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirStamp {
    path: PathBuf,
    modified: Option<SystemTime>,
}

struct CachedCatalog {
    stamps: Vec<DirStamp>,
    catalog: Arc<FontCatalog>,
}

static FONT_CATALOG_CACHE: OnceLock<RwLock<Option<CachedCatalog>>> = OnceLock::new();

fn cache_lock() -> &'static RwLock<Option<CachedCatalog>> {
    FONT_CATALOG_CACHE.get_or_init(|| RwLock::new(None))
}

fn default_font_dirs() -> Vec<FontDirSpec> {
    let mut dirs_out = Vec::new();
    let home = dirs::home_dir();

    #[cfg(target_os = "macos")]
    {
        if let Some(h) = home {
            dirs_out.push(FontDirSpec {
                path: h.join("Library/Fonts"),
                source: FontSource::User,
            });
        }
        dirs_out.push(FontDirSpec {
            path: PathBuf::from("/Library/Fonts"),
            source: FontSource::Local,
        });
        dirs_out.push(FontDirSpec {
            path: PathBuf::from("/System/Library/Fonts"),
            source: FontSource::System,
        });
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
            let trimmed = xdg_data.trim();
            if !trimmed.is_empty() {
                dirs_out.push(FontDirSpec {
                    path: PathBuf::from(trimmed).join("fonts"),
                    source: FontSource::User,
                });
            }
        }
        if let Some(h) = home {
            let local_share = h.join(".local/share/fonts");
            if !dirs_out.iter().any(|d| d.path == local_share) {
                dirs_out.push(FontDirSpec {
                    path: local_share,
                    source: FontSource::User,
                });
            }
            dirs_out.push(FontDirSpec {
                path: h.join(".fonts"),
                source: FontSource::User,
            });
        }
        dirs_out.push(FontDirSpec {
            path: PathBuf::from("/usr/local/share/fonts"),
            source: FontSource::Local,
        });
        dirs_out.push(FontDirSpec {
            path: PathBuf::from("/usr/share/fonts"),
            source: FontSource::System,
        });
    }

    dirs_out
}

fn snapshot_dir_stamps(dirs: &[FontDirSpec]) -> Vec<DirStamp> {
    dirs.iter()
        .map(|d| {
            let modified = fs::metadata(&d.path).ok().and_then(|m| m.modified().ok());
            DirStamp {
                path: d.path.clone(),
                modified,
            }
        })
        .collect()
}

fn get_or_build_catalog(force_refresh: bool) -> Arc<FontCatalog> {
    let dirs = default_font_dirs();
    let stamps = snapshot_dir_stamps(&dirs);

    if !force_refresh {
        if let Ok(guard) = cache_lock().read() {
            if let Some(cached) = guard.as_ref() {
                if cached.stamps == stamps {
                    return Arc::clone(&cached.catalog);
                }
            }
        }
    }

    let catalog = Arc::new(build_catalog_from_dirs(
        &dirs,
        cfg!(target_os = "macos"),
        cfg!(target_os = "macos"),
    ));

    if let Ok(mut guard) = cache_lock().write() {
        *guard = Some(CachedCatalog {
            stamps,
            catalog: Arc::clone(&catalog),
        });
    }

    catalog
}

/// Return all installed OS font families (sorted alphabetically).
pub fn list_installed_fonts(force_refresh: bool) -> Vec<InstalledFontFamily> {
    get_or_build_catalog(force_refresh).families.clone()
}

/// Return the selected `FontFace` descriptors for a given family name (case-insensitive).
pub fn get_font_family_faces(family: &str) -> Vec<FontFaceDescriptor> {
    let key = family.trim().to_ascii_lowercase();
    if key.is_empty() {
        return Vec::new();
    }
    let catalog = get_or_build_catalog(false);
    catalog.family_faces.get(&key).cloned().unwrap_or_default()
}

/// Load the raw binary bytes of a cataloged font face by its opaque `face_id`.
///
/// Enforces canonical path confinement inside the verified OS font directories,
/// regular-file check, font-extension allowlist, and a 64 MiB safety ceiling.
pub fn read_font_face_bytes(face_id: &str) -> Result<Vec<u8>, String> {
    let catalog = get_or_build_catalog(false);
    read_font_face_bytes_from_catalog(&catalog, face_id)
}

fn read_font_face_bytes_from_catalog(
    catalog: &FontCatalog,
    face_id: &str,
) -> Result<Vec<u8>, String> {
    let trimmed = face_id.trim();
    if trimmed.is_empty() {
        return Err("Font face id is required".to_string());
    }
    let path = catalog
        .face_paths
        .get(trimmed)
        .ok_or_else(|| format!("Unknown font face id: {trimmed}"))?;

    let canonical =
        fs::canonicalize(path).map_err(|e| format!("Failed to resolve font file: {e}"))?;

    if !catalog
        .allowed_roots
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        return Err("Font path is outside allowed OS font directories".to_string());
    }

    if !is_standalone_font_face_ext(&canonical) {
        return Err("Unsupported font file extension".to_string());
    }

    let meta = fs::metadata(&canonical).map_err(|e| format!("Failed to stat font file: {e}"))?;
    if !meta.is_file() {
        return Err("Font path is not a regular file".to_string());
    }
    if meta.len() == 0 || meta.len() > MAX_FONT_FILE_READ_BYTES {
        return Err(format!(
            "Font file size out of bounds ({} bytes)",
            meta.len()
        ));
    }

    let bytes = fs::read(&canonical).map_err(|e| format!("Failed to read font file: {e}"))?;
    if bytes.len() < 4 || !is_loadable_font_magic(&bytes[0..4]) {
        return Err("File does not have a valid SFNT/WOFF font header".to_string());
    }
    Ok(bytes)
}

fn build_catalog_from_dirs(
    dirs: &[FontDirSpec],
    wkwebview_blocks_user_fonts: bool,
    include_macos_virtual_fonts: bool,
) -> FontCatalog {
    let mut allowed_roots = Vec::new();
    let mut scanned_faces: Vec<ScannedFace> = Vec::new();

    for spec in dirs {
        if !spec.path.exists() {
            continue;
        }
        let canonical_root = match fs::canonicalize(&spec.path) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if !allowed_roots.contains(&canonical_root) {
            allowed_roots.push(canonical_root.clone());
        }
        scan_font_dir_recursive(
            &canonical_root,
            &canonical_root,
            spec.source,
            0,
            &mut scanned_faces,
        );
    }

    // Group faces by lowercase family key while preserving canonical display casing.
    let mut grouped: BTreeMap<String, Vec<ScannedFace>> = BTreeMap::new();
    for face in scanned_faces {
        let key = face.family.to_ascii_lowercase();
        grouped.entry(key).or_default().push(face);
    }

    let mut families = Vec::with_capacity(grouped.len() + 4);
    let mut family_faces: HashMap<String, Vec<FontFaceDescriptor>> = HashMap::new();
    let mut face_paths: HashMap<String, PathBuf> = HashMap::new();

    for (key, faces) in grouped {
        let display_family = faces
            .iter()
            .min_by_key(|f| source_priority(f.source))
            .map(|f| f.family.clone())
            .unwrap_or_else(|| key.clone());

        let best_source = faces
            .iter()
            .map(|f| f.source)
            .min_by_key(|s| source_priority(*s))
            .unwrap_or(FontSource::System);

        let all_system = faces.iter().all(|f| f.source == FontSource::System);
        let monospace =
            faces.iter().any(|f| f.monospace) || is_known_monospace_family(&display_family);
        let symbol_only = is_symbol_only_family(&display_family);

        let selected = select_optimal_faces(&faces);
        let has_loadable = !selected.is_empty();
        for (desc, path) in &selected {
            face_paths.insert(desc.id.clone(), path.clone());
        }
        if has_loadable {
            family_faces.insert(key, selected.into_iter().map(|(desc, _)| desc).collect());
        }

        families.push(InstalledFontFamily {
            family: display_family,
            monospace,
            source: best_source,
            needs_font_face: wkwebview_blocks_user_fonts && !all_system && has_loadable,
            symbol_only,
        });
    }

    // Add macOS virtual system font aliases (`SF Mono` -> `ui-monospace`,
    // `SF Pro Text` -> `-apple-system`) whose on-disk SFNT names start with `.`.
    if include_macos_virtual_fonts {
        let virtuals = [
            (
                "SF Mono",
                true,
                Path::new("/System/Library/Fonts/SFNSMono.ttf").exists(),
            ),
            (
                "SF Pro Text",
                false,
                Path::new("/System/Library/Fonts/SFNS.ttf").exists(),
            ),
        ];
        for (name, mono, present) in virtuals {
            if present && !families.iter().any(|f| f.family.eq_ignore_ascii_case(name)) {
                families.push(InstalledFontFamily {
                    family: name.to_string(),
                    monospace: mono,
                    source: FontSource::System,
                    needs_font_face: false,
                    symbol_only: false,
                });
            }
        }
    }

    families.sort_by(|a, b| {
        a.family
            .to_ascii_lowercase()
            .cmp(&b.family.to_ascii_lowercase())
            .then_with(|| a.family.cmp(&b.family))
    });

    FontCatalog {
        allowed_roots,
        families,
        family_faces,
        face_paths,
    }
}

fn source_priority(source: FontSource) -> u8 {
    match source {
        FontSource::User => 0,
        FontSource::Local => 1,
        FontSource::System => 2,
    }
}

fn scan_font_dir_recursive(
    root: &Path,
    dir: &Path,
    source: FontSource,
    depth: usize,
    out: &mut Vec<ScannedFace>,
) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        if let Some(name_str) = file_name.to_str() {
            if name_str.starts_with('.') {
                continue;
            }
        }
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let is_symlink = file_type.is_symlink();

        if file_type.is_dir() {
            scan_font_dir_recursive(root, &path, source, depth + 1, out);
            continue;
        }
        if is_symlink {
            let meta = match fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.is_dir() {
                if let Ok(canon_dir) = fs::canonicalize(&path) {
                    if canon_dir.starts_with(root) {
                        scan_font_dir_recursive(root, &canon_dir, source, depth + 1, out);
                    }
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
        } else if !file_type.is_file() {
            continue;
        }
        if !is_scannable_font_ext(&path) {
            continue;
        }

        let canonical = if is_symlink {
            match fs::canonicalize(&path) {
                Ok(c) => c,
                Err(_) => continue,
            }
        } else {
            // `root` and every non-symlink parent directory are already canonical.
            path
        };
        let size_bytes = match fs::metadata(&canonical) {
            Ok(m) => m.len(),
            Err(_) => continue,
        };
        // Symlinks inside `/Library/Fonts` pointing into `/System/Library/Fonts`
        // (such as macOS's `Arial Unicode.ttf`) are system fonts already visible to WKWebView.
        let effective_source =
            if source != FontSource::System && canonical.starts_with("/System/Library/Fonts") {
                FontSource::System
            } else {
                source
            };
        let loadable = is_standalone_font_face_ext(&canonical) && canonical.starts_with(root);

        if let Ok(parsed_list) = parse_font_file(&canonical) {
            let face_id = fnv1a_hex(canonical.to_string_lossy().as_bytes());
            for parsed in parsed_list {
                if parsed.family.is_empty() || parsed.family.starts_with('.') {
                    continue;
                }
                out.push(ScannedFace {
                    id: face_id.clone(),
                    family: parsed.family,
                    path: canonical.clone(),
                    source: effective_source,
                    monospace: parsed.monospace,
                    weight: parsed.weight,
                    weight_range: parsed.weight_range,
                    style: parsed.style,
                    size_bytes,
                    loadable_font_face: loadable,
                });
            }
        }
    }
}

fn is_scannable_font_ext(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => matches!(
            ext.to_ascii_lowercase().as_str(),
            "ttf" | "otf" | "ttc" | "otc"
        ),
        None => false,
    }
}

fn is_standalone_font_face_ext(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => matches!(
            ext.to_ascii_lowercase().as_str(),
            "ttf" | "otf" | "woff" | "woff2"
        ),
        None => false,
    }
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn select_optimal_faces(faces: &[ScannedFace]) -> Vec<(FontFaceDescriptor, PathBuf)> {
    let loadable: Vec<&ScannedFace> = faces
        .iter()
        .filter(|f| {
            f.loadable_font_face && f.size_bytes > 0 && f.size_bytes <= MAX_FONT_FILE_READ_BYTES
        })
        .collect();
    if loadable.is_empty() {
        return Vec::new();
    }

    // 1. Prefer variable `wght` fonts — a single normal + italic pair covers all weights
    //    (e.g. `JetBrainsMono[wght].ttf` = 296 KB vs 16 static files = 4.3 MB).
    let var_normal = loadable
        .iter()
        .filter(|f| f.weight_range.is_some() && f.style == FaceStyle::Normal)
        .min_by_key(|f| (source_priority(f.source), f.size_bytes))
        .copied();
    let var_italic = loadable
        .iter()
        .filter(|f| f.weight_range.is_some() && f.style == FaceStyle::Italic)
        .min_by_key(|f| (source_priority(f.source), f.size_bytes))
        .copied()
        .or_else(|| {
            loadable
                .iter()
                .filter(|f| f.weight_range.is_some() && f.style == FaceStyle::Oblique)
                .min_by_key(|f| (source_priority(f.source), f.size_bytes))
                .copied()
        });

    if var_normal.is_some() || var_italic.is_some() {
        let mut chosen = Vec::new();
        if let Some(f) = var_normal {
            chosen.push((face_to_descriptor(f), f.path.clone()));
        }
        if let Some(f) = var_italic {
            chosen.push((face_to_descriptor(f), f.path.clone()));
        }
        return chosen;
    }

    // 2. Static faces: deduplicate by (is_slanted, weight), preferring User source,
    //    true Italic over Oblique, and smaller file size.
    let mut best_normal: BTreeMap<u16, &ScannedFace> = BTreeMap::new();
    let mut best_italic: BTreeMap<u16, &ScannedFace> = BTreeMap::new();

    for f in &loadable {
        match f.style {
            FaceStyle::Normal => {
                best_normal
                    .entry(f.weight)
                    .and_modify(|cur| {
                        if (source_priority(f.source), f.size_bytes)
                            < (source_priority(cur.source), cur.size_bytes)
                        {
                            *cur = f;
                        }
                    })
                    .or_insert(f);
            }
            FaceStyle::Italic | FaceStyle::Oblique => {
                let style_rank = |s: FaceStyle| if s == FaceStyle::Italic { 0u8 } else { 1u8 };
                best_italic
                    .entry(f.weight)
                    .and_modify(|cur| {
                        if (style_rank(f.style), source_priority(f.source), f.size_bytes)
                            < (
                                style_rank(cur.style),
                                source_priority(cur.source),
                                cur.size_bytes,
                            )
                        {
                            *cur = f;
                        }
                    })
                    .or_insert(f);
            }
        }
    }

    let avg_size: u64 =
        loadable.iter().map(|f| f.size_bytes).sum::<u64>() / (loadable.len() as u64).max(1);
    let is_large = avg_size > LARGE_STATIC_FACE_THRESHOLD;

    // Order matches Gato's typography: Regular (400), Light (300 - terminal default),
    // Medium (500 - terminal bold), Bold (700), SemiBold (600).
    let mut chosen: Vec<&ScannedFace> = Vec::new();

    if is_large {
        // Large Nerd Fonts (e.g. 13 MiB/file Iosevka): cap at 4 essential weights
        // so rendering stays snappy without moving hundreds of MiB over IPC.
        let max_count = 4;
        for w in [400u16, 300, 500, 700] {
            if let Some(&f) = best_normal.get(&w) {
                push_unique_face(&mut chosen, f, max_count);
            }
            if chosen.len() >= 3 {
                break;
            }
        }
        if chosen.is_empty() {
            if let Some(&f) = best_normal
                .values()
                .min_by_key(|f| (i32::from(f.weight) - 400).abs())
            {
                push_unique_face(&mut chosen, f, max_count);
            }
        }
        for w in [400u16, 300, 700] {
            if let Some(&f) = best_italic.get(&w) {
                push_unique_face(&mut chosen, f, max_count);
                break;
            }
        }
    } else {
        let max_count = 7;
        for w in [400u16, 300, 500, 700, 600] {
            if let Some(&f) = best_normal.get(&w) {
                push_unique_face(&mut chosen, f, max_count);
            }
        }
        if chosen.is_empty() {
            if let Some(&f) = best_normal
                .values()
                .min_by_key(|f| (i32::from(f.weight) - 400).abs())
            {
                push_unique_face(&mut chosen, f, max_count);
            }
        }
        for w in [400u16, 700, 300] {
            if let Some(&f) = best_italic.get(&w) {
                push_unique_face(&mut chosen, f, max_count);
            }
        }
        if chosen.is_empty() {
            if let Some(&f) = best_italic
                .values()
                .min_by_key(|f| (i32::from(f.weight) - 400).abs())
            {
                push_unique_face(&mut chosen, f, max_count);
            }
        }
    }

    chosen
        .into_iter()
        .map(|f| (face_to_descriptor(f), f.path.clone()))
        .collect()
}

fn push_unique_face<'a>(
    chosen: &mut Vec<&'a ScannedFace>,
    face: &'a ScannedFace,
    max_count: usize,
) {
    if chosen.len() >= max_count {
        return;
    }
    if !chosen.iter().any(|existing| existing.id == face.id) {
        chosen.push(face);
    }
}

fn face_to_descriptor(face: &ScannedFace) -> FontFaceDescriptor {
    let (weight, variable) = match face.weight_range {
        Some((min_w, max_w)) => (format!("{min_w} {max_w}"), true),
        None => (face.weight.to_string(), false),
    };
    FontFaceDescriptor {
        id: face.id.clone(),
        family: face.family.clone(),
        weight,
        style: face.style.as_css().to_string(),
        variable,
        size_bytes: face.size_bytes,
    }
}

fn is_known_monospace_family(family: &str) -> bool {
    let lower = family.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "monaco"
            | "courier"
            | "courier new"
            | "menlo"
            | "sf mono"
            | "consolas"
            | "hack"
            | "iosevka"
            | "inconsolata"
            | "pragmatapro"
            | "meslolgs nf"
            | "anonymous pro"
            | "fixedsys"
    ) {
        return true;
    }
    if lower.contains("nerd font") {
        return true;
    }
    if lower.contains("mono") && !lower.contains("monotype") {
        return true;
    }
    lower.contains(" code")
        || lower.starts_with("code ")
        || lower.ends_with("code")
        || lower.contains("courier")
        || lower.contains("console")
        || lower.contains("fixed")
        || lower.contains("terminal")
}

fn is_symbol_only_family(family: &str) -> bool {
    let lower = family.to_ascii_lowercase();
    lower.contains("symbols")
        || lower.contains("emoji")
        || lower.contains("dingbats")
        || lower.contains("braille")
        || lower.contains("lastresort")
        || lower == "symbol"
        || lower == "wingdings"
        || lower == "webdings"
}

// ============================================================================
// Pure-Rust Bounded SFNT / TTC Binary Parser
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedFontMeta {
    family: String,
    monospace: bool,
    weight: u16,
    weight_range: Option<(u16, u16)>,
    style: FaceStyle,
}

fn parse_font_file(path: &Path) -> Result<Vec<ParsedFontMeta>, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header).map_err(|e| e.to_string())?;

    if &header[0..4] == b"ttcf" {
        let num_fonts = (read_u32_be(&header, 8).unwrap_or(0) as usize).min(MAX_TTC_FACES);
        let mut offsets_buf = vec![0u8; num_fonts * 4];
        file.read_exact(&mut offsets_buf)
            .map_err(|e| e.to_string())?;
        let mut faces = Vec::with_capacity(num_fonts);
        for i in 0..num_fonts {
            if let Some(off) = read_u32_be(&offsets_buf, i * 4) {
                if let Some(meta) = parse_sfnt_face(&mut file, u64::from(off)) {
                    faces.push(meta);
                }
            }
        }
        return Ok(faces);
    }

    if is_sfnt_magic(&header[0..4]) {
        if let Some(meta) = parse_sfnt_face(&mut file, 0) {
            return Ok(vec![meta]);
        }
    }

    Ok(Vec::new())
}

fn is_sfnt_magic(magic: &[u8]) -> bool {
    magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO" || magic == b"true"
}

fn is_loadable_font_magic(magic: &[u8]) -> bool {
    is_sfnt_magic(magic) || magic == b"wOFF" || magic == b"wOF2"
}

fn parse_sfnt_face(file: &mut File, offset: u64) -> Option<ParsedFontMeta> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut hdr = [0u8; 12];
    file.read_exact(&mut hdr).ok()?;
    if !is_sfnt_magic(&hdr[0..4]) {
        return None;
    }

    let num_tables = (read_u16_be(&hdr, 4)? as usize).min(MAX_SFNT_TABLES);
    let mut dir_buf = vec![0u8; num_tables * 16];
    file.read_exact(&mut dir_buf).ok()?;

    let mut name_loc: Option<(u64, usize)> = None;
    let mut post_loc: Option<(u64, usize)> = None;
    let mut os2_loc: Option<(u64, usize)> = None;
    let mut head_loc: Option<(u64, usize)> = None;
    let mut fvar_loc: Option<(u64, usize)> = None;

    for i in 0..num_tables {
        let base = i * 16;
        let tag = &dir_buf[base..base + 4];
        let tbl_offset = u64::from(read_u32_be(&dir_buf, base + 8)?);
        let tbl_len = read_u32_be(&dir_buf, base + 12)? as usize;
        match tag {
            b"name" => name_loc = Some((tbl_offset, tbl_len)),
            b"post" => post_loc = Some((tbl_offset, tbl_len)),
            b"OS/2" => os2_loc = Some((tbl_offset, tbl_len)),
            b"head" => head_loc = Some((tbl_offset, tbl_len)),
            b"fvar" => fvar_loc = Some((tbl_offset, tbl_len)),
            _ => {}
        }
    }

    let (name_off, name_len) = name_loc?;
    let (family, subfamily) = parse_name_table(file, name_off, name_len)?;
    if family.is_empty() {
        return None;
    }

    let mut is_fixed_pitch = false;
    if let Some((post_off, post_len)) = post_loc {
        if post_len >= 16 && file.seek(SeekFrom::Start(post_off + 12)).is_ok() {
            let mut buf = [0u8; 4];
            if file.read_exact(&mut buf).is_ok() {
                is_fixed_pitch = u32::from_be_bytes(buf) != 0;
            }
        }
    }

    let mut weight: Option<u16> = None;
    let mut os2_italic = false;
    let mut os2_oblique = false;
    let mut panose_mono = false;

    if let Some((os2_off, os2_len)) = os2_loc {
        let read_len = os2_len.min(64);
        if read_len >= 6 && file.seek(SeekFrom::Start(os2_off)).is_ok() {
            let mut buf = vec![0u8; read_len];
            if file.read_exact(&mut buf).is_ok() {
                if let Some(w) = read_u16_be(&buf, 4) {
                    if (100..=1000).contains(&w) {
                        weight = Some(w);
                    }
                }
                if read_len >= 36 && buf[32] == 2 && buf[35] == 9 {
                    panose_mono = true;
                }
                if read_len >= 64 {
                    if let Some(fs_sel) = read_u16_be(&buf, 62) {
                        os2_italic = (fs_sel & 0x0001) != 0;
                        os2_oblique = (fs_sel & 0x0200) != 0;
                    }
                }
            }
        }
    }

    let mut head_bold = false;
    let mut head_italic = false;
    if let Some((head_off, head_len)) = head_loc {
        if head_len >= 46 && file.seek(SeekFrom::Start(head_off + 44)).is_ok() {
            let mut buf = [0u8; 2];
            if file.read_exact(&mut buf).is_ok() {
                let mac_style = u16::from_be_bytes(buf);
                head_bold = (mac_style & 0x0001) != 0;
                head_italic = (mac_style & 0x0002) != 0;
            }
        }
    }

    let sub_lower = subfamily.to_ascii_lowercase();
    let style = if os2_italic || head_italic || sub_lower.contains("italic") {
        FaceStyle::Italic
    } else if os2_oblique || sub_lower.contains("oblique") || sub_lower.contains("slanted") {
        FaceStyle::Oblique
    } else {
        FaceStyle::Normal
    };

    let resolved_weight = weight.unwrap_or_else(|| infer_weight(&sub_lower, head_bold));

    let weight_range =
        fvar_loc.and_then(|(fvar_off, fvar_len)| parse_fvar_weight_range(file, fvar_off, fvar_len));

    Some(ParsedFontMeta {
        family,
        monospace: is_fixed_pitch || panose_mono,
        weight: resolved_weight,
        weight_range,
        style,
    })
}

fn parse_name_table(file: &mut File, offset: u64, length: usize) -> Option<(String, String)> {
    let to_read = length.min(MAX_NAME_TABLE_BYTES);
    if to_read < 6 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut data = vec![0u8; to_read];
    file.read_exact(&mut data).ok()?;

    let count = read_u16_be(&data, 2)? as usize;
    let string_offset = read_u16_be(&data, 4)? as usize;

    let mut best: HashMap<u16, (u8, String)> = HashMap::new();

    for i in 0..count {
        let base = 6usize.checked_add(i.checked_mul(12)?)?;
        if base + 12 > data.len() {
            break;
        }
        let platform_id = read_u16_be(&data, base)?;
        let encoding_id = read_u16_be(&data, base + 2)?;
        let language_id = read_u16_be(&data, base + 4)?;
        let name_id = read_u16_be(&data, base + 6)?;
        if !matches!(name_id, 1 | 2 | 16 | 17) {
            continue;
        }
        let str_len = read_u16_be(&data, base + 8)? as usize;
        let str_off = read_u16_be(&data, base + 10)? as usize;
        let start = string_offset.checked_add(str_off)?;
        let end = start.checked_add(str_len)?;
        if end > data.len() {
            continue;
        }
        let raw = &data[start..end];

        let decoded: Option<(u8, String)> = match platform_id {
            3 if matches!(encoding_id, 1 | 10) => decode_utf16_be(raw).map(|s| {
                let prio = if language_id == 0x0409 {
                    5
                } else if (language_id & 0x00ff) == 0x0009 {
                    4
                } else {
                    3
                };
                (prio, s)
            }),
            0 => decode_utf16_be(raw).map(|s| (2, s)),
            1 if encoding_id == 0 => {
                let prio = if language_id == 0 { 1 } else { 0 };
                Some((prio, decode_mac_roman(raw)))
            }
            _ => None,
        };

        if let Some((prio, text)) = decoded {
            let cleaned = text.replace('\0', "").trim().to_string();
            if cleaned.is_empty() {
                continue;
            }
            let replace = match best.get(&name_id) {
                None => true,
                Some((existing_prio, _)) => prio > *existing_prio,
            };
            if replace {
                best.insert(name_id, (prio, cleaned));
            }
        }
    }

    let family = best
        .remove(&16)
        .or_else(|| best.remove(&1))
        .map(|(_, s)| s)?;
    let subfamily = best
        .remove(&17)
        .or_else(|| best.remove(&2))
        .map(|(_, s)| s)
        .unwrap_or_default();

    Some((family, subfamily))
}

fn parse_fvar_weight_range(file: &mut File, offset: u64, length: usize) -> Option<(u16, u16)> {
    let to_read = length.min(MAX_FVAR_TABLE_BYTES);
    if to_read < 16 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut data = vec![0u8; to_read];
    file.read_exact(&mut data).ok()?;

    let axes_offset = read_u16_be(&data, 4)? as usize;
    let axis_count = read_u16_be(&data, 8)? as usize;
    let axis_size = read_u16_be(&data, 10)? as usize;
    if axis_size < 16 {
        return None;
    }

    for i in 0..axis_count {
        let base = axes_offset.checked_add(i.checked_mul(axis_size)?)?;
        if base + 16 > data.len() {
            break;
        }
        if &data[base..base + 4] == b"wght" {
            let min_fixed = read_i32_be(&data, base + 4)?;
            let max_fixed = read_i32_be(&data, base + 12)?;
            let min_w = ((min_fixed as f64) / 65536.0).round().clamp(100.0, 1000.0) as u16;
            let max_w = ((max_fixed as f64) / 65536.0).round().clamp(100.0, 1000.0) as u16;
            if max_w > min_w {
                return Some((min_w, max_w));
            }
        }
    }
    None
}

fn infer_weight(sub_lower: &str, head_bold: bool) -> u16 {
    if sub_lower.contains("thin") || sub_lower.contains("hair") {
        100
    } else if sub_lower.contains("extralight")
        || sub_lower.contains("extra light")
        || sub_lower.contains("ultralight")
        || sub_lower.contains("ultra light")
    {
        200
    } else if sub_lower.contains("light") {
        300
    } else if sub_lower.contains("medium") {
        500
    } else if sub_lower.contains("semibold")
        || sub_lower.contains("semi bold")
        || sub_lower.contains("demibold")
        || sub_lower.contains("demi bold")
    {
        600
    } else if sub_lower.contains("extrabold")
        || sub_lower.contains("extra bold")
        || sub_lower.contains("ultrabold")
        || sub_lower.contains("ultra bold")
    {
        800
    } else if sub_lower.contains("black") || sub_lower.contains("heavy") {
        900
    } else if sub_lower.contains("bold") || head_bold {
        700
    } else {
        400
    }
}

fn decode_utf16_be(raw: &[u8]) -> Option<String> {
    if raw.len() < 2 || raw.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

fn decode_mac_roman(raw: &[u8]) -> String {
    raw.iter()
        .filter_map(|&b| {
            if (0x20..=0x7e).contains(&b) {
                Some(b as char)
            } else if b >= 0x80 {
                // Keep printable fallback for extended bytes without panicking
                Some(' ')
            } else {
                None
            }
        })
        .collect()
}

fn read_u16_be(buf: &[u8], offset: usize) -> Option<u16> {
    let slice = buf.get(offset..offset + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32_be(buf: &[u8], offset: usize) -> Option<u32> {
    let slice = buf.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_be(buf: &[u8], offset: usize) -> Option<i32> {
    let slice = buf.get(offset..offset + 4)?;
    Some(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn encode_utf16_be(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
    }

    struct SyntheticFontSpec<'a> {
        family_id1: &'a str,
        family_id16: Option<&'a str>,
        subfamily: &'a str,
        fixed_pitch: bool,
        weight: u16,
        italic: bool,
        oblique: bool,
        wght_range: Option<(u16, u16)>,
        use_mac_roman_only: bool,
    }

    fn build_synthetic_sfnt(spec: &SyntheticFontSpec<'_>) -> Vec<u8> {
        // Build `name` table
        let mut records: Vec<(u16, u16, u16, u16, Vec<u8>)> = Vec::new();
        let mut add_name = |nid: u16, text: &str| {
            if spec.use_mac_roman_only {
                records.push((1, 0, 0, nid, text.as_bytes().to_vec()));
            } else {
                records.push((3, 1, 0x0409, nid, encode_utf16_be(text)));
            }
        };
        add_name(1, spec.family_id1);
        add_name(2, spec.subfamily);
        if let Some(f16) = spec.family_id16 {
            add_name(16, f16);
        }

        let header_len = 6 + records.len() * 12;
        let mut name_table = Vec::new();
        name_table.extend_from_slice(&0u16.to_be_bytes());
        name_table.extend_from_slice(&(records.len() as u16).to_be_bytes());
        name_table.extend_from_slice(&(header_len as u16).to_be_bytes());

        let mut string_storage = Vec::new();
        for (pid, eid, lid, nid, bytes) in records {
            let off = string_storage.len() as u16;
            name_table.extend_from_slice(&pid.to_be_bytes());
            name_table.extend_from_slice(&eid.to_be_bytes());
            name_table.extend_from_slice(&lid.to_be_bytes());
            name_table.extend_from_slice(&nid.to_be_bytes());
            name_table.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            name_table.extend_from_slice(&off.to_be_bytes());
            string_storage.extend_from_slice(&bytes);
        }
        name_table.extend_from_slice(&string_storage);

        // Build `post` table (16 bytes)
        let mut post_table = vec![0u8; 16];
        post_table[12..16].copy_from_slice(&(u32::from(spec.fixed_pitch)).to_be_bytes());

        // Build `OS/2` table (64 bytes)
        let mut os2_table = vec![0u8; 64];
        os2_table[4..6].copy_from_slice(&spec.weight.to_be_bytes());
        let mut fs_sel: u16 = 0;
        if spec.italic {
            fs_sel |= 0x0001;
        }
        if spec.oblique {
            fs_sel |= 0x0200;
        }
        os2_table[62..64].copy_from_slice(&fs_sel.to_be_bytes());

        let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"OS/2", os2_table),
            (*b"name", name_table),
            (*b"post", post_table),
        ];

        if let Some((mn, mx)) = spec.wght_range {
            let mut fvar = vec![0u8; 36];
            fvar[0..2].copy_from_slice(&1u16.to_be_bytes());
            fvar[4..6].copy_from_slice(&16u16.to_be_bytes()); // axesArrayOffset
            fvar[8..10].copy_from_slice(&1u16.to_be_bytes()); // axisCount
            fvar[10..12].copy_from_slice(&20u16.to_be_bytes()); // axisSize
            fvar[16..20].copy_from_slice(b"wght");
            fvar[20..24].copy_from_slice(&((i32::from(mn)) << 16).to_be_bytes());
            fvar[24..28].copy_from_slice(&(400i32 << 16).to_be_bytes());
            fvar[28..32].copy_from_slice(&((i32::from(mx)) << 16).to_be_bytes());
            tables.push((*b"fvar", fvar));
        }

        let mut out = Vec::new();
        out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);

        let mut data_offset = 12 + tables.len() * 16;
        let mut body = Vec::new();
        for (tag, bytes) in tables {
            out.extend_from_slice(&tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(data_offset as u32).to_be_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            data_offset += bytes.len();
            body.extend_from_slice(&bytes);
        }
        out.extend_from_slice(&body);
        out
    }

    fn build_synthetic_ttc(faces: &[Vec<u8>]) -> Vec<u8> {
        let header_size = 12 + faces.len() * 4;
        let mut out = Vec::new();
        out.extend_from_slice(b"ttcf");
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(faces.len() as u32).to_be_bytes());

        // Adjust internal table offsets of each embedded SFNT face by its start offset
        let mut cur_off = header_size;
        let mut adjusted_faces = Vec::new();
        for face in faces {
            out.extend_from_slice(&(cur_off as u32).to_be_bytes());
            let mut copy = face.clone();
            let num_tables = read_u16_be(&copy, 4).unwrap() as usize;
            for i in 0..num_tables {
                let off_pos = 12 + i * 16 + 8;
                let old_off = read_u32_be(&copy, off_pos).unwrap();
                copy[off_pos..off_pos + 4]
                    .copy_from_slice(&(old_off + cur_off as u32).to_be_bytes());
            }
            cur_off += copy.len();
            adjusted_faces.push(copy);
        }
        for f in adjusted_faces {
            out.extend_from_slice(&f);
        }
        out
    }

    #[test]
    fn parses_sfnt_name_id16_variable_weights_and_ttc_collections() {
        let dir = TempDir::new().unwrap();
        let user_dir = dir.path().join("user");
        let sys_dir = dir.path().join("system");
        fs::create_dir_all(&user_dir).unwrap();
        fs::create_dir_all(&sys_dir).unwrap();

        // User variable font + static weights for the same family: variable must win!
        fs::write(
            user_dir.join("MapleMono[wght].ttf"),
            build_synthetic_sfnt(&SyntheticFontSpec {
                family_id1: "Maple Mono Regular",
                family_id16: Some("Maple Mono"),
                subfamily: "Regular",
                fixed_pitch: true,
                weight: 400,
                italic: false,
                oblique: false,
                wght_range: Some((100, 800)),
                use_mac_roman_only: false,
            }),
        )
        .unwrap();
        fs::write(
            user_dir.join("MapleMono-Bold.ttf"),
            build_synthetic_sfnt(&SyntheticFontSpec {
                family_id1: "Maple Mono Bold",
                family_id16: Some("Maple Mono"),
                subfamily: "Bold",
                fixed_pitch: true,
                weight: 700,
                italic: false,
                oblique: false,
                wght_range: None,
                use_mac_roman_only: false,
            }),
        )
        .unwrap();

        // System TTC containing two faces (Menlo + Monaco using MacRoman name table)
        let menlo = build_synthetic_sfnt(&SyntheticFontSpec {
            family_id1: "Menlo",
            family_id16: None,
            subfamily: "Regular",
            fixed_pitch: true,
            weight: 400,
            italic: false,
            oblique: false,
            wght_range: None,
            use_mac_roman_only: true,
        });
        let monaco = build_synthetic_sfnt(&SyntheticFontSpec {
            family_id1: "Monaco",
            family_id16: None,
            subfamily: "Regular",
            fixed_pitch: false, // Mirrors real macOS Monaco.ttf!
            weight: 400,
            italic: false,
            oblique: false,
            wght_range: None,
            use_mac_roman_only: true,
        });
        fs::write(
            sys_dir.join("SystemMono.ttc"),
            build_synthetic_ttc(&[menlo, monaco]),
        )
        .unwrap();

        // Corrupt file should be silently skipped without panic
        fs::write(user_dir.join("broken.ttf"), b"not a font").unwrap();

        let catalog = build_catalog_from_dirs(
            &[
                FontDirSpec {
                    path: user_dir.clone(),
                    source: FontSource::User,
                },
                FontDirSpec {
                    path: sys_dir.clone(),
                    source: FontSource::System,
                },
            ],
            true,
            false,
        );

        let maple = catalog
            .families
            .iter()
            .find(|f| f.family == "Maple Mono")
            .expect("Maple Mono discovered via Name ID 16");
        assert!(maple.monospace);
        assert_eq!(maple.source, FontSource::User);
        assert!(maple.needs_font_face);

        let maple_faces = catalog.family_faces.get("maple mono").unwrap();
        assert_eq!(
            maple_faces.len(),
            1,
            "variable font should supersede static weights"
        );
        assert!(maple_faces[0].variable);
        assert_eq!(maple_faces[0].weight, "100 800");
        assert_eq!(maple_faces[0].style, "normal");

        // Bytes readable via opaque face_id, unknown id rejected
        let bytes = read_font_face_bytes_from_catalog(&catalog, &maple_faces[0].id).unwrap();
        assert!(!bytes.is_empty());
        assert!(read_font_face_bytes_from_catalog(&catalog, "../../etc/passwd").is_err());

        // System TTC faces discovered, Monaco classified monospace despite fixed_pitch=false
        let menlo_fam = catalog
            .families
            .iter()
            .find(|f| f.family == "Menlo")
            .expect("Menlo from TTC");
        assert!(menlo_fam.monospace);
        assert!(!menlo_fam.needs_font_face);

        let monaco_fam = catalog
            .families
            .iter()
            .find(|f| f.family == "Monaco")
            .expect("Monaco from TTC");
        assert!(monaco_fam.monospace);
        assert!(!monaco_fam.needs_font_face);
    }

    #[test]
    fn prefers_italic_over_oblique_and_prioritizes_static_weights() {
        let dir = TempDir::new().unwrap();
        for (file, weight, italic, oblique) in [
            ("Custom-Thin.ttf", 100, false, false),
            ("Custom-Light.ttf", 300, false, false),
            ("Custom-Regular.ttf", 400, false, false),
            ("Custom-Medium.ttf", 500, false, false),
            ("Custom-Bold.ttf", 700, false, false),
            ("Custom-Oblique.ttf", 400, false, true),
            ("Custom-Italic.ttf", 400, true, false),
        ] {
            fs::write(
                dir.path().join(file),
                build_synthetic_sfnt(&SyntheticFontSpec {
                    family_id1: "Custom Mono",
                    family_id16: Some("Custom Mono"),
                    subfamily: "Regular",
                    fixed_pitch: true,
                    weight,
                    italic,
                    oblique,
                    wght_range: None,
                    use_mac_roman_only: false,
                }),
            )
            .unwrap();
        }

        let catalog = build_catalog_from_dirs(
            &[FontDirSpec {
                path: dir.path().to_path_buf(),
                source: FontSource::User,
            }],
            true,
            false,
        );

        let faces = catalog.family_faces.get("custom mono").unwrap();
        // 400, 300, 500, 700 normal + 400 italic (not oblique, not thin)
        assert_eq!(faces.len(), 5);
        assert_eq!(faces[0].weight, "400");
        assert_eq!(faces[0].style, "normal");
        assert_eq!(faces[1].weight, "300");
        assert_eq!(faces[2].weight, "500");
        assert_eq!(faces[3].weight, "700");
        assert_eq!(faces[4].weight, "400");
        assert_eq!(faces[4].style, "italic");
    }

    #[test]
    fn caps_large_static_families_and_rejects_out_of_root_paths() {
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_file = outside.path().join("Outside.ttf");
        fs::write(
            &outside_file,
            build_synthetic_sfnt(&SyntheticFontSpec {
                family_id1: "Outside Font",
                family_id16: Some("Outside Font"),
                subfamily: "Regular",
                fixed_pitch: true,
                weight: 400,
                italic: false,
                oblique: false,
                wght_range: None,
                use_mac_roman_only: false,
            }),
        )
        .unwrap();

        // Synthetic large static faces (> 4 MiB each) directly via select_optimal_faces
        let make_large = |id: &str, weight: u16, style: FaceStyle| ScannedFace {
            id: id.to_string(),
            family: "Iosevka Nerd Font Mono".to_string(),
            path: dir.path().join(format!("{id}.ttf")),
            source: FontSource::User,
            monospace: true,
            weight,
            weight_range: None,
            style,
            size_bytes: 13 * 1024 * 1024,
            loadable_font_face: true,
        };
        let huge = vec![
            make_large("thin", 100, FaceStyle::Normal),
            make_large("extralight", 200, FaceStyle::Normal),
            make_large("light", 300, FaceStyle::Normal),
            make_large("regular", 400, FaceStyle::Normal),
            make_large("medium", 500, FaceStyle::Normal),
            make_large("semibold", 600, FaceStyle::Normal),
            make_large("bold", 700, FaceStyle::Normal),
            make_large("italic", 400, FaceStyle::Italic),
            make_large("bolditalic", 700, FaceStyle::Italic),
        ];
        let picked = select_optimal_faces(&huge);
        assert_eq!(
            picked.len(),
            4,
            "large static families must cap at 4 essential weights"
        );
        assert_eq!(picked[0].0.weight, "400");
        assert_eq!(picked[1].0.weight, "300");
        assert_eq!(picked[2].0.weight, "500");
        assert_eq!(picked[3].0.style, "italic");

        // Catalog with injected out-of-root path must reject reads
        let mut fake_paths = HashMap::new();
        fake_paths.insert("evil".to_string(), outside_file);
        let catalog = FontCatalog {
            allowed_roots: vec![fs::canonicalize(dir.path()).unwrap()],
            families: Vec::new(),
            family_faces: HashMap::new(),
            face_paths: fake_paths,
        };
        let err = read_font_face_bytes_from_catalog(&catalog, "evil").unwrap_err();
        assert!(err.contains("outside allowed"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_host_discovers_system_and_user_fonts() {
        let t0 = std::time::Instant::now();
        let families = list_installed_fonts(true);
        let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = std::time::Instant::now();
        let cached = list_installed_fonts(false);
        let cached_ms = t1.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "[fonts.rs] discovered {} families (cold={:.1}ms, cached={:.3}ms)",
            families.len(),
            cold_ms,
            cached_ms
        );
        assert_eq!(families.len(), cached.len());
        assert!(
            families.iter().any(|f| f.family == "Menlo" && f.monospace),
            "Menlo must be detected on macOS"
        );
        assert!(
            families.iter().any(|f| f.family == "Monaco" && f.monospace),
            "Monaco must be detected on macOS"
        );
        assert!(
            families
                .iter()
                .any(|f| f.family == "SF Mono" && f.monospace),
            "SF Mono virtual system font must be present on macOS"
        );
        assert!(
            families
                .iter()
                .any(|f| f.family == "SF Pro Text" && !f.monospace),
            "SF Pro Text virtual system font must be present on macOS"
        );

        // If user has ~/Library/Fonts entries (e.g. JetBrains Mono, Maple Mono), verify
        // they are discovered with `needs_font_face = true` and loadable bytes.
        let user_fonts: Vec<_> = families
            .iter()
            .filter(|f| f.source == FontSource::User)
            .collect();
        if let Some(first_user) = user_fonts.first() {
            assert!(first_user.needs_font_face);
            let faces = get_font_family_faces(&first_user.family);
            assert!(!faces.is_empty());
            let bytes = read_font_face_bytes(&faces[0].id).unwrap();
            assert!(!bytes.is_empty());
        }
    }
}
