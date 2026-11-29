import { useMemo } from "react";

import { useWebSettings } from "../../hooks/useWebSettings";
import { UI_FONT_PRESETS } from "../../lib/fontConfig";
import { UI_FONT_CANDIDATES, detectInstalledFonts } from "../../lib/fontDetect";
import { FontPicker } from "./FontPicker";

interface TypographySettingsProps {
  /** Optional jump callback to the Terminal tab for terminal font & size controls. */
  onOpenTerminalSettings?: () => void;
}

/** UI typography preferences rendered inside `Settings -> Appearance -> Theme`.
 *  Persisted via `useWebSettings` (`aoe-web-settings` + `webUiSync`) and applied
 *  live to `--font-sans` with zero page reload. */
export function TypographySettings({ onOpenTerminalSettings }: TypographySettingsProps) {
  const { settings, update } = useWebSettings();
  const detectedUiFonts = useMemo(() => detectInstalledFonts(UI_FONT_CANDIDATES), []);

  return (
    <div className="border-t border-surface-700/60 pt-6 space-y-4">
      <div className="flex items-center justify-between gap-3">
        <h3 className="font-mono text-sm uppercase tracking-widest text-text-muted">Typography</h3>
        {onOpenTerminalSettings && (
          <button
            type="button"
            onClick={onOpenTerminalSettings}
            className="text-xs text-brand-400 hover:text-brand-300 transition-colors cursor-pointer"
          >
            Terminal font &amp; size &rarr;
          </button>
        )}
      </div>

      <FontPicker
        kind="ui"
        label="UI font family"
        description="Font used for dashboard navigation, dialogs, and prose. Pick a preset or enter any font installed on this device; updates apply live without reloading."
        placeholder="Default (Geist Sans)"
        value={settings.uiFontFamily}
        onChange={(uiFontFamily) => update({ uiFontFamily })}
        presets={UI_FONT_PRESETS}
        detectedFonts={detectedUiFonts}
        inputId="ui-font-family"
        datalistId="ui-font-options"
        testIdPrefix="ui-font"
      />
    </div>
  );
}
