import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Bell, GitBranch, Home, MessageSquare, Pin, Plus, Search, Server, Settings, Sparkles, X } from "lucide-react";
import { shouldSuppressIosEdgeSwipe, useIosEdgeSwipeGuard } from "../../hooks/useIosEdgeSwipeGuard";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { isMobileViewportRootLocked } from "../../hooks/useMobileViewportLock";
import { getAgentDisplayName, getAgentIconUrl } from "../../lib/agentIcons";
import { mobileComposerBottomStyle } from "../../lib/mobileComposerLayout";
import { isIOS, isStandalone } from "../../lib/platform";
import { getRemoteMachineHost, getRemoteMachineLabel, isFederatedRemoteSession } from "../../lib/remoteSession";
import { getStatusDotClass } from "../../lib/session";
import type { SessionResponse } from "../../lib/types";
import type { MobileTab } from "./MobileBottomNav";

export interface MobileSwipeDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Disable global swipe-to-open while desktop, settings, or another modal is open. */
  swipeEnabled: boolean;
  sessions: SessionResponse[];
  /** Optional persisted manual workspace ordering from `/api/sessions`. */
  workspaceOrdering?: readonly string[];
  activeSessionId: string | null;
  activeTab: MobileTab;
  hubUnreadCount: number;
  activityBadgeCount: number;
  showHub?: boolean;
  profile?: string;
  readOnly?: boolean;
  onSelectSession: (sessionId: string) => void;
  onSelectTab: (tab: MobileTab) => void;
  onOpenAgentChat?: (sessionId: string) => void;
  onNewSession: () => void;
  onOpenSettings: () => void;
  onOpenSearch: () => void;
}

const MOBILE_BREAKPOINT = 768;
const LEFT_ZONE_PX = 72;
const LEFT_ZONE_ACTIVATE_DX = 12;
const ANYWHERE_ACTIVATE_DX = 32;
const VERTICAL_CANCEL_PX = 16;
const DRAWER_MAX_WIDTH = 320;
const OPEN_SNAP_PROGRESS = 0.32;
const CLOSE_SNAP_PROGRESS = 0.72;
const SNAP_VELOCITY_PX_MS = 0.45;

interface DrawerRemoteMachineSection {
  host: string;
  label: string;
  sessions: SessionResponse[];
}

const EMPTY_SESSION_LIST: SessionResponse[] = [];
const EMPTY_REMOTE_SECTIONS: DrawerRemoteMachineSection[] = [];

function repoBasename(path: string | null | undefined): string {
  if (!path) return "Workspace";
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  return idx >= 0 ? trimmed.slice(idx + 1) || trimmed : trimmed;
}

function workspaceIdForSession(s: SessionResponse): string {
  const repoPath = (s.main_repo_path || s.project_path).replace(/\/+$/, "");
  const base = s.branch ? `${repoPath}::${s.branch}` : `${repoPath}::__session__::${s.id}`;
  const remoteHost = getRemoteMachineHost(s);
  return remoteHost ? `remote::${remoteHost}::${base}` : base;
}

function createdAtMs(s: SessionResponse): number {
  const ms = Date.parse(s.created_at);
  return Number.isFinite(ms) ? ms : 0;
}

interface SortableDrawerSession {
  session: SessionResponse;
  pinned: number;
  workspaceRank: number;
  createdAt: number;
}

/**
 * Deterministic, fixed channel order for the mobile drawer:
 * 1. Explicitly pinned / favorited sessions first
 * 2. Persisted manual workspace ordering when available
 * 3. Immutable creation time descending (newest first, matching TUI/desktop default)
 * 4. Immutable session id ascending as final tie-breaker
 *
 * Intentionally ignores dynamic status (`Waiting`/`Running`/`Idle`),
 * `unread`, `chat_unread`, `urgent`, `last_accessed_at`, and `idle_entered_at`
 * so channels never jump around while agents work or when tapped.
 */
function compareDrawerSessions(a: SortableDrawerSession, b: SortableDrawerSession): number {
  if (a.pinned !== b.pinned) return a.pinned - b.pinned;
  if (a.workspaceRank !== b.workspaceRank) {
    return a.workspaceRank < b.workspaceRank ? -1 : 1;
  }
  if (a.createdAt !== b.createdAt) return b.createdAt - a.createdAt;
  return a.session.id.localeCompare(b.session.id);
}

