import { useCallback, useSyncExternalStore } from "react";

import { DEFAULT_CONVERSATION_FONT_SIZE, normalizeConversationFontSize } from "../lib/conversationFontSize";
import { DEFAULT_TERMINAL_LINE_HEIGHT, normalizeTerminalLineHeight } from "../lib/fontConfig";
import { DEFAULT_PERSISTENT_TERMINALS, normalizePersistentTerminalLimit } from "../lib/persistentTerminals";
import { safeGetItem, safeSetItem } from "../lib/safeStorage";

const STORAGE_KEY = "aoe-web-settings";

export interface WebSettings {
  mobileFontSize: number;
  desktopFontSize: number;
  /** Base font size (px) for the structured-view conversation transcript on
   *  mobile. Independent of `mobileFontSize`, which sizes terminal cells. */
  structuredMobileFontSize: number;
  /** Base font size (px) for the structured-view conversation transcript on
   *  desktop. Independent of `desktopFontSize`. */
  structuredDesktopFontSize: number;
  terminalFontFamily: string;
  /** Line-height ratio for the web terminal grid (`1.0`–`1.8`, default `1.2`). */
  terminalLineHeight: number;
  /** Proportional UI font family for dashboard chrome & prose (`""` = bundled Geist Sans). */
  uiFontFamily: string;
  autoOpenKeyboard: boolean;
  persistentTerminals: boolean;
  maxPersistentTerminals: number;
  diffViewMode: "flat" | "tree";
  diffViewLayout: "unified" | "split";
  /** How Markdown files render in the file viewer: `rendered` shows formatted
   *  HTML (default), `raw` shows the syntax-highlighted source / diff. Only
   *  affects `.md`/`.markdown` files. Client-local. See #3088. */
  markdownPreview: "rendered" | "raw";
  collapsedDiffDirs: string[];
  /** Which edge the session sidebar slides in from on mobile. Client-local;
   *  desktop layout (md:static) is unaffected. See #2244. */
  sidebarSide: "left" | "right";
  /** Compact (slim) sidebar rail: fixed narrow width, status icon + truncated
   *  title only, trailing badges hidden. Client-local; reclaims horizontal
   *  space on mobile/foldable without hiding the sidebar. See #2288. */
  sidebarCompact: boolean;
  /** Auto-open the diff pane in newly opened sessions (#3035). Off keeps it
   *  closed by default; the activity-bar toggle still opens it on demand. */
  autoOpenDiffPane: boolean;
  /** Auto-open a terminal pane in newly opened sessions (#3035). */
  autoOpenTerminalPane: boolean;
  /** Auto-open plugin panes (e.g. the GitHub PR pane) when available (#3035).
   *  Off keeps plugin panes closed by default; the activity-bar toggle still
   *  opens them on demand. Unlike the diff/terminal flags this is an ongoing
   *  policy: turning it back on can add newly available plugin panes to
   *  existing sessions too. */
  autoOpenPluginPanes: boolean;
}

function getDefaults(): WebSettings {
  return {
    mobileFontSize: 8,
    desktopFontSize: 14,
    structuredMobileFontSize: DEFAULT_CONVERSATION_FONT_SIZE,
    structuredDesktopFontSize: DEFAULT_CONVERSATION_FONT_SIZE,
    terminalFontFamily: "",
    terminalLineHeight: DEFAULT_TERMINAL_LINE_HEIGHT,
    uiFontFamily: "",
    autoOpenKeyboard: true,
    persistentTerminals: false,
    maxPersistentTerminals: DEFAULT_PERSISTENT_TERMINALS,
    diffViewMode: window.innerWidth < 768 ? "flat" : "tree",
    diffViewLayout: "unified",
    markdownPreview: "rendered",
    collapsedDiffDirs: [],
    sidebarSide: "left",
    sidebarCompact: false,
    autoOpenDiffPane: true,
    autoOpenTerminalPane: true,
    autoOpenPluginPanes: false,
  };
}

