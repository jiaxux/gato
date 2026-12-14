/**
 * Unified Diff Stage wrapper centering on a theme-matched embedded Lazygit TUI
 * (`TerminalPane paneKind="lazygit"`) with a slim 30px solid-opaque top strip
 * featuring a segmented `[Lazygit | Patch]` mode switcher and 1-click fallback
 * to `DiffReviewPane` for inline line-comment patch reviews.
 */

import React, { memo, useCallback, useEffect, useState } from "react";
import { FileDiff, GitBranch, RotateCcw } from "lucide-react";
import type { DesktopFontSettings } from "../lib/fonts";
import type { GatoSession, ThemePalette } from "../lib/ipc";
import { DEFAULT_THEME } from "../lib/theme";
import type { NotifyFn } from "../lib/uiTypes";
import { DiffReviewPane } from "./DiffReviewPane";
import { TerminalPane } from "./TerminalPane";

export type DiffStageMode = "lazygit" | "patch";
export type FontSettings = DesktopFontSettings;

export interface DiffStagePaneProps {
  session: GatoSession;
  font?: Partial<DesktopFontSettings>;
  theme?: ThemePalette;
  active?: boolean;
  initialMode?: DiffStageMode;
  mode?: DiffStageMode;
  onModeChange?: (mode: DiffStageMode) => void;
  onFocusTerminal?: () => void;
  onOpenFile?: (path: string) => void;
  /** Compact mode forwarded to DiffReviewPane when mounted in a split pane. */
  compact?: boolean;
  /** Platform flag forwarded to TerminalPane. */
  isMac?: boolean;
  /** Toast notification callback forwarded to TerminalPane and DiffReviewPane. */
  onNotify?: NotifyFn;
  /** Callback forwarded to DiffReviewPane when review comments are sent to agent. */
  onSentToAgent?: () => void;
}

const NOOP_NOTIFY: NotifyFn = () => {};

export const DiffStagePane: React.FC<DiffStagePaneProps> = memo(({
  session,
  font: _font,
  theme,
  active = true,
  initialMode = "lazygit",
  mode,
  onModeChange,
  onFocusTerminal,
  onOpenFile: _onOpenFile,
  compact = false,
  isMac,
  onNotify,
  onSentToAgent,
}) => {
  const [internalMode, setInternalMode] = useState<DiffStageMode>(initialMode);
  const [restartNonce, setRestartNonce] = useState(0);

  // Sync uncontrolled mode if caller switches initialMode cleanly on mount/reset
  useEffect(() => {
    if (mode !== undefined) {
      setInternalMode(mode);
    }
  }, [mode]);

  const effectiveMode: DiffStageMode = mode ?? internalMode;
  const resolvedTheme = theme ?? DEFAULT_THEME;
  const resolvedNotify = onNotify ?? NOOP_NOTIFY;

  const setMode = useCallback(
    (next: DiffStageMode) => {
      if (mode === undefined) {
        setInternalMode(next);
      }
      onModeChange?.(next);
    },
    [mode, onModeChange],
  );

  const handleSwitchToPatch = useCallback(() => {
    setMode("patch");
  }, [setMode]);

  const handleRestartLazygit = useCallback(() => {
    setRestartNonce((n) => n + 1);
  }, []);

  return (
    <div
      data-testid="diff-stage-pane"
      data-diff-mode={effectiveMode}
      className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden bg-[var(--gato-bg)]"
    >
      {/* Slim 30px solid-opaque header strip */}
      <div
        data-testid="diff-stage-header"
        className="shrink-0 h-[30px] px-2.5 flex items-center justify-between gap-2 border-b border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] select-none"
      >
        <div className="flex items-center gap-2 min-w-0">
          <div
            role="group"
            aria-label="Diff view mode"
            data-testid="diff-stage-mode-switcher"
            className="inline-flex h-[22px] shrink-0 items-center rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-bg)] p-0.5"
          >
            <button
              type="button"
              data-testid="diff-stage-mode-lazygit"
              aria-pressed={effectiveMode === "lazygit"}
              onClick={() => setMode("lazygit")}
              className={`inline-flex h-[18px] items-center gap-1 rounded-full px-2 text-[11px] font-medium transition-colors cursor-pointer ${
                effectiveMode === "lazygit"
                  ? "bg-[var(--gato-active-bg)] text-[var(--gato-text)]"
                  : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <GitBranch
                className="w-3 h-3 shrink-0"
                style={{
                  color:
                    effectiveMode === "lazygit"
                      ? "var(--gato-accent)"
                      : "currentColor",
                }}
              />
              <span>Lazygit</span>
            </button>
            <button
              type="button"
              data-testid="diff-stage-mode-patch"
              aria-pressed={effectiveMode === "patch"}
              onClick={() => setMode("patch")}
              className={`inline-flex h-[18px] items-center gap-1 rounded-full px-2 text-[11px] font-medium transition-colors cursor-pointer ${
                effectiveMode === "patch"
                  ? "bg-[var(--gato-active-bg)] text-[var(--gato-text)]"
                  : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <FileDiff
                className="w-3 h-3 shrink-0"
                style={{
                  color:
                    effectiveMode === "patch"
                      ? "var(--gato-accent)"
                      : "currentColor",
                }}
              />
              <span>Patch</span>
            </button>
          </div>

          {session.branch && (
            <span
              title={`Branch: ${session.branch}`}
              className="hidden sm:inline-flex items-center truncate font-mono text-[10.5px] text-[var(--gato-dimmed)]"
            >
              {session.branch}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1 shrink-0">
          {effectiveMode === "lazygit" && (
            <button
              type="button"
              data-testid="diff-stage-restart-lazygit"
              onClick={handleRestartLazygit}
              title="Restart Lazygit"
              aria-label="Restart Lazygit"
              className="inline-flex h-[22px] items-center gap-1 rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-pill-bg)] px-2 text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <RotateCcw className="w-3 h-3 shrink-0" />
              <span>Restart</span>
            </button>
          )}
        </div>
      </div>

      {/* Active Diff Mode Content */}
      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden bg-[var(--gato-bg)]">
        {effectiveMode === "lazygit" ? (
          <TerminalPane
            session={session}
            paneKind="lazygit"
            theme={resolvedTheme}
            isMac={isMac}
            isActive={active}
            restartNonce={restartNonce}
            lazygitFallbackToPatch={handleSwitchToPatch}
            onFocus={onFocusTerminal}
            onNotify={resolvedNotify}
          />
        ) : (
          <DiffReviewPane
            session={session}
            theme={resolvedTheme}
            compact={compact}
            onNotify={resolvedNotify}
            onSentToAgent={onSentToAgent}
          />
        )}
      </div>
    </div>
  );
});

export default DiffStagePane;
