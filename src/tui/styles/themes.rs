//! Built-in themes and the `Theme` palette struct.

use std::time::Duration;

use ratatui::style::Color;
use serde::{Deserialize, Serialize};

use super::palette::color_to_palette;

/// Whether a theme renders against a dark or light surface. Drives
/// web-side surface ramp derivation (dark themes lighten from
/// background, light themes darken from background) and selects the
/// fallback syntax highlighter theme when none is specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeAppearance {
    Dark,
    Light,
}

/// Per-theme syntax-highlighter metadata. Lives in `[syntax]` in the
/// TOML so renderer-specific knobs don't pollute the flat semantic
/// color fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeSyntax {
    /// Name of the Shiki theme module to load on the web (`github-dark`,
    /// `dracula`, `catppuccin-latte`, etc.). `None` falls back by
    /// appearance: dark themes get `github-dark`, light themes get
    /// `github-light`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shiki_theme: Option<String>,
}

impl ThemeSyntax {
    fn is_default(&self) -> bool {
        self.shiki_theme.is_none()
    }
}

/// Convert the user-configured decay duration (minutes) into a `Duration`.
/// `0` returns `Duration::ZERO`, which the freshness logic treats as
/// "fully decayed immediately" — a documented opt-out: every Idle row
/// renders with the static idle look the moment its Stop hook fires.
pub fn idle_decay_window(minutes: u64) -> Duration {
    Duration::from_secs(minutes.saturating_mul(60))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    // Background and borders
    #[serde(with = "hex_color")]
    pub background: Color,
    #[serde(with = "hex_color")]
    pub border: Color,
    #[serde(with = "hex_color")]
    pub terminal_border: Color,
    #[serde(with = "hex_color")]
    pub selection: Color,
    #[serde(with = "hex_color")]
    pub session_selection: Color,

    // Text colors
    #[serde(with = "hex_color")]
    pub title: Color,
    #[serde(with = "hex_color")]
    pub text: Color,
    #[serde(with = "hex_color")]
    pub dimmed: Color,
    #[serde(with = "hex_color")]
    pub hint: Color,

    // Status colors
    #[serde(with = "hex_color")]
    pub running: Color,
    #[serde(with = "hex_color")]
    pub waiting: Color,
    /// Color for a session within the idle decay window (just transitioned
    /// to Idle, hasn't aged out yet). Held constant for the full window so
    /// the breathe rattle's pulse stays visually consistent, then snaps to
    /// `idle` once the window expires. Should sit between `waiting`
    /// (brightest, "needs you NOW") and `idle` (dimmest, "no rush") on the
    /// theme's perceived-attention scale.
    #[serde(with = "hex_color")]
    pub fresh_idle: Color,
    #[serde(with = "hex_color")]
    pub idle: Color,
    /// Color for a session carrying an unread marker (a finished turn the
    /// user hasn't viewed, or a manual "flag for later"). Applied to resting
    /// rows (Idle/Unknown) in place of the decaying idle color so unread work
    /// stands out without being as loud as Waiting/Error. Gated behind the
    /// `session.unread_indicator` config toggle (on by default). A theme TOML
    /// that omits this key inherits that theme's own `accent` (filled at load
    /// time by `fill_unread_from_accent`), not Empire's default.
    #[serde(with = "hex_color")]
    pub unread: Color,
    #[serde(with = "hex_color")]
    pub error: Color,
    #[serde(with = "hex_color")]
    pub terminal_active: Color,

    // UI elements
    #[serde(with = "hex_color")]
    pub group: Color,
    #[serde(with = "hex_color")]
    pub search: Color,
    #[serde(with = "hex_color")]
    pub accent: Color,

    #[serde(with = "hex_color")]
    pub diff_add: Color,
    #[serde(with = "hex_color")]
    pub diff_delete: Color,
    #[serde(with = "hex_color")]
    pub diff_modified: Color,
    #[serde(with = "hex_color")]
    pub diff_header: Color,

    #[serde(with = "hex_color")]
    pub help_key: Color,

    #[serde(with = "hex_color")]
    pub branch: Color,
    #[serde(with = "hex_color")]
    pub sandbox: Color,

    /// Whether the theme is dark or light. Optional; when absent the
    /// resolver classifies the theme from `background` luminance. Use
    /// per-field `#[serde(default)]` so a partial custom TOML that
    /// omits this field deserializes to `None` rather than inheriting
    /// Empire's `Dark`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<ThemeAppearance>,

    /// Renderer-specific syntax-highlighter overrides. Lives in nested
    /// `[syntax]`; empty by default so custom TOMLs without it round-trip
    /// without a stray empty section.
    #[serde(default, skip_serializing_if = "ThemeSyntax::is_default")]
    pub syntax: ThemeSyntax,
}

