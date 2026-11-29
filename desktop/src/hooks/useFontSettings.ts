/**
 * Shared `useSyncExternalStore`-backed hook & imperative mutators for Gato Desktop
 * font settings. Keeps ALL mounted `TerminalPane` instances (primary + split right)
 * and `FontSettingsModal` instantaneously synchronized without React context churn,
 * and triggers background `FontFace` registration for macOS user-installed fonts.
 */

import { useSyncExternalStore } from "react";
import {
  applyDesktopFontsToDocument,
  DEFAULT_DESKTOP_FONT_SETTINGS,
  DESKTOP_FONTS_STORAGE_KEY,
  ensureFontFamilyLoaded,
  ensureFontsForSettings,
  fontSettingsEqual,
  isMacPlatform,
  isTauriFontBridgeAvailable,
  loadDesktopFontSettings,
  normalizeDesktopFontSettings,
  saveDesktopFontSettings,
  type DesktopFontSettings,
} from "../lib/fonts";

type Listener = () => void;

const listeners = new Set<Listener>();
let initialized = false;
let currentSnapshot: DesktopFontSettings = { ...DEFAULT_DESKTOP_FONT_SETTINGS };
let storageListenerAttached = false;
let symbolFallbackScheduled = false;

function scheduleIdleSymbolFallback(): void {
  if (symbolFallbackScheduled) return;
  if (!isTauriFontBridgeAvailable() || !isMacPlatform()) return;
  if (typeof window === "undefined") return;
  symbolFallbackScheduled = true;
  // Load `Symbols Nerd Font Mono` lazily after initial paint so Nerd Font glyphs
  // render in macOS WKWebView without adding any cold-start latency.
  window.setTimeout(() => {
    void ensureFontFamilyLoaded("Symbols Nerd Font Mono");
  }, 1200);
}

function hydrateCustomFontFaces(settings: DesktopFontSettings): void {
  if (settings.terminalFontFamily || settings.uiFontFamily) {
    void ensureFontsForSettings(settings);
  }
}

function ensureInitialized(): void {
  if (!initialized) {
    currentSnapshot = loadDesktopFontSettings();
    initialized = true;
    hydrateCustomFontFaces(currentSnapshot);
    scheduleIdleSymbolFallback();
  }
  if (!storageListenerAttached && typeof window !== "undefined") {
    storageListenerAttached = true;
    window.addEventListener("storage", (ev: StorageEvent) => {
      if (ev.key === null || ev.key === DESKTOP_FONTS_STORAGE_KEY) {
        reloadDesktopFontSettings();
      }
    });
  }
}

function emitChange(): void {
  for (const listener of listeners) {
    listener();
  }
}

/** Read the current referentially-stable font settings snapshot. */
export function getDesktopFontSettings(): DesktopFontSettings {
  ensureInitialized();
  return currentSnapshot;
}

/** Subscribe to live font settings updates. */
export function subscribeDesktopFontSettings(listener: Listener): () => void {
  ensureInitialized();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * Update one or more Desktop font settings fields, persist to `localStorage`,
 * re-apply `--font-sans` / `--font-mono` on `document.documentElement`, load any
 * user-installed WKWebView `FontFace`s in the background, and live-notify every
 * subscribed `TerminalPane` and modal.
 */
export function updateDesktopFontSettings(
  patch:
    | Partial<DesktopFontSettings>
    | ((prev: DesktopFontSettings) => Partial<DesktopFontSettings>),
): DesktopFontSettings {
  ensureInitialized();
  const resolved = typeof patch === "function" ? patch(currentSnapshot) : patch;
  const next = normalizeDesktopFontSettings({ ...currentSnapshot, ...resolved });
  if (fontSettingsEqual(currentSnapshot, next)) {
    return currentSnapshot;
  }
  currentSnapshot = saveDesktopFontSettings(next);
  applyDesktopFontsToDocument(currentSnapshot);
  hydrateCustomFontFaces(currentSnapshot);
  emitChange();
  return currentSnapshot;
}

/** Reset all Desktop typography settings back to their defaults. */
export function resetDesktopFontSettings(): DesktopFontSettings {
  ensureInitialized();
  const next: DesktopFontSettings = { ...DEFAULT_DESKTOP_FONT_SETTINGS };
  currentSnapshot = saveDesktopFontSettings(next);
  applyDesktopFontsToDocument(currentSnapshot);
  emitChange();
  return currentSnapshot;
}

/** Re-read font settings from `localStorage` (used by cross-window sync & tests). */
export function reloadDesktopFontSettings(): DesktopFontSettings {
  const next = loadDesktopFontSettings();
  initialized = true;
  if (!fontSettingsEqual(currentSnapshot, next)) {
    currentSnapshot = next;
    applyDesktopFontsToDocument(currentSnapshot);
    hydrateCustomFontFaces(currentSnapshot);
    emitChange();
  }
  return currentSnapshot;
}

export interface UseFontSettingsResult {
  settings: DesktopFontSettings;
  updateSettings: typeof updateDesktopFontSettings;
  resetSettings: typeof resetDesktopFontSettings;
}

export function useFontSettings(): UseFontSettingsResult {
  const settings = useSyncExternalStore(
    subscribeDesktopFontSettings,
    getDesktopFontSettings,
    getDesktopFontSettings,
  );
  return {
    settings,
    updateSettings: updateDesktopFontSettings,
    resetSettings: resetDesktopFontSettings,
  };
}