function isSunk(s: SessionResponse): boolean {
  return s.trashed_at != null || s.archived_at != null || s.snoozed_until != null;
}

/**
 * Return true if the touch starts inside an element that owns horizontal gestures
 * (code blocks, tables, xterm, sliders, or explicit `data-no-swipe-drawer` guards).
 */
function shouldBlockSwipeDrawer(target: EventTarget | null): boolean {
  let el: Element | null = target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
  while (el && el !== document.body && el !== document.documentElement) {
    if (el.hasAttribute("data-no-swipe-drawer")) return true;
    const tag = el.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
    if (tag === "PRE" || tag === "CODE" || tag === "TABLE") {
      if (el.scrollWidth > el.clientWidth + 1) return true;
    }
    if (el.classList.contains("xterm") || el.classList.contains("xterm-screen")) return true;
    if (el.scrollWidth > el.clientWidth + 1) {
      const ox = window.getComputedStyle(el).overflowX;
      if ((ox === "auto" || ox === "scroll") && el.scrollLeft > 0) {
        return true;
      }
    }
    el = el.parentElement;
  }
  return false;
}

function blurActiveInput(): void {
  const active = document.activeElement;
  if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
    active.blur();
  }
}

/**
 * Slack iOS-style left slide-over menu & fast channel switcher.
 * Supports live finger-tracking swipe-right from the left side (or horizontal
 * right-swipe in body content) to open, and swipe-left / backdrop tap to close.
 */