#[derive(Debug, Deserialize)]
struct RawThemeDefaults {
    #[serde(with = "hex_color")]
    background: Color,
    #[serde(with = "hex_color")]
    border: Color,
    #[serde(with = "hex_color")]
    terminal_border: Color,
    #[serde(with = "hex_color")]
    selection: Color,
    #[serde(with = "hex_color")]
    session_selection: Color,
    #[serde(with = "hex_color")]
    title: Color,
    #[serde(with = "hex_color")]
    text: Color,
    #[serde(with = "hex_color")]
    dimmed: Color,
    #[serde(with = "hex_color")]
    hint: Color,
    #[serde(with = "hex_color")]
    running: Color,
    #[serde(with = "hex_color")]
    waiting: Color,
    #[serde(with = "hex_color")]
    fresh_idle: Color,
    #[serde(with = "hex_color")]
    idle: Color,
    #[serde(with = "hex_color")]
    unread: Color,
    #[serde(with = "hex_color")]
    error: Color,
    #[serde(with = "hex_color")]
    terminal_active: Color,
    #[serde(with = "hex_color")]
    group: Color,
    #[serde(with = "hex_color")]
    search: Color,
    #[serde(with = "hex_color")]
    accent: Color,
    #[serde(with = "hex_color")]
    diff_add: Color,
    #[serde(with = "hex_color")]
    diff_delete: Color,
    #[serde(with = "hex_color")]
    diff_modified: Color,
    #[serde(with = "hex_color")]
    diff_header: Color,
    #[serde(with = "hex_color")]
    help_key: Color,
    #[serde(with = "hex_color")]
    branch: Color,
    #[serde(with = "hex_color")]
    sandbox: Color,
}

impl From<RawThemeDefaults> for Theme {
    fn from(raw: RawThemeDefaults) -> Self {
        Self {
            background: raw.background,
            border: raw.border,
            terminal_border: raw.terminal_border,
            selection: raw.selection,
            session_selection: raw.session_selection,
            title: raw.title,
            text: raw.text,
            dimmed: raw.dimmed,
            hint: raw.hint,
            running: raw.running,
            waiting: raw.waiting,
            fresh_idle: raw.fresh_idle,
            idle: raw.idle,
            unread: raw.unread,
            error: raw.error,
            terminal_active: raw.terminal_active,
            group: raw.group,
            search: raw.search,
            accent: raw.accent,
            diff_add: raw.diff_add,
            diff_delete: raw.diff_delete,
            diff_modified: raw.diff_modified,
            diff_header: raw.diff_header,
            help_key: raw.help_key,
            branch: raw.branch,
            sandbox: raw.sandbox,
            appearance: None,
            syntax: ThemeSyntax { shiki_theme: None },
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        // Serde calls Theme::default() while deserializing partial custom
        // TOMLs, so this must not call load_theme() or parse Theme itself.
        // Parse the Empire builtin through a raw no-default shape instead:
        // empire.toml stays the single source for fallback colors, while
        // optional renderer metadata still defaults to None / empty here.
        //
        // Cached: serde seeds every partial custom TOML (and dozens of
        // `..Theme::default()` call sites) from this, so parse once. The
        // initializer never calls `Theme::default()` itself, so no reentrancy.
        static DEFAULT: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
        DEFAULT
            .get_or_init(|| {
                let raw: RawThemeDefaults =
                    toml::from_str(include_str!("../../../themes/builtin/empire.toml"))
                        .expect("embedded empire theme defaults must parse");
                raw.into()
            })
            .clone()
    }
}

impl Theme {
    /// Color for an Idle session, given the elapsed time since it
    /// transitioned to Idle and the user-configured decay window.
    ///
    /// Two-state binary: `fresh_idle` while age is inside the window,
    /// `idle` once past it (or when age/window aren't usable: `None` age,
    /// zero window). The pulse phase deliberately holds a constant color
    /// — a continuous lerp under the breathe rattle reads as noisy. If we
    /// ever want a gradient back, add an interpolator and call it here.
    pub fn idle_color_at_age(&self, age: Option<Duration>, window: Duration) -> Color {
        let Some(age) = age else {
            return self.idle;
        };
        if window.is_zero() || age >= window {
            return self.idle;
        }
        self.fresh_idle
    }

