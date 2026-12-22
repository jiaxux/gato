import { memo, useCallback, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Archive,
  ChevronDown,
  ChevronRight,
  Command,
  GitBranch,
  Mail,
  MailOpen,
  MoreHorizontal,
  Pin,
  Play,
  Plus,
  Search,
  Server,
  Settings,
  Sparkles,
  Square,
  X,
} from "lucide-react";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { getAgentDisplayName, getAgentIconUrl } from "../../lib/agentIcons";
import { formatRelativeTime } from "../../lib/relativeTime";
import {
  getRemoteMachineHost,
  getRemoteMachineLabel,
  isFederatedRemoteSession,
  isRawSshSession,
} from "../../lib/remoteSession";
import { getStatusDotClass } from "../../lib/session";
import type { SessionResponse } from "../../lib/types";
import { MobileSwipeRow, type SwipeRowAction } from "./MobileSwipeRow";

export type MobileHomeFilter = "active" | "attention" | "all" | "inactive";

export interface MobileHomeViewProps {
  sessions: SessionResponse[];
  activeSessionId: string | null;
  profile?: string;
  isOffline: boolean;
  isDevBuild?: boolean;
  readOnly?: boolean;
  onSelectSession: (sessionId: string) => void;
  onOpenSearch: () => void;
  onNewSession: () => void;
  onOpenSettings: () => void;
  onOpenSessionActions: (session: SessionResponse) => void;
  onStartSession: (session: SessionResponse) => void;
  onPinSession?: (session: SessionResponse) => void;
  onToggleUnread?: (session: SessionResponse) => void;
  onStopSession?: (session: SessionResponse) => void;
  onArchiveSession?: (session: SessionResponse) => void;
  onOpenAgentChat?: (sessionId: string) => void;
}

function repoBasename(path: string | null | undefined): string {
  if (!path) return "Workspace";
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  return idx >= 0 ? trimmed.slice(idx + 1) || trimmed : trimmed;
}

function sessionTimestampMs(session: SessionResponse): number {
  const candidates = [session.last_accessed_at, session.idle_entered_at, session.created_at];
  let best = 0;
  for (const raw of candidates) {
    if (!raw) continue;
    const ms = Date.parse(raw);
    if (Number.isFinite(ms) && ms > best) best = ms;
  }
  return best;
}

function isSunkSession(session: SessionResponse): boolean {
  return session.archived_at != null || session.snoozed_until != null;
}

function isInactiveSession(session: SessionResponse): boolean {
  return session.status === "Stopped" || session.status === "Error" || isSunkSession(session);
}

function isLiveWorkingOrWaiting(session: SessionResponse): boolean {
  return (
    !isSunkSession(session) &&
    (session.status === "Running" || session.status === "Waiting" || session.status === "Starting")
  );
}

function hasAttention(session: SessionResponse): boolean {
  if (session.trashed_at || isSunkSession(session)) return false;
  return (
    session.status === "Waiting" || session.unread === true || session.urgent === true || (session.chat_unread ?? 0) > 0
  );
}

function compactRelative(ms: number): string {
  if (!ms) return "";
  const label = formatRelativeTime(ms, { includeMonths: true });
  return label === "just now" ? "now" : label.replace(/ ago$/, "");
}

function statusSummary(session: SessionResponse): { text: string; toneClass: string; allowTruncate?: boolean } {
  switch (session.status) {
    case "Waiting":
      return { text: "Waiting", toneClass: "text-status-waiting font-medium" };
    case "Running":
      return { text: "Working…", toneClass: "text-status-running font-medium" };
    case "Starting":
      return { text: "Starting…", toneClass: "text-status-starting" };
    case "Error":
      return session.last_error
        ? { text: `Error · ${session.last_error}`, toneClass: "text-status-error", allowTruncate: true }
        : { text: "Error", toneClass: "text-status-error" };
    case "Stopped":
      return { text: "Stopped", toneClass: "text-text-muted" };
    case "Idle":
      return { text: session.dormant ? "Dormant" : "Idle", toneClass: "text-text-dim" };
    default:
      return { text: session.status, toneClass: "text-text-dim" };
  }
}

function sessionRank(s: SessionResponse): number {
  if (s.status === "Waiting") return 0;
  if (s.urgent) return 1;
  if (s.status === "Running" || s.status === "Starting") return 2;
  if (s.unread || (s.chat_unread ?? 0) > 0) return 3;
  if (s.pinned_at != null || s.favorited) return 4;
  if (s.status === "Idle") return 5;
  if (s.status === "Stopped") return 6;
  return 7;
}

function compareSessions(a: SessionResponse, b: SessionResponse, timestamps: ReadonlyMap<string, number>): number {
  // Waiting -> Running/Starting -> Unread -> Pinned -> Most recent
  const ra = sessionRank(a);
  const rb = sessionRank(b);
  if (ra !== rb) return ra - rb;
  return (timestamps.get(b.id) ?? 0) - (timestamps.get(a.id) ?? 0) || a.title.localeCompare(b.title);
}