export const MobileSwipeDrawer = memo(function MobileSwipeDrawer({
  open,
  onOpenChange,
  swipeEnabled,
  sessions,
  workspaceOrdering,
  activeSessionId,
  activeTab,
  hubUnreadCount,
  activityBadgeCount,
  showHub = true,
  profile,
  readOnly = false,
  onSelectSession,
  onSelectTab,
  onOpenAgentChat,
  onNewSession,
  onOpenSettings,
  onOpenSearch,
}: MobileSwipeDrawerProps) {
  const drawerRef = useRef<HTMLDivElement | null>(null);
  const backdropRef = useRef<HTMLDivElement | null>(null);
  const openRef = useRef(open);
  const onOpenChangeRef = useRef(onOpenChange);
  const [filter, setFilter] = useState("");
  const [showInactive, setShowInactive] = useState(false);
  useIosEdgeSwipeGuard(swipeEnabled || open);
  const { keyboardOpen, keyboardHeight, iosPwaAccessoryOverlap } = useMobileKeyboard();
  const effectiveAccessoryOverlap =
    iosPwaAccessoryOverlap ?? (keyboardOpen && isIOS() && isStandalone() && keyboardHeight === 0);
  const dockBottomStyle = mobileComposerBottomStyle({
    keyboardOpen,
    keyboardHeight,
    rootLockedToVisualViewport: isMobileViewportRootLocked(),
    iosPwaAccessoryOverlap: effectiveAccessoryOverlap,
  });

  // Scroll-to-dismiss keyboard inside drawer list
  const listTouchStartYRef = useRef<number | null>(null);
  const listDismissedRef = useRef(false);

  useEffect(() => {
    openRef.current = open;
  }, [open]);

  useEffect(() => {
    onOpenChangeRef.current = onOpenChange;
  }, [onOpenChange]);

  // Escape key closes drawer
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onOpenChange(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onOpenChange]);

  // Live finger-tracking swipe gesture: swipe right to open, swipe left to close.
  useEffect(() => {
    if (!swipeEnabled && !open) return;

    let tracking = false;
    let locked = false;
    let mode: "opening" | "closing" = "opening";
    let startX = 0;
    let startY = 0;
    let startTime = 0;
    let lastDx = 0;
    let maxAbsMove = 0;
    let startedInLeftZone = false;
    let startedOnBackdrop = false;
    let backdropTouchSuppressed = false;
    let drawerWidth = DRAWER_MAX_WIDTH;

    const clearInlineDragStyles = () => {
      const drawer = drawerRef.current;
      const backdrop = backdropRef.current;
      if (drawer) {
        drawer.style.transition = "";
        drawer.style.transform = "";
        drawer.style.willChange = "";
      }
      if (backdrop) {
        backdrop.style.transition = "";
        backdrop.style.opacity = "";
        backdrop.style.pointerEvents = "";
      }
    };

    const applyProgress = (progress: number) => {
      const clamped = Math.max(0, Math.min(1, progress));
      const drawer = drawerRef.current;
      const backdrop = backdropRef.current;
      if (drawer) {
        drawer.style.transition = "none";
        drawer.style.willChange = "transform";
        const offsetPx = (clamped - 1) * drawerWidth;
        drawer.style.transform = `translate3d(${offsetPx}px, 0, 0)`;
      }
      if (backdrop) {
        backdrop.style.transition = "none";
        backdrop.style.opacity = String(clamped);
        backdrop.style.pointerEvents = clamped > 0.05 ? "auto" : "none";
      }
    };

    const onTouchStart = (e: TouchEvent) => {
      if (window.innerWidth >= MOBILE_BREAKPOINT || e.touches.length !== 1) return;
      const t = e.touches[0];
      if (!t) return;

      const isOpen = openRef.current;
      if (!isOpen) {
        if (!swipeEnabled) return;
        if (shouldBlockSwipeDrawer(e.target)) return;
        mode = "opening";
        startedInLeftZone = t.clientX <= LEFT_ZONE_PX;
        startedOnBackdrop = false;
        backdropTouchSuppressed = false;
      } else {
        mode = "closing";
        startedInLeftZone = false;
        startedOnBackdrop = e.target === backdropRef.current;
        backdropTouchSuppressed = startedOnBackdrop && (e.defaultPrevented || shouldSuppressIosEdgeSwipe(e));
      }

      drawerWidth = drawerRef.current?.offsetWidth || Math.min(DRAWER_MAX_WIDTH, Math.round(window.innerWidth * 0.84));
      startX = t.clientX;
      startY = t.clientY;
      startTime = performance.now();
      lastDx = 0;
      maxAbsMove = 0;
      tracking = true;
      locked = false;
    };

    const onTouchMove = (e: TouchEvent) => {
      if (!tracking) return;
      if (e.touches.length !== 1) {
        if (locked) clearInlineDragStyles();
        tracking = false;
        locked = false;
        return;
      }
      const t = e.touches[0];
      if (!t) return;

      const dx = t.clientX - startX;
      const dy = t.clientY - startY;
      const absDx = Math.abs(dx);
      const absDy = Math.abs(dy);
      if (absDx > maxAbsMove) maxAbsMove = absDx;
      if (absDy > maxAbsMove) maxAbsMove = absDy;

      if (!locked) {
        if (absDy > VERTICAL_CANCEL_PX && absDy >= absDx) {
          tracking = false;
          return;
        }
        if (mode === "opening") {
          const threshold = startedInLeftZone ? LEFT_ZONE_ACTIVATE_DX : ANYWHERE_ACTIVATE_DX;
          const ratio = startedInLeftZone ? 1.35 : 1.5;
          if (dx > threshold && dx > absDy * ratio) {
            locked = true;
            blurActiveInput();
          } else if (dx < -14) {
            tracking = false;
            return;
          } else {
            return;
          }
        } else {
          // Closing: swipe left
          if (dx < -14 && absDx > absDy * 1.25) {
            locked = true;
            blurActiveInput();
          } else if (dx > 18) {
            tracking = false;
            return;
          } else {
            return;
          }
        }
      }

      if (e.cancelable) e.preventDefault();
      lastDx = dx;
      const progress = mode === "opening" ? dx / drawerWidth : 1 + dx / drawerWidth;
      applyProgress(progress);
    };

    const onTouchEnd = (e: TouchEvent) => {
      if (!tracking) return;
      const wasLocked = locked;
      const elapsed = Math.max(1, performance.now() - startTime);
      const velocity = lastDx / elapsed;
      tracking = false;
      locked = false;

      if (!wasLocked) {
        // When a tap lands on the far-right 24px strip of the backdrop, the iOS
        // edge guard cancels `touchstart` (which suppresses the synthetic click);
        // close the drawer cleanly on stationary touchend instead.
        if (
          e.type === "touchend" &&
          startedOnBackdrop &&
          backdropTouchSuppressed &&
          maxAbsMove < 10 &&
          openRef.current
        ) {
          onOpenChangeRef.current(false);
        }
        return;
      }

      const progress = mode === "opening" ? lastDx / drawerWidth : 1 + lastDx / drawerWidth;
      const shouldOpen =
        mode === "opening"
          ? progress >= OPEN_SNAP_PROGRESS || velocity >= SNAP_VELOCITY_PX_MS
          : !(progress <= CLOSE_SNAP_PROGRESS || velocity <= -SNAP_VELOCITY_PX_MS);

      clearInlineDragStyles();
      if (shouldOpen !== openRef.current) {
        if (shouldOpen) blurActiveInput();
        onOpenChangeRef.current(shouldOpen);
      }
    };

    window.addEventListener("touchstart", onTouchStart, { passive: true });
    window.addEventListener("touchmove", onTouchMove, { passive: false });
    window.addEventListener("touchend", onTouchEnd, { passive: true });
    window.addEventListener("touchcancel", onTouchEnd, { passive: true });
    return () => {
      clearInlineDragStyles();
      window.removeEventListener("touchstart", onTouchStart);
      window.removeEventListener("touchmove", onTouchMove);
      window.removeEventListener("touchend", onTouchEnd);
      window.removeEventListener("touchcancel", onTouchEnd);
    };
  }, [swipeEnabled, open]);

  const { localActiveList, remoteActiveSections, inactiveList } = useMemo(() => {
    // Skip O(N log N) filtering & timestamp parsing while the drawer is closed
    // so 3s fleet polls cost zero work offscreen.
    if (!open) {
      return {
        localActiveList: EMPTY_SESSION_LIST,
        remoteActiveSections: EMPTY_REMOTE_SECTIONS,
        inactiveList: EMPTY_SESSION_LIST,
      };
    }
    const q = filter.trim().toLowerCase();
    const workspaceRankMap =
      workspaceOrdering && workspaceOrdering.length > 0
        ? new Map(workspaceOrdering.map((id, idx) => [id, idx] as const))
        : null;
    const localActive: SortableDrawerSession[] = [];
    const remoteActiveByHost = new Map<string, { host: string; label: string; entries: SortableDrawerSession[] }>();
    const inactive: SortableDrawerSession[] = [];

    for (const s of sessions) {
      if (isSunk(s)) continue;
      if (q) {
        const remoteLabel = getRemoteMachineLabel(s) ?? "";
        const remoteHost = getRemoteMachineHost(s) ?? "";
        const hay =
          `${s.title} ${repoBasename(s.main_repo_path || s.project_path)} ${s.branch ?? ""} ${s.tool} ${s.ssh_host ?? ""} ${remoteLabel} ${remoteHost}`.toLowerCase();
        if (!hay.includes(q)) continue;
      }
      const entry: SortableDrawerSession = {
        session: s,
        pinned: s.pinned_at != null || s.favorited ? 0 : 1,
        workspaceRank: workspaceRankMap ? (workspaceRankMap.get(workspaceIdForSession(s)) ?? Infinity) : Infinity,
        createdAt: createdAtMs(s),
      };
      if (s.status === "Stopped" || s.status === "Error") {
        inactive.push(entry);
      } else if (isFederatedRemoteSession(s)) {
        const host = getRemoteMachineHost(s) ?? "remote";
        const label = getRemoteMachineLabel(s) ?? host;
        let group = remoteActiveByHost.get(host);
        if (!group) {
          group = { host, label, entries: [] };
          remoteActiveByHost.set(host, group);
        }
        group.entries.push(entry);
      } else {
        localActive.push(entry);
      }
    }

    localActive.sort(compareDrawerSessions);
    inactive.sort(compareDrawerSessions);
    const remoteSections: DrawerRemoteMachineSection[] = Array.from(remoteActiveByHost.values())
      .sort((a, b) => a.label.localeCompare(b.label) || a.host.localeCompare(b.host))
      .map((group) => {
        group.entries.sort(compareDrawerSessions);
        return {
          host: group.host,
          label: group.label,
          sessions: group.entries.map((entry) => entry.session),
        };
      });

    return {
      localActiveList: localActive.map((entry) => entry.session),
      remoteActiveSections: remoteSections,
      inactiveList: inactive.map((entry) => entry.session),
    };
  }, [open, sessions, filter, workspaceOrdering]);

  const handleClose = useCallback(() => onOpenChange(false), [onOpenChange]);

  const handlePickSession = useCallback(
    (id: string) => {
      onOpenChange(false);
      onSelectSession(id);
    },
    [onOpenChange, onSelectSession],
  );

  const handlePickTab = useCallback(
    (tab: MobileTab) => {
      onOpenChange(false);
      onSelectTab(tab);
    },
    [onOpenChange, onSelectTab],
  );

  const handlePickAgentChat = useMemo(
    () =>
      onOpenAgentChat
        ? (id: string) => {
            onOpenChange(false);
            onOpenAgentChat(id);
          }
        : undefined,
    [onOpenChange, onOpenAgentChat],
  );

  const handleListTouchStart = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (e.touches.length !== 1) return;
    listTouchStartYRef.current = e.touches[0]?.clientY ?? null;
    listDismissedRef.current = false;
  }, []);

  const handleListTouchMove = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (listDismissedRef.current || listTouchStartYRef.current === null || e.touches.length !== 1) return;
    const y = e.touches[0]?.clientY;
    if (y === undefined) return;
    if (Math.abs(y - listTouchStartYRef.current) > 12) {
      listDismissedRef.current = true;
      blurActiveInput();
    }
  }, []);

  const handleListTouchEnd = useCallback(() => {
    listTouchStartYRef.current = null;
    listDismissedRef.current = false;
  }, []);

  return (
    <div className="md:hidden">
      {/* Dimmed backdrop */}
      <div
        ref={backdropRef}
        onClick={handleClose}
        aria-hidden={!open}
        data-testid="mobile-swipe-drawer-backdrop"
        className={`fixed inset-x-0 z-40 bg-black/55 transition-opacity duration-250 ease-out ${
          open ? "opacity-100 pointer-events-auto" : "opacity-0 pointer-events-none"
        }`}
        style={{
          top: "var(--mobile-vv-top, 0px)",
          height: "var(--mobile-vv-height, 100%)",
        }}
      />

      {/* Slide-over Slack channel/menu drawer */}
      <aside
        ref={drawerRef}
        role="dialog"
        aria-modal={open}
        aria-label="Workspace menu"
        aria-hidden={!open}
        inert={!open ? true : undefined}
        data-testid="mobile-swipe-drawer"
        data-open={open ? "true" : "false"}
        className={`fixed left-0 z-50 flex w-[min(84vw,320px)] flex-col bg-surface-900 border-r border-surface-700/60 shadow-2xl transition-transform duration-[260ms] [transition-timing-function:var(--ease-ios-spring,cubic-bezier(0.22,1,0.36,1))] ${
          open ? "translate-x-0" : "-translate-x-full"
        }`}
        style={{
          top: "var(--mobile-vv-top, 0px)",
          height: "var(--mobile-vv-height, 100%)",
          paddingTop: "env(safe-area-inset-top, 0px)",
          paddingLeft: "env(safe-area-inset-left, 0px)",
        }}
      >
        {/* Minimal calm workspace header (high-frequency actions live in the bottom thumb dock) */}
        <div className="shrink-0 flex items-center gap-2 border-b border-surface-700/60 px-3.5 py-2">
          <img src="/icon-192.png" alt="" width={24} height={24} className="rounded-md shrink-0" />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5">
              <span className="truncate text-[16px] font-bold text-text-bright">gato</span>
              {profile && (
                <span className="rounded bg-surface-850 px-1.5 py-0.5 font-mono text-[10px] text-text-dim border border-surface-700/60">
                  {profile}
                </span>
              )}
            </div>
          </div>
          <button
            type="button"
            onClick={handleClose}
            aria-label="Close menu"
            data-testid="mobile-swipe-drawer-close"
            className="mobile-tap grid size-9 place-items-center rounded-xl text-text-dim active:bg-surface-800 cursor-pointer"
          >
            <X className="h-5 w-5" aria-hidden="true" />
          </button>
        </div>

        {/* Scrollable channel switcher — inner justify-end rests short active lists
            naturally in the lower thumb zone while long lists scroll cleanly */}
        <div
          className="mobile-slack-scroll flex-1 min-h-0 px-2 py-2"
          onTouchStart={handleListTouchStart}
          onTouchMove={handleListTouchMove}
          onTouchEnd={handleListTouchEnd}
          onTouchCancel={handleListTouchEnd}
        >
          <div className="flex min-h-full flex-col justify-end space-y-2.5">
            {inactiveList.length > 0 && (
              <div>
                <button
                  type="button"
                  onClick={() => setShowInactive((v) => !v)}
                  className="mobile-tap flex w-full min-h-[36px] items-center justify-between rounded-lg px-2 py-1 text-[10.5px] font-semibold uppercase tracking-wider text-text-dim active:bg-surface-850 cursor-pointer"
                >
                  <span>Stopped &amp; Errors · {inactiveList.length}</span>
                  <span className="font-mono text-[11px]">{showInactive || filter.trim() ? "Hide" : "Show"}</span>
                </button>
                {(showInactive || filter.trim().length > 0) && (
                  <div className="mt-0.5 space-y-0.5">
                    {inactiveList.slice(0, 40).map((s) => (
                      <DrawerSessionRow
                        key={s.id}
                        session={s}
                        selected={s.id === activeSessionId}
                        onSelect={handlePickSession}
                        onOpenAgentChat={handlePickAgentChat}
                      />
                    ))}
                  </div>
                )}
              </div>
            )}

            {localActiveList.length > 0 && (
              <div>
                <div className="px-2 py-1 text-[10.5px] font-semibold uppercase tracking-wider text-text-dim">
                  Active channels · {localActiveList.length}
                </div>
                <div className="space-y-0.5">
                  {localActiveList.map((s) => (
                    <DrawerSessionRow
                      key={s.id}
                      session={s}
                      selected={s.id === activeSessionId}
                      onSelect={handlePickSession}
                      onOpenAgentChat={handlePickAgentChat}
                    />
                  ))}
                </div>
              </div>
            )}

            {remoteActiveSections.map((section) => (
              <div key={section.host} data-testid="mobile-drawer-remote-section" data-remote-machine={section.host}>
                <div className="flex items-center gap-1.5 px-2 py-1 text-[10.5px] font-semibold tracking-wider text-text-dim">
                  <Server className="h-3 w-3 shrink-0 text-accent-500" aria-hidden="true" />
                  <span className="truncate font-mono text-text-secondary">{section.label}</span>
                  <span aria-hidden="true">·</span>
                  <span className="shrink-0 font-mono tabular-nums">{section.sessions.length}</span>
                </div>
                <div className="space-y-0.5">
                  {section.sessions.map((s) => (
                    <DrawerSessionRow
                      key={s.id}
                      session={s}
                      selected={s.id === activeSessionId}
                      onSelect={handlePickSession}
                      onOpenAgentChat={handlePickAgentChat}
                    />
                  ))}
                </div>
              </div>
            ))}

            {localActiveList.length === 0 && remoteActiveSections.length === 0 && inactiveList.length === 0 && (
              <p className="px-3 py-8 text-center text-xs text-text-dim">No matching channels.</p>
            )}
          </div>
        </div>

        {/* Bottom-anchored thumb dock: filter input, Home/Hub/Activity tiles, and + New / Search / Settings */}
        <div
          data-testid="mobile-drawer-thumb-dock"
          className="shrink-0 border-t border-surface-700/60 bg-surface-900/95 px-3 pt-2.5 space-y-2"
          style={dockBottomStyle}
        >
          {/* Quick filter input (16px prevents iOS auto-zoom) */}
          <div className="flex items-center gap-2 rounded-xl border border-surface-700/70 bg-surface-850 px-2.5 min-h-[42px] focus-within:border-brand-500">
            <Search className="h-4 w-4 shrink-0 text-text-dim" aria-hidden="true" />
            <input
              type="search"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="Switch channel…"
              aria-label="Filter channels"
              data-testid="mobile-drawer-filter"
              className="min-w-0 flex-1 bg-transparent py-1.5 text-[16px] leading-snug text-text-primary placeholder:text-text-dim outline-none"
            />
            {filter && (
              <button
                type="button"
                onClick={() => setFilter("")}
                aria-label="Clear filter"
                className="mobile-tap grid size-8 place-items-center rounded-md text-text-dim active:bg-surface-800 cursor-pointer"
              >
                <X className="h-3.5 w-3.5" aria-hidden="true" />
              </button>
            )}
          </div>

          {/* Quick Nav destinations */}
          {!keyboardOpen && (
            <div className={`grid gap-1.5 ${showHub ? "grid-cols-3" : "grid-cols-2"}`}>
              <DrawerNavTile
                icon={<Home className="h-4 w-4" aria-hidden="true" />}
                label="Home"
                active={!activeSessionId && activeTab === "home"}
                onClick={() => handlePickTab("home")}
              />
              {showHub && (
                <DrawerNavTile
                  icon={<MessageSquare className="h-4 w-4" aria-hidden="true" />}
                  label="Chats"
                  ariaLabel={hubUnreadCount > 0 ? `Chats, ${hubUnreadCount} unread` : "Agent Chats"}
                  testId="mobile-drawer-nav-hub"
                  badge={hubUnreadCount}
                  active={!activeSessionId && activeTab === "hub"}
                  onClick={() => handlePickTab("hub")}
                />
              )}
              <DrawerNavTile
                icon={<Bell className="h-4 w-4" aria-hidden="true" />}
                label="Activity"
                badge={activityBadgeCount}
                active={!activeSessionId && activeTab === "activity"}
                onClick={() => handlePickTab("activity")}
              />
            </div>
          )}

          {/* Primary thumb action bar: + New, Search all, Settings */}
          {!keyboardOpen && (
            <div className="flex items-center gap-1.5">
              {!readOnly && (
                <button
                  type="button"
                  onClick={() => {
                    onOpenChange(false);
                    onNewSession();
                  }}
                  aria-label="New session"
                  data-testid="mobile-drawer-new-session"
                  className="mobile-tap flex min-h-[44px] flex-1 items-center justify-center gap-1.5 rounded-xl bg-brand-600 px-3 text-xs font-semibold text-text-on-brand active:scale-95 cursor-pointer"
                >
                  <Plus className="h-4 w-4" strokeWidth={2.4} aria-hidden="true" />
                  <span>New</span>
                </button>
              )}
              <button
                type="button"
                onClick={() => {
                  onOpenChange(false);
                  onOpenSearch();
                }}
                className="mobile-tap flex min-h-[44px] flex-1 items-center justify-center gap-1.5 rounded-xl bg-surface-850 px-3 text-xs font-medium text-text-secondary active:bg-surface-800 cursor-pointer"
              >
                <Search className="h-3.5 w-3.5" aria-hidden="true" />
                <span>Search</span>
              </button>
              <button
                type="button"
                onClick={() => {
                  onOpenChange(false);
                  onOpenSettings();
                }}
                aria-label="Settings"
                className="mobile-tap grid min-h-[44px] min-w-[44px] shrink-0 place-items-center rounded-xl bg-surface-850 px-2.5 text-text-secondary active:bg-surface-800 cursor-pointer"
              >
                <Settings className="h-4 w-4" aria-hidden="true" />
              </button>
            </div>
          )}
        </div>
      </aside>
    </div>
  );
});