    /// Color for a session shown as dormant: a structured-view worker that was
    /// auto-stopped for inactivity and is resumable (see
    /// `Instance::is_shown_dormant`). A dim amber, the `fresh_idle` attention
    /// amber pulled halfway toward `dimmed`, so it reads as "parked, not
    /// urgent" and stays distinct from both the bright fresh-idle amber and
    /// the neutral `dimmed` used for a deliberate Stop. Derived from existing
    /// theme colors (not a stored field) so it needs no per-theme definition
    /// and stays out of the `color_fields_mut` drift guard. See #2250.
    pub fn dormant(&self) -> Color {
        blend(self.fresh_idle, self.dimmed, 0.5)
    }

    /// Subtle hairline border for internal separators (shelf divider, output
    /// rule, footer dots) derived by pulling `border` softly toward
    /// `background` so structural chrome never competes with session content.
    pub fn chrome_border(&self) -> Color {
        blend(self.border, self.background, 0.38)
    }

    /// Secondary text tone sitting between `text` and `dimmed` (on Kanagawa
    /// Wave this lands near `oldWhite`, `#c8c093`) for paths, metadata values,
    /// footer descriptions, and calm placeholder copy.
    pub fn secondary_text(&self) -> Color {
        blend(self.text, self.dimmed, 0.28)
    }

    /// Softened accent for unfocused chrome cues (inactive selection gutter,
    /// subtle decorative rules) derived by blending `accent` toward `dimmed`.
    pub fn accent_muted(&self) -> Color {
        blend(self.accent, self.dimmed, 0.35)
    }

    /// Deeper dual-tone ink surface for the sidebar and top command chrome,
    /// subtly separated from the main chat canvas (`background`). Dark themes
    /// step gently toward deep sumi ink (on Kanagawa Wave `#1f1f28` this lands
    /// around `#1b1b23`, between `sumiInk2` and `sumiInk3`); light themes step
    /// softly toward `selection` so dual-tone depth holds on every builtin.
    pub fn sidebar_bg(&self) -> Color {
        let dark = match self.background {
            Color::Rgb(r, g, b) => {
                0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b) < 128.0
            }
            _ => true,
        };
        if dark {
            blend(self.background, Color::Rgb(16, 16, 22), 0.28)
        } else {
            blend(self.background, self.selection, 0.25)
        }
    }

    /// Elevated pill surface derived between `background` and `selection` (on
    /// Kanagawa Wave `#212b3c`, distinct from both `background` and raw
    /// `selection`) for top-bar view/host chips, metadata tags, and live pills.
    pub fn pill_bg(&self) -> Color {
        blend(self.background, self.selection, 0.62)
    }

