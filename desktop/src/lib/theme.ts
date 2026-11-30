/**
 * Gato Theme Engine: maps Gato's `ThemePalette` (loaded from `<app_dir>/config.toml`
 * + built-in/custom themes) into `:root` CSS custom properties for Apple Liquid Glass
 * surfaces and `@xterm/xterm`'s `ITheme`.
 */

import type { ITheme } from "@xterm/xterm";
import type { ThemePalette } from "./ipc";

/** Default Kanagawa Wave palette matching Gato's native dark default before bootstrap resolves. */
export const DEFAULT_THEME: ThemePalette = {
  name: "kanagawa",
  appearance: "dark",
  background: "#1f1f28",
  border: "#54546d",
  terminal_border: "#7e9cd8",
  selection: "#2d4f67",
  session_selection: "#2a2a37",
  title: "#7e9cd8",
  text: "#dcd7ba",
  dimmed: "#938aa9",
  hint: "#727169",
  running: "#98bb6c",
  waiting: "#e6c384",
  fresh_idle: "#7fb4ca",
  idle: "#727169",
  unread: "#ffa066",
  error: "#e46876",
  terminal_active: "#7aa89f",
  group: "#957fb8",
  search: "#ff9e3b",
  accent: "#7e9cd8",
  diff_add: "#98bb6c",
  diff_delete: "#e46876",
  diff_modified: "#e6c384",
  diff_header: "#7fb4ca",
  help_key: "#ffa066",
  branch: "#957fb8",
  sandbox: "#7aa89f",
  ansi: [
    "#16161d",
    "#c34043",
    "#76946a",
    "#c0a36e",
    "#7e9cd8",
    "#957fb8",
    "#6a9589",
    "#c8c093",
    "#727169",
    "#e82424",
    "#98bb6c",
    "#e6c384",
    "#7fb4ca",
    "#938aa9",
    "#7aa89f",
    "#dcd7ba",
  ],
  cursor: "#c8c093",
  cursor_text: "#1f1f28",
};

interface RgbTuple {
  r: number;
  g: number;
  b: number;
}

/** Parse `#rgb` or `#rrggbb` into RGB channels; returns null for non-hex values. */
export function hexToRgb(hex: string): RgbTuple | null {
  const clean = hex.trim().replace(/^#/, "");
  if (clean.length === 3) {
    const r = parseInt(clean[0] + clean[0], 16);
    const g = parseInt(clean[1] + clean[1], 16);
    const b = parseInt(clean[2] + clean[2], 16);
    if (Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b)) return null;
    return { r, g, b };
  }
  if (clean.length === 6) {
    const r = parseInt(clean.slice(0, 2), 16);
    const g = parseInt(clean.slice(2, 4), 16);
    const b = parseInt(clean.slice(4, 6), 16);
    if (Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b)) return null;
    return { r, g, b };
  }
  return null;
}

function rgbToHex({ r, g, b }: RgbTuple): string {
  const clamp = (n: number) => Math.max(0, Math.min(255, Math.round(n)));
  return (
    "#" +
    [clamp(r), clamp(g), clamp(b)]
      .map((n) => n.toString(16).padStart(2, "0"))
      .join("")
  );
}

/** Blend two hex colors (`weight` = 0..1 of `other`). */
function mixHex(baseHex: string, otherHex: string, weight: number): string {
  const a = hexToRgb(baseHex);
  const b = hexToRgb(otherHex);
  if (!a || !b) return baseHex;
  const w = Math.max(0, Math.min(1, weight));
  return rgbToHex({
    r: a.r * (1 - w) + b.r * w,
    g: a.g * (1 - w) + b.g * w,
    b: a.b * (1 - w) + b.b * w,
  });
}

function rgbString(hex: string, fallback: string): string {
  const rgb = hexToRgb(hex);
  return rgb ? `${rgb.r} ${rgb.g} ${rgb.b}` : fallback;
}

/**
 * Detect initial OS platform synchronously before Tauri `bootstrap()` resolves
 * so platform-specific glass opacity tokens apply on first paint with zero FOUC.
 */
export function detectInitialPlatform(): string {
  if (typeof navigator !== "undefined" && /Mac/i.test(navigator.platform)) {
    return "macos";
  }
  return "linux";
}

/**
 * Sync the active OS platform (`macos`, `linux`, `windows`, etc.) onto `:root`
 * so CSS can pair macOS's native `NSVisualEffectMaterial::Sidebar` vibrancy
 * with thin tints while giving Linux/Windows matched frosted-opacity surfaces.
 */
export function applyPlatformToDocument(platform: string): void {
  if (typeof document === "undefined") return;
  const normalized = platform.trim().toLowerCase() || "linux";
  document.documentElement.setAttribute("data-platform", normalized);
}

/**
 * Derive a refined elevated surface, sidebar fill & subtle hover tint from the
 * theme's background while respecting dark vs light appearance.
 */
