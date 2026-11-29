/**
 * Configurable UI & Terminal Typography engine for Gato Desktop.
 *
 * - Persists settings in `localStorage["gato.desktop.fonts.v1"]`
 * - Seamlessly migrates legacy `localStorage["gato-desktop:terminal-font-size"]`
 * - Discovers real OS-installed system & user fonts via native Tauri backend
 *   (`list_installed_fonts`), with a permission-free Canvas 2D width-probe fallback
 *   (`detectInstalledFonts`) for browser/test environments
 * - Dynamically registers macOS user-installed fonts (`~/Library/Fonts`, `/Library/Fonts`)
 *   via the W3C CSS Font Loading API (`new FontFace(family, ArrayBuffer)` +
 *   `document.fonts.add`) so WKWebView actually renders user fonts in both UI chrome
 *   and xterm.js WebGL terminals
 * - Builds safe sanitized CSS font stacks and applies `--font-sans` / `--font-mono`
 *   synchronously to `document.documentElement` for zero-FOUC startup and live updates.
 */

import { invoke } from "@tauri-apps/api/core";

export const DESKTOP_FONTS_STORAGE_KEY = "gato.desktop.fonts.v1";
export const LEGACY_TERMINAL_FONT_SIZE_KEY = "gato-desktop:terminal-font-size";
export const FONT_FACE_LOADED_EVENT = "gato:font-face-loaded";

export const DEFAULT_TERMINAL_FONT_SIZE = 13.5;
export const MIN_TERMINAL_FONT_SIZE = 10;
export const MAX_TERMINAL_FONT_SIZE = 24;
export const TERMINAL_FONT_SIZE_STEP = 0.5;

export const DEFAULT_TERMINAL_LINE_HEIGHT = 1.32;
export const MIN_TERMINAL_LINE_HEIGHT = 1.0;
export const MAX_TERMINAL_LINE_HEIGHT = 1.8;
export const TERMINAL_LINE_HEIGHT_STEP = 0.04;

export interface DesktopFontSettings {
  /** Empty string uses the platform-optimized default monospace + Nerd Font fallback stack. */
  terminalFontFamily: string;
  /** Terminal font size in CSS pixels (`10..24`, step `0.5`, default `13.5`). */
  terminalFontSize: number;
  /** Terminal line height multiplier (`1.0..1.8`, step `0.04`, default `1.32`). */
  terminalLineHeight: number;
  /** Empty string uses the system sans-serif Liquid Glass UI stack. */
  uiFontFamily: string;
}

export const DEFAULT_DESKTOP_FONT_SETTINGS: Readonly<DesktopFontSettings> = Object.freeze({
  terminalFontFamily: "",
  terminalFontSize: DEFAULT_TERMINAL_FONT_SIZE,
  terminalLineHeight: DEFAULT_TERMINAL_LINE_HEIGHT,
  uiFontFamily: "",
});

export interface FontPreset {
  label: string;
  value: string;
  note?: string;
  nerdFont?: boolean;
}

export type InstalledFontSource = "user" | "local" | "system";

export interface InstalledFontInfo {
  family: string;
  monospace: boolean;
  source: InstalledFontSource;
  /** True on macOS for user/local fonts blocked by WKWebView's direct CSS sandbox. */
  needs_font_face: boolean;
  /** True for symbol/emoji-only fallback families (e.g. `Symbols Nerd Font Mono`). */
  symbol_only: boolean;
}

export interface FontFaceDescriptor {
  id: string;
  family: string;
  weight: string;
  style: string;
  variable: boolean;
  size_bytes: number;
}

