//! Shared configuration, app-directory discovery, theme resolution, and
//! `~/.ssh/config` host discovery matching terminal `gato` identically on
//! macOS and Linux.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::Result;
use serde::Deserialize;

use crate::models::{GatoConfigSnapshot, SshHostEntry, ThemePalette, ThemeSummary};

/// Embedded copies of every built-in Gato theme TOML so `Gato Desktop` always
/// renders the exact same palette as terminal `gato` even when distributed as
/// a standalone `.app` or `.AppImage`.
const BUILTIN_THEMES: &[(&str, &str)] = &[
    (
        "kanagawa-wave",
        include_str!("../../../themes/builtin/kanagawa-wave.toml"),
    ),
    (
        "catppuccin-latte",
        include_str!("../../../themes/builtin/catppuccin-latte.toml"),
    ),
    (
        "deep-ocean",
        include_str!("../../../themes/builtin/deep-ocean.toml"),
    ),
    (
        "dracula",
        include_str!("../../../themes/builtin/dracula.toml"),
    ),
    (
        "empire",
        include_str!("../../../themes/builtin/empire.toml"),
    ),
    (
        "phosphor",
        include_str!("../../../themes/builtin/phosphor.toml"),
    ),
    (
        "rose-pine",
        include_str!("../../../themes/builtin/rose-pine.toml"),
    ),
    (
        "tokyo-night-storm",
        include_str!("../../../themes/builtin/tokyo-night-storm.toml"),
    ),
    ("zinc", include_str!("../../../themes/builtin/zinc.toml")),
];

pub const DEFAULT_THEME_NAME: &str = "kanagawa-wave";

pub const REMOTE_SSH_TOOLS: &[&str] = &[
    "claude",
    "codex",
    "antigravity",
    "shell",
    "opencode",
    "gemini",
    "pi",
    "cursor",
];

// ============================================================================
// Cross-Platform Release App Directory Resolution (mirrors src/session/mod.rs)
// ============================================================================

fn xdg_config_base() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        if dir.is_absolute() {
            return Some(dir);
        }
    }
    dirs::home_dir().map(|h| h.join(".config"))
}

#[cfg(target_os = "macos")]
fn xdg_config_home_set() -> bool {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(|v| Path::new(&v).is_absolute())
        .unwrap_or(false)
}

/// Resolve the exact same **release** Gato data directory as terminal `gato`
/// on macOS and Linux (`~/.config/gato`, `~/.gato`, `~/.agent-of-empires`, etc.).
///
/// Honors optional `GATO_APP_DIR` override for tests and custom setups.
pub fn resolve_app_dir() -> Result<PathBuf> {
    if let Some(override_dir) = std::env::var_os("GATO_APP_DIR") {
        if !override_dir.is_empty() {
            return Ok(PathBuf::from(override_dir));
        }
    }

    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot find home directory"))?;
    let xdg_base = xdg_config_base().unwrap_or_else(|| home.join(".config"));

    #[cfg(target_os = "macos")]
    let dir = {
        let candidates = [
            xdg_base.join("gato"),
            home.join(".gato"),
            xdg_base.join("armada"),
            home.join(".armada"),
            xdg_base.join("agent-of-empires"),
            home.join(".agent-of-empires"),
        ];
        if let Some(found) = candidates.into_iter().find(|p| p.exists()) {
            found
        } else if xdg_config_home_set() {
            xdg_base.join("gato")
        } else {
            home.join(".gato")
        }
    };

    #[cfg(target_os = "linux")]
    let dir = {
        let candidates = [
            xdg_base.join("gato"),
            xdg_base.join("armada"),
            xdg_base.join("agent-of-empires"),
            home.join(".gato"),
            home.join(".agent-of-empires"),
        ];
        candidates
            .into_iter()
            .find(|p| p.exists())
            .unwrap_or_else(|| xdg_base.join("gato"))
    };

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let dir = {
        let candidates = [
            home.join(".gato"),
            home.join(".armada"),
            home.join(".agent-of-empires"),
        ];
        candidates
            .into_iter()
            .find(|p| p.exists())
            .unwrap_or_else(|| home.join(".gato"))
    };

    Ok(dir)
}