    /// Tactile keycap fill derived by lifting `background` subtly toward
    /// `border` (on Kanagawa Wave `#2c2c39`, right beside `sumiInk4 #2a2a37`)
    /// so shortcut keycaps read crisply without clashing with `selection`.
    pub fn keycap_bg(&self) -> Color {
        blend(self.background, self.border, 0.24)
    }
}

/// Linear RGB blend of `a` and `b` at `t` (0.0 = all `a`, 1.0 = all `b`).
/// Falls back to `a` if either color is a non-RGB terminal color; theme
/// colors are always loaded as RGB via `hex_color`, so that path is defensive
/// only. Mirrors the private `mix` in `resolved.rs`; kept local to avoid a
/// backwards dependency from this foundational module onto `resolved`.
fn blend(a: Color, b: Color, t: f32) -> Color {
    let rgb = |c: Color| match c {
        Color::Rgb(r, g, bl) => Some((r, g, bl)),
        _ => None,
    };
    let (Some((ar, ag, ab)), Some((br, bg, bb))) = (rgb(a), rgb(b)) else {
        return a;
    };
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| ((x as f32) * (1.0 - t) + (y as f32) * t).round() as u8;
    Color::Rgb(lerp(ar, br), lerp(ag, bg), lerp(ab, bb))
}

impl Theme {
    /// Mutable references to every `Color` field, in declaration order. The
    /// single authoritative list shared by `downsample_to_palette` and the
    /// structural guard test. New `Color` fields added to `Theme` must be
    /// added here too; non-color metadata (appearance, syntax, etc.) must not.
    pub fn color_fields_mut(&mut self) -> [&mut Color; 26] {
        [
            &mut self.background,
            &mut self.border,
            &mut self.terminal_border,
            &mut self.selection,
            &mut self.session_selection,
            &mut self.title,
            &mut self.text,
            &mut self.dimmed,
            &mut self.hint,
            &mut self.running,
            &mut self.waiting,
            &mut self.fresh_idle,
            &mut self.idle,
            &mut self.unread,
            &mut self.error,
            &mut self.terminal_active,
            &mut self.group,
            &mut self.search,
            &mut self.accent,
            &mut self.diff_add,
            &mut self.diff_delete,
            &mut self.diff_modified,
            &mut self.diff_header,
            &mut self.help_key,
            &mut self.branch,
            &mut self.sandbox,
        ]
    }

    /// Read-only counterpart to `color_fields_mut`.
    pub fn color_fields(&self) -> [Color; 26] {
        [
            self.background,
            self.border,
            self.terminal_border,
            self.selection,
            self.session_selection,
            self.title,
            self.text,
            self.dimmed,
            self.hint,
            self.running,
            self.waiting,
            self.fresh_idle,
            self.idle,
            self.unread,
            self.error,
            self.terminal_active,
            self.group,
            self.search,
            self.accent,
            self.diff_add,
            self.diff_delete,
            self.diff_modified,
            self.diff_header,
            self.help_key,
            self.branch,
            self.sandbox,
        ]
    }

    /// Convert every `Color::Rgb` field to the nearest xterm-256 palette index
    /// (`Color::Indexed`). In-place. Idempotent: already-Indexed / named /
    /// Reset colors are untouched. Use when the downstream transport mangles
    /// 24-bit RGB escapes but handles 256-palette fine (e.g. Termius mosh).
    pub fn downsample_to_palette(&mut self) {
        for field in self.color_fields_mut() {
            *field = color_to_palette(*field);
        }
    }