export const TERMINAL_FONT_PRESETS: readonly FontPreset[] = [
  { label: "Default", value: "", note: "System mono" },
  { label: "JetBrains Mono", value: "JetBrains Mono" },
  { label: "JetBrainsMono Nerd Font", value: "JetBrainsMono Nerd Font", nerdFont: true },
  { label: "SF Mono", value: "SF Mono" },
  { label: "Menlo", value: "Menlo" },
  { label: "Monaco", value: "Monaco" },
  { label: "Fira Code", value: "Fira Code" },
  { label: "FiraCode Nerd Font", value: "FiraCode Nerd Font", nerdFont: true },
  { label: "Cascadia Code", value: "Cascadia Code" },
  { label: "CaskaydiaCove Nerd Font", value: "CaskaydiaCove Nerd Font", nerdFont: true },
  { label: "Geist Mono", value: "Geist Mono" },
  { label: "Hack", value: "Hack" },
  { label: "Hack Nerd Font", value: "Hack Nerd Font", nerdFont: true },
  { label: "Maple Mono", value: "Maple Mono" },
  { label: "MesloLGS NF", value: "MesloLGS NF", nerdFont: true },
  { label: "Iosevka", value: "Iosevka" },
  { label: "IBM Plex Mono", value: "IBM Plex Mono" },
  { label: "Source Code Pro", value: "Source Code Pro" },
  { label: "Victor Mono", value: "Victor Mono" },
];

export const UI_FONT_PRESETS: readonly FontPreset[] = [
  { label: "Default", value: "", note: "System sans" },
  { label: "System UI", value: "system-ui" },
  { label: "Inter", value: "Inter" },
  { label: "SF Pro Text", value: "SF Pro Text" },
  { label: "Geist Sans", value: "Geist Sans" },
  { label: "IBM Plex Sans", value: "IBM Plex Sans" },
  { label: "Plus Jakarta Sans", value: "Plus Jakarta Sans" },
  { label: "Segoe UI", value: "Segoe UI" },
];

export const DEFAULT_UI_FONT_STACK =
  '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter", "Segoe UI", system-ui, sans-serif';

export const DEFAULT_TERMINAL_FONT_STACK_MAC =
  'ui-monospace, "SF Mono", "Symbols Nerd Font Mono", "JetBrains Mono", Menlo, monospace';

export const DEFAULT_TERMINAL_FONT_STACK_OTHER =
  '"JetBrains Mono", "Fira Code", "Cascadia Code", "Symbols Nerd Font Mono", ui-monospace, Consolas, monospace';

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
  "emoji",
  "math",
  "fangsong",
  "-apple-system",
  "blinkmacsystemfont",
]);

const MAX_FONT_INPUT_LEN = 120;

export function isMacPlatform(): boolean {
  return typeof navigator !== "undefined" && /Mac/i.test(navigator.platform || "");
}

export function isTauriFontBridgeAvailable(): boolean {
  return (
    typeof window !== "undefined" &&
    ("__TAURI_INTERNALS__" in window || "__TAURI__" in window)
  );
}

/**
 * Sanitize user-entered or stored font family strings to strip CSS injection
 * characters (`"`, `'`, `;`, `{`, `}`, `\`, `<`, `>`, control chars) while
 * supporting optional comma-separated fallback lists.
 */