/**
 * Slack-style mobile workspace Home (`< 768px`).
 * Keeps active/waiting sessions front and center even when dozens of older
 * Stopped/Error sessions exist, with instant inline search, attention banner,
 * and collapsible per-repo channel sections.
 */
export const MobileHomeView = memo(function MobileHomeView({
  sessions,
  activeSessionId,
  profile,
  isOffline,
  isDevBuild = false,
  readOnly = false,
  onSelectSession,
  onOpenSearch,
  onNewSession,
  onOpenSettings,
  onOpenSessionActions,
  onStartSession,
  onPinSession,
  onToggleUnread,
  onStopSession,
  onArchiveSession,
  onOpenAgentChat,
}: MobileHomeViewProps) {
  const [userFilter, setUserFilter] = useState<MobileHomeFilter | null>(null);
  const [query, setQuery] = useState("");
  const [collapsedGroups, setCollapsedGroups] = useState<ReadonlySet<string>>(() => new Set());
  const { keyboardOpen } = useMobileKeyboard();
  const scrollTouchStartYRef = useRef<number | null>(null);
  const scrollDismissedRef = useRef(false);

  const handleListTouchStart = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (e.touches.length !== 1) return;
    scrollTouchStartYRef.current = e.touches[0]?.clientY ?? null;
    scrollDismissedRef.current = false;
  }, []);

  const handleListTouchMove = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (scrollDismissedRef.current || scrollTouchStartYRef.current === null || e.touches.length !== 1) return;
    const y = e.touches[0]?.clientY;
    if (y === undefined) return;
    if (Math.abs(y - scrollTouchStartYRef.current) > 12) {
      scrollDismissedRef.current = true;
      const active = document.activeElement;
      if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
        active.blur();
      }
    }
  }, []);

  const handleListTouchEnd = useCallback(() => {
    scrollTouchStartYRef.current = null;
    scrollDismissedRef.current = false;
  }, []);

  const nonTrashed = useMemo(() => sessions.filter((s) => !s.trashed_at), [sessions]);

  const buckets = useMemo(() => {
    const timestamps = new Map<string, number>();
    const active: SessionResponse[] = [];
    const attention: SessionResponse[] = [];
    const inactive: SessionResponse[] = [];
    let waitingCount = 0;

    for (const s of nonTrashed) {
      timestamps.set(s.id, sessionTimestampMs(s));
      if (s.status === "Waiting" && !isSunkSession(s)) waitingCount++;
      if (hasAttention(s)) attention.push(s);
      if (isInactiveSession(s)) {
        inactive.push(s);
      } else {
        active.push(s);
      }
    }

    const cmp = (a: SessionResponse, b: SessionResponse) => compareSessions(a, b, timestamps);
    active.sort(cmp);
    attention.sort(cmp);
    inactive.sort(cmp);
    const all = [...nonTrashed].sort(cmp);

    return { active, attention, inactive, all, waitingCount, timestamps };
  }, [nonTrashed]);

  const effectiveFilter: MobileHomeFilter = userFilter ?? (buckets.active.length > 0 ? "active" : "all");
  const trimmedQuery = query.trim().toLowerCase();

  const filteredSessions = useMemo(() => {
    if (trimmedQuery.length === 0) {
      return buckets[effectiveFilter];
    }
    return buckets.all.filter((s) => {
      const repo = repoBasename(s.main_repo_path || s.project_path);
      const remoteLabel = getRemoteMachineLabel(s) ?? "";
      const remoteHost = getRemoteMachineHost(s) ?? "";
      const hay =
        `${s.title} ${repo} ${s.branch ?? ""} ${s.tool} ${s.group_path} ${s.status} ${s.ssh_host ?? ""} ${remoteLabel} ${remoteHost}`.toLowerCase();
      return hay.includes(trimmedQuery);
    });
  }, [buckets, effectiveFilter, trimmedQuery]);

  const sections = useMemo(() => {
    const pinned: SessionResponse[] = [];
    const activeNow: SessionResponse[] = [];
    const byRepo = new Map<string, { id: string; name: string; sessions: SessionResponse[]; latestMs: number }>();
    const byRemoteMachine = new Map<
      string,
      { id: string; host: string; label: string; sessions: SessionResponse[]; latestMs: number }
    >();

    for (const s of filteredSessions) {
      if (trimmedQuery.length === 0 && effectiveFilter !== "inactive" && (s.pinned_at != null || s.favorited)) {
        pinned.push(s);
        continue;
      }
      if (
        trimmedQuery.length === 0 &&
        (effectiveFilter === "active" || effectiveFilter === "all") &&
        isLiveWorkingOrWaiting(s)
      ) {
        activeNow.push(s);
        continue;
      }
      if (isFederatedRemoteSession(s)) {
        const host = getRemoteMachineHost(s) ?? "remote";
        const label = getRemoteMachineLabel(s) ?? host;
        const machineKey = `__remote__::${host}`;
        let group = byRemoteMachine.get(machineKey);
        if (!group) {
          group = { id: machineKey, host, label, sessions: [], latestMs: 0 };
          byRemoteMachine.set(machineKey, group);
        }
        group.sessions.push(s);
        const ts = buckets.timestamps.get(s.id) ?? 0;
        if (ts > group.latestMs) group.latestMs = ts;
        continue;
      }
      const repoKey = s.scratch ? "__scratch__" : s.main_repo_path || s.project_path || "__other__";
      const repoName = s.scratch ? "Scratch" : repoBasename(s.main_repo_path || s.project_path);
      let group = byRepo.get(repoKey);
      if (!group) {
        group = { id: repoKey, name: repoName, sessions: [], latestMs: 0 };
        byRepo.set(repoKey, group);
      }
      group.sessions.push(s);
      const ts = buckets.timestamps.get(s.id) ?? 0;
      if (ts > group.latestMs) group.latestMs = ts;
    }

    const repoGroups = Array.from(byRepo.values()).sort(
      (a, b) => b.latestMs - a.latestMs || a.name.localeCompare(b.name),
    );
    const remoteMachineGroups = Array.from(byRemoteMachine.values()).sort(
      (a, b) => b.latestMs - a.latestMs || a.label.localeCompare(b.label) || a.host.localeCompare(b.host),
    );

    return { pinned, activeNow, repoGroups, remoteMachineGroups };
  }, [buckets.timestamps, filteredSessions, effectiveFilter, trimmedQuery]);

  const toggleGroup = useCallback((groupId: string) => {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      return next;
    });
  }, []);

  const topAttention = buckets.attention[0] ?? null;
  const showAttentionPill =
    !keyboardOpen && trimmedQuery.length === 0 && effectiveFilter !== "attention" && Boolean(topAttention);
  const showNewFab = !readOnly && !keyboardOpen;
  const showThumbDock = showAttentionPill || showNewFab;

  return (
    <div
      data-testid="mobile-home-view"
      className="relative flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden bg-surface-900 text-text-primary mobile-view-enter"
    >
      {/* Top workspace header */}
      <header className="shrink-0 flex items-center gap-2 px-3.5 pt-2 pb-1.5">
        <div className="flex min-w-0 flex-1 items-center gap-2.5">
          <img src="/icon-192.png" alt="" width={26} height={26} className="rounded-lg shrink-0 shadow-sm" />
          <div className="min-w-0">
            <div className="flex items-center gap-1.5">
              <h1 className="truncate text-[18px] font-bold tracking-tight text-text-bright leading-tight">gato</h1>
              {profile && (
                <span className="shrink-0 rounded-md border border-surface-700/70 bg-surface-850 px-1.5 py-0.5 font-mono text-[10px] text-text-dim">
                  {profile}
                </span>
              )}
              {isDevBuild && (
                <span className="shrink-0 rounded-full bg-status-waiting/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-status-waiting ring-1 ring-status-waiting/30">
                  DEV
                </span>
              )}
              {isOffline && (
                <span className="shrink-0 inline-flex items-center gap-1 rounded-full bg-status-error/15 px-2 py-0.5 font-mono text-[10px] text-status-error">
                  <span className="size-1.5 rounded-full bg-status-error animate-pulse" />
                  offline
                </span>
              )}
            </div>
          </div>
        </div>

        <button
          type="button"
          onClick={onOpenSettings}
          aria-label="Settings"
          data-testid="mobile-settings-btn"
          className="mobile-tap grid size-10 place-items-center rounded-xl text-text-secondary active:bg-surface-800 active:scale-95 cursor-pointer"
        >
          <Settings className="h-[19px] w-[19px]" aria-hidden="true" />
        </button>
      </header>

      {/* Slack-style Jump / Search pill */}
      <div className="shrink-0 px-3.5 pb-2.5">
        <div className="flex items-center gap-2 rounded-xl border border-surface-700/70 bg-surface-850 px-3 min-h-[42px] focus-within:border-brand-500">
          <Search className="h-4 w-4 shrink-0 text-text-dim" aria-hidden="true" />
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Jump to or search…"
            aria-label="Filter sessions"
            data-testid="mobile-home-search"
            className="min-w-0 flex-1 bg-transparent py-2 text-[16px] leading-snug text-text-primary placeholder:text-text-dim outline-none"
          />
          {query ? (
            <button
              type="button"
              onClick={() => setQuery("")}
              aria-label="Clear search"
              className="mobile-tap grid size-8 place-items-center rounded-lg text-text-dim active:bg-surface-800 cursor-pointer"
            >
              <X className="h-4 w-4" aria-hidden="true" />
            </button>
          ) : (
            <button
              type="button"
              onClick={onOpenSearch}
              aria-label="Open command palette"
              data-testid="mobile-home-palette-btn"
              className="mobile-tap inline-flex h-7 items-center gap-1 rounded-lg border border-surface-700/70 bg-surface-800 px-2 text-[11px] font-mono text-text-secondary active:bg-surface-700 cursor-pointer"
            >
              <Command className="h-3 w-3" aria-hidden="true" />
              <span>All</span>
            </button>
          )}
        </div>
      </div>

      {/* Filter chip strip */}
      <div className="shrink-0 px-3.5 pb-2.5">
        <div role="tablist" aria-label="Filter channels" data-no-swipe-drawer="true" className="mobile-chip-strip">
          <FilterChip
            id="mobile-home-filter-active"
            label="Active"
            count={buckets.active.length}
            active={trimmedQuery.length === 0 && effectiveFilter === "active"}
            onClick={() => {
              setQuery("");
              setUserFilter("active");
            }}
          />
          <FilterChip
            id="mobile-home-filter-attention"
            label="Needs you"
            count={buckets.attention.length}
            tone={buckets.waitingCount > 0 ? "waiting" : buckets.attention.length > 0 ? "unread" : "default"}
            active={trimmedQuery.length === 0 && effectiveFilter === "attention"}
            onClick={() => {
              setQuery("");
              setUserFilter("attention");
            }}
          />
          <FilterChip
            id="mobile-home-filter-all"
            label="All"
            count={nonTrashed.length}
            active={trimmedQuery.length === 0 && effectiveFilter === "all"}
            onClick={() => {
              setQuery("");
              setUserFilter("all");
            }}
          />
          <FilterChip
            id="mobile-home-filter-inactive"
            label="Stopped & Errors"
            count={buckets.inactive.length}
            active={trimmedQuery.length === 0 && effectiveFilter === "inactive"}
            onClick={() => {
              setQuery("");
              setUserFilter("inactive");
            }}
          />
        </div>
      </div>

      {/* Scrollable workspace channel list */}
      <div
        className={`mobile-slack-scroll flex-1 min-h-0 px-2 ${showThumbDock ? "pb-20" : "pb-3"}`}
        onTouchStart={handleListTouchStart}
        onTouchMove={handleListTouchMove}
        onTouchEnd={handleListTouchEnd}
        onTouchCancel={handleListTouchEnd}
      >
        {filteredSessions.length === 0 ? (
          <div className="flex flex-col items-center justify-center px-6 py-12 text-center">
            <p className="text-[15px] font-semibold text-text-primary">
              {trimmedQuery
                ? `No sessions matching "${query.trim()}"`
                : effectiveFilter === "attention"
                  ? "Nothing needs your attention"
                  : effectiveFilter === "active"
                    ? "No active sessions right now"
                    : "No sessions yet"}
            </p>
            <p className="mt-1 text-xs text-text-dim max-w-[260px]">
              {trimmedQuery
                ? "Try searching another repo, branch, or agent name."
                : effectiveFilter === "active" && buckets.inactive.length > 0
                  ? `${buckets.inactive.length} stopped or errored sessions are tucked away cleanly.`
                  : "Start a new session to talk to an agent from your phone."}
            </p>
            <div className="mt-4 flex flex-wrap justify-center gap-2">
              {trimmedQuery ? (
                <button
                  type="button"
                  onClick={() => setQuery("")}
                  className="mobile-tap min-h-[44px] rounded-xl border border-surface-700 bg-surface-850 px-4 text-sm font-medium text-text-primary active:bg-surface-800 cursor-pointer"
                >
                  Clear filter
                </button>
              ) : effectiveFilter !== "all" && nonTrashed.length > 0 ? (
                <button
                  type="button"
                  onClick={() => setUserFilter("all")}
                  className="mobile-tap min-h-[44px] rounded-xl border border-surface-700 bg-surface-850 px-4 text-sm font-medium text-text-primary active:bg-surface-800 cursor-pointer"
                >
                  Show all {nonTrashed.length} sessions
                </button>
              ) : null}
              {!readOnly && (
                <button
                  type="button"
                  onClick={onNewSession}
                  className="mobile-tap min-h-[44px] rounded-xl bg-brand-600 px-4 text-sm font-semibold text-text-on-brand active:scale-95 cursor-pointer"
                >
                  New session
                </button>
              )}
            </div>
          </div>
        ) : (
          <div className="space-y-3">
            {/* Pinned section */}
            {sections.pinned.length > 0 && (
              <section aria-label="Pinned sessions">
                <SectionHeader title="Pinned" count={sections.pinned.length} />
                <div className="space-y-0.5">
                  {sections.pinned.map((session) => (
                    <MobileSessionRow
                      key={session.id}
                      session={session}
                      isActive={session.id === activeSessionId}
                      showRepoInSubtitle
                      showQuickStart={false}
                      readOnly={readOnly}
                      onSelect={onSelectSession}
                      onOpenActions={onOpenSessionActions}
                      onStartSession={onStartSession}
                      onPinSession={onPinSession}
                      onToggleUnread={onToggleUnread}
                      onStopSession={onStopSession}
                      onArchiveSession={onArchiveSession}
                      onOpenAgentChat={onOpenAgentChat}
                    />
                  ))}
                </div>
              </section>
            )}

            {/* Active Now (Running / Waiting / Starting) */}
            {sections.activeNow.length > 0 && (
              <section aria-label="Active now">
                <SectionHeader title="Active now" count={sections.activeNow.length} liveDot />
                <div className="space-y-0.5">
                  {sections.activeNow.map((session) => (
                    <MobileSessionRow
                      key={session.id}
                      session={session}
                      isActive={session.id === activeSessionId}
                      showRepoInSubtitle
                      showQuickStart={false}
                      readOnly={readOnly}
                      onSelect={onSelectSession}
                      onOpenActions={onOpenSessionActions}
                      onStartSession={onStartSession}
                      onPinSession={onPinSession}
                      onToggleUnread={onToggleUnread}
                      onStopSession={onStopSession}
                      onArchiveSession={onArchiveSession}
                      onOpenAgentChat={onOpenAgentChat}
                    />
                  ))}
                </div>
              </section>
            )}

            {/* Repo-grouped sections (local) */}
            {sections.repoGroups.map((group) => {
              const collapsed = trimmedQuery.length === 0 && collapsedGroups.has(group.id);
              const groupAttention = group.sessions.filter(hasAttention).length;
              return (
                <section key={group.id} aria-label={group.name}>
                  <button
                    type="button"
                    onClick={() => toggleGroup(group.id)}
                    aria-expanded={!collapsed}
                    className="mobile-tap flex w-full min-h-[36px] items-center gap-1.5 rounded-lg px-2 py-1 text-left text-xs font-semibold uppercase tracking-wider text-text-dim active:bg-surface-850 cursor-pointer"
                  >
                    {collapsed ? (
                      <ChevronRight className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    )}
                    <span className="truncate flex-1">{group.name}</span>
                    {groupAttention > 0 && (
                      <span className="rounded-full bg-status-waiting/20 px-1.5 py-0.5 text-[10px] font-bold text-status-waiting tabular-nums">
                        {groupAttention}
                      </span>
                    )}
                    <span className="font-mono text-[11px] font-normal text-text-muted tabular-nums">
                      {group.sessions.length}
                    </span>
                  </button>
                  {!collapsed && (
                    <div className="mt-0.5 space-y-0.5">
                      {group.sessions.map((session) => (
                        <MobileSessionRow
                          key={session.id}
                          session={session}
                          isActive={session.id === activeSessionId}
                          showRepoInSubtitle={false}
                          showQuickStart={effectiveFilter === "inactive"}
                          readOnly={readOnly}
                          onSelect={onSelectSession}
                          onOpenActions={onOpenSessionActions}
                          onStartSession={onStartSession}
                          onPinSession={onPinSession}
                          onToggleUnread={onToggleUnread}
                          onStopSession={onStopSession}
                          onArchiveSession={onArchiveSession}
                          onOpenAgentChat={onOpenAgentChat}
                        />
                      ))}
                    </div>
                  )}
                </section>
              );
            })}

            {/* Remote machine-grouped sections (federated remote daemons) */}
            {sections.remoteMachineGroups.map((group) => {
              const collapsed = trimmedQuery.length === 0 && collapsedGroups.has(group.id);
              const groupAttention = group.sessions.filter(hasAttention).length;
              return (
                <section
                  key={group.id}
                  aria-label={`Remote machine ${group.label}`}
                  data-testid="mobile-home-remote-machine-section"
                  data-remote-machine={group.host}
                >
                  <button
                    type="button"
                    onClick={() => toggleGroup(group.id)}
                    aria-expanded={!collapsed}
                    data-testid="mobile-home-remote-machine-toggle"
                    className="mobile-tap flex w-full min-h-[36px] items-center gap-1.5 rounded-lg px-2 py-1 text-left text-xs font-semibold tracking-wide text-text-dim active:bg-surface-850 cursor-pointer"
                  >
                    {collapsed ? (
                      <ChevronRight className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    )}
                    <Server className="h-3.5 w-3.5 shrink-0 text-accent-500" aria-hidden="true" />
                    <span className="truncate flex-1 font-mono text-text-secondary">{group.label}</span>
                    {groupAttention > 0 && (
                      <span
                        data-testid="mobile-home-remote-machine-attention"
                        className="rounded-full bg-status-waiting/20 px-1.5 py-0.5 text-[10px] font-bold text-status-waiting tabular-nums"
                      >
                        {groupAttention}
                      </span>
                    )}
                    <span className="font-mono text-[11px] font-normal text-text-muted tabular-nums">
                      {group.sessions.length}
                    </span>
                  </button>
                  {!collapsed && (
                    <div className="mt-0.5 space-y-0.5">
                      {group.sessions.map((session) => (
                        <MobileSessionRow
                          key={session.id}
                          session={session}
                          isActive={session.id === activeSessionId}
                          showRepoInSubtitle
                          showQuickStart={effectiveFilter === "inactive"}
                          readOnly={readOnly}
                          onSelect={onSelectSession}
                          onOpenActions={onOpenSessionActions}
                          onStartSession={onStartSession}
                          onPinSession={onPinSession}
                          onToggleUnread={onToggleUnread}
                          onStopSession={onStopSession}
                          onArchiveSession={onArchiveSession}
                          onOpenAgentChat={onOpenAgentChat}
                        />
                      ))}
                    </div>
                  )}
                </section>
              );
            })}

            {/* Subtle footer jump when on Active filter and there are older inactive sessions */}
            {trimmedQuery.length === 0 && effectiveFilter === "active" && buckets.inactive.length > 0 && (
              <div className="px-2 pt-2">
                <button
                  type="button"
                  onClick={() => setUserFilter("inactive")}
                  className="mobile-tap flex w-full min-h-[46px] items-center justify-between rounded-xl border border-surface-700/50 bg-surface-850/60 px-3.5 py-2 text-left text-xs text-text-secondary active:bg-surface-800 cursor-pointer"
                >
                  <span>Stopped &amp; errored sessions</span>
                  <span className="inline-flex items-center gap-1 font-mono text-text-dim">
                    {buckets.inactive.length}
                    <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                  </span>
                </button>
              </div>
            )}
          </div>
        )}
      </div>

      {/* Floating bottom thumb dock: Needs-Attention Jump pill + bottom-right New Session FAB */}
      {showThumbDock && (
        <div
          data-testid="mobile-home-thumb-dock"
          className="pointer-events-none absolute inset-x-3 bottom-3 z-20 flex items-center justify-end gap-2"
        >
          {showAttentionPill && topAttention && (
            <button
              type="button"
              onClick={() => onSelectSession(topAttention.id)}
              data-testid="mobile-home-attention-banner"
              className="mobile-tap mobile-thumb-glass pointer-events-auto flex min-h-[50px] min-w-0 flex-1 items-center gap-2.5 rounded-2xl border border-status-waiting/40 px-3 py-2 text-left shadow-lg active:scale-[0.98] transition-transform cursor-pointer"
            >
              <span className="grid size-8 shrink-0 place-items-center rounded-xl bg-status-waiting/20 text-status-waiting mobile-attention-pulse">
                <AlertCircle className="h-4 w-4" aria-hidden="true" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13px] font-semibold text-text-bright leading-tight">
                  {buckets.waitingCount > 0 ? `${buckets.waitingCount} waiting` : `${buckets.attention.length} unread`}
                </span>
                <span className="mt-0.5 block truncate text-[11.5px] text-text-secondary leading-tight">
                  {topAttention.title}
                </span>
              </span>
              <span className="inline-flex min-h-[26px] min-w-[46px] shrink-0 items-center justify-center rounded-full bg-status-waiting px-2.5 py-1 text-xs font-bold text-surface-950">
                Jump
              </span>
            </button>
          )}

          {showNewFab && (
            <button
              type="button"
              onClick={onNewSession}
              aria-label="New session"
              data-testid="mobile-new-session-btn"
              className="mobile-tap pointer-events-auto grid size-[50px] shrink-0 place-items-center rounded-2xl bg-brand-600 text-text-on-brand shadow-lg shadow-brand-600/30 ring-1 ring-brand-400/30 active:scale-95 transition-transform cursor-pointer"
            >
              <Plus className="h-6 w-6" strokeWidth={2.4} aria-hidden="true" />
            </button>
          )}
        </div>
      )}
    </div>
  );
});

