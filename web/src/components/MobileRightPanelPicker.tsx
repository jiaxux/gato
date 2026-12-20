import { memo, useCallback, useEffect, useRef } from "react";
import type { RightPanelView } from "../lib/rightPanelView";
import type { PluginPane } from "../lib/pluginPanes";

interface Entry {
  view: RightPanelView;
  label: string;
  hint: string;
}

const ENTRIES: Entry[] = [
  { view: "agent", label: "Agent terminal", hint: "The session's main view" },
  { view: "diff", label: "Diff", hint: "Changed files and review" },
  { view: "files", label: "Files", hint: "Browse project files" },
  { view: "paired", label: "Paired terminal", hint: "Host or container shell" },
];

const DISMISS_DRAG_PX = 56;

interface Props {
  open: boolean;
  active: RightPanelView;
  pluginPanes: PluginPane[];
  onSelect: (view: RightPanelView) => void;
  onClose: () => void;
}

/** Mobile-only bottom sheet that promotes the chosen view into the single
 *  full-viewport main pane (#1452). Replaces the old slide-in right-panel
 *  overlay, which collapsed the paired terminal to zero height under the
 *  soft keyboard. Animates purely via GPU-composited translate3d + opacity
 *  with interactive swipe-down dismissal for 120Hz ProMotion smoothness. */
export const MobileRightPanelPicker = memo(function MobileRightPanelPicker({
  open,
  active,
  pluginPanes,
  onSelect,
  onClose,
}: Props) {
  const sheetRef = useRef<HTMLDivElement | null>(null);
  const dragStartYRef = useRef<number | null>(null);
  const dragDeltaYRef = useRef(0);

  // Close on Escape, matching the other dismissible overlays.
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  const handleTouchStart = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (e.touches.length !== 1) return;
    const t = e.touches[0];
    if (!t) return;
    dragStartYRef.current = t.clientY;
    dragDeltaYRef.current = 0;
    const sheet = sheetRef.current;
    if (sheet) {
      sheet.style.transition = "none";
      sheet.style.willChange = "transform";
    }
  }, []);

  const handleTouchMove = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    const startY = dragStartYRef.current;
    if (startY === null || e.touches.length !== 1) return;
    const t = e.touches[0];
    if (!t) return;
    const dy = Math.max(0, t.clientY - startY);
    dragDeltaYRef.current = dy;
    const sheet = sheetRef.current;
    if (sheet) {
      sheet.style.transform = dy > 0 ? `translate3d(0, ${dy}px, 0)` : "";
    }
  }, []);

  const handleTouchEnd = useCallback(() => {
    if (dragStartYRef.current === null) return;
    const dy = dragDeltaYRef.current;
    dragStartYRef.current = null;
    dragDeltaYRef.current = 0;
    const sheet = sheetRef.current;
    if (dy >= DISMISS_DRAG_PX) {
      if (sheet) {
        sheet.style.willChange = "";
        sheet.style.transform = "";
        sheet.style.transition = "";
      }
      onClose();
      return;
    }
    if (sheet) {
      sheet.style.transition = "transform 220ms var(--ease-ios-spring, cubic-bezier(0.22, 1, 0.36, 1))";
      sheet.style.transform = "translate3d(0, 0, 0)";
      sheet.style.willChange = "";
    }
  }, [onClose]);

  if (!open) return null;
  return (
    <div
      className="md:hidden fixed inset-x-0 z-50 flex flex-col justify-end overscroll-none"
      style={{ top: "var(--mobile-vv-top, 0px)", height: "var(--mobile-vv-height, 100%)" }}
      data-no-swipe-drawer="true"
    >
      <div
        className="absolute inset-0 bg-black/55 animate-fade-in"
        onClick={onClose}
        data-testid="mobile-right-panel-picker-backdrop"
      />
      <div
        ref={sheetRef}
        onTouchStart={handleTouchStart}
        onTouchMove={handleTouchMove}
        onTouchEnd={handleTouchEnd}
        onTouchCancel={handleTouchEnd}
        className="relative bg-surface-900 border-t border-surface-700/40 rounded-t-2xl shadow-2xl animate-sheet-up overscroll-contain pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)]"
        style={{
          paddingBottom: "var(--mobile-nav-bottom-pad, max(0.5rem, calc(env(safe-area-inset-bottom, 0px) - 14px)))",
        }}
        role="dialog"
        aria-modal="true"
        aria-label="Select view"
        data-testid="mobile-right-panel-picker"
      >
        <div className="flex justify-center py-2.5">
          <div className="w-10 h-1 rounded-full bg-surface-500/50" />
        </div>
        <ul className="px-2.5 pb-2 space-y-1">
          {ENTRIES.map((entry) => {
            const isActive = entry.view === active;
            return (
              <li key={entry.view}>
                <button
                  type="button"
                  onClick={() => onSelect(entry.view)}
                  aria-current={isActive ? "true" : undefined}
                  data-testid={`mobile-right-panel-pick-${entry.view}`}
                  className={`w-full min-h-[48px] flex flex-col items-start justify-center gap-0.5 px-3.5 py-2.5 rounded-xl text-left cursor-pointer touch-manipulation transition-[background-color,transform] duration-100 active:scale-[0.99] ${
                    isActive
                      ? "bg-brand-600/15 text-brand-400 active:bg-brand-600/20"
                      : "text-text-secondary hover:bg-surface-800 active:bg-surface-800/90"
                  }`}
                >
                  <span className="text-[15px] font-medium leading-snug">{entry.label}</span>
                  <span className="text-xs text-text-dim">{entry.hint}</span>
                </button>
              </li>
            );
          })}
          {pluginPanes.map((pane) => {
            const isActive = pane.id === active;
            return (
              <li key={pane.id}>
                <button
                  type="button"
                  onClick={() => onSelect(pane.id as RightPanelView)}
                  aria-current={isActive ? "true" : undefined}
                  data-testid={`mobile-right-panel-pick-${pane.id}`}
                  className={`w-full min-h-[48px] flex flex-col items-start justify-center gap-0.5 px-3.5 py-2.5 rounded-xl text-left cursor-pointer touch-manipulation transition-[background-color,transform] duration-100 active:scale-[0.99] ${
                    isActive
                      ? "bg-brand-600/15 text-brand-400 active:bg-brand-600/20"
                      : "text-text-secondary hover:bg-surface-800 active:bg-surface-800/90"
                  }`}
                >
                  <span className="text-[15px] font-medium leading-snug">{pane.title}</span>
                  <span className="text-xs text-text-dim">Plugin</span>
                </button>
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
});