export function sanitizeFontFamilyInput(raw: unknown): string {
  if (typeof raw !== "string") return "";
  const cleaned = raw
    .replace(/["';{}<>\\\r\n\0]/g, "")
    .slice(0, MAX_FONT_INPUT_LEN);
  const parts = cleaned
    .split(",")
    .map((part) => part.replace(/\s+/g, " ").trim())
    .filter((part) => part.length > 0);
  return parts.join(", ");
}

/** Split a sanitized font stack input into individual non-generic family names. */
export function parseCustomFontFamilies(raw: string): string[] {
  const sanitized = sanitizeFontFamilyInput(raw);
  if (!sanitized) return [];
  const seen = new Set<string>();
  const families: string[] = [];
  for (const part of sanitized.split(",")) {
    const trimmed = part.trim();
    if (!trimmed) continue;
    const lower = trimmed.toLowerCase();
    if (GENERIC_CSS_FAMILIES.has(lower) || seen.has(lower)) continue;
    seen.add(lower);
    families.push(trimmed);
  }
  return families;
}

function formatFontToken(token: string): string {
  const lower = token.toLowerCase();
  if (GENERIC_CSS_FAMILIES.has(lower)) {
    return token;
  }
  return `"${token}"`;
}

function formatCustomFontList(raw: string): string {
  const sanitized = sanitizeFontFamilyInput(raw);
  if (!sanitized) return "";
  return sanitized
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean)
    .map(formatFontToken)
    .join(", ");
}

/**
 * Resolve the platform-native monospace stack with Nerd Font glyph fallback,
 * prepending any user-selected `terminalFontFamily`.
 */
export function buildTerminalFontStack(
  customFamily: string = "",
  isMac: boolean = isMacPlatform(),
): string {
  const fallback = isMac
    ? DEFAULT_TERMINAL_FONT_STACK_MAC
    : DEFAULT_TERMINAL_FONT_STACK_OTHER;
  const formatted = formatCustomFontList(customFamily);
  if (!formatted) return fallback;
  return `${formatted}, ${fallback}`;
}

/**
 * Resolve the Liquid Glass UI sans-serif stack, prepending any user-selected
 * `uiFontFamily`.
 */
export function buildUiFontStack(customFamily: string = ""): string {
  const formatted = formatCustomFontList(customFamily);
  if (!formatted) return DEFAULT_UI_FONT_STACK;
  return `${formatted}, ${DEFAULT_UI_FONT_STACK}`;
}

/** Clamp & snap terminal font size to `[10, 24]` in `0.5` increments. */
export function clampTerminalFontSize(value: unknown): number {
  const num = typeof value === "number" ? value : Number.parseFloat(String(value));
  if (!Number.isFinite(num)) return DEFAULT_TERMINAL_FONT_SIZE;
  const clamped = Math.max(MIN_TERMINAL_FONT_SIZE, Math.min(MAX_TERMINAL_FONT_SIZE, num));
  return Math.round(clamped * 2) / 2;
}

/** Clamp & round terminal line height to `[1.0, 1.8]` with 2 decimal places. */
export function clampTerminalLineHeight(value: unknown): number {
  const num = typeof value === "number" ? value : Number.parseFloat(String(value));
  if (!Number.isFinite(num)) return DEFAULT_TERMINAL_LINE_HEIGHT;
  const clamped = Math.max(
    MIN_TERMINAL_LINE_HEIGHT,
    Math.min(MAX_TERMINAL_LINE_HEIGHT, num),
  );
  return Math.round(clamped * 100) / 100;
}

/** Normalize any untrusted partial/persisted object into a valid `DesktopFontSettings`. */
export function normalizeDesktopFontSettings(raw: unknown): DesktopFontSettings {
  if (!raw || typeof raw !== "object") {
    return { ...DEFAULT_DESKTOP_FONT_SETTINGS };
  }
  const obj = raw as Record<string, unknown>;
  return {
    terminalFontFamily: sanitizeFontFamilyInput(obj.terminalFontFamily),
    terminalFontSize: clampTerminalFontSize(obj.terminalFontSize),
    terminalLineHeight: clampTerminalLineHeight(obj.terminalLineHeight),
    uiFontFamily: sanitizeFontFamilyInput(obj.uiFontFamily),
  };
}

export function fontSettingsEqual(
  a: DesktopFontSettings,
  b: DesktopFontSettings,
): boolean {
  return (
    a.terminalFontFamily === b.terminalFontFamily &&
    a.terminalFontSize === b.terminalFontSize &&
    a.terminalLineHeight === b.terminalLineHeight &&
    a.uiFontFamily === b.uiFontFamily
  );
}

export function isDefaultFontSettings(settings: DesktopFontSettings): boolean {
  return fontSettingsEqual(settings, DEFAULT_DESKTOP_FONT_SETTINGS);
}

/**
 * Load persisted Desktop font settings from `localStorage["gato.desktop.fonts.v1"]`,
 * seamlessly migrating the legacy `gato-desktop:terminal-font-size` preference once.
 */
export function loadDesktopFontSettings(): DesktopFontSettings {
  if (typeof window === "undefined") {
    return { ...DEFAULT_DESKTOP_FONT_SETTINGS };
  }
  try {
    const raw = window.localStorage.getItem(DESKTOP_FONTS_STORAGE_KEY);
    if (raw) {
      const parsed: unknown = JSON.parse(raw);
      return normalizeDesktopFontSettings(parsed);
    }

    // One-time seamless migration from legacy terminal font-size key
    const legacySizeRaw = window.localStorage.getItem(LEGACY_TERMINAL_FONT_SIZE_KEY);
    if (legacySizeRaw !== null && legacySizeRaw.trim() !== "") {
      const parsedSize = Number.parseFloat(legacySizeRaw);
      if (Number.isFinite(parsedSize)) {
        const migrated: DesktopFontSettings = {
          ...DEFAULT_DESKTOP_FONT_SETTINGS,
          terminalFontSize: clampTerminalFontSize(parsedSize),
        };
        try {
          window.localStorage.setItem(
            DESKTOP_FONTS_STORAGE_KEY,
            JSON.stringify(migrated),
          );
        } catch {
          // ignore write error
        }
        return migrated;
      }
    }
  } catch {
    // Ignore corrupt JSON or storage access errors
  }
  return { ...DEFAULT_DESKTOP_FONT_SETTINGS };
}

/** Persist normalized Desktop font settings to `localStorage`. */
export function saveDesktopFontSettings(
  settings: DesktopFontSettings,
): DesktopFontSettings {
  const normalized = normalizeDesktopFontSettings(settings);
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(
        DESKTOP_FONTS_STORAGE_KEY,
        JSON.stringify(normalized),
      );
    } catch {
      // Ignore storage quota or private-mode errors
    }
  }
  return normalized;
}