function DrawerNavTile({
  icon,
  label,
  ariaLabel,
  testId,
  badge = 0,
  active,
  onClick,
}: {
  icon: React.ReactNode;
  label: string;
  ariaLabel?: string;
  testId?: string;
  badge?: number;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={ariaLabel}
      data-testid={testId}
      className={`mobile-tap relative flex min-h-[48px] flex-col items-center justify-center gap-0.5 rounded-xl px-2 py-1.5 text-[11px] font-medium transition-colors active:scale-95 cursor-pointer ${
        active
          ? "bg-brand-600/18 text-brand-300 ring-1 ring-brand-500/40"
          : "bg-surface-850/80 text-text-secondary active:bg-surface-800"
      }`}
    >
      {icon}
      <span>{label}</span>
      {badge > 0 && (
        <span className="absolute right-1.5 top-1 min-w-[16px] h-4 px-1 rounded-full bg-brand-500 text-text-on-brand text-[9.5px] font-bold leading-4 text-center tabular-nums">
          {badge > 99 ? "99+" : badge}
        </span>
      )}
    </button>
  );
}

const DrawerSessionRow = memo(function DrawerSessionRow({
  session,
  selected,
  onSelect,
  onOpenAgentChat,
}: {
  session: SessionResponse;
  selected: boolean;
  onSelect: (id: string) => void;
  onOpenAgentChat?: (id: string) => void;
}) {
  const icon = getAgentIconUrl(session.tool);
  const name = getAgentDisplayName(session.tool) ?? session.tool;
  const dotClass = getStatusDotClass(session);
  const isWaiting = session.status === "Waiting";
  const isWorking = session.status === "Running" || session.status === "Starting";
  const isUnread = session.unread === true;
  const chatUnread = session.chat_unread ?? 0;
  const remoteMachineLabel = getRemoteMachineLabel(session);

  return (
    <div
      data-testid="mobile-drawer-session-row"
      data-session-id={session.id}
      className={`flex w-full items-center gap-1 rounded-xl transition-colors ${
        selected ? "bg-brand-600/15 ring-1 ring-brand-500/35" : "active:bg-surface-850"
      }`}
    >
      <button
        type="button"
        onClick={() => onSelect(session.id)}
        className="mobile-tap flex min-h-[48px] min-w-0 flex-1 items-center gap-2.5 rounded-xl px-2.5 py-1.5 text-left active:scale-[0.99] cursor-pointer"
      >
        <span className="relative shrink-0">
          {icon ? (
            <img
              src={icon}
              alt=""
              className="size-8 rounded-lg bg-surface-800 object-contain p-1 ring-1 ring-surface-700/60"
            />
          ) : (
            <span
              aria-hidden="true"
              className="grid size-8 place-items-center rounded-lg bg-surface-800 text-xs font-bold text-text-primary"
            >
              {name.slice(0, 1).toUpperCase()}
            </span>
          )}
          <span
            aria-hidden="true"
            className={`absolute -bottom-0.5 -right-0.5 size-2.5 rounded-full ring-2 ring-surface-900 ${dotClass} ${
              isWaiting || isWorking ? "motion-safe:animate-pulse" : ""
            }`}
          />
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1">
            {(session.pinned_at != null || session.favorited) && (
              <Pin className="h-2.5 w-2.5 shrink-0 -rotate-45 text-brand-400" aria-hidden="true" />
            )}
            <span
              className={`truncate text-[14px] leading-snug ${
                isUnread || isWaiting ? "font-bold text-text-bright" : "font-medium text-text-primary"
              }`}
            >
              {session.title}
            </span>
            {remoteMachineLabel && (
              <span
                data-testid="mobile-drawer-remote-badge"
                title={`Remote machine: ${remoteMachineLabel}`}
                className="inline-flex max-w-[4.75rem] shrink-0 items-center rounded-full border border-accent-500/35 bg-accent-500/12 px-1.5 py-px font-mono text-[9.5px] font-medium leading-tight text-accent-500"
              >
                <span className="truncate">{remoteMachineLabel}</span>
              </span>
            )}
          </span>
          <span className="flex items-center gap-1 truncate text-[11px] text-text-dim">
            <span className="truncate">{repoBasename(session.main_repo_path || session.project_path)}</span>
            {session.branch && (
              <>
                <span aria-hidden="true">·</span>
                <GitBranch className="h-2.5 w-2.5 shrink-0 opacity-70" aria-hidden="true" />
                <span className="truncate font-mono">{session.branch}</span>
              </>
            )}
          </span>
        </span>
        {chatUnread > 0 && !onOpenAgentChat && (
          <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-status-waiting/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-status-waiting ring-1 ring-status-waiting/35 tabular-nums">
            <Sparkles className="h-2.5 w-2.5" aria-hidden="true" />
            {chatUnread > 99 ? "99+" : chatUnread}
          </span>
        )}
        {isUnread && !isWaiting && (
          <span className="size-2 shrink-0 rounded-full bg-status-unread" aria-label="Unread" />
        )}
      </button>
      {chatUnread > 0 && onOpenAgentChat && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onOpenAgentChat(session.id);
          }}
          aria-label={`Open agent chat for ${session.title}, ${chatUnread} unread`}
          data-testid="mobile-drawer-chat-pill"
          className="mobile-tap mr-1 inline-flex min-h-[34px] min-w-[36px] shrink-0 items-center justify-center gap-0.5 rounded-full bg-status-waiting/15 px-2 font-mono text-[11px] font-bold text-status-waiting ring-1 ring-status-waiting/40 active:bg-status-waiting/25 active:scale-95 tabular-nums cursor-pointer"
        >
          <Sparkles className="h-2.5 w-2.5 shrink-0" aria-hidden="true" />
          <span>{chatUnread > 99 ? "99+" : chatUnread}</span>
        </button>
      )}
    </div>
  );
});