function deriveSurfaces(theme: ThemePalette): {
  surface: string;
  sidebar: string;
  hover: string;
} {
  const isLight = theme.appearance === "light";
  const surface = isLight
    ? mixHex(theme.background, "#ffffff", 0.42)
    : mixHex(theme.background, "#ffffff", 0.055);
  const sidebar = isLight
    ? mixHex(theme.background, "#000000", 0.035)
    : mixHex(theme.background, "#ffffff", 0.03);
  const hover = isLight
    ? mixHex(theme.background, "#000000", 0.055)
    : mixHex(theme.background, "#ffffff", 0.085);
  return { surface, sidebar, hover };
}

/**
 * Apply a Gato `ThemePalette` to `document.documentElement` CSS custom properties
 * and `data-theme-appearance` (`dark` | `light`).
 */
export function applyThemeToDocument(theme: ThemePalette): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  const appearance: "dark" | "light" =
    theme.appearance === "light" ? "light" : "dark";
  const { surface, sidebar, hover } = deriveSurfaces(theme);

  root.setAttribute("data-theme-appearance", appearance);
  root.setAttribute("data-theme-name", theme.name);
  root.classList.toggle("dark", appearance === "dark");
  root.classList.toggle("light", appearance === "light");
  root.style.colorScheme = appearance;

  const vars: Record<string, string> = {
    "--gato-bg": theme.background,
    "--gato-surface": surface,
    "--gato-sidebar": sidebar,
    "--gato-text": theme.text,
    "--gato-dimmed": theme.dimmed,
    "--gato-hint": theme.hint,
    "--gato-accent": theme.accent,
    "--gato-title": theme.title,
    "--gato-running": theme.running,
    "--gato-waiting": theme.waiting,
    "--gato-fresh-idle": theme.fresh_idle,
    "--gato-idle": theme.idle,
    "--gato-unread": theme.unread,
    "--gato-error": theme.error,
    "--gato-terminal-active": theme.terminal_active,
    "--gato-branch": theme.branch,
    "--gato-group": theme.group,
    "--gato-sandbox": theme.sandbox,
    "--gato-search": theme.search,
    "--gato-help-key": theme.help_key,
    "--gato-selection": theme.selection,
    "--gato-session-selection": theme.session_selection,
    "--gato-hover": hover,
    "--gato-border": theme.border,
    "--gato-terminal-border": theme.terminal_border,
    "--gato-diff-add": theme.diff_add,
    "--gato-diff-delete": theme.diff_delete,
    "--gato-diff-modified": theme.diff_modified,
    "--gato-diff-header": theme.diff_header,
    "--gato-cursor": theme.cursor,
    // Space-separated RGB channels for translucent Liquid Glass compositing
    "--gato-bg-rgb": rgbString(theme.background, "31 31 40"),
    "--gato-surface-rgb": rgbString(surface, "42 42 54"),
    "--gato-sidebar-rgb": rgbString(sidebar, "38 38 47"),
    "--gato-text-rgb": rgbString(theme.text, "220 215 186"),
    "--gato-accent-rgb": rgbString(theme.accent, "126 156 216"),
    "--gato-border-rgb": rgbString(theme.border, "84 84 109"),
    "--gato-selection-rgb": rgbString(theme.selection, "45 79 103"),
    "--gato-waiting-rgb": rgbString(theme.waiting, "230 195 132"),
    "--gato-running-rgb": rgbString(theme.running, "152 187 108"),
    "--gato-error-rgb": rgbString(theme.error, "228 104 118"),
  };

  for (const [key, value] of Object.entries(vars)) {
    root.style.setProperty(key, value);
  }
}

/** Convert Gato's `ThemePalette` (including 16 ANSI colors) into an `@xterm/xterm` `ITheme`. */
export function themeToXterm(theme: ThemePalette): ITheme {
  const ansi = theme.ansi ?? DEFAULT_THEME.ansi;
  const pick = (idx: number): string =>
    ansi[idx] ?? DEFAULT_THEME.ansi[idx] ?? theme.text;

  return {
    background: theme.background,
    foreground: theme.text,
    cursor: theme.cursor || theme.text,
    cursorAccent: theme.cursor_text || theme.background,
    selectionBackground: theme.selection,
    selectionInactiveBackground: theme.session_selection || theme.selection,
    black: pick(0),
    red: pick(1),
    green: pick(2),
    yellow: pick(3),
    blue: pick(4),
    magenta: pick(5),
    cyan: pick(6),
    white: pick(7),
    brightBlack: pick(8),
    brightRed: pick(9),
    brightGreen: pick(10),
    brightYellow: pick(11),
    brightBlue: pick(12),
    brightMagenta: pick(13),
    brightCyan: pick(14),
    brightWhite: pick(15),
  };
}