/**
 * Apply UI and monospace CSS custom properties (`--font-sans`, `--font-mono`)
 * onto `document.documentElement`. Call synchronously in `main.tsx` before
 * `createRoot` for zero FOUC and reactively whenever settings change.
 */
export function applyDesktopFontsToDocument(
  settings: DesktopFontSettings,
  isMac?: boolean,
): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  root.style.setProperty("--font-sans", buildUiFontStack(settings.uiFontFamily));
  root.style.setProperty(
    "--font-mono",
    buildTerminalFontStack(settings.terminalFontFamily, isMac),
  );
}

// ============================================================================
// Permission-Free Installed Local Font Detection (Canvas Width-Probe Fallback)
// ============================================================================

const PROBE_BASELINES = ["monospace", "serif", "sans-serif"] as const;
const PROBE_STRING = "mmmmmmmmmmlliWQ0Ogq{}[]#@";

export const DEFAULT_DETECT_CANDIDATES: readonly string[] = [
  ...TERMINAL_FONT_PRESETS.map((p) => p.value),
  ...UI_FONT_PRESETS.map((p) => p.value),
].filter((name, idx, arr) => {
  if (!name) return false;
  if (GENERIC_CSS_FAMILIES.has(name.toLowerCase())) return false;
  return arr.indexOf(name) === idx;
});

/**
 * Permission-free cross-platform canvas width-probe detecting which candidate
 * fonts are directly accessible to the WebView/browser (returns `[]` cleanly
 * when Canvas 2D is unavailable, e.g. in headless jsdom tests).
 *
 * Note: On macOS 14+/15+/26+/27+, WKWebView hides user-installed fonts in
 * `~/Library/Fonts` from Canvas/CSS. In Tauri desktop runtime, prefer
 * `fetchInstalledFonts()` which uses the native Rust font catalog + `FontFace`
 * loader instead.
 */
export function detectInstalledFonts(
  candidates: readonly string[] = DEFAULT_DETECT_CANDIDATES,
): string[] {
  if (typeof document === "undefined") return [];
  try {
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    if (!ctx || typeof ctx.measureText !== "function") return [];

    const size = 48;
    const baselineWidths: Record<string, number> = {};
    for (const base of PROBE_BASELINES) {
      ctx.font = `${size}px ${base}`;
      baselineWidths[base] = ctx.measureText(PROBE_STRING).width;
    }

    const detected: string[] = [];
    for (const candidate of candidates) {
      const sanitized = sanitizeFontFamilyInput(candidate);
      if (!sanitized || GENERIC_CSS_FAMILIES.has(sanitized.toLowerCase())) {
        continue;
      }
      const matched = PROBE_BASELINES.some((base) => {
        ctx.font = `${size}px "${sanitized}", ${base}`;
        return ctx.measureText(PROBE_STRING).width !== baselineWidths[base];
      });
      if (matched) {
        detected.push(candidate);
      }
    }
    return detected;
  } catch {
    return [];
  }
}