    /// Apply per-token hex color overrides (e.g. from `init.lua`'s
    /// `theme = { name = "kanagawa-wave", colors = { accent = "#E6C384" } }`
    /// or `[theme.colors]` in `config.toml`). Invalid hex strings or unknown
    /// token names log a warning and are skipped without panicking.
    pub fn apply_color_overrides(
        &mut self,
        overrides: &std::collections::BTreeMap<String, String>,
    ) {
        if overrides.is_empty() {
            return;
        }
        let mut unread_overridden = false;
        let mut accent_overridden = false;
        let original_unread = self.unread;
        let original_accent = self.accent;

        for (key, hex) in overrides {
            let color = match hex_color::parse_hex_color(hex) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        target: "tui.styles",
                        token = %key,
                        value = %hex,
                        "Ignoring invalid theme color override: {e}"
                    );
                    continue;
                }
            };
            match key.as_str() {
                "background" => self.background = color,
                "border" => self.border = color,
                "terminal_border" => self.terminal_border = color,
                "selection" => self.selection = color,
                "session_selection" => self.session_selection = color,
                "title" => self.title = color,
                "text" => self.text = color,
                "dimmed" => self.dimmed = color,
                "hint" => self.hint = color,
                "running" => self.running = color,
                "waiting" => self.waiting = color,
                "fresh_idle" => self.fresh_idle = color,
                "idle" => self.idle = color,
                "unread" => {
                    self.unread = color;
                    unread_overridden = true;
                }
                "error" => self.error = color,
                "terminal_active" => self.terminal_active = color,
                "group" => self.group = color,
                "search" => self.search = color,
                "accent" => {
                    self.accent = color;
                    accent_overridden = true;
                }
                "diff_add" => self.diff_add = color,
                "diff_delete" => self.diff_delete = color,
                "diff_modified" => self.diff_modified = color,
                "diff_header" => self.diff_header = color,
                "help_key" => self.help_key = color,
                "branch" => self.branch = color,
                "sandbox" => self.sandbox = color,
                other => {
                    tracing::warn!(
                        target: "tui.styles",
                        token = %other,
                        "Ignoring unknown theme color override token"
                    );
                }
            }
        }

        // Preserve the invariant that themes whose `unread` tracked `accent`
        // stay harmonious when only `accent` is customized.
        if accent_overridden && !unread_overridden && original_unread == original_accent {
            self.unread = self.accent;
        }
    }
}

