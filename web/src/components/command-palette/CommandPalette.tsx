import { type KeyboardEvent as ReactKeyboardEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Command, defaultFilter } from "cmdk";
import { X } from "lucide-react";
import { StatusGlyph } from "../StatusGlyph";
import { CheatOverlay } from "./CheatOverlay";
import { GROUP_ORDER, TAB_ORDER, type PaletteTab } from "./groups";
import type { CommandAction, CommandActionGroup } from "./types";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { isMobileViewportRootLocked } from "../../hooks/useMobileViewportLock";
import { matchCheat, type CheatEffect } from "../../lib/cheats";
import { mobileComposerBottomStyle } from "../../lib/mobileComposerLayout";
import { isIOS, isStandalone } from "../../lib/platform";
import { reportInfo } from "../../lib/toastBus";

const SHEET_DISMISS_DRAG_PX = 56;
const LIST_BLUR_DRAG_PX = 14;

// The cmdk item value: id plus the searchable text. Kept in one place so the
// pre-filter that drives tab/count visibility and the <Command.Item value=...>
// that cmdk actually scores stay in sync.
function actionValue(a: CommandAction): string {
  return `${a.id} ${[a.title, a.subtitle ?? "", ...(a.keywords ?? [])].join(" ")}`;
}

// cmdk's fuzzy scorer keeps any nonzero score, but a short query like "test"
// scatter-matches across a row's id + keywords (t·e·s·t picked from
// "acTion nEw seSsion sTart") for a tiny ~0.15 score, surfacing unrelated
// rows. Real substring / prefix / acronym hits score ~0.9+, so require a
// floor well above the scatter band. Tune here if legitimate fuzzy matches
// start dropping.
const MIN_SCORE = 0.3;

// The single scoring predicate for a row against the current query, used both
// to pre-filter groups (tab/count visibility) and as the <Command> filter so
// the two never disagree. Conversation hits are matched server-side by content
// the client text lacks, so force-keep them; an empty query keeps everything.
function scoreValue(value: string, search: string): number {
  if (value.startsWith("conversation:")) return 1;
  if (!search) return 1;
  const score = defaultFilter!(value, search) ?? 0;
  return score >= MIN_SCORE ? score : 0;
}

interface Props {
  open: boolean;
  onClose: () => void;
  actions: CommandAction[];
  /** Called with the current search text (debounced upstream) so the host
   *  can run an async conversation-content search. */
  onSearchChange?: (query: string) => void;
  /** True while a conversation-content search is in flight; renders a
   *  spinner row in the Conversations group. */
  searching?: boolean;
}