// ============================================================================
// Native Tauri Font Catalog & WKWebView `FontFace` Runtime Loader
// ============================================================================

export interface NativeFontBackend {
  listInstalledFonts: (forceRefresh?: boolean) => Promise<InstalledFontInfo[]>;
  loadFontFamilyFaces: (family: string) => Promise<FontFaceDescriptor[]>;
  loadFontFaceBytes: (id: string) => Promise<ArrayBuffer>;
}

const defaultTauriFontBackend: NativeFontBackend = {
  listInstalledFonts: (forceRefresh = false) =>
    invoke<InstalledFontInfo[]>("list_installed_fonts", { forceRefresh }),
  loadFontFamilyFaces: (family: string) =>
    invoke<FontFaceDescriptor[]>("load_font_family_faces", { family }),
  loadFontFaceBytes: (id: string) =>
    invoke<ArrayBuffer>("load_font_face_bytes", { id }),
};

let activeFontBackend: NativeFontBackend | null = null;
let cachedCatalog: InstalledFontInfo[] | null = null;
let catalogInFlight: Promise<InstalledFontInfo[]> | null = null;
const loadedFontFamilies = new Set<string>();
const inFlightFontLoads = new Map<string, Promise<boolean>>();

/** Test hook for injecting a fake native font backend (pass `null` to restore default). */
export function setNativeFontBackendForTests(backend: NativeFontBackend | null): void {
  activeFontBackend = backend;
  cachedCatalog = null;
  catalogInFlight = null;
  loadedFontFamilies.clear();
  inFlightFontLoads.clear();
}

function getFontBackend(): NativeFontBackend | null {
  if (activeFontBackend) return activeFontBackend;
  if (isTauriFontBridgeAvailable()) return defaultTauriFontBackend;
  return null;
}

/** True when running under Tauri or with an injected test backend. */
export function hasNativeFontBackend(): boolean {
  return getFontBackend() !== null;
}

/**
 * Fetch the real OS-installed font catalog from the native Rust backend.
 * Falls back gracefully to `detectInstalledFonts()` outside Tauri.
 */
export async function fetchInstalledFonts(
  forceRefresh = false,
): Promise<InstalledFontInfo[]> {
  if (!forceRefresh && cachedCatalog) {
    return cachedCatalog;
  }

  const backend = getFontBackend();
  if (!backend) {
    const monoSet = new Set(
      TERMINAL_FONT_PRESETS.map((p) => p.value.toLowerCase()).filter(Boolean),
    );
    const detected = detectInstalledFonts().map<InstalledFontInfo>((family) => ({
      family,
      monospace: monoSet.has(family.toLowerCase()),
      source: "system",
      needs_font_face: false,
      symbol_only: false,
    }));
    cachedCatalog = detected;
    return detected;
  }

  if (!forceRefresh && catalogInFlight) {
    return catalogInFlight;
  }

  const req = backend
    .listInstalledFonts(forceRefresh)
    .then((list) => {
      const normalized = Array.isArray(list) ? list : [];
      cachedCatalog = normalized;
      return normalized;
    })
    .catch(() => cachedCatalog ?? [])
    .finally(() => {
      if (catalogInFlight === req) {
        catalogInFlight = null;
      }
    });

  catalogInFlight = req;
  return req;
}

/** Case-insensitive lookup of a font family in an `InstalledFontInfo` catalog. */
export function findInstalledFont(
  catalog: readonly InstalledFontInfo[],
  family: string,
): InstalledFontInfo | undefined {
  const key = family.trim().toLowerCase();
  if (!key) return undefined;
  return catalog.find((item) => item.family.toLowerCase() === key);
}

function dispatchFontFaceLoaded(family: string): void {
  if (typeof window === "undefined") return;
  try {
    window.dispatchEvent(
      new CustomEvent(FONT_FACE_LOADED_EVENT, { detail: { family } }),
    );
  } catch {
    // ignore in minimal environments
  }
}