/// Serde helper for Color as hex string (#rrggbb)
pub(super) mod hex_color {
    use ratatui::style::Color;
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(color: &Color, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match *color {
            Color::Rgb(r, g, b) => {
                serializer.serialize_str(&format!("#{:02x}{:02x}{:02x}", r, g, b))
            }
            _ => serializer.serialize_str("#000000"),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Color, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s: String = String::deserialize(deserializer)?;
        parse_hex_color(&s).map_err(serde::de::Error::custom)
    }

    pub fn parse_hex_color(s: &str) -> Result<Color, String> {
        let hex = s.strip_prefix('#').unwrap_or(s);
        if !hex.is_ascii() || hex.len() != 6 {
            return Err(format!(
                "invalid hex color '{}': expected 6 hex digits (e.g. #ff0000)",
                s
            ));
        }
        let r =
            u8::from_str_radix(&hex[0..2], 16).map_err(|_| format!("invalid hex color '{}'", s))?;
        let g =
            u8::from_str_radix(&hex[2..4], 16).map_err(|_| format!("invalid hex color '{}'", s))?;
        let b =
            u8::from_str_radix(&hex[4..6], 16).map_err(|_| format!("invalid hex color '{}'", s))?;
        Ok(Color::Rgb(r, g, b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::styles::{builtin_theme_names, load_theme};

    #[test]
    fn downsample_to_palette_converts_all_fields() {
        // Structural guard: every Color field listed in `color_fields_mut`
        // must survive downsampling without an Rgb left behind.
        //
        // Tradeoff vs the pre-PR version: that one cross-checked against
        // the serialized field count, so a Color field added to Theme but
        // missing from `downsample_to_palette` failed loud. Here the test
        // is only as strong as `color_fields_mut`: if a new Color field is
        // added to Theme but not to `color_fields_mut`, the downsample
        // silently misses it and this test still passes. We accept that
        // because `color_fields_mut` is the single source of truth for
        // "what counts as a color field" (both downsample and the
        // `default_matches_empire_toml` drift guard consume it), so the
        // only way to drift is to forget two spots at once instead of one.
        let mut theme = load_theme("empire");
        theme.downsample_to_palette();
        for color in theme.color_fields() {
            assert!(
                !matches!(color, Color::Rgb(_, _, _)),
                "Rgb still present after downsample: {:?}",
                color
            );
        }
    }

    #[test]
    fn test_hex_color_parse() {
        assert_eq!(
            hex_color::parse_hex_color("#ff0000").unwrap(),
            Color::Rgb(255, 0, 0)
        );
        assert_eq!(
            hex_color::parse_hex_color("#00ff00").unwrap(),
            Color::Rgb(0, 255, 0)
        );
        assert_eq!(
            hex_color::parse_hex_color("#0000ff").unwrap(),
            Color::Rgb(0, 0, 255)
        );
        assert_eq!(
            hex_color::parse_hex_color("#0f172a").unwrap(),
            Color::Rgb(15, 23, 42)
        );
        // Without # prefix
        assert_eq!(
            hex_color::parse_hex_color("fbbf24").unwrap(),
            Color::Rgb(251, 191, 36)
        );
    }

    #[test]
    fn test_hex_color_parse_invalid() {
        assert!(hex_color::parse_hex_color("#fff").is_err());
        assert!(hex_color::parse_hex_color("#gggggg").is_err());
        assert!(hex_color::parse_hex_color("").is_err());
        // Multi-byte UTF-8 that happens to be 6 bytes must not panic
        assert!(hex_color::parse_hex_color("\u{00e9}\u{00e9}\u{00e9}").is_err());
        assert!(hex_color::parse_hex_color("#\u{00e9}\u{00e9}\u{00e9}").is_err());
    }

    #[test]
    fn idle_color_at_age_boundaries() {
        let theme = load_theme("empire");
        let window = idle_decay_window(20);
        // No timestamp = decayed.
        assert_eq!(theme.idle_color_at_age(None, window), theme.idle);
        // Zero age = fresh.
        assert_eq!(
            theme.idle_color_at_age(Some(Duration::ZERO), window),
            theme.fresh_idle
        );
        // Inside the window = fresh.
        assert_eq!(
            theme.idle_color_at_age(Some(window / 2), window),
            theme.fresh_idle
        );
        // At the boundary clamps to decayed (age >= window).
        assert_eq!(theme.idle_color_at_age(Some(window), window), theme.idle);
        // Past the window = decayed.
        assert_eq!(
            theme.idle_color_at_age(Some(window + Duration::from_secs(60)), window),
            theme.idle
        );
    }

    #[test]
    fn idle_color_at_age_zero_window_disables_freshness() {
        // window = 0 is the documented opt-out: every Idle row renders
        // as fully decayed regardless of age. No pulse, no fresh tint.
        let theme = load_theme("empire");
        assert_eq!(
            theme.idle_color_at_age(Some(Duration::from_secs(1)), Duration::ZERO),
            theme.idle
        );
        assert_eq!(
            theme.idle_color_at_age(Some(Duration::from_secs(1_000_000)), Duration::ZERO),
            theme.idle
        );
    }

    #[test]
    fn theme_attention_hierarchy_holds() {
        // Visual hierarchy: Waiting is the most attention-grabbing state;
        // fresh-idle sits one rung dimmer; decayed idle blends in. On dark
        // backgrounds "more attention" means HIGHER perceived luminance;
        // on light backgrounds it means LOWER (the warm hues read against
        // the bright surface). The check picks the comparison direction
        // off the theme's own background. Rec. 601 is good enough for a
        // pairwise sanity check, not a formal contrast metric.
        //
        // Heuristic limit: a custom user theme with a mid-tone background
        // (luminance near the 128 cutoff) could fall on the wrong side of
        // the dark/light split and fail this assertion in surprising
        // ways. That's intentional, the test guards every built-in
        // registered in `BUILTIN_THEMES`, not arbitrary user themes loaded
        // from `~/.config/agent-of-empires/themes/*.toml`. If a custom-theme
        // contributor needs to bypass this, they should pick `fresh_idle`
        // themselves rather than rely on the test to validate it.
        fn luminance(c: Color) -> f32 {
            match c {
                Color::Rgb(r, g, b) => 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32,
                _ => 0.0,
            }
        }
        for name in builtin_theme_names() {
            let theme = load_theme(name);
            let bg = luminance(theme.background);
            let dark_bg = bg < 128.0;
            let cmp = |label_a, a, label_b, b| {
                if dark_bg {
                    assert!(
                        a > b,
                        "{name} (dark bg): {label_a} luminance {a:.1} should exceed {label_b} {b:.1}"
                    );
                } else {
                    assert!(
                        a < b,
                        "{name} (light bg): {label_a} luminance {a:.1} should be below {label_b} {b:.1}"
                    );
                }
            };
            let w = luminance(theme.waiting);
            let f = luminance(theme.fresh_idle);
            let i = luminance(theme.idle);
            let u = luminance(theme.unread);
            // Waiting beats fresh-idle.
            cmp("waiting", w, "fresh_idle", f);
            // Fresh-idle beats fully-decayed idle.
            cmp("fresh_idle", f, "idle", i);
            // Unread sits between waiting and idle (Attention sort
            // promoter from #2088). Its relationship to fresh_idle is
            // intentionally unconstrained: themes may tie them.
            cmp("waiting", w, "unread", u);
            cmp("unread", u, "idle", i);
        }
    }

    #[test]
    fn derived_chrome_colors_stay_within_theme_ramp() {
        let theme = load_theme("kanagawa-wave");
        assert!(matches!(theme.chrome_border(), Color::Rgb(_, _, _)));
        assert!(matches!(theme.secondary_text(), Color::Rgb(_, _, _)));
        assert!(matches!(theme.accent_muted(), Color::Rgb(_, _, _)));
        assert!(matches!(theme.sidebar_bg(), Color::Rgb(_, _, _)));
        assert!(matches!(theme.pill_bg(), Color::Rgb(_, _, _)));
        assert!(matches!(theme.keycap_bg(), Color::Rgb(_, _, _)));
        assert_ne!(theme.chrome_border(), theme.background);
        assert_ne!(theme.chrome_border(), theme.border);
        assert_ne!(theme.secondary_text(), theme.text);
        assert_ne!(theme.secondary_text(), theme.dimmed);
        assert_ne!(theme.sidebar_bg(), theme.background);
        assert_ne!(theme.pill_bg(), theme.selection);
        assert_ne!(theme.keycap_bg(), theme.selection);

        // Light themes also derive distinct dual-tone chrome cleanly.
        let light = load_theme("catppuccin-latte");
        assert_ne!(light.sidebar_bg(), light.background);
        assert_ne!(light.keycap_bg(), light.selection);
    }

    #[test]
    fn apply_color_overrides_updates_named_tokens_and_ignores_invalid() {
        let mut theme = load_theme("kanagawa-wave");
        let original_title = theme.title;
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("accent".to_string(), "#e6c384".to_string());
        overrides.insert("background".to_string(), "#16161d".to_string());
        overrides.insert("title".to_string(), "not-a-color".to_string());
        overrides.insert("nonexistent_token".to_string(), "#ffffff".to_string());

        theme.apply_color_overrides(&overrides);
        assert_eq!(theme.accent, Color::Rgb(0xe6, 0xc3, 0x84));
        assert_eq!(theme.background, Color::Rgb(0x16, 0x16, 0x1d));
        // Invalid hex leaves existing color intact.
        assert_eq!(theme.title, original_title);
    }
}
