import { useMemo } from "react";

import { useWebSettings } from "../hooks/useWebSettings";
import {
  DEFAULT_TERMINAL_LINE_HEIGHT,
  MAX_TERMINAL_LINE_HEIGHT,
  MIN_TERMINAL_LINE_HEIGHT,
  TERMINAL_FONT_PRESETS,
  normalizeTerminalLineHeight,
} from "../lib/fontConfig";
import { detectInstalledFonts } from "../lib/fontDetect";
import {
  MAX_PERSISTENT_TERMINALS,
  MIN_PERSISTENT_TERMINALS,
  normalizePersistentTerminalLimit,
} from "../lib/persistentTerminals";
import { FontPicker } from "./settings/FontPicker";
import { FontSizeControl } from "./settings/FontSizeControl";

const LINE_HEIGHT_PRESETS = [1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6] as const;

export function TerminalSettings() {
  const { settings, update } = useWebSettings();
  const maxPersistentTerminals = normalizePersistentTerminalLimit(settings.maxPersistentTerminals);
  const terminalLineHeight = normalizeTerminalLineHeight(settings.terminalLineHeight);
  // Probe once per mount; the set of installed fonts doesn't change while the
  // panel is open.
  const detectedFonts = useMemo(() => detectInstalledFonts(), []);

  return (
    <div>
      <h3 className="font-mono text-sm uppercase tracking-widest text-text-muted mb-4">Terminal</h3>

      <div className="space-y-5">
        <FontSizeControl
          label="Mobile font size"
          testIdPrefix="terminal-mobile-font-size"
          value={settings.mobileFontSize}
          onChange={(value) => update({ mobileFontSize: value })}
          description="Font size for web terminal sessions on mobile devices, including tmux-backed sessions. Pinch the terminal with two fingers to zoom; the new size is saved here."
        />

        <FontSizeControl
          label="Desktop font size"
          testIdPrefix="terminal-desktop-font-size"
          value={settings.desktopFontSize}
          onChange={(value) => update({ desktopFontSize: value })}
          description="Font size for web terminal sessions on desktop, including tmux-backed sessions. Hold Ctrl and scroll over the terminal (or pinch on a trackpad) to zoom; the new size is saved here."
        />

        <FontPicker
          kind="terminal"
          label="Font family"
          description="Font for web terminal sessions and code views. Pick a preset or type any font name installed on this device. Leave blank for the bundled default. Use a Nerd Font to render powerline and icon glyphs."
          placeholder="Default (Geist Mono)"
          value={settings.terminalFontFamily}
          onChange={(terminalFontFamily) => update({ terminalFontFamily })}
          presets={TERMINAL_FONT_PRESETS}
          detectedFonts={detectedFonts}
          inputId="terminal-font-family"
          datalistId="terminal-font-options"
          testIdPrefix="terminal-font"
          previewFontSize={settings.desktopFontSize}
          previewLineHeight={terminalLineHeight}
        />

        <div>
          <div className="flex items-center justify-between gap-2 mb-2">
            <label htmlFor="terminal-line-height" className="block text-[13px] text-text-secondary">
              Line height
            </label>
            <div className="flex items-center gap-2">
              {terminalLineHeight !== DEFAULT_TERMINAL_LINE_HEIGHT && (
                <button
                  type="button"
                  data-testid="terminal-line-height-reset"
                  onClick={() => update({ terminalLineHeight: DEFAULT_TERMINAL_LINE_HEIGHT })}
                  className="text-[11px] font-mono text-text-muted hover:text-text-primary transition-colors cursor-pointer"
                >
                  Reset
                </button>
              )}
              <span
                data-testid="terminal-line-height-value"
                className="font-mono text-xs text-text-primary bg-surface-800 border border-surface-700 rounded px-1.5 py-0.5 tabular-nums"
              >
                {terminalLineHeight.toFixed(2)}
              </span>
            </div>
          </div>
          <div className="flex items-center gap-3">
            <input
              id="terminal-line-height"
              type="range"
              aria-label="Line height"
              data-testid="terminal-line-height-slider"
              min={MIN_TERMINAL_LINE_HEIGHT}
              max={MAX_TERMINAL_LINE_HEIGHT}
              step={0.05}
              value={terminalLineHeight}
              onChange={(e) => update({ terminalLineHeight: normalizeTerminalLineHeight(Number(e.target.value)) })}
              className="flex-1 accent-brand-600 h-1.5"
            />
          </div>
          <div className="flex flex-wrap gap-1.5 mt-2">
            {LINE_HEIGHT_PRESETS.map((lh) => (
              <button
                key={lh}
                type="button"
                aria-pressed={Math.abs(terminalLineHeight - lh) < 0.005}
                onClick={() => update({ terminalLineHeight: lh })}
                className={`rounded border px-2 py-0.5 text-[11px] font-mono transition-colors cursor-pointer ${
                  Math.abs(terminalLineHeight - lh) < 0.005
                    ? "border-brand-500 bg-brand-600/15 text-text-bright"
                    : "border-surface-700 bg-surface-800/70 text-text-muted hover:text-text-primary"
                }`}
              >
                {lh.toFixed(1)}
              </button>
            ))}
          </div>
          <p className="text-[11px] text-text-muted mt-1">
            Vertical spacing between terminal rows (default 1.20). Applies live across mounted terminal sessions.
          </p>
        </div>

        <div>
          <label className="flex items-center justify-between gap-3 cursor-pointer">
            <div>
              <div className="text-[13px] text-text-secondary">Auto-open keyboard on mobile</div>
              <p className="text-[11px] text-text-muted mt-1">
                Open the soft keyboard when you select a session. Turn off for monitoring-first workflows.
              </p>
            </div>
            <input
              type="checkbox"
              checked={settings.autoOpenKeyboard}
              onChange={(e) => update({ autoOpenKeyboard: e.target.checked })}
              className="accent-brand-600 w-4 h-4 shrink-0"
            />
          </label>
        </div>

        <div>
          <label htmlFor="sidebar-side" className="block text-[13px] text-text-secondary mb-2">
            Sidebar side (mobile)
          </label>
          <select
            id="sidebar-side"
            value={settings.sidebarSide}
            onChange={(e) => update({ sidebarSide: e.target.value === "right" ? "right" : "left" })}
            className="w-full bg-surface-800 border border-surface-700 rounded-md px-2 py-1 text-sm text-text-primary"
          >
            <option value="left">Left (default)</option>
            <option value="right">Right</option>
          </select>
          <p className="text-[11px] text-text-muted mt-1">
            Which edge the session sidebar slides in from on mobile. Move it to the right so the session list sits
            within thumb reach of the keyboard button. The swipe-to-open gesture is disabled while on the right. Desktop
            layout is unaffected.
          </p>
        </div>

        <div>
          <div className="space-y-3">
            <label className="flex items-center justify-between gap-3 cursor-pointer">
              <div>
                <div className="text-[13px] text-text-secondary">
                  Keep terminals alive <span className="font-mono text-[11px] text-text-muted">(Beta)</span>
                </div>
                <p className="text-[11px] text-text-muted mt-1">
                  Keep recently viewed web terminals mounted for faster switching across many sessions. Uses more
                  browser memory and keeps extra terminal connections open.
                </p>
              </div>
              <input
                type="checkbox"
                checked={settings.persistentTerminals}
                onChange={(e) => update({ persistentTerminals: e.target.checked })}
                className="accent-brand-600 w-4 h-4 shrink-0"
              />
            </label>

            {settings.persistentTerminals && (
              <div>
                <label className="block text-[13px] text-text-secondary mb-2">Terminal keep-alive limit</label>
                <div className="flex items-center gap-3">
                  <input
                    type="range"
                    min={MIN_PERSISTENT_TERMINALS}
                    max={MAX_PERSISTENT_TERMINALS}
                    step={1}
                    value={maxPersistentTerminals}
                    onChange={(e) =>
                      update({
                        maxPersistentTerminals: normalizePersistentTerminalLimit(Number(e.target.value)),
                      })
                    }
                    className="flex-1 accent-brand-600 h-1.5"
                  />
                  <input
                    type="number"
                    min={MIN_PERSISTENT_TERMINALS}
                    max={MAX_PERSISTENT_TERMINALS}
                    step={1}
                    value={maxPersistentTerminals}
                    onChange={(e) =>
                      update({
                        maxPersistentTerminals: normalizePersistentTerminalLimit(Number(e.target.value)),
                      })
                    }
                    className="bg-surface-800 border border-surface-700 rounded-md px-2 py-1 text-sm text-text-primary font-mono w-16 text-center"
                  />
                </div>
                <p className="text-[11px] text-text-muted mt-1">
                  Higher limits improve switching across large workspaces but keep more total terminal renderers,
                  sockets, and tmux attachments alive.
                </p>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