function SectionHeader({ title, count, liveDot = false }: { title: string; count: number; liveDot?: boolean }) {
  return (
    <div className="flex items-center gap-1.5 px-2.5 py-1 text-[11px] font-semibold uppercase tracking-wider text-text-dim">
      {liveDot && <span className="size-1.5 rounded-full bg-status-running motion-safe:animate-pulse" aria-hidden />}
      <span className="flex-1 truncate">{title}</span>
      <span className="font-mono text-[11px] font-normal text-text-muted tabular-nums">{count}</span>
    </div>
  );
}

function FilterChip({
  id,
  label,
  count,
  active,
  tone = "default",
  onClick,
}: {
  id: string;
  label: string;
  count: number;
  active: boolean;
  tone?: "default" | "waiting" | "unread";
  onClick: () => void;
}) {
  const toneStyle = active
    ? "bg-brand-600/20 text-brand-300 ring-1 ring-brand-500/45 font-semibold"
    : tone === "waiting"
      ? "bg-status-waiting/12 text-status-waiting ring-1 ring-status-waiting/35 font-medium"
      : tone === "unread"
        ? "bg-status-unread/12 text-status-unread ring-1 ring-status-unread/35 font-medium"
        : "bg-surface-850 text-text-secondary ring-1 ring-surface-700/60";

  return (
    <button
      type="button"
      role="tab"
      aria-selected={active}
      data-testid={id}
      onClick={onClick}
      className={`mobile-tap shrink-0 inline-flex items-center gap-1.5 min-h-[36px] rounded-full px-3 text-[13px] transition-colors active:scale-95 cursor-pointer ${toneStyle}`}
    >
      <span>{label}</span>
      <span className="font-mono text-[11px] opacity-80 tabular-nums">{count}</span>
    </button>
  );
}

