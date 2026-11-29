import { useEffect, useMemo, useState, type KeyboardEvent } from "react";
import { Check, Minus, Plus, RotateCcw, Terminal, Type, X } from "lucide-react";
import {
  buildTerminalFontStack,
  buildUiFontStack,
  clampTerminalFontSize,
  clampTerminalLineHeight,
  detectInstalledFonts,
  ensureFontFamilyLoaded,
  fetchInstalledFonts,
  FONT_FACE_LOADED_EVENT,
  hasNativeFontBackend,
  isDefaultFontSettings,
  isFontFamilyFaceLoaded,
  isMacPlatform,
  MAX_TERMINAL_FONT_SIZE,
  MAX_TERMINAL_LINE_HEIGHT,
  MIN_TERMINAL_FONT_SIZE,
  MIN_TERMINAL_LINE_HEIGHT,
  parseCustomFontFamilies,
  sanitizeFontFamilyInput,
  TERMINAL_FONT_PRESETS,
  TERMINAL_FONT_SIZE_STEP,
  TERMINAL_LINE_HEIGHT_STEP,
  UI_FONT_PRESETS,
  type FontPreset,
  type InstalledFontInfo,
} from "../../lib/fonts";
import { useFontSettings } from "../../hooks/useFontSettings";
import type { FontSettingsModalProps } from "../../lib/uiTypes";

const MAX_EXTRA_USER_MONO_CHIPS = 6;
const MAX_EXTRA_USER_UI_CHIPS = 4;
const MAX_SUGGESTIONS = 8;

const CURATED_SYSTEM_UI_SUGGESTIONS = [
  "SF Pro Text",
  "Helvetica Neue",
  "Avenir Next",
  "Avenir",
  "Optima",
  "Georgia",
  "Palatino",
  "Ubuntu",
  "Cantarell",
  "Noto Sans",
];

function buildTerminalPresetList(
  installedCatalog: readonly InstalledFontInfo[],
  installedLowerSet: ReadonlySet<string>,
): FontPreset[] {
  const baseKeys = new Set(
    TERMINAL_FONT_PRESETS.map((p) => p.value.toLowerCase()).filter(Boolean),
  );

  // Surface user/local-installed coding fonts not already in the static curated list
  // (e.g. `Iosevka Nerd Font Mono`, `JetBrains Mono NL`, `CodeNewRoman Nerd Font Mono`),
  // skipping symbol-only fonts and redundant `Propo` variants when a `Mono`/base exists.
  const allNamesLower = new Set(installedCatalog.map((f) => f.family.toLowerCase()));
  const extraUserMono: FontPreset[] = [];
  for (const item of installedCatalog) {
    if (extraUserMono.length >= MAX_EXTRA_USER_MONO_CHIPS) break;
    if (!item.monospace || item.symbol_only) continue;
    if (item.source === "system") continue;
    const lower = item.family.toLowerCase();
    if (baseKeys.has(lower)) continue;
    if (lower.endsWith(" propo")) {
      const base = lower.slice(0, -" propo".length);
      if (allNamesLower.has(`${base} mono`) || allNamesLower.has(base)) {
        continue;
      }
    }
    // If both `Foo Nerd Font` and `Foo Nerd Font Mono` exist, prefer `Foo Nerd Font Mono`
    if (lower.endsWith(" nerd font") && allNamesLower.has(`${lower} mono`)) {
      continue;
    }
    extraUserMono.push({
      label: item.family,
      value: item.family,
      nerdFont: lower.includes("nerd font"),
    });
  }

  const defaultPreset = TERMINAL_FONT_PRESETS[0];
  const rest = TERMINAL_FONT_PRESETS.slice(1);
  const installedCurated = rest.filter((p) =>
    installedLowerSet.has(p.value.toLowerCase()),
  );
  const uninstalledCurated = rest.filter(
    (p) => !installedLowerSet.has(p.value.toLowerCase()),
  );

  return [defaultPreset, ...installedCurated, ...extraUserMono, ...uninstalledCurated];
}