function normalizeBool(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

function normalizeFontString(value: unknown): string {
  return typeof value === "string" ? value.slice(0, 120) : "";
}

function normalizeSnapshot(settings: WebSettings): WebSettings {
  const defaults = getDefaults();
  return {
    ...settings,
    terminalFontFamily: normalizeFontString(settings.terminalFontFamily),
    terminalLineHeight: normalizeTerminalLineHeight(settings.terminalLineHeight),
    uiFontFamily: normalizeFontString(settings.uiFontFamily),
    persistentTerminals:
      typeof settings.persistentTerminals === "boolean" ? settings.persistentTerminals : defaults.persistentTerminals,
    maxPersistentTerminals: normalizePersistentTerminalLimit(settings.maxPersistentTerminals),
    // A malformed value here reaches CSS directly, so clamp it rather than let
    // the transcript render at NaN/0px.
    structuredMobileFontSize: normalizeConversationFontSize(settings.structuredMobileFontSize),
    structuredDesktopFontSize: normalizeConversationFontSize(settings.structuredDesktopFontSize),
    // localStorage is user-editable: a corrupted stringy "false" must not read
    // truthy and silently auto-open panes the user disabled.
    sidebarCompact: normalizeBool(settings.sidebarCompact, defaults.sidebarCompact),
    autoOpenDiffPane: normalizeBool(settings.autoOpenDiffPane, defaults.autoOpenDiffPane),
    autoOpenTerminalPane: normalizeBool(settings.autoOpenTerminalPane, defaults.autoOpenTerminalPane),
    autoOpenPluginPanes: normalizeBool(settings.autoOpenPluginPanes, defaults.autoOpenPluginPanes),
    // Same reason: a corrupted value must not reach the viewer as a third state
    // that renders neither the rendered nor the raw branch.
    markdownPreview:
      settings.markdownPreview === "rendered" || settings.markdownPreview === "raw"
        ? settings.markdownPreview
        : defaults.markdownPreview,
  };
}

function parseSnapshot(raw: string | null): WebSettings {
  if (raw) {
    try {
      return normalizeSnapshot({ ...getDefaults(), ...JSON.parse(raw) });
    } catch {
      // malformed JSON; fall through to defaults
    }
  }
  return getDefaults();
}

function getSnapshot(): WebSettings {
  return parseSnapshot(safeGetItem(STORAGE_KEY));
}

/** Fresh, normalized settings read outside React. Used by non-reactive code
 *  paths (e.g. the pane-layout `setStore` updater) that must read the latest
 *  prefs synchronously without subscribing, avoiding a stale closure. */
export function getWebSettingsSnapshot(): WebSettings {
  return getSnapshot();
}

// Subscribers for useSyncExternalStore
let listeners: Array<() => void> = [];

function subscribe(listener: () => void) {
  listeners = [...listeners, listener];
  return () => {
    listeners = listeners.filter((l) => l !== listener);
  };
}

function emitChange() {
  for (const l of listeners) l();
}

const UNSET = Symbol("unset");

// Cache snapshot to return stable reference when nothing changed. Uses a
// distinct sentinel (`UNSET`) instead of `null` so removing the key from
// localStorage (where `safeGetItem` returns `null`) still invalidates and
// resets subscribers back to defaults.
let cachedRaw: string | null | typeof UNSET = UNSET;
let cachedSettings: WebSettings = getDefaults();

/** Invalidate the snapshot cache and notify subscribers after an out-of-band
 *  localStorage update (e.g. `hydrateWebUiStateFromServer()`). */
export function notifyWebSettingsExternalChange(): void {
  cachedRaw = UNSET;
  emitChange();
}

function getStableSnapshot(): WebSettings {
  const raw = safeGetItem(STORAGE_KEY);
  if (raw !== cachedRaw) {
    cachedRaw = raw;
    cachedSettings = parseSnapshot(raw);
  }
  return cachedSettings;
}

export function useWebSettings() {
  const settings = useSyncExternalStore(subscribe, getStableSnapshot);

  const update = useCallback((patch: Partial<WebSettings>) => {
    const current = getSnapshot();
    const next = { ...current, ...patch };
    if (!safeSetItem(STORAGE_KEY, JSON.stringify(next))) {
      console.warn("aoe-web-settings: failed to persist (storage full or disabled)");
    }
    cachedRaw = UNSET;
    emitChange();
  }, []);

  return { settings, update };
}
