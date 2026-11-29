import { useMemo } from "react";

import {
  DEFAULT_TERMINAL_LINE_HEIGHT,
  buildMonoFontStack,
  buildUiFontStack,
  type FontPreset,
} from "../../lib/fontConfig";

export interface FontPickerProps {
  kind: "terminal" | "ui";
  label: string;
  description: string;
  placeholder: string;
  value: string;
  onChange: (value: string) => void;
  presets: readonly FontPreset[];
  detectedFonts: readonly string[];
  inputId: string;
  datalistId: string;
  testIdPrefix: string;
  /** Preview size in px (terminal preview only). */
  previewFontSize?: number;
  /** Preview line height ratio (terminal preview only). */
  previewLineHeight?: number;
}

function normalizeMatch(value: string): string {
  return value.trim().toLowerCase();
}

export function FontPicker({
  kind,
  label,
  description,
  placeholder,
  value,
  onChange,
  presets,
  detectedFonts,
  inputId,
  datalistId,
  testIdPrefix,
  previewFontSize = 13,
  previewLineHeight = DEFAULT_TERMINAL_LINE_HEIGHT,
}: FontPickerProps) {
  const detectedSet = useMemo(() => new Set(detectedFonts.map(normalizeMatch)), [detectedFonts]);

  // Include any extra locally detected fonts (e.g., Nerd Fonts not in the top
  // curated chips) right alongside the curated presets for one-click picking.
  const allPresets = useMemo(() => {
    const seen = new Set(presets.map((p) => normalizeMatch(p.value)));
    const extra: FontPreset[] = [];
    for (const font of detectedFonts) {
      const key = normalizeMatch(font);
      if (!key || seen.has(key)) continue;
      seen.add(key);
      extra.push({ label: font, value: font, tag: /nerd|nf\b/i.test(font) ? "Nerd" : undefined });
    }
    return [...presets, ...extra];
  }, [presets, detectedFonts]);

  const activeKey = normalizeMatch(value);
  const previewStack = kind === "terminal" ? buildMonoFontStack(value) : buildUiFontStack(value);
  const isCustom = value.trim().length > 0;

  return (
    <div className="space-y-3" data-testid={`${testIdPrefix}-picker`}>
      <div className="flex items-center justify-between gap-2">
        <label htmlFor={inputId} className="block text-[13px] text-text-secondary">
          {label}
        </label>
        {isCustom && (
          <button
            type="button"
            data-testid={`${testIdPrefix}-reset`}
            onClick={() => onChange("")}
            className="text-[11px] font-mono text-text-muted hover:text-text-primary transition-colors cursor-pointer"
          >
            Reset to default
          </button>
        )}
      </div>

      <input
        id={inputId}
        type="text"
        list={datalistId}
        value={value}
        placeholder={placeholder}
        onChange={(e) => onChange(e.target.value)}
        className={`w-full bg-surface-800 border border-surface-700 rounded-md px-2.5 py-1.5 text-sm text-text-primary placeholder:text-text-dim focus:border-brand-600 focus:outline-none ${
          kind === "terminal" ? "font-mono" : ""
        }`}
      />
      <datalist id={datalistId}>
        {detectedFonts.map((f) => (
          <option key={f} value={f} />
        ))}
      </datalist>

      {/* Curated & detected quick-pick font chips */}
      <div className="flex flex-wrap gap-1.5" role="group" aria-label={`${label} presets`}>
        {allPresets.map((preset) => {
          const presetKey = normalizeMatch(preset.value);
          const isSelected = activeKey === presetKey;
          const isInstalled = preset.value !== "" && detectedSet.has(presetKey);
          const chipFont = kind === "terminal" ? buildMonoFontStack(preset.value) : buildUiFontStack(preset.value);
          return (
            <button
              key={preset.value || "__default__"}
              type="button"
              aria-pressed={isSelected}
              data-testid={`${testIdPrefix}-preset-${preset.value ? presetKey.replace(/\s+/g, "-") : "default"}`}
              onClick={() => onChange(preset.value)}
              style={{ fontFamily: chipFont }}
              className={`inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs transition-colors cursor-pointer ${
                isSelected
                  ? "border-brand-500 bg-brand-600/15 text-text-bright"
                  : "border-surface-700 bg-surface-800/70 text-text-secondary hover:border-surface-600 hover:text-text-primary"
              }`}
            >
              <span>{preset.label}</span>
              {preset.tag && (
                <span className="rounded bg-surface-700/80 px-1 py-px text-[9px] font-mono uppercase tracking-wider text-text-dim">
                  {preset.tag}
                </span>
              )}
              {isInstalled && (
                <span
                  title="Detected on this device"
                  aria-label="Installed"
                  className="inline-block h-1.5 w-1.5 rounded-full bg-status-running shrink-0"
                />
              )}
            </button>
          );
        })}
      </div>

      {/* Live Preview */}
      {kind === "terminal" ? (
        <div
          data-testid={`${testIdPrefix}-preview`}
          className="rounded-md border border-surface-700/80 p-3 overflow-x-auto"
          style={{
            background: "var(--term-bg, #1c1c1f)",
            color: "var(--term-fg, #e4e4e7)",
            fontFamily: previewStack,
            fontSize: `${previewFontSize}px`,
            lineHeight: `${previewFontSize * previewLineHeight}px`,
            fontVariantLigatures: "none",
          }}
        >
          <div className="whitespace-pre">
            <span style={{ color: "var(--color-status-running, #22c55e)" }}>~/code/gato</span>{" "}
            <span style={{ color: "var(--color-branch, #0d9488)" }}>(main)</span>{" "}
            <span style={{ color: "var(--color-brand-400, #f7b13c)" }}>$</span> git status -sb
          </div>
          <div className="whitespace-pre opacity-90">
            <span style={{ color: "var(--color-status-waiting, #fbbf24)" }}> M</span> src/fonts.ts{"  "}
            <span className="opacity-65">{"// -> != === 0O1lI {}[]"}</span>
          </div>
        </div>
      ) : (
        <div
          data-testid={`${testIdPrefix}-preview`}
          className="rounded-md border border-surface-700/80 bg-surface-850 p-3 space-y-1.5"
          style={{ fontFamily: previewStack }}
        >
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2 min-w-0">
              <span className="h-2 w-2 rounded-full bg-status-running shrink-0" />
              <span className="text-sm font-semibold text-text-primary truncate">feat/font-settings</span>
            </div>
            <span className="text-[11px] font-mono text-text-dim shrink-0">Running · 2m</span>
          </div>
          <p className="text-xs text-text-secondary leading-relaxed">
            The quick brown fox jumps over 0123456789 lazy agents — live preview applied across sidebar, modals, and
            structured conversations.
          </p>
        </div>
      )}

      <p className="text-[11px] text-text-muted">{description}</p>
    </div>
  );
}