export function CommandPalette({ open, onClose, actions, onSearchChange, searching }: Props) {
  const inputRef = useRef<HTMLInputElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const sheetRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const dragStartYRef = useRef<number | null>(null);
  const dragStartXRef = useRef<number | null>(null);
  const dragDeltaYRef = useRef(0);
  const listTouchStartYRef = useRef<number | null>(null);
  const listBlurredRef = useRef(false);
  const [search, setSearch] = useState("");
  const { isMobile, keyboardOpen, keyboardHeight, iosPwaAccessoryOverlap } = useMobileKeyboard();
  const effectiveAccessoryOverlap =
    iosPwaAccessoryOverlap ?? (keyboardOpen && isIOS() && isStandalone() && keyboardHeight === 0);
  const mobileInputBarStyle = isMobile
    ? mobileComposerBottomStyle({
        keyboardOpen,
        keyboardHeight,
        rootLockedToVisualViewport: isMobileViewportRootLocked(),
        iosPwaAccessoryOverlap: effectiveAccessoryOverlap,
      })
    : undefined;
  // JetBrains "Search Everywhere"-style tabs: "All" shows every group (the
  // default flat view), a category tab scopes the list to one group.
  const [activeTab, setActiveTab] = useState<PaletteTab>("All");
  // Active easter-egg effect plus a monotonic id so retyping the same cheat
  // replays the animation (the id is the overlay's React key).
  const [cheat, setCheat] = useState<{ effect: CheatEffect; id: number } | null>(null);

  // A full-string match on a known Age of Empires cheat code fires a toast and
  // a one-off visual, then clears the input. Anything else is a normal search.
  const handleSearchChange = (value: string) => {
    const hit = matchCheat(value);
    if (hit) {
      reportInfo(hit.toast);
      setCheat((prev) => ({ effect: hit.effect, id: (prev?.id ?? 0) + 1 }));
      setSearch("");
      onSearchChange?.("");
      return;
    }
    setSearch(value);
    onSearchChange?.(value);
  };

  // Capture the launcher before moving focus into the palette, then restore
  // it on close so Esc / backdrop-close return keyboard users to where they
  // were instead of dropping focus on <body>. autoFocus cannot restore focus,
  // and capturing in a post-commit effect would already see the input.
  useEffect(() => {
    if (!open) return;
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    const t = setTimeout(() => inputRef.current?.focus(), 0);
    return () => {
      clearTimeout(t);
      const prev = previousFocusRef.current;
      if (prev?.isConnected) prev.focus();
    };
  }, [open]);

  // Controlled input keeps its value across open/close, so reset it when the
  // palette closes; also drop any in-flight cheat so reopening does not replay
  // the last one. Adjusting during render on the open->closed edge is the
  // React-recommended pattern, no effect needed.
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (!open) {
      setSearch("");
      setCheat(null);
      setActiveTab("All");
    }
  }

  // Stable so the overlay's cleanup timer is not reset by unrelated re-renders
  // (e.g. the user typing again while an effect is still on screen).
  const clearCheat = useCallback(() => setCheat(null), []);

  // 1:1 finger-tracked swipe-down dismissal on mobile (< md) from the drag
  // handle or whenever the results list is scrolled to top.
  const handleSheetTouchStart = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (e.touches.length !== 1) return;
    const t = e.touches[0];
    if (!t) return;
    const target = e.target instanceof HTMLElement ? e.target : null;
    const inList = Boolean(listRef.current && target && listRef.current.contains(target));
    if (inList && listRef.current && listRef.current.scrollTop > 0) return;
    dragStartYRef.current = t.clientY;
    dragStartXRef.current = t.clientX;
    dragDeltaYRef.current = 0;
  }, []);

  const handleSheetTouchMove = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    const startY = dragStartYRef.current;
    const startX = dragStartXRef.current;
    if (startY === null || startX === null || e.touches.length !== 1) return;
    const t = e.touches[0];
    if (!t) return;
    const dy = t.clientY - startY;
    const dx = Math.abs(t.clientX - startX);
    if (dragDeltaYRef.current === 0 && (dy <= 0 || dx > dy)) {
      if (dy < -8 || dx > 12) {
        dragStartYRef.current = null;
        dragStartXRef.current = null;
      }
      return;
    }
    const clampedDy = Math.max(0, dy);
    dragDeltaYRef.current = clampedDy;
    const sheet = sheetRef.current;
    if (sheet) {
      sheet.style.transition = "none";
      sheet.style.willChange = "transform";
      sheet.style.transform = clampedDy > 0 ? `translate3d(0, ${clampedDy}px, 0)` : "";
    }
  }, []);

  const handleSheetTouchEnd = useCallback(() => {
    if (dragStartYRef.current === null) return;
    const dy = dragDeltaYRef.current;
    dragStartYRef.current = null;
    dragStartXRef.current = null;
    dragDeltaYRef.current = 0;
    const sheet = sheetRef.current;
    if (dy >= SHEET_DISMISS_DRAG_PX) {
      if (sheet) {
        sheet.style.willChange = "";
        sheet.style.transform = "";
        sheet.style.transition = "";
      }
      inputRef.current?.blur();
      onClose();
      return;
    }
    if (sheet && dy > 0) {
      sheet.style.transition = "transform 220ms var(--ease-ios-spring, cubic-bezier(0.22, 1, 0.36, 1))";
      sheet.style.transform = "translate3d(0, 0, 0)";
      sheet.style.willChange = "";
    }
  }, [onClose]);

  const handleListTouchStart = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (e.touches.length !== 1) return;
    listTouchStartYRef.current = e.touches[0]?.clientY ?? null;
    listBlurredRef.current = false;
  }, []);

  const handleListTouchMove = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (listBlurredRef.current || listTouchStartYRef.current === null || e.touches.length !== 1) return;
    const y = e.touches[0]?.clientY;
    if (y !== undefined && Math.abs(y - listTouchStartYRef.current) > LIST_BLUR_DRAG_PX) {
      listBlurredRef.current = true;
      inputRef.current?.blur();
    }
  }, []);

  const handleListTouchEnd = useCallback(() => {
    listTouchStartYRef.current = null;
    listBlurredRef.current = false;
  }, []);

  // Group only the rows that survive cmdk's search filter, and memoize their
  // scores once so `<Command filter>` doesn't re-run `defaultFilter` on every
  // row a second time. Skip all work while closed.
  const { grouped, scoreMap } = useMemo(() => {
    const map = new Map<CommandActionGroup, CommandAction[]>();
    const scores = new Map<string, number>();
    for (const g of GROUP_ORDER) map.set(g, []);
    if (!open) return { grouped: map, scoreMap: scores };
    for (const a of actions) {
      const arr = map.get(a.group);
      if (!arr) continue;
      const val = actionValue(a);
      const score = scoreValue(val, search);
      if (score > 0) {
        arr.push(a);
        scores.set(val, score);
      }
    }
    return { grouped: map, scoreMap: scores };
  }, [open, actions, search]);

  // Tabs to render: "All" always, plus any group that has rows for the current
  // query. The Conversations tab also shows while a content search is in
  // flight so it is reachable before the first hit lands.
  const tabs = useMemo(
    () =>
      TAB_ORDER.filter(
        (t) => t === "All" || (grouped.get(t)?.length ?? 0) > 0 || (t === "Conversations" && !!searching),
      ),
    [grouped, searching],
  );

  // The active tab can go stale when the query changes out from under it (its
  // group emptied). Fall back to "All" rather than render an empty scope.
  if (activeTab !== "All" && !tabs.includes(activeTab)) setActiveTab("All");

  const visibleGroups = activeTab === "All" ? GROUP_ORDER : [activeTab];
  const visibleCount = visibleGroups.reduce((n, g) => n + (grouped.get(g)?.length ?? 0), 0);

  if (!open) return null;

  const run = (action: CommandAction) => {
    onClose();
    queueMicrotask(() => action.perform());
  };

  // Tab / Shift+Tab cycle the scope tabs (JetBrains mirror). preventDefault so
  // the key does not move focus out of the input or type into it.
  const cycleTab = (dir: 1 | -1) => {
    if (tabs.length < 3) return;
    const i = tabs.indexOf(activeTab);
    const next = tabs[(i + dir + tabs.length) % tabs.length];
    if (next) setActiveTab(next);
  };

  const onKeyDown = (e: ReactKeyboardEvent) => {
    if (e.key !== "Tab") return;
    e.preventDefault();
    cycleTab(e.shiftKey ? -1 : 1);
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Command palette"
      className="fixed inset-x-0 z-[60] flex items-end md:items-start justify-center bg-black/75 md:bg-black/80 backdrop-blur-sm animate-fade-in md:pt-[15vh] md:px-3 overscroll-none"
      style={{ top: "var(--mobile-vv-top, 0px)", height: "var(--mobile-vv-height, 100%)" }}
      onClick={onClose}
      onKeyDown={onKeyDown}
      data-no-swipe-drawer="true"
      data-testid="command-palette-backdrop"
    >
      <div
        ref={sheetRef}
        onTouchStart={handleSheetTouchStart}
        onTouchMove={handleSheetTouchMove}
        onTouchEnd={handleSheetTouchEnd}
        onTouchCancel={handleSheetTouchEnd}
        onClick={(e) => e.stopPropagation()}
        data-testid="command-palette-sheet"
        className={`flex w-full max-w-[600px] max-h-[86%] md:max-h-none flex-col bg-surface-850 md:bg-surface-800 border-t md:border border-surface-700/50 rounded-t-2xl md:rounded-lg shadow-2xl overflow-hidden ${
          isMobile ? "animate-sheet-up" : "animate-slide-up"
        } overscroll-contain pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)] md:pl-0 md:pr-0`}
      >
        <Command
          label="Command palette"
          loop
          filter={(value, searchText) => {
            const cached = scoreMap.get(value);
            if (cached !== undefined) return cached;
            return scoreValue(value, searchText);
          }}
          className="flex min-h-0 flex-1 flex-col overflow-hidden"
        >
          {/* Mobile-only swipe-down drag handle */}
          <div
            data-testid="command-palette-drag-handle"
            className="order-1 md:hidden flex shrink-0 justify-center pt-2.5 pb-1"
          >
            <span className="h-1 w-10 rounded-full bg-surface-500/55" aria-hidden="true" />
          </div>

          {/* Search input: bottom-anchored on mobile (< md) right above thumb/keyboard, top-anchored on desktop (md+) */}
          <div
            data-testid="command-palette-input-bar"
            className="order-4 md:order-1 shrink-0 flex items-center gap-2 px-3.5 md:px-4 pt-2 md:py-0 md:h-12 border-t md:border-t-0 md:border-b border-surface-700/50 bg-surface-900/60 md:bg-transparent"
            style={mobileInputBarStyle}
          >
            <svg
              width="16"
              height="16"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="text-text-muted shrink-0"
            >
              <circle cx="11" cy="11" r="7" />
              <line x1="21" y1="21" x2="16.65" y2="16.65" />
            </svg>
            <Command.Input
              ref={inputRef}
              value={search}
              onValueChange={handleSearchChange}
              placeholder="Search actions, sessions, settings…"
              className="flex-1 min-w-0 bg-transparent py-2 md:py-0 outline-none text-[16px] md:text-[15px] text-text-primary placeholder:text-text-muted"
            />
            {search.length > 0 && (
              <button
                type="button"
                onClick={() => handleSearchChange("")}
                aria-label="Clear search"
                className="md:hidden mobile-tap grid size-8 shrink-0 place-items-center rounded-lg text-text-muted active:bg-surface-700 cursor-pointer"
              >
                <X className="h-4 w-4" aria-hidden="true" />
              </button>
            )}
            <button
              type="button"
              onClick={onClose}
              className="md:hidden mobile-tap min-h-[36px] shrink-0 rounded-lg px-2.5 text-sm font-medium text-brand-400 active:bg-surface-800 cursor-pointer"
            >
              Cancel
            </button>
            <kbd className="hidden md:inline-block font-mono text-[10px] px-1.5 py-0.5 rounded bg-surface-900 border border-surface-700 text-text-muted">
              esc
            </kbd>
          </div>

          {tabs.length > 2 && (
            <div
              role="tablist"
              aria-label="Result categories"
              className="order-3 md:order-2 shrink-0 flex items-center gap-1.5 md:gap-1 px-3 md:px-2 py-1.5 md:py-0 md:h-9 border-t md:border-t-0 md:border-b border-surface-700/50 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
            >
              {tabs.map((tab) => (
                <button
                  key={tab}
                  type="button"
                  role="tab"
                  aria-selected={activeTab === tab}
                  onClick={() => setActiveTab(tab)}
                  className={`mobile-tap shrink-0 min-h-[34px] md:min-h-0 px-3 md:px-2.5 py-1 rounded-full md:rounded text-xs font-medium cursor-pointer ${
                    activeTab === tab
                      ? "bg-brand-600/20 text-brand-300 ring-1 ring-brand-500/40 md:ring-0 md:bg-surface-700 md:text-text-bright"
                      : "bg-surface-800 md:bg-transparent text-text-muted hover:text-text-primary hover:bg-surface-700/50"
                  }`}
                >
                  {tab}
                </button>
              ))}
              <span className="hidden md:block flex-1" />
              <kbd className="hidden md:inline-block font-mono text-[10px] px-1.5 py-0.5 rounded bg-surface-900 border border-surface-700 text-text-muted">
                tab
              </kbd>
            </div>
          )}

          <Command.List
            ref={listRef}
            onTouchStart={handleListTouchStart}
            onTouchMove={handleListTouchMove}
            onTouchEnd={handleListTouchEnd}
            onTouchCancel={handleListTouchEnd}
            className="order-2 md:order-3 flex-1 min-h-0 max-h-[54vh] md:max-h-[50vh] overflow-y-auto overscroll-contain p-1.5 md:p-1 [-webkit-overflow-scrolling:touch]"
          >
            <Command.Empty className="px-4 py-8 text-center text-sm text-text-muted">No matches</Command.Empty>

            {visibleGroups.map((groupName) => {
              const items = grouped.get(groupName) ?? [];
              // The Conversations group still renders while a content search
              // is in flight, so the spinner replaces a premature "No matches".
              const showSpinner = groupName === "Conversations" && !!searching;
              if (items.length === 0 && !showSpinner) return null;
              return (
                <Command.Group
                  key={groupName}
                  heading={groupName}
                  className="mb-1 [&_[cmdk-group-heading]]:px-3 [&_[cmdk-group-heading]]:pt-2 [&_[cmdk-group-heading]]:pb-1 [&_[cmdk-group-heading]]:text-[10px] [&_[cmdk-group-heading]]:font-mono [&_[cmdk-group-heading]]:uppercase [&_[cmdk-group-heading]]:tracking-wider [&_[cmdk-group-heading]]:text-text-muted"
                >
                  {showSpinner && (
                    <Command.Item
                      value="conversation:__loading__"
                      disabled
                      className="flex items-center gap-2 px-3 min-h-[44px] md:min-h-0 md:h-9 rounded-xl md:rounded-md text-sm text-text-muted"
                    >
                      <span className="h-3 w-3 shrink-0 animate-spin rounded-full border-2 border-text-muted border-t-transparent" />
                      <span>Searching conversations…</span>
                    </Command.Item>
                  )}
                  {items.map((action) => {
                    return (
                      <Command.Item
                        key={action.id}
                        value={actionValue(action)}
                        onSelect={() => run(action)}
                        className="flex items-center gap-2.5 md:gap-2 px-3 min-h-[44px] md:min-h-0 md:h-9 rounded-xl md:rounded-md cursor-pointer text-[14.5px] md:text-sm text-text-primary data-[selected=true]:bg-surface-700 data-[selected=true]:text-text-bright touch-manipulation"
                      >
                        {action.status && (
                          <span className="font-mono text-text-muted w-4 shrink-0 text-center">
                            <StatusGlyph status={action.status} createdAt={action.statusCreatedAt ?? null} />
                          </span>
                        )}
                        {action.icon && <span className="shrink-0 text-text-muted">{action.icon}</span>}
                        <span className="truncate">{action.title}</span>
                        {action.subtitle && <span className="truncate text-text-muted text-xs">{action.subtitle}</span>}
                        <span className="flex-1" />
                        {action.shortcut && (
                          <kbd className="hidden md:inline-block font-mono text-[10px] px-1.5 py-0.5 rounded bg-surface-900 border border-surface-700 text-text-muted">
                            {action.shortcut}
                          </kbd>
                        )}
                      </Command.Item>
                    );
                  })}
                </Command.Group>
              );
            })}
          </Command.List>

          <div className="hidden md:flex md:order-4 shrink-0 items-center justify-between px-4 h-8 border-t border-surface-700/50 text-[11px] font-mono text-text-muted">
            <span>↑↓ navigate · ↵ select · esc close</span>
            <span>
              {visibleCount} action{visibleCount === 1 ? "" : "s"}
            </span>
          </div>
        </Command>
      </div>
      {cheat && <CheatOverlay key={cheat.id} effect={cheat.effect} onDone={clearCheat} />}
    </div>
  );
}
