/**
 * Configurable UI & Terminal font utilities for the Web Dashboard.
 *
 * Kept separate from `fontDetect.ts` so existing component tests that mock
 * `fontDetect` with `{ detectInstalledFonts }` continue to work cleanly.
 */

export const DEFAULT_TERMINAL_LINE_HEIGHT = 1.2;
export const MIN_TERMINAL_LINE_HEIGHT = 1.0;
export const MAX_TERMINAL_LINE_HEIGHT = 1.8;

export const DEFAULT_WEB_SANS_STACK = '"Geist Sans", system-ui, -apple-system, sans-serif';
export const DEFAULT_WEB_MONO_STACK = '"Geist Mono", ui-monospace, "SFMono-Regular", monospace';

export interface FontPreset {
  label: string;
  /** Value stored in `WebSettings` (`""` means bundled default). */
  value: string;
  /** Optional short badge shown on curated preset chips (e.g. `"Nerd"`). */
  tag?: string;
}

export const TERMINAL_FONT_PRESETS: readonly FontPreset[] = [
  { label: "Geist Mono", value: "", tag: "Default" },
  { label: "JetBrains Mono", value: "JetBrains Mono" },
  { label: "JetBrainsMono NF", value: "JetBrainsMono Nerd Font", tag: "Nerd" },
  { label: "SF Mono", value: "SF Mono" },
  { label: "Menlo", value: "Menlo" },
  { label: "Fira Code", value: "Fira Code" },
  { label: "FiraCode NF", value: "FiraCode Nerd Font", tag: "Nerd" },
  { label: "Cascadia Code", value: "Cascadia Code" },
  { label: "CaskaydiaCove NF", value: "CaskaydiaCove Nerd Font", tag: "Nerd" },
  { label: "Hack", value: "Hack" },
  { label: "Maple Mono", value: "Maple Mono" },
  { label: "MesloLGS NF", value: "MesloLGS NF", tag: "Nerd" },
  { label: "Iosevka", value: "Iosevka" },
  { label: "IBM Plex Mono", value: "IBM Plex Mono" },
];

export const UI_FONT_PRESETS: readonly FontPreset[] = [
  { label: "Geist Sans", value: "", tag: "Default" },
  { label: "System UI", value: "system-ui" },
  { label: "Inter", value: "Inter" },
  { label: "SF Pro Text", value: "SF Pro Text" },
  { label: "IBM Plex Sans", value: "IBM Plex Sans" },
  { label: "Plus Jakarta Sans", value: "Plus Jakarta Sans" },
  { label: "Segoe UI", value: "Segoe UI" },
  { label: "Helvetica Neue", value: "Helvetica Neue" },
];

const GENERIC_CSS_FAMILIES = new Set([
  "serif",
  "sans-serif",
  "monospace",
  "cursive",
  "fantasy",
  "system-ui",
  "ui-serif",
  "ui-sans-serif",
  "ui-monospace",
  "ui-rounded",
]);

/** Strip CSS-breaking characters (`"`, `'`, `;`, `{`, `}`, control chars) and
 *  bound length so user-entered font names can safely reach CSS custom properties. */
export function sanitizeFontFamilyName(raw: unknown): string {
  if (typeof raw !== "string") return "";
  const cleaned = raw
    .replace(/["';{}\r\n\\]/g, "")
    .trim()
    .slice(0, 120);
  return cleaned;
}

function formatPrimaryFamily(name: string): string {
  if (GENERIC_CSS_FAMILIES.has(name.toLowerCase())) {
    return name.toLowerCase();
  }
  return `"${name}"`;
}

/** Resolve the full CSS `font-family` stack for monospace / terminal / code surfaces. */
export function buildMonoFontStack(fontFamily: string): string {
  const clean = sanitizeFontFamilyName(fontFamily);
  if (!clean) return DEFAULT_WEB_MONO_STACK;
  return `${formatPrimaryFamily(clean)}, ${DEFAULT_WEB_MONO_STACK}`;
}

/** Resolve the full CSS `font-family` stack for proportional UI chrome & prose. */
export function buildUiFontStack(fontFamily: string): string {
  const clean = sanitizeFontFamilyName(fontFamily);
  if (!clean) return DEFAULT_WEB_SANS_STACK;
  return `${formatPrimaryFamily(clean)}, ${DEFAULT_WEB_SANS_STACK}`;
}

/** Clamp and normalize a persisted terminal line-height ratio into `[1.0, 1.8]`. */
export function normalizeTerminalLineHeight(value: unknown): number {
  const n =
    typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : Number.NaN;
  if (!Number.isFinite(n)) return DEFAULT_TERMINAL_LINE_HEIGHT;
  const clamped = Math.min(MAX_TERMINAL_LINE_HEIGHT, Math.max(MIN_TERMINAL_LINE_HEIGHT, n));
  return Math.round(clamped * 100) / 100;
}

/** Apply configured UI & monospace font stacks directly to `:root` CSS custom
 *  properties (including `@pierre/diffs` Shadow DOM variables) with zero reload. */
export function applyWebFontsToDocument(settings: { uiFontFamily?: string; terminalFontFamily?: string }): void {
  if (typeof document === "undefined" || !document.documentElement) return;
  const root = document.documentElement;
  const sansStack = buildUiFontStack(settings.uiFontFamily ?? "");
  const monoStack = buildMonoFontStack(settings.terminalFontFamily ?? "");

  root.style.setProperty("--font-sans", sansStack);
  root.style.setProperty("--font-mono", monoStack);
  // Propagate into `@pierre/diffs` Shadow DOM via inherited CSS custom properties.
  root.style.setProperty("--diffs-font-family", monoStack);
  root.style.setProperty("--diffs-header-font-family", sansStack);
}