const MobileSessionRow = memo(function MobileSessionRow({
  session,
  isActive,
  showRepoInSubtitle,
  showQuickStart,
  readOnly,
  onSelect,
  onOpenActions,
  onStartSession,
  onPinSession,
  onToggleUnread,
  onStopSession,
  onArchiveSession,
  onOpenAgentChat,
}: {
  session: SessionResponse;
  isActive: boolean;
  showRepoInSubtitle: boolean;
  showQuickStart: boolean;
  readOnly: boolean;
  onSelect: (sessionId: string) => void;
  onOpenActions: (session: SessionResponse) => void;
  onStartSession: (session: SessionResponse) => void;
  onPinSession?: (session: SessionResponse) => void;
  onToggleUnread?: (session: SessionResponse) => void;
  onStopSession?: (session: SessionResponse) => void;
  onArchiveSession?: (session: SessionResponse) => void;
  onOpenAgentChat?: (sessionId: string) => void;
}) {
  const agentName = getAgentDisplayName(session.tool) ?? session.tool;
  const agentIcon = getAgentIconUrl(session.tool);
  const dotClass = getStatusDotClass(session);
  const isWaiting = session.status === "Waiting";
  const isWorking = session.status === "Running" || session.status === "Starting";
  const isStopped = session.status === "Stopped";
  const isPinned = session.pinned_at != null || session.favorited;
  const isUnread = session.unread === true;
  const chatUnread = session.chat_unread ?? 0;
  const statusInfo = statusSummary(session);
  const relTime = compactRelative(sessionTimestampMs(session));
  const repoName = repoBasename(session.main_repo_path || session.project_path);
  const remoteMachineLabel = getRemoteMachineLabel(session);
  const rawSsh = isRawSshSession(session);

  const swipeActions = useMemo<SwipeRowAction[]>(() => {
    const items: SwipeRowAction[] = [];
    if (!readOnly && onPinSession) {
      items.push({
        id: "pin",
        label: isPinned ? "Unpin" : "Pin",
        ariaLabel: `${isPinned ? "Unpin" : "Pin"} ${session.title}`,
        icon: <Pin className="h-4 w-4" />,
        tone: "brand",
        testId: "swipe-action-pin",
        onAction: () => onPinSession(session),
      });
    }
    if (onToggleUnread) {
      items.push({
        id: "unread",
        label: isUnread ? "Read" : "Unread",
        ariaLabel: `Mark ${session.title} ${isUnread ? "read" : "unread"}`,
        icon: isUnread ? <MailOpen className="h-4 w-4" /> : <Mail className="h-4 w-4" />,
        tone: "default",
        testId: "swipe-action-unread",
        onAction: () => onToggleUnread(session),
      });
    }
    if (!readOnly) {
      if (isStopped || session.status === "Error") {
        items.push({
          id: "start",
          label: "Start",
          ariaLabel: `Start ${session.title}`,
          icon: <Play className="h-4 w-4 fill-current" />,
          tone: "success",
          testId: "swipe-action-start",
          onAction: () => onStartSession(session),
        });
      } else if (onStopSession) {
        items.push({
          id: "stop",
          label: "Stop",
          ariaLabel: `Stop ${session.title}`,
          icon: <Square className="h-3.5 w-3.5 fill-current" />,
          tone: "warning",
          testId: "swipe-action-stop",
          onAction: () => onStopSession(session),
        });
      }
      if (onArchiveSession) {
        const archived = session.archived_at != null;
        items.push({
          id: "archive",
          label: archived ? "Restore" : "Archive",
          ariaLabel: `${archived ? "Unarchive" : "Archive"} ${session.title}`,
          icon: <Archive className="h-4 w-4" />,
          tone: "danger",
          testId: "swipe-action-archive",
          onAction: () => onArchiveSession(session),
        });
      }
    }
    return items;
  }, [
    isPinned,
    isStopped,
    isUnread,
    onArchiveSession,
    onPinSession,
    onStartSession,
    onStopSession,
    onToggleUnread,
    readOnly,
    session,
  ]);

  return (
    <MobileSwipeRow actions={swipeActions} disabled={swipeActions.length === 0} roundedClass="rounded-xl">
      <div
        data-testid="mobile-session-row"
        data-session-id={session.id}
        className={`flex items-center gap-1 rounded-xl transition-colors ${
          isActive ? "bg-surface-850 ring-1 ring-brand-500/35" : "active:bg-surface-850/90"
        }`}
      >
        <button
          type="button"
          onClick={() => onSelect(session.id)}
          className="mobile-tap flex min-h-[60px] min-w-0 flex-1 items-center gap-3 rounded-xl px-2.5 py-2 text-left cursor-pointer"
        >
          {/* Agent avatar + presence indicator */}
          <span className="relative shrink-0">
            {agentIcon ? (
              <img
                src={agentIcon}
                alt=""
                className="size-10 rounded-xl bg-surface-800 object-contain p-1.5 ring-1 ring-surface-700/60"
              />
            ) : (
              <span
                aria-hidden="true"
                className="grid size-10 place-items-center rounded-xl bg-surface-800 text-sm font-bold text-text-primary ring-1 ring-surface-700/60"
              >
                {agentName.slice(0, 1).toUpperCase()}
              </span>
            )}
            <span
              aria-hidden="true"
              className={`absolute -bottom-0.5 -right-0.5 size-3 rounded-full ring-2 ring-surface-900 ${
                isStopped ? "bg-surface-900 border-2 border-status-stopped" : dotClass
              } ${isWaiting || isWorking ? "motion-safe:animate-pulse" : ""}`}
            />
          </span>

          {/* Title + subtitle */}
          <span className="min-w-0 flex-1">
            <span className="flex items-center gap-1.5">
              {(session.pinned_at != null || session.favorited) && (
                <Pin className="h-3 w-3 shrink-0 -rotate-45 text-brand-400" aria-hidden="true" />
              )}
              <span
                className={`truncate text-[15px] leading-snug ${
                  isUnread || isWaiting ? "font-bold text-text-bright" : "font-medium text-text-primary"
                }`}
              >
                {session.title}
              </span>
              {remoteMachineLabel && (
                <span
                  data-testid="mobile-session-remote-badge"
                  title={`Remote machine: ${remoteMachineLabel}`}
                  className="inline-flex max-w-[5.25rem] shrink-0 items-center gap-0.5 rounded-full border border-accent-500/35 bg-accent-500/12 px-1.5 py-px font-mono text-[10px] font-medium leading-tight text-accent-500"
                >
                  <Server className="h-2.5 w-2.5 shrink-0" aria-hidden="true" />
                  <span className="truncate">{remoteMachineLabel}</span>
                </span>
              )}
              {chatUnread > 0 && !onOpenAgentChat && (
                <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-status-waiting/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-status-waiting ring-1 ring-status-waiting/35 tabular-nums">
                  <Sparkles className="h-2.5 w-2.5" aria-hidden="true" />
                  {chatUnread > 99 ? "99+" : chatUnread}
                </span>
              )}
              {isUnread && !isWaiting && (
                <span aria-label="Unread" className="size-2 shrink-0 rounded-full bg-status-unread" />
              )}
              <span className="ml-auto shrink-0 font-mono text-[11px] text-text-muted tabular-nums">{relTime}</span>
            </span>

            <span className="mt-0.5 flex min-w-0 items-center gap-1.5 overflow-hidden text-[12.5px] leading-snug text-text-dim">
              <span className={`${statusInfo.allowTruncate ? "min-w-0 truncate" : "shrink-0"} ${statusInfo.toneClass}`}>
                {statusInfo.text}
              </span>
              {showRepoInSubtitle && (
                <>
                  <span aria-hidden="true" className="shrink-0">
                    ·
                  </span>
                  <span className="min-w-0 truncate text-text-secondary">{repoName}</span>
                </>
              )}
              {session.branch && (
                <>
                  <span aria-hidden="true" className="shrink-0">
                    ·
                  </span>
                  <span className="inline-flex min-w-0 items-center gap-0.5 truncate font-mono text-[11.5px]">
                    <GitBranch className="h-3 w-3 shrink-0 opacity-70" aria-hidden="true" />
                    <span className="truncate">{session.branch}</span>
                  </span>
                </>
              )}
              {rawSsh && session.ssh_host && (
                <span
                  data-testid="mobile-session-ssh-badge"
                  className="shrink-0 rounded bg-surface-800 px-1 py-0.2 font-mono text-[10px] text-text-secondary"
                >
                  ssh:{session.ssh_host}
                </span>
              )}
            </span>
          </span>
        </button>

        {chatUnread > 0 && onOpenAgentChat && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onOpenAgentChat(session.id);
            }}
            aria-label={`Open agent chat for ${session.title}, ${chatUnread} unread`}
            data-testid="mobile-session-chat-pill"
            className="mobile-tap inline-flex min-h-[36px] min-w-[36px] shrink-0 items-center justify-center gap-0.5 rounded-full bg-status-waiting/15 px-2 font-mono text-[11px] font-bold text-status-waiting ring-1 ring-status-waiting/40 active:bg-status-waiting/25 active:scale-95 tabular-nums cursor-pointer"
          >
            <Sparkles className="h-3 w-3 shrink-0" aria-hidden="true" />
            <span>{chatUnread > 99 ? "99+" : chatUnread}</span>
          </button>
        )}

        {showQuickStart && !readOnly && (session.status === "Stopped" || session.status === "Error") && (
          <button
            type="button"
            onClick={() => onStartSession(session)}
            aria-label={`Resume ${session.title}`}
            className="mobile-tap inline-flex min-h-[38px] shrink-0 items-center gap-1 rounded-xl bg-brand-600/20 px-2.5 text-xs font-semibold text-brand-300 ring-1 ring-brand-500/35 active:scale-95 cursor-pointer"
          >
            <Play className="h-3 w-3 fill-current" aria-hidden="true" />
            <span>Start</span>
          </button>
        )}

        <button
          type="button"
          onClick={() => onOpenActions(session)}
          aria-label={`More actions for ${session.title}`}
          data-testid="mobile-session-row-more"
          className="mobile-tap grid min-h-[44px] min-w-[40px] shrink-0 place-items-center rounded-xl text-text-dim active:bg-surface-800 active:text-text-primary cursor-pointer"
        >
          <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
        </button>
      </div>
    </MobileSwipeRow>
  );
});