function buildUiPresetList(
  installedCatalog: readonly InstalledFontInfo[],
  installedLowerSet: ReadonlySet<string>,
): FontPreset[] {
  const baseKeys = new Set(
    UI_FONT_PRESETS.map((p) => p.value.toLowerCase()).filter(Boolean),
  );
  const allNamesLower = new Set(installedCatalog.map((f) => f.family.toLowerCase()));
  const extraUserUi: FontPreset[] = [];
  for (const item of installedCatalog) {
    if (extraUserUi.length >= MAX_EXTRA_USER_UI_CHIPS) break;
    if (item.monospace || item.symbol_only) continue;
    if (item.source === "system") continue;
    const lower = item.family.toLowerCase();
    if (baseKeys.has(lower)) continue;
    if (lower.endsWith(" condensed")) {
      const base = lower.slice(0, -" condensed".length);
      if (allNamesLower.has(base)) continue;
    }
    extraUserUi.push({ label: item.family, value: item.family });
  }

  const defaultPreset = UI_FONT_PRESETS[0];
  const rest = UI_FONT_PRESETS.slice(1);
  const installedCurated = rest.filter((p) =>
    installedLowerSet.has(p.value.toLowerCase()),
  );
  const uninstalledCurated = rest.filter(
    (p) => !installedLowerSet.has(p.value.toLowerCase()),
  );

  return [defaultPreset, ...installedCurated, ...extraUserUi, ...uninstalledCurated];
}

function filterFontSuggestions(
  catalog: readonly InstalledFontInfo[],
  query: string,
  preferMonospace: boolean,
): InstalledFontInfo[] {
  const usable = catalog.filter((f) => !f.symbol_only);
  if (usable.length === 0) return [];

  const q = query.trim().toLowerCase();
  if (!q) {
    if (preferMonospace) {
      return usable
        .filter((f) => f.monospace)
        .sort((a, b) => {
          const aUser = a.source === "system" ? 1 : 0;
          const bUser = b.source === "system" ? 1 : 0;
          if (aUser !== bUser) return aUser - bUser;
          return a.family.localeCompare(b.family);
        })
        .slice(0, MAX_SUGGESTIONS);
    }
    const curatedLower = new Set(
      CURATED_SYSTEM_UI_SUGGESTIONS.map((s) => s.toLowerCase()),
    );
    return usable
      .filter(
        (f) =>
          !f.monospace &&
          (f.source !== "system" || curatedLower.has(f.family.toLowerCase())),
      )
      .sort((a, b) => {
        const aUser = a.source === "system" ? 1 : 0;
        const bUser = b.source === "system" ? 1 : 0;
        if (aUser !== bUser) return aUser - bUser;
        return a.family.localeCompare(b.family);
      })
      .slice(0, MAX_SUGGESTIONS);
  }

  const matches = usable.filter((f) => f.family.toLowerCase().includes(q));
  matches.sort((a, b) => {
    const aStarts = a.family.toLowerCase().startsWith(q) ? 0 : 1;
    const bStarts = b.family.toLowerCase().startsWith(q) ? 0 : 1;
    if (aStarts !== bStarts) return aStarts - bStarts;
    if (preferMonospace && a.monospace !== b.monospace) {
      return a.monospace ? -1 : 1;
    }
    if (!preferMonospace && a.monospace !== b.monospace) {
      return a.monospace ? 1 : -1;
    }
    return a.family.localeCompare(b.family);
  });
  return matches.slice(0, MAX_SUGGESTIONS);
}

export function FontSettingsModal(props: FontSettingsModalProps) {
  if (!props.open) return null;
  return <FontSettingsModalInner {...props} />;
}