/// Enumerate real (non-symlink) profile directories inside `<app_dir>/profiles/`.
pub fn list_local_profiles(app_dir: &Path) -> Vec<String> {
    let profiles_dir = app_dir.join("profiles");
    let Ok(entries) = fs::read_dir(profiles_dir) else {
        return Vec::new();
    };
    let mut profiles = Vec::new();
    for entry in entries.flatten() {
        if let Ok(ft) = entry.file_type() {
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                profiles.push(name.to_string());
            }
        }
    }
    profiles.sort();
    profiles
}

// ============================================================================
// Shared config.toml & state.toml Parsing
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct RawConfigToml {
    #[serde(default)]
    default_profile: String,
    #[serde(default)]
    theme: RawThemeSection,
    #[serde(default)]
    mux: RawMuxSection,
    #[serde(default)]
    tmux: RawTmuxSection,
    #[serde(default)]
    session: RawSessionSection,
}

#[derive(Debug, Default, Deserialize)]
struct RawThemeSection {
    #[serde(default)]
    name: String,
    #[serde(default)]
    idle_decay_minutes: u64,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawMuxSection {
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    vt_engine: Option<String>,
    #[serde(default)]
    detach_key: Option<String>,
    #[serde(default)]
    scrollback_lines: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct RawTmuxSection {
    #[serde(default)]
    socket_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawSessionSection {
    #[serde(default = "default_true")]
    unread_indicator: bool,
    #[serde(default = "default_true")]
    favorites_first: bool,
    #[serde(default = "default_true")]
    delete_to_trash: bool,
    #[serde(default)]
    yolo_mode_default: bool,
    #[serde(default = "default_snooze_minutes")]
    snooze_duration_minutes: u32,
    #[serde(default)]
    row_tag: String,
}

impl Default for RawSessionSection {
    fn default() -> Self {
        Self {
            unread_indicator: true,
            favorites_first: true,
            delete_to_trash: true,
            yolo_mode_default: false,
            snooze_duration_minutes: 30,
            row_tag: "branch".to_string(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_snooze_minutes() -> u32 {
    30
}

#[derive(Debug, Default, Deserialize)]
struct RawStateToml {
    #[serde(default)]
    archived_section_collapsed: bool,
    #[serde(default)]
    inactive_section_collapsed: bool,
    #[serde(default)]
    recent_ssh_hosts: Vec<String>,
}

/// Read `<app_dir>/config.toml` and `<app_dir>/state.toml` defensively.
pub fn load_config_snapshot(app_dir: &Path) -> GatoConfigSnapshot {
    let raw_cfg: RawConfigToml = fs::read_to_string(app_dir.join("config.toml"))
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();

    let raw_state: RawStateToml = fs::read_to_string(app_dir.join("state.toml"))
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default();

    let default_profile = if !raw_cfg.default_profile.trim().is_empty() {
        raw_cfg.default_profile.trim().to_string()
    } else {
        list_local_profiles(app_dir)
            .into_iter()
            .next()
            .unwrap_or_else(|| "main".to_string())
    };

    let theme_name = if raw_cfg.theme.name.trim().is_empty() {
        DEFAULT_THEME_NAME.to_string()
    } else {
        raw_cfg.theme.name.trim().to_string()
    };

    let row_tag = if raw_cfg.session.row_tag.trim().is_empty() {
        "branch".to_string()
    } else {
        raw_cfg.session.row_tag.trim().to_string()
    };

    let trim_opt = |opt: Option<String>| -> Option<String> {
        opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };

    GatoConfigSnapshot {
        default_profile,
        theme_name,
        theme_overrides: raw_cfg.theme.colors,
        tmux_socket_name: trim_opt(raw_cfg.tmux.socket_name),
        mux_backend: trim_opt(raw_cfg.mux.backend),
        mux_vt_engine: trim_opt(raw_cfg.mux.vt_engine),
        mux_detach_key: trim_opt(raw_cfg.mux.detach_key),
        mux_scrollback_lines: raw_cfg.mux.scrollback_lines,
        unread_indicator: raw_cfg.session.unread_indicator,
        favorites_first: raw_cfg.session.favorites_first,
        delete_to_trash: raw_cfg.session.delete_to_trash,
        yolo_mode_default: raw_cfg.session.yolo_mode_default,
        snooze_duration_minutes: raw_cfg.session.snooze_duration_minutes,
        row_tag,
        idle_decay_minutes: raw_cfg.theme.idle_decay_minutes,
        archived_section_collapsed: raw_state.archived_section_collapsed,
        inactive_section_collapsed: raw_state.inactive_section_collapsed,
        recent_ssh_hosts: raw_state.recent_ssh_hosts,
    }
}

// ============================================================================
// Theme Parsing & 16-Color ANSI Derivation
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct RawThemeToml {
    #[serde(default)]
    appearance: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    border: Option<String>,
    #[serde(default)]
    terminal_border: Option<String>,
    #[serde(default)]
    selection: Option<String>,
    #[serde(default)]
    session_selection: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    dimmed: Option<String>,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    running: Option<String>,
    #[serde(default)]
    waiting: Option<String>,
    #[serde(default)]
    fresh_idle: Option<String>,
    #[serde(default)]
    idle: Option<String>,
    #[serde(default)]
    unread: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    terminal_active: Option<String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    accent: Option<String>,
    #[serde(default)]
    diff_add: Option<String>,
    #[serde(default)]
    diff_delete: Option<String>,
    #[serde(default)]
    diff_modified: Option<String>,
    #[serde(default)]
    diff_header: Option<String>,
    #[serde(default)]
    help_key: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    sandbox: Option<String>,
}

fn kanagawa_wave_fallback() -> ThemePalette {
    ThemePalette {
        name: "kanagawa-wave".into(),
        appearance: "dark".into(),
        background: "#1f1f28".into(),
        border: "#54546d".into(),
        terminal_border: "#7fb4ca".into(),
        selection: "#223249".into(),
        session_selection: "#2d4f67".into(),
        title: "#7e9cd8".into(),
        text: "#dcd7ba".into(),
        dimmed: "#727169".into(),
        hint: "#938aa9".into(),
        running: "#98bb6c".into(),
        waiting: "#e6c384".into(),
        fresh_idle: "#dca561".into(),
        idle: "#727169".into(),
        unread: "#7e9cd8".into(),
        error: "#e46876".into(),
        terminal_active: "#7fb4ca".into(),
        group: "#7fb4ca".into(),
        search: "#e6c384".into(),
        accent: "#957fb8".into(),
        diff_add: "#98bb6c".into(),
        diff_delete: "#e46876".into(),
        diff_modified: "#e6c384".into(),
        diff_header: "#7e9cd8".into(),
        help_key: "#e6c384".into(),
        branch: "#7aa89f".into(),
        sandbox: "#d27e99".into(),
        ansi: [
            "#16161d".into(),
            "#c34043".into(),
            "#76946a".into(),
            "#c0a36e".into(),
            "#7e9cd8".into(),
            "#957fb8".into(),
            "#6a9589".into(),
            "#c8c093".into(),
            "#727169".into(),
            "#e82424".into(),
            "#98bb6c".into(),
            "#e6c384".into(),
            "#7fb4ca".into(),
            "#938aa9".into(),
            "#7aa89f".into(),
            "#dcd7ba".into(),
        ],
        cursor: "#dcd7ba".into(),
        cursor_text: "#1f1f28".into(),
    }
}

fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let trimmed = hex.trim().strip_prefix('#')?;
    if trimmed.len() != 6 || !trimmed.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
    let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
    let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
    Some((r, g, b))
}

fn blend_hex(a: &str, b: &str, t: f32) -> String {
    match (parse_hex_rgb(a), parse_hex_rgb(b)) {
        (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
            let lerp = |x: u8, y: u8| -> u8 {
                ((x as f32) * (1.0 - t) + (y as f32) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            format!(
                "#{:02x}{:02x}{:02x}",
                lerp(r1, r2),
                lerp(g1, g2),
                lerp(b1, b2)
            )
        }
        _ => a.to_string(),
    }
}

fn build_ansi_palette(p: &ThemePalette) -> [String; 16] {
    if p.name == "kanagawa-wave" {
        return kanagawa_wave_fallback().ansi;
    }
    let is_light = p.appearance == "light";
    let black = if is_light {
        p.text.clone()
    } else {
        blend_hex(&p.background, "#000000", 0.25)
    };
    let white = if is_light {
        p.background.clone()
    } else {
        blend_hex(&p.text, &p.background, 0.12)
    };
    let bright_target = if is_light { "#000000" } else { "#ffffff" };
    [
        black,
        p.error.clone(),
        p.running.clone(),
        p.waiting.clone(),
        p.title.clone(),
        p.accent.clone(),
        p.branch.clone(),
        white,
        p.dimmed.clone(),
        blend_hex(&p.error, bright_target, 0.18),
        blend_hex(&p.running, bright_target, 0.18),
        blend_hex(&p.waiting, bright_target, 0.18),
        blend_hex(&p.terminal_active, bright_target, 0.12),
        blend_hex(&p.sandbox, bright_target, 0.15),
        blend_hex(&p.group, bright_target, 0.15),
        p.text.clone(),
    ]
}

fn is_valid_hex(s: &str) -> bool {
    parse_hex_rgb(s).is_some()
}

/// Parse a Gato theme `.toml` document into a complete `ThemePalette`.
pub fn parse_theme_toml(name: &str, content: &str) -> Result<ThemePalette> {
    let raw: RawThemeToml = toml::from_str(content)?;
    let base = kanagawa_wave_fallback();
    let pick = |opt: Option<String>, fallback: &str| -> String {
        opt.filter(|v| is_valid_hex(v))
            .unwrap_or_else(|| fallback.to_string())
    };
    let appearance = match raw.appearance.as_deref() {
        Some("light") => "light".to_string(),
        _ => "dark".to_string(),
    };
    let mut palette = ThemePalette {
        name: name.to_string(),
        appearance,
        background: pick(raw.background, &base.background),
        border: pick(raw.border, &base.border),
        terminal_border: pick(raw.terminal_border, &base.terminal_border),
        selection: pick(raw.selection, &base.selection),
        session_selection: pick(raw.session_selection, &base.session_selection),
        title: pick(raw.title, &base.title),
        text: pick(raw.text, &base.text),
        dimmed: pick(raw.dimmed, &base.dimmed),
        hint: pick(raw.hint, &base.hint),
        running: pick(raw.running, &base.running),
        waiting: pick(raw.waiting, &base.waiting),
        fresh_idle: pick(raw.fresh_idle, &base.fresh_idle),
        idle: pick(raw.idle, &base.idle),
        unread: pick(raw.unread, &base.unread),
        error: pick(raw.error, &base.error),
        terminal_active: pick(raw.terminal_active, &base.terminal_active),
        group: pick(raw.group, &base.group),
        search: pick(raw.search, &base.search),
        accent: pick(raw.accent, &base.accent),
        diff_add: pick(raw.diff_add, &base.diff_add),
        diff_delete: pick(raw.diff_delete, &base.diff_delete),
        diff_modified: pick(raw.diff_modified, &base.diff_modified),
        diff_header: pick(raw.diff_header, &base.diff_header),
        help_key: pick(raw.help_key, &base.help_key),
        branch: pick(raw.branch, &base.branch),
        sandbox: pick(raw.sandbox, &base.sandbox),
        ansi: base.ansi,
        cursor: String::new(),
        cursor_text: String::new(),
    };
    palette.ansi = build_ansi_palette(&palette);
    palette.cursor = palette.text.clone();
    palette.cursor_text = palette.background.clone();
    Ok(palette)
}

pub fn apply_theme_overrides(palette: &mut ThemePalette, overrides: &BTreeMap<String, String>) {
    if overrides.is_empty() {
        return;
    }
    for (k, v) in overrides {
        if !is_valid_hex(v) {
            continue;
        }
        match k.as_str() {
            "background" => palette.background = v.clone(),
            "border" => palette.border = v.clone(),
            "terminal_border" => palette.terminal_border = v.clone(),
            "selection" => palette.selection = v.clone(),
            "session_selection" => palette.session_selection = v.clone(),
            "title" => palette.title = v.clone(),
            "text" => palette.text = v.clone(),
            "dimmed" => palette.dimmed = v.clone(),
            "hint" => palette.hint = v.clone(),
            "running" => palette.running = v.clone(),
            "waiting" => palette.waiting = v.clone(),
            "fresh_idle" => palette.fresh_idle = v.clone(),
            "idle" => palette.idle = v.clone(),
            "unread" => palette.unread = v.clone(),
            "error" => palette.error = v.clone(),
            "terminal_active" => palette.terminal_active = v.clone(),
            "group" => palette.group = v.clone(),
            "search" => palette.search = v.clone(),
            "accent" => palette.accent = v.clone(),
            "diff_add" => palette.diff_add = v.clone(),
            "diff_delete" => palette.diff_delete = v.clone(),
            "diff_modified" => palette.diff_modified = v.clone(),
            "diff_header" => palette.diff_header = v.clone(),
            "help_key" => palette.help_key = v.clone(),
            "branch" => palette.branch = v.clone(),
            "sandbox" => palette.sandbox = v.clone(),
            _ => {}
        }
    }
    palette.ansi = build_ansi_palette(palette);
    palette.cursor = palette.text.clone();
    palette.cursor_text = palette.background.clone();
}

/// Load a theme by name, checking `<app_dir>/themes/<name>.toml` first (user
/// custom override), then the embedded built-in themes, then falling back to
/// `kanagawa-wave`.
pub fn load_theme(
    app_dir: &Path,
    name: &str,
    overrides: Option<&BTreeMap<String, String>>,
) -> ThemePalette {
    let clean = name.trim();
    let target = if clean.is_empty() {
        DEFAULT_THEME_NAME
    } else {
        clean
    };

    // Guard against path traversal in user-supplied theme name.
    let safe_name = !target.contains('/') && !target.contains('\\') && !target.contains("..");

    let mut palette = if safe_name {
        let user_path = app_dir.join("themes").join(format!("{target}.toml"));
        if let Ok(raw) = fs::read_to_string(&user_path) {
            parse_theme_toml(target, &raw).unwrap_or_else(|_| kanagawa_wave_fallback())
        } else if let Some((_, embedded)) = BUILTIN_THEMES.iter().find(|(n, _)| *n == target) {
            parse_theme_toml(target, embedded).unwrap_or_else(|_| kanagawa_wave_fallback())
        } else {
            kanagawa_wave_fallback()
        }
    } else {
        kanagawa_wave_fallback()
    };

    if let Some(ov) = overrides {
        apply_theme_overrides(&mut palette, ov);
    }
    palette
}

/// Resolve the active theme directly from an already-loaded [`GatoConfigSnapshot`]
/// without re-reading `config.toml` / `state.toml` from disk.
pub fn load_active_theme_from_snapshot(app_dir: &Path, snap: &GatoConfigSnapshot) -> ThemePalette {
    load_theme(app_dir, &snap.theme_name, Some(&snap.theme_overrides))
}

/// Load the currently configured active theme from `<app_dir>/config.toml`.
pub fn load_active_theme(app_dir: &Path) -> ThemePalette {
    let snap = load_config_snapshot(app_dir);
    load_active_theme_from_snapshot(app_dir, &snap)
}

fn builtin_theme_summaries() -> &'static [ThemeSummary] {
    static CACHE: OnceLock<Vec<ThemeSummary>> = OnceLock::new();
    CACHE.get_or_init(|| {
        BUILTIN_THEMES
            .iter()
            .map(|(name, content)| {
                let p =
                    parse_theme_toml(name, content).unwrap_or_else(|_| kanagawa_wave_fallback());
                ThemeSummary {
                    name: (*name).to_string(),
                    appearance: p.appearance,
                    background: p.background,
                    accent: p.accent,
                    text: p.text,
                    builtin: true,
                }
            })
            .collect()
    })
}

/// Enumerate all built-in + user custom themes available for switching.
pub fn list_available_themes(app_dir: &Path) -> Vec<ThemeSummary> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    // User custom themes in `<app_dir>/themes/*.toml` first.
    if let Ok(entries) = fs::read_dir(app_dir.join("themes")) {
        let mut custom_names = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("toml") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    custom_names.push(stem.to_string());
                }
            }
        }
        custom_names.sort();
        for name in custom_names {
            if seen.insert(name.clone()) {
                let p = load_theme(app_dir, &name, None);
                out.push(ThemeSummary {
                    name,
                    appearance: p.appearance,
                    background: p.background,
                    accent: p.accent,
                    text: p.text,
                    builtin: false,
                });
            }
        }
    }

    for summary in builtin_theme_summaries() {
        if seen.insert(summary.name.clone()) {
            out.push(summary.clone());
        }
    }

    out
}

// ============================================================================
// `~/.ssh/config` Parser & Recent Host Discovery (mirrors src/session/ssh_config.rs)
// ============================================================================

const MAX_SSH_INCLUDE_DEPTH: usize = 4;

fn format_ssh_picker_label(entry: &SshHostEntry) -> String {
    let mut detail = String::new();
    if let Some(ref user) = entry.user {
        detail.push_str(user);
        detail.push('@');
    }
    if let Some(ref hostname) = entry.hostname {
        if hostname != &entry.alias || !detail.is_empty() {
            detail.push_str(hostname);
        }
    } else if !detail.is_empty() {
        detail.push_str(&entry.alias);
    }
    if let Some(port) = entry.port {
        if port != 22 {
            detail.push_str(&format!(":{port}"));
        }
    }
    if detail.is_empty() {
        entry.alias.clone()
    } else {
        format!("{} ({})", entry.alias, detail)
    }
}

fn strip_ssh_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return line[..idx].trim(),
            _ => {}
        }
    }
    line.trim()
}