async function registerSingleFontFace(
  backend: NativeFontBackend,
  desc: FontFaceDescriptor,
): Promise<boolean> {
  if (typeof FontFace === "undefined" || typeof document === "undefined" || !document.fonts) {
    return false;
  }
  try {
    const raw = await backend.loadFontFaceBytes(desc.id);
    const buffer =
      raw instanceof ArrayBuffer
        ? raw
        : ArrayBuffer.isView(raw)
          ? raw
          : new Uint8Array(raw as unknown as ArrayLike<number>).buffer;
    if (!buffer || buffer.byteLength === 0) return false;
    const face = new FontFace(desc.family, buffer, {
      weight: desc.weight,
      style: desc.style,
    });
    // Add before `load()` so `document.fonts` transitions loading -> loaded and
    // fires native `loadingdone` events in WebKit/WKWebView; clean up on error.
    document.fonts.add(face);
    try {
      await face.load();
    } catch {
      try {
        document.fonts.delete?.(face);
      } catch {
        // ignore
      }
      return false;
    }
    return true;
  } catch {
    return false;
  }
}

/**
 * Ensure a user-installed OS font family is registered with `document.fonts`
 * via `FontFace` so macOS WKWebView actually renders it (zero-op for system
 * fonts, CSS generics, or already-loaded families).
 */
export async function ensureFontFamilyLoaded(family: string): Promise<boolean> {
  const trimmed = sanitizeFontFamilyInput(family).split(",")[0]?.trim() ?? "";
  if (!trimmed) return false;
  const key = trimmed.toLowerCase();
  if (GENERIC_CSS_FAMILIES.has(key)) return false;
  if (loadedFontFamilies.has(key)) return true;

  const existing = inFlightFontLoads.get(key);
  if (existing) return existing;

  const backend = getFontBackend();
  if (!backend) return false;

  const task = (async () => {
    const catalog = await fetchInstalledFonts(false);
    const info = findInstalledFont(catalog, trimmed);
    if (!info || !info.needs_font_face) {
      return false;
    }

    const descriptors = await backend.loadFontFamilyFaces(info.family).catch(() => []);
    if (!Array.isArray(descriptors) || descriptors.length === 0) {
      return false;
    }

    // Progressive load: register primary face first so UI & WebGL terminal paint
    // immediately (~5-20ms), then load remaining weights/italics in parallel.
    const [primary, ...rest] = descriptors;
    let loadedAny = false;
    if (primary && (await registerSingleFontFace(backend, primary))) {
      loadedAny = true;
      loadedFontFamilies.add(key);
      loadedFontFamilies.add(info.family.toLowerCase());
      dispatchFontFaceLoaded(info.family);
    }

    if (rest.length > 0) {
      const results = await Promise.all(
        rest.map((desc) => registerSingleFontFace(backend, desc)),
      );
      if (results.some(Boolean)) {
        loadedAny = true;
        loadedFontFamilies.add(key);
        loadedFontFamilies.add(info.family.toLowerCase());
        dispatchFontFaceLoaded(info.family);
      }
    }

    return loadedAny;
  })().finally(() => {
    inFlightFontLoads.delete(key);
  });

  inFlightFontLoads.set(key, task);
  return task;
}

/**
 * Ensure all custom families referenced in `settings.terminalFontFamily` and
 * `settings.uiFontFamily` are loaded into `document.fonts` if needed by WKWebView.
 */
export async function ensureFontsForSettings(
  settings: DesktopFontSettings,
): Promise<boolean> {
  const families = [
    ...parseCustomFontFamilies(settings.terminalFontFamily),
    ...parseCustomFontFamilies(settings.uiFontFamily),
  ];
  if (families.length === 0) return false;
  const results = await Promise.all(families.map((f) => ensureFontFamilyLoaded(f)));
  return results.some(Boolean);
}

/**
 * Returns whether a given custom family has already been loaded via `FontFace`
 * in the current session.
 */
export function isFontFamilyFaceLoaded(family: string): boolean {
  const key = family.trim().toLowerCase();
  return key.length > 0 && loadedFontFamilies.has(key);
}