function FontSettingsModalInner({
  isMac = isMacPlatform(),
  onClose,
}: Omit<FontSettingsModalProps, "open">) {
  const { settings, updateSettings, resetSettings } = useFontSettings();

  const [terminalDraft, setTerminalDraft] = useState(settings.terminalFontFamily);
  const [uiDraft, setUiDraft] = useState(settings.uiFontFamily);
  const [nativeCatalog, setNativeCatalog] = useState<InstalledFontInfo[]>([]);
  const [terminalFocused, setTerminalFocused] = useState(false);
  const [uiFocused, setUiFocused] = useState(false);
  const [loadingTerminalFont, setLoadingTerminalFont] = useState(false);
  const [loadingUiFont, setLoadingUiFont] = useState(false);
  const [, setFontLoadTick] = useState(0);

  // Keep draft inputs aligned when presets or Reset Defaults change settings externally,
  // without clobbering an in-progress trailing space while the user is typing.
  useEffect(() => {
    if (sanitizeFontFamilyInput(terminalDraft) !== settings.terminalFontFamily) {
      setTerminalDraft(settings.terminalFontFamily);
    }
  }, [settings.terminalFontFamily, terminalDraft]);

  useEffect(() => {
    if (sanitizeFontFamilyInput(uiDraft) !== settings.uiFontFamily) {
      setUiDraft(settings.uiFontFamily);
    }
  }, [settings.uiFontFamily, uiDraft]);

  // Synchronous Canvas 2D fallback (used in browser/jsdom tests); augmented on mount
  // by the real native OS font catalog from Rust (`list_installed_fonts`).
  const fallbackInstalled = useMemo(() => {
    const candidates = [
      ...TERMINAL_FONT_PRESETS.map((p) => p.value),
      ...UI_FONT_PRESETS.map((p) => p.value),
    ].filter(Boolean);
    return detectInstalledFonts(candidates);
  }, []);

  useEffect(() => {
    if (!hasNativeFontBackend()) return;
    let cancelled = false;
    void fetchInstalledFonts(true).then((list) => {
      if (!cancelled && Array.isArray(list) && list.length > 0) {
        setNativeCatalog(list);
      }
    });
    return () => {
      cancelled = true;
    };
  }, []);

  // Re-render preview smoothly whenever a user-installed WKWebView FontFace finishes loading.
  useEffect(() => {
    const onLoaded = () => setFontLoadTick((n) => n + 1);
    window.addEventListener(FONT_FACE_LOADED_EVENT, onLoaded);
    return () => window.removeEventListener(FONT_FACE_LOADED_EVENT, onLoaded);
  }, []);

  const installedByLower = useMemo(() => {
    const map = new Map<string, InstalledFontInfo>();
    for (const item of nativeCatalog) {
      map.set(item.family.toLowerCase(), item);
    }
    return map;
  }, [nativeCatalog]);

  const installedLowerSet = useMemo(() => {
    const set = new Set<string>();
    for (const name of fallbackInstalled) {
      set.add(name.toLowerCase());
    }
    for (const item of nativeCatalog) {
      set.add(item.family.toLowerCase());
    }
    return set;
  }, [fallbackInstalled, nativeCatalog]);

  // Trigger FontFace loading when the selected terminal/UI font requires it on macOS.
  useEffect(() => {
    const primary = parseCustomFontFamilies(settings.terminalFontFamily)[0];
    if (!primary) {
      setLoadingTerminalFont(false);
      return;
    }
    const info = installedByLower.get(primary.toLowerCase());
    if (!info?.needs_font_face || isFontFamilyFaceLoaded(info.family)) {
      setLoadingTerminalFont(false);
      return;
    }
    let cancelled = false;
    setLoadingTerminalFont(true);
    void ensureFontFamilyLoaded(info.family).finally(() => {
      if (!cancelled) setLoadingTerminalFont(false);
    });
    return () => {
      cancelled = true;
    };
  }, [settings.terminalFontFamily, installedByLower]);

  useEffect(() => {
    const primary = parseCustomFontFamilies(settings.uiFontFamily)[0];
    if (!primary) {
      setLoadingUiFont(false);
      return;
    }
    const info = installedByLower.get(primary.toLowerCase());
    if (!info?.needs_font_face || isFontFamilyFaceLoaded(info.family)) {
      setLoadingUiFont(false);
      return;
    }
    let cancelled = false;
    setLoadingUiFont(true);
    void ensureFontFamilyLoaded(info.family).finally(() => {
      if (!cancelled) setLoadingUiFont(false);
    });
    return () => {
      cancelled = true;
    };
  }, [settings.uiFontFamily, installedByLower]);

  const terminalPresets = useMemo(
    () => buildTerminalPresetList(nativeCatalog, installedLowerSet),
    [nativeCatalog, installedLowerSet],
  );
  const uiPresets = useMemo(
    () => buildUiPresetList(nativeCatalog, installedLowerSet),
    [nativeCatalog, installedLowerSet],
  );

  const terminalSuggestions = useMemo(
    () =>
      terminalFocused
        ? filterFontSuggestions(nativeCatalog, terminalDraft, true)
        : [],
    [nativeCatalog, terminalDraft, terminalFocused],
  );
  const uiSuggestions = useMemo(
    () => (uiFocused ? filterFontSuggestions(nativeCatalog, uiDraft, false) : []),
    [nativeCatalog, uiDraft, uiFocused],
  );

  const installedMonoCount = useMemo(
    () => nativeCatalog.filter((f) => f.monospace && !f.symbol_only).length,
    [nativeCatalog],
  );

  const customTerminalPrimary = parseCustomFontFamilies(terminalDraft)[0] ?? "";
  const customTerminalInstalled =
    customTerminalPrimary.length > 0 &&
    installedLowerSet.has(customTerminalPrimary.toLowerCase());

  const customUiPrimary = parseCustomFontFamilies(uiDraft)[0] ?? "";
  const customUiInstalled =
    customUiPrimary.length > 0 &&
    installedLowerSet.has(customUiPrimary.toLowerCase());

  const isDefault = isDefaultFontSettings(settings);
  const resolvedTerminalStack = useMemo(
    () => buildTerminalFontStack(settings.terminalFontFamily, isMac),
    [settings.terminalFontFamily, isMac],
  );
  const resolvedUiStack = useMemo(
    () => buildUiFontStack(settings.uiFontFamily),
    [settings.uiFontFamily],
  );

  // Close on Escape globally while modal is open
  useEffect(() => {
    const onWindowKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onWindowKeyDown, true);
    return () => window.removeEventListener("keydown", onWindowKeyDown, true);
  }, [onClose]);

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  };

  const handleSelectTerminalPreset = (value: string) => {
    setTerminalDraft(value);
    updateSettings({ terminalFontFamily: value });
  };

  const handleSelectUiPreset = (value: string) => {
    setUiDraft(value);
    updateSettings({ uiFontFamily: value });
  };

  const handleStepFontSize = (delta: number) => {
    updateSettings((prev) => ({
      terminalFontSize: clampTerminalFontSize(prev.terminalFontSize + delta),
    }));
  };

  const handleStepLineHeight = (delta: number) => {
    updateSettings((prev) => ({
      terminalLineHeight: clampTerminalLineHeight(prev.terminalLineHeight + delta),
    }));
  };

  const handleReset = () => {
    resetSettings();
    setTerminalDraft("");
    setUiDraft("");
  };

  const mod = isMac ? "⌘" : "Ctrl+";

  return (
    <div
      className="fixed inset-0 z-[95] flex items-center justify-center bg-[var(--glass-backdrop)] p-4"
      onMouseDown={onClose}
      data-testid="font-settings-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="font-settings-title"
        data-testid="font-settings-modal"
        onKeyDown={onDialogKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[88vh] w-[660px] max-w-[95vw] flex-col overflow-hidden rounded-2xl outline-none"
      >
        {/* Header */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-edge)] px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]">
              <Type className="h-4 w-4" aria-hidden="true" />
            </div>
            <div className="min-w-0">
              <h2
                id="font-settings-title"
                className="truncate text-sm font-semibold text-[var(--gato-text)]"
              >
                Fonts &amp; Typography
              </h2>
              <p className="truncate text-[11px] text-[var(--gato-dimmed)]">
                Live-applies to all terminal panes and desktop chrome
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <kbd className="gato-kbd">{mod},</kbd>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              title="Close (Esc)"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </header>

        {/* Scrollable Body */}
        <div className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-4">
          {/* Live Side-by-Side UI + Terminal Preview Card */}
          <section aria-label="Live typography preview">
            <div className="mb-2 flex items-center justify-between">
              <span className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                Live Preview
              </span>
              <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                {settings.terminalFontSize}px · {settings.terminalLineHeight.toFixed(2)}× line height
              </span>
            </div>

            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              {/* UI Chrome Preview */}
              <div
                data-testid="font-preview-ui"
                className="rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.55)] p-3"
                style={{ fontFamily: resolvedUiStack }}
              >
                <div className="mb-1.5 flex items-center justify-between gap-2">
                  <span className="text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                    Interface Font
                  </span>
                  <span className="rounded-md bg-[rgb(var(--gato-accent-rgb)/0.16)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--gato-accent)]">
                    {loadingUiFont
                      ? "Loading…"
                      : settings.uiFontFamily || "Default"}
                  </span>
                </div>
                <div className="flex items-center gap-2">
                  <span
                    className="h-2 w-2 shrink-0 rounded-full"
                    style={{ backgroundColor: "var(--gato-running)" }}
                  />
                  <span
                    className="truncate text-[13px] font-semibold"
                    style={{ color: "var(--gato-running)" }}
                  >
                    api-refactor
                  </span>
                  <span className="ml-auto text-[11px] text-[var(--gato-dimmed)]">
                    2m14s
                  </span>
                </div>
                <p className="mt-1.5 text-[11.5px] leading-snug text-[var(--gato-dimmed)]">
                  The quick brown fox ships zero-lag workspaces with crisp clarity.
                </p>
              </div>

              {/* Terminal Preview */}
              <div
                data-testid="font-preview-terminal"
                className="overflow-hidden rounded-xl border border-[var(--glass-edge)] p-3"
                style={{
                  backgroundColor: "var(--gato-bg)",
                  fontFamily: resolvedTerminalStack,
                  fontSize: `${settings.terminalFontSize}px`,
                  lineHeight: settings.terminalLineHeight,
                }}
              >
                <div className="flex items-center gap-1.5 text-[var(--gato-running)]">
                  <span className="opacity-80">❯</span>
                  <span className="text-[var(--gato-text)]">gato status --watch</span>
                </div>
                <div className="text-[var(--gato-accent)]">
                  const ok = 0 !== O &amp;&amp; 1 !== l;
                </div>
                <div className="text-[var(--gato-waiting)]">
                  ⚡ claude · feat/fonts (+42 -8)
                </div>
              </div>
            </div>
          </section>

          {/* Terminal Font Family */}
          <section aria-labelledby="terminal-font-heading" className="space-y-2.5">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <Terminal className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                <h3
                  id="terminal-font-heading"
                  className="font-mono text-[11px] font-semibold uppercase tracking-wider text-[var(--gato-dimmed)]"
                >
                  Terminal Font Family
                </h3>
                {installedMonoCount > 0 && (
                  <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                    · {installedMonoCount} installed
                  </span>
                )}
              </div>
              {settings.terminalFontFamily && (
                <button
                  type="button"
                  onClick={() => handleSelectTerminalPreset("")}
                  className="font-mono text-[10.5px] text-[var(--gato-hint)] hover:text-[var(--gato-accent)] cursor-pointer"
                >
                  Use default
                </button>
              )}
            </div>

            <div
              className="flex flex-wrap gap-1.5"
              role="group"
              aria-label="Terminal font presets"
            >
              {terminalPresets.map((preset) => {
                const active =
                  settings.terminalFontFamily.toLowerCase() ===
                  preset.value.toLowerCase();
                const installed =
                  preset.value !== "" &&
                  installedLowerSet.has(preset.value.toLowerCase());
                return (
                  <button
                    key={preset.label}
                    type="button"
                    aria-pressed={active}
                    onClick={() => handleSelectTerminalPreset(preset.value)}
                    className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11.5px] transition-colors cursor-pointer ${
                      active
                        ? "border-[rgb(var(--gato-accent-rgb)/0.6)] bg-[rgb(var(--gato-accent-rgb)/0.2)] font-medium text-[var(--gato-text)]"
                        : "border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.45)] text-[var(--gato-dimmed)] hover:border-[rgb(var(--gato-accent-rgb)/0.35)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    {active && (
                      <Check
                        className="h-3 w-3 shrink-0 text-[var(--gato-accent)]"
                        aria-hidden="true"
                      />
                    )}
                    <span
                      style={
                        preset.value
                          ? { fontFamily: buildTerminalFontStack(preset.value, isMac) }
                          : undefined
                      }
                    >
                      {preset.label}
                    </span>
                    {installed && (
                      <span
                        data-testid={`installed-badge-${preset.value}`}
                        className="rounded-full bg-[rgb(var(--gato-running-rgb)/0.18)] px-1.5 py-[1px] font-mono text-[9px] font-medium text-[var(--gato-running)]"
                      >
                        Installed
                      </span>
                    )}
                  </button>
                );
              })}
            </div>

            <div className="relative">
              <div className="relative flex items-center">
                <label htmlFor="desktop-terminal-font-input" className="sr-only">
                  Custom terminal font family
                </label>
                <input
                  id="desktop-terminal-font-input"
                  type="text"
                  value={terminalDraft}
                  onFocus={() => setTerminalFocused(true)}
                  onBlur={() => setTerminalFocused(false)}
                  onChange={(e) => {
                    const nextVal = e.target.value;
                    setTerminalDraft(nextVal);
                    updateSettings({ terminalFontFamily: nextVal });
                  }}
                  placeholder="Custom or search installed monospace font (e.g. Maple Mono, Iosevka)…"
                  className="w-full rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.72)] py-2 pr-24 pl-3 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none transition-colors focus:border-[var(--gato-accent)]"
                />
                <div className="absolute right-2.5 flex items-center gap-1.5">
                  {loadingTerminalFont ? (
                    <span className="rounded-full bg-[rgb(var(--gato-accent-rgb)/0.16)] px-1.5 py-[1px] font-mono text-[9px] font-medium text-[var(--gato-accent)]">
                      Loading…
                    </span>
                  ) : customTerminalInstalled ? (
                    <span className="rounded-full bg-[rgb(var(--gato-running-rgb)/0.18)] px-1.5 py-[1px] font-mono text-[9px] font-medium text-[var(--gato-running)]">
                      Installed
                    </span>
                  ) : null}
                  {terminalDraft && (
                    <button
                      type="button"
                      onClick={() => handleSelectTerminalPreset("")}
                      aria-label="Clear custom terminal font"
                      className="text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  )}
                </div>
              </div>

              {terminalSuggestions.length > 0 && (
                <div
                  role="listbox"
                  aria-label="Installed monospace font suggestions"
                  data-testid="terminal-font-suggestions"
                  className="liquid-glass-menu mt-1.5 max-h-44 overflow-y-auto rounded-xl border border-[var(--glass-edge)] p-1 shadow-lg"
                >
                  {terminalSuggestions.map((item) => {
                    const selected =
                      settings.terminalFontFamily.toLowerCase() ===
                      item.family.toLowerCase();
                    return (
                      <button
                        key={item.family}
                        type="button"
                        role="option"
                        aria-selected={selected}
                        onMouseDown={(e) => {
                          e.preventDefault();
                          handleSelectTerminalPreset(item.family);
                          setTerminalFocused(false);
                        }}
                        className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer ${
                          selected
                            ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)]"
                            : "text-[var(--gato-dimmed)] hover:bg-[rgb(var(--gato-surface-rgb)/0.65)] hover:text-[var(--gato-text)]"
                        }`}
                      >
                        <span className="truncate font-mono">{item.family}</span>
                        <span className="shrink-0 font-mono text-[9.5px] text-[var(--gato-hint)]">
                          {item.source === "system" ? "System" : "User"}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </section>

          {/* Terminal Size & Line Height Sliders */}
          <section className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            {/* Terminal Font Size */}
            <div className="rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.38)] p-3">
              <div className="mb-2 flex items-center justify-between">
                <label
                  htmlFor="desktop-terminal-font-size"
                  className="font-mono text-[10.5px] font-semibold uppercase tracking-wider text-[var(--gato-dimmed)]"
                >
                  Terminal Size
                </label>
                <span
                  data-testid="terminal-font-size-value"
                  className="font-mono text-xs font-semibold tabular-nums text-[var(--gato-accent)]"
                >
                  {settings.terminalFontSize}px
                </span>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  aria-label="Decrease terminal font size"
                  disabled={settings.terminalFontSize <= MIN_TERMINAL_FONT_SIZE}
                  onClick={() => handleStepFontSize(-TERMINAL_FONT_SIZE_STEP)}
                  className="liquid-glass-pill flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                >
                  <Minus className="h-3 w-3" />
                </button>
                <input
                  id="desktop-terminal-font-size"
                  type="range"
                  min={MIN_TERMINAL_FONT_SIZE}
                  max={MAX_TERMINAL_FONT_SIZE}
                  step={TERMINAL_FONT_SIZE_STEP}
                  value={settings.terminalFontSize}
                  onChange={(e) =>
                    updateSettings({
                      terminalFontSize: Number.parseFloat(e.target.value),
                    })
                  }
                  className="min-w-0 flex-1 accent-[var(--gato-accent)] cursor-pointer"
                />
                <button
                  type="button"
                  aria-label="Increase terminal font size"
                  disabled={settings.terminalFontSize >= MAX_TERMINAL_FONT_SIZE}
                  onClick={() => handleStepFontSize(TERMINAL_FONT_SIZE_STEP)}
                  className="liquid-glass-pill flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                >
                  <Plus className="h-3 w-3" />
                </button>
              </div>
            </div>

            {/* Terminal Line Height */}
            <div className="rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.38)] p-3">
              <div className="mb-2 flex items-center justify-between">
                <label
                  htmlFor="desktop-terminal-line-height"
                  className="font-mono text-[10.5px] font-semibold uppercase tracking-wider text-[var(--gato-dimmed)]"
                >
                  Line Height
                </label>
                <span
                  data-testid="terminal-line-height-value"
                  className="font-mono text-xs font-semibold tabular-nums text-[var(--gato-accent)]"
                >
                  {settings.terminalLineHeight.toFixed(2)}
                </span>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  aria-label="Decrease terminal line height"
                  disabled={settings.terminalLineHeight <= MIN_TERMINAL_LINE_HEIGHT}
                  onClick={() => handleStepLineHeight(-TERMINAL_LINE_HEIGHT_STEP)}
                  className="liquid-glass-pill flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                >
                  <Minus className="h-3 w-3" />
                </button>
                <input
                  id="desktop-terminal-line-height"
                  type="range"
                  min={MIN_TERMINAL_LINE_HEIGHT}
                  max={MAX_TERMINAL_LINE_HEIGHT}
                  step={TERMINAL_LINE_HEIGHT_STEP}
                  value={settings.terminalLineHeight}
                  onChange={(e) =>
                    updateSettings({
                      terminalLineHeight: Number.parseFloat(e.target.value),
                    })
                  }
                  className="min-w-0 flex-1 accent-[var(--gato-accent)] cursor-pointer"
                />
                <button
                  type="button"
                  aria-label="Increase terminal line height"
                  disabled={settings.terminalLineHeight >= MAX_TERMINAL_LINE_HEIGHT}
                  onClick={() => handleStepLineHeight(TERMINAL_LINE_HEIGHT_STEP)}
                  className="liquid-glass-pill flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                >
                  <Plus className="h-3 w-3" />
                </button>
              </div>
            </div>
          </section>

          {/* UI Font Family */}
          <section aria-labelledby="ui-font-heading" className="space-y-2.5">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <Type className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                <h3
                  id="ui-font-heading"
                  className="font-mono text-[11px] font-semibold uppercase tracking-wider text-[var(--gato-dimmed)]"
                >
                  UI Font Family
                </h3>
              </div>
              {settings.uiFontFamily && (
                <button
                  type="button"
                  onClick={() => handleSelectUiPreset("")}
                  className="font-mono text-[10.5px] text-[var(--gato-hint)] hover:text-[var(--gato-accent)] cursor-pointer"
                >
                  Use default
                </button>
              )}
            </div>

            <div
              className="flex flex-wrap gap-1.5"
              role="group"
              aria-label="UI font presets"
            >
              {uiPresets.map((preset) => {
                const active =
                  settings.uiFontFamily.toLowerCase() ===
                  preset.value.toLowerCase();
                const installed =
                  preset.value !== "" &&
                  installedLowerSet.has(preset.value.toLowerCase());
                return (
                  <button
                    key={preset.label}
                    type="button"
                    aria-pressed={active}
                    onClick={() => handleSelectUiPreset(preset.value)}
                    className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11.5px] transition-colors cursor-pointer ${
                      active
                        ? "border-[rgb(var(--gato-accent-rgb)/0.6)] bg-[rgb(var(--gato-accent-rgb)/0.2)] font-medium text-[var(--gato-text)]"
                        : "border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.45)] text-[var(--gato-dimmed)] hover:border-[rgb(var(--gato-accent-rgb)/0.35)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    {active && (
                      <Check
                        className="h-3 w-3 shrink-0 text-[var(--gato-accent)]"
                        aria-hidden="true"
                      />
                    )}
                    <span
                      style={
                        preset.value
                          ? { fontFamily: buildUiFontStack(preset.value) }
                          : undefined
                      }
                    >
                      {preset.label}
                    </span>
                    {installed && (
                      <span
                        data-testid={`installed-badge-${preset.value}`}
                        className="rounded-full bg-[rgb(var(--gato-running-rgb)/0.18)] px-1.5 py-[1px] font-mono text-[9px] font-medium text-[var(--gato-running)]"
                      >
                        Installed
                      </span>
                    )}
                  </button>
                );
              })}
            </div>

            <div className="relative">
              <div className="relative flex items-center">
                <label htmlFor="desktop-ui-font-input" className="sr-only">
                  Custom UI font family
                </label>
                <input
                  id="desktop-ui-font-input"
                  type="text"
                  value={uiDraft}
                  onFocus={() => setUiFocused(true)}
                  onBlur={() => setUiFocused(false)}
                  onChange={(e) => {
                    const nextVal = e.target.value;
                    setUiDraft(nextVal);
                    updateSettings({ uiFontFamily: nextVal });
                  }}
                  placeholder="Custom or search installed UI font (e.g. Helvetica Neue, Fira Sans)…"
                  className="w-full rounded-xl border border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.72)] py-2 pr-24 pl-3 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none transition-colors focus:border-[var(--gato-accent)]"
                />
                <div className="absolute right-2.5 flex items-center gap-1.5">
                  {loadingUiFont ? (
                    <span className="rounded-full bg-[rgb(var(--gato-accent-rgb)/0.16)] px-1.5 py-[1px] font-mono text-[9px] font-medium text-[var(--gato-accent)]">
                      Loading…
                    </span>
                  ) : customUiInstalled ? (
                    <span className="rounded-full bg-[rgb(var(--gato-running-rgb)/0.18)] px-1.5 py-[1px] font-mono text-[9px] font-medium text-[var(--gato-running)]">
                      Installed
                    </span>
                  ) : null}
                  {uiDraft && (
                    <button
                      type="button"
                      onClick={() => handleSelectUiPreset("")}
                      aria-label="Clear custom UI font"
                      className="text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  )}
                </div>
              </div>

              {uiSuggestions.length > 0 && (
                <div
                  role="listbox"
                  aria-label="Installed UI font suggestions"
                  data-testid="ui-font-suggestions"
                  className="liquid-glass-menu mt-1.5 max-h-44 overflow-y-auto rounded-xl border border-[var(--glass-edge)] p-1 shadow-lg"
                >
                  {uiSuggestions.map((item) => {
                    const selected =
                      settings.uiFontFamily.toLowerCase() ===
                      item.family.toLowerCase();
                    return (
                      <button
                        key={item.family}
                        type="button"
                        role="option"
                        aria-selected={selected}
                        onMouseDown={(e) => {
                          e.preventDefault();
                          handleSelectUiPreset(item.family);
                          setUiFocused(false);
                        }}
                        className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer ${
                          selected
                            ? "bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)]"
                            : "text-[var(--gato-dimmed)] hover:bg-[rgb(var(--gato-surface-rgb)/0.65)] hover:text-[var(--gato-text)]"
                        }`}
                      >
                        <span className="truncate">{item.family}</span>
                        <span className="shrink-0 font-mono text-[9.5px] text-[var(--gato-hint)]">
                          {item.source === "system" ? "System" : "User"}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </section>
        </div>

        {/* Footer */}
        <footer className="flex shrink-0 items-center justify-between gap-3 border-t border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.4)] px-5 py-3">
          <button
            type="button"
            onClick={handleReset}
            disabled={isDefault}
            className="liquid-glass-pill inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
          >
            <RotateCcw className="h-3.5 w-3.5" />
            <span>Reset defaults</span>
          </button>

          <div className="flex items-center gap-3">
            <span className="hidden items-center gap-1.5 font-mono text-[10px] text-[var(--gato-hint)] sm:inline-flex">
              <kbd className="gato-kbd">{mod}+/-</kbd>
              <span>zoom</span>
              <span className="opacity-50">·</span>
              <span>saved automatically</span>
            </span>
            <button
              type="button"
              onClick={onClose}
              className="inline-flex items-center rounded-xl bg-[var(--gato-accent)] px-3.5 py-1.5 text-xs font-semibold text-[var(--gato-bg)] shadow-sm transition-opacity hover:opacity-90 cursor-pointer"
            >
              Done
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}

export default FontSettingsModal;