fn split_ssh_directive(line: &str) -> Option<(String, &str)> {
    let trimmed = strip_ssh_comment(line);
    if trimmed.is_empty() {
        return None;
    }
    let sep_pos = trimmed.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = trimmed[..sep_pos].trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let rest = trimmed[sep_pos..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    if rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

fn is_concrete_host_pattern(pattern: &str) -> bool {
    let p = pattern.trim_matches('"');
    !p.is_empty()
        && !p.starts_with('!')
        && !p.starts_with('-')
        && !p.contains('*')
        && !p.contains('?')
}

pub fn parse_ssh_config_str(content: &str) -> Vec<SshHostEntry> {
    let mut entries: Vec<SshHostEntry> = Vec::new();
    let mut active_indices: Vec<usize> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for raw_line in content.lines() {
        let Some((key, value)) = split_ssh_directive(raw_line) else {
            continue;
        };
        match key.as_str() {
            "host" => {
                active_indices.clear();
                for token in value.split_whitespace() {
                    let alias = token.trim_matches('"');
                    if !is_concrete_host_pattern(alias) {
                        continue;
                    }
                    let lower = alias.to_ascii_lowercase();
                    if seen.insert(lower) {
                        let idx = entries.len();
                        entries.push(SshHostEntry {
                            alias: alias.to_string(),
                            hostname: None,
                            user: None,
                            port: None,
                            recent: false,
                            label: alias.to_string(),
                        });
                        active_indices.push(idx);
                    } else if let Some(idx) = entries
                        .iter()
                        .position(|e| e.alias.eq_ignore_ascii_case(alias))
                    {
                        active_indices.push(idx);
                    }
                }
            }
            "match" => active_indices.clear(),
            "hostname" => {
                let val = value.trim_matches('"').to_string();
                if !val.is_empty() {
                    for &idx in &active_indices {
                        if entries[idx].hostname.is_none() {
                            entries[idx].hostname = Some(val.clone());
                        }
                    }
                }
            }
            "user" => {
                let val = value.trim_matches('"').to_string();
                if !val.is_empty() {
                    for &idx in &active_indices {
                        if entries[idx].user.is_none() {
                            entries[idx].user = Some(val.clone());
                        }
                    }
                }
            }
            "port" => {
                if let Ok(port) = value.trim_matches('"').parse::<u16>() {
                    if port > 0 {
                        for &idx in &active_indices {
                            if entries[idx].port.is_none() {
                                entries[idx].port = Some(port);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    for entry in &mut entries {
        entry.label = format_ssh_picker_label(entry);
    }
    entries
}

fn resolve_include_patterns(raw_value: &str, base_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for token in raw_value.split_whitespace() {
        let token = token.trim_matches('"');
        let expanded = if let Some(rest) = token.strip_prefix("~/") {
            match dirs::home_dir() {
                Some(home) => home.join(rest),
                None => continue,
            }
        } else {
            let p = PathBuf::from(token);
            if p.is_absolute() {
                p
            } else {
                base_dir.join(p)
            }
        };
        let pattern_str = expanded.to_string_lossy();
        match glob::glob(&pattern_str) {
            Ok(paths) => {
                let mut matched: Vec<PathBuf> = paths.flatten().filter(|p| p.is_file()).collect();
                matched.sort();
                out.extend(matched);
            }
            Err(_) => {
                if expanded.is_file() {
                    out.push(expanded);
                }
            }
        }
    }
    out
}

pub fn parse_ssh_config_file(path: &Path) -> Vec<SshHostEntry> {
    let mut visited = HashSet::new();
    let mut entries = Vec::new();
    let mut seen_aliases = HashSet::new();
    parse_ssh_config_recursive(path, 0, &mut visited, &mut entries, &mut seen_aliases);
    for entry in &mut entries {
        entry.label = format_ssh_picker_label(entry);
    }
    entries
}

fn parse_ssh_config_recursive(
    path: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<SshHostEntry>,
    seen_aliases: &mut HashSet<String>,
) {
    if depth > MAX_SSH_INCLUDE_DEPTH {
        return;
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };

    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut chunk = String::new();

    let flush_chunk =
        |chunk: &mut String, out: &mut Vec<SshHostEntry>, seen_aliases: &mut HashSet<String>| {
            if chunk.is_empty() {
                return;
            }
            for entry in parse_ssh_config_str(chunk) {
                let key = entry.alias.to_ascii_lowercase();
                if seen_aliases.insert(key) {
                    out.push(entry);
                } else if let Some(existing) = out
                    .iter_mut()
                    .find(|e| e.alias.eq_ignore_ascii_case(&entry.alias))
                {
                    if existing.hostname.is_none() {
                        existing.hostname = entry.hostname;
                    }
                    if existing.user.is_none() {
                        existing.user = entry.user;
                    }
                    if existing.port.is_none() {
                        existing.port = entry.port;
                    }
                }
            }
            chunk.clear();
        };

    for raw_line in content.lines() {
        if let Some((key, value)) = split_ssh_directive(raw_line) {
            if key == "include" {
                flush_chunk(&mut chunk, out, seen_aliases);
                for included in resolve_include_patterns(value, base_dir) {
                    parse_ssh_config_recursive(&included, depth + 1, visited, out, seen_aliases);
                }
                continue;
            }
        }
        chunk.push_str(raw_line);
        chunk.push('\n');
    }
    flush_chunk(&mut chunk, out, seen_aliases);
}

pub fn merge_ssh_hosts(
    recent_hosts: &[String],
    config_entries: Vec<SshHostEntry>,
) -> Vec<SshHostEntry> {
    let mut merged = Vec::with_capacity(recent_hosts.len() + config_entries.len());
    let mut seen = HashSet::new();

    for raw in recent_hosts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if !seen.insert(lower) {
            continue;
        }
        if let Some(cfg) = config_entries
            .iter()
            .find(|e| e.alias.eq_ignore_ascii_case(trimmed))
        {
            let mut enriched = cfg.clone();
            enriched.recent = true;
            enriched.label = format_ssh_picker_label(&enriched);
            merged.push(enriched);
        } else {
            let mut entry = SshHostEntry {
                alias: trimmed.to_string(),
                hostname: None,
                user: None,
                port: None,
                recent: true,
                label: trimmed.to_string(),
            };
            entry.label = format_ssh_picker_label(&entry);
            merged.push(entry);
        }
    }

    for mut entry in config_entries {
        let lower = entry.alias.to_ascii_lowercase();
        if seen.insert(lower) {
            entry.label = format_ssh_picker_label(&entry);
            merged.push(entry);
        }
    }

    merged
}

pub fn discover_ssh_hosts(app_dir: &Path) -> Vec<SshHostEntry> {
    let snap = load_config_snapshot(app_dir);
    let config_entries = dirs::home_dir()
        .map(|home| parse_ssh_config_file(&home.join(".ssh").join("config")))
        .unwrap_or_default();
    merge_ssh_hosts(&snap.recent_ssh_hosts, config_entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_all_embedded_builtin_themes() {
        assert_eq!(BUILTIN_THEMES.len(), 9);
        for (name, toml_src) in BUILTIN_THEMES {
            let parsed = parse_theme_toml(name, toml_src)
                .unwrap_or_else(|e| panic!("failed to parse builtin theme {name}: {e}"));
            assert_eq!(parsed.name, *name);
            assert!(parsed.background.starts_with('#'));
            assert!(parsed.accent.starts_with('#'));
            assert_eq!(parsed.ansi.len(), 16);
        }
        let kw = parse_theme_toml("kanagawa-wave", BUILTIN_THEMES[0].1).unwrap();
        assert_eq!(kw.background, "#1f1f28");
        assert_eq!(kw.accent, "#957fb8");
        assert_eq!(kw.running, "#98bb6c");
        assert_eq!(kw.waiting, "#e6c384");
    }

    #[test]
    fn loads_config_snapshot_and_custom_theme_overrides() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("profiles").join("work")).unwrap();
        fs::write(
            dir.path().join("config.toml"),
            r##"
default_profile = "work"

[theme]
name = "dracula"

[theme.colors]
accent = "#ff00aa"

[tmux]
socket_name = "custom-sock"

[session]
unread_indicator = false
snooze_duration_minutes = 45
"##,
        )
        .unwrap();
        fs::write(
            dir.path().join("state.toml"),
            r#"
archived_section_collapsed = true
recent_ssh_hosts = ["gpu-box", "ubuntu@10.0.0.5"]
"#,
        )
        .unwrap();

        let snap = load_config_snapshot(dir.path());
        assert_eq!(snap.default_profile, "work");
        assert_eq!(snap.theme_name, "dracula");
        assert_eq!(snap.tmux_socket_name.as_deref(), Some("custom-sock"));
        assert!(!snap.unread_indicator);
        assert_eq!(snap.snooze_duration_minutes, 45);
        assert!(snap.archived_section_collapsed);
        assert_eq!(snap.recent_ssh_hosts, vec!["gpu-box", "ubuntu@10.0.0.5"]);

        let theme = load_active_theme(dir.path());
        assert_eq!(theme.name, "dracula");
        assert_eq!(theme.background, "#282a36");
        assert_eq!(theme.accent, "#ff00aa");
    }

    #[test]
    fn parse_hex_rgb_rejects_six_byte_non_ascii_without_panicking() {
        // "#aééb" has 6 UTF-8 bytes after '#' where byte 2 splits 'é'.
        assert_eq!(parse_hex_rgb("#aééb"), None);
        assert_eq!(parse_hex_rgb("#ééé"), None);
        assert_eq!(parse_hex_rgb("#1f1f28"), Some((0x1f, 0x1f, 0x28)));

        let mut palette = kanagawa_wave_fallback();
        let mut overrides = BTreeMap::new();
        overrides.insert("accent".to_string(), "#aééb".to_string());
        apply_theme_overrides(&mut palette, &overrides);
        assert_eq!(palette.accent, "#957fb8");
    }

    #[test]
    fn parses_mux_config_section_compatibly_with_ghostty_mux() {
        let dir = TempDir::new().unwrap();

        // Absent `[mux]` leaves all mux fields None.
        let empty = load_config_snapshot(dir.path());
        assert!(empty.mux_backend.is_none());
        assert!(empty.mux_vt_engine.is_none());
        assert!(empty.mux_detach_key.is_none());
        assert!(empty.mux_scrollback_lines.is_none());

        fs::write(
            dir.path().join("config.toml"),
            r#"
[mux]
backend = "native"
vt_engine = "ghostty"
detach_key = "ctrl-a"
scrollback_lines = 4000
"#,
        )
        .unwrap();

        let snap = load_config_snapshot(dir.path());
        assert_eq!(snap.mux_backend.as_deref(), Some("native"));
        assert_eq!(snap.mux_vt_engine.as_deref(), Some("ghostty"));
        assert_eq!(snap.mux_detach_key.as_deref(), Some("ctrl-a"));
        assert_eq!(snap.mux_scrollback_lines, Some(4000));
    }

    #[test]
    fn parses_ssh_config_with_recursive_includes_and_guards_cycles() {
        let dir = TempDir::new().unwrap();
        let conf_d = dir.path().join("config.d");
        fs::create_dir_all(&conf_d).unwrap();
        fs::write(
            conf_d.join("01-gpu.conf"),
            format!(
                "Include {}\nHost gpu-node !bad-host *.wild\n  HostName 10.1.2.3\n  User ubuntu\n  Port 2222\n",
                dir.path().join("config").display()
            ),
        )
        .unwrap();
        fs::write(
            dir.path().join("config"),
            "Host *\n  ServerAliveInterval 60\nInclude config.d/*.conf\nHost = nas-box\n  HostName=nas.local # inline comment\n",
        )
        .unwrap();

        let entries = parse_ssh_config_file(&dir.path().join("config"));
        let aliases: Vec<&str> = entries.iter().map(|e| e.alias.as_str()).collect();
        assert_eq!(aliases, vec!["gpu-node", "nas-box"]);
        assert_eq!(entries[0].user.as_deref(), Some("ubuntu"));
        assert_eq!(entries[0].port, Some(2222));
        assert_eq!(entries[0].label, "gpu-node (ubuntu@10.1.2.3:2222)");

        let merged = merge_ssh_hosts(&["gpu-node".to_string(), "alice@edge".to_string()], entries);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].recent);
        assert_eq!(merged[0].alias, "gpu-node");
        assert_eq!(merged[0].hostname.as_deref(), Some("10.1.2.3"));
        assert!(merged[1].recent);
        assert_eq!(merged[1].alias, "alice@edge");
        assert!(!merged[2].recent);
        assert_eq!(merged[2].alias, "nas-box");
    }
}
