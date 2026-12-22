import { memo, useCallback, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Bell,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  MessageSquare,
  Play,
  Sparkles,
} from "lucide-react";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { getAgentDisplayName, getAgentIconUrl } from "../../lib/agentIcons";
import type { ChatMessage } from "../../lib/api";
import { formatRelativeTime } from "../../lib/relativeTime";
import type { SessionResponse } from "../../lib/types";
import { MobileSwipeRow, type SwipeRowAction } from "./MobileSwipeRow";

type ActivityFilter = "all" | "waiting" | "unread" | "hub" | "errors";

export interface MobileActivityViewProps {
  sessions: SessionResponse[];
  hubMessages: ChatMessage[];
  hubUnreadCount: number;
  readOnly?: boolean;
  onSelectSession: (sessionId: string) => void;
  onOpenHub: () => void;
  onStartSession: (session: SessionResponse) => void;
  onMarkSessionRead: (sessionId: string) => void;
  onMarkAllHubRead: () => void;
}

function repoBasename(path: string | null | undefined): string {
  if (!path) return "";
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

function sessionActivityMs(session: SessionResponse): number {
  const raw = session.last_accessed_at ?? session.idle_entered_at ?? session.created_at;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : 0;
}

/**
 * Slack-style mobile Activity / Triage inbox (`< 768px`).
 * Aggregates Waiting prompts, Unread agent completions, Currently Running work,
 * recent Agent Hub messages, and collapsible Recent Errors.
 */
export const MobileActivityView = memo(function MobileActivityView({
  sessions,
  hubMessages,
  hubUnreadCount,
  readOnly = false,
  onSelectSession,
  onOpenHub,
  onStartSession,
  onMarkSessionRead,
  onMarkAllHubRead,
}: MobileActivityViewProps) {
  const [filter, setFilter] = useState<ActivityFilter>("all");
  const [errorsExpanded, setErrorsExpanded] = useState(false);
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

  const grouped = useMemo(() => {
    const waiting: SessionResponse[] = [];
    const unread: SessionResponse[] = [];
    const running: SessionResponse[] = [];
    const errors: SessionResponse[] = [];

    for (const s of sessions) {
      if (s.trashed_at || s.archived_at != null || s.snoozed_until != null) continue;
      if (s.status === "Waiting") {
        waiting.push(s);
      } else if (s.unread || s.urgent) {
        unread.push(s);
      } else if (s.status === "Running" || s.status === "Starting") {
        running.push(s);
      } else if (s.status === "Error") {
        errors.push(s);
      }
    }

    const byRecent = (a: SessionResponse, b: SessionResponse) => sessionActivityMs(b) - sessionActivityMs(a);
    waiting.sort(byRecent);
    unread.sort(byRecent);
    running.sort(byRecent);
    errors.sort(byRecent);

    const recentHub = [...hubMessages].sort((a, b) => b.seq - a.seq).slice(0, 8);

    return { waiting, unread, running, errors, recentHub };
  }, [sessions, hubMessages]);

  const showWaiting = filter === "all" || filter === "waiting";
  const showUnread = filter === "all" || filter === "unread";
  const showRunning = filter === "all";
  const showHub = filter === "all" || filter === "hub";
  const showErrors = filter === "all" || filter === "errors";

  const hasAnyVisible =
    (showWaiting && grouped.waiting.length > 0) ||
    (showUnread && grouped.unread.length > 0) ||
    (showRunning && grouped.running.length > 0) ||
    (showHub && grouped.recentHub.length > 0) ||
    (showErrors && grouped.errors.length > 0);

  const firstWaiting = grouped.waiting[0] ?? null;
  const showNextWaitingPill = !keyboardOpen && Boolean(firstWaiting);

  return (
    <div
      data-testid="mobile-activity-view"
      className="relative flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden bg-surface-900 text-text-primary mobile-view-enter"
    >
      {/* Header */}
      <header className="shrink-0 flex items-center justify-between gap-2 px-3.5 pt-2.5 pb-2">
        <div className="flex items-center gap-2">
          <Bell className="h-5 w-5 text-brand-400" aria-hidden="true" />
          <h1 className="text-[18px] font-bold tracking-tight text-text-bright">Activity</h1>
        </div>
        {hubUnreadCount > 0 && (
          <button
            type="button"
            onClick={onMarkAllHubRead}
            className="mobile-tap min-h-[36px] rounded-lg px-2.5 text-xs font-medium text-brand-400 active:bg-surface-800 cursor-pointer"
          >
            Mark chats read
          </button>
        )}
      </header>

      {/* Filter pills */}
      <div className="shrink-0 px-3.5 pb-2.5">
        <div role="tablist" aria-label="Filter activity" data-no-swipe-drawer="true" className="mobile-chip-strip">
          <ActivityPill
            label="All"
            count={grouped.waiting.length + grouped.unread.length + grouped.running.length}
            active={filter === "all"}
            onClick={() => setFilter("all")}
          />
          <ActivityPill
            label="Waiting"
            count={grouped.waiting.length}
            tone="waiting"
            active={filter === "waiting"}
            onClick={() => setFilter("waiting")}
          />
          <ActivityPill
            label="Unread"
            count={grouped.unread.length}
            tone="unread"
            active={filter === "unread"}
            onClick={() => setFilter("unread")}
          />
          <ActivityPill
            label="Chats"
            count={hubUnreadCount || grouped.recentHub.length}
            active={filter === "hub"}
            onClick={() => setFilter("hub")}
          />
          <ActivityPill
            label="Errors"
            count={grouped.errors.length}
            tone="error"
            active={filter === "errors"}
            onClick={() => setFilter("errors")}
          />
        </div>
      </div>

      {/* Scrollable triage list */}
      <div
        className={`mobile-slack-scroll flex-1 min-h-0 px-3.5 space-y-4 ${showNextWaitingPill ? "pb-20" : "pb-3"}`}
        onTouchStart={handleListTouchStart}
        onTouchMove={handleListTouchMove}
        onTouchEnd={handleListTouchEnd}
        onTouchCancel={handleListTouchEnd}
      >
        {!hasAnyVisible ? (
          <div className="flex flex-col items-center justify-center py-16 text-center">
            <span className="grid size-12 place-items-center rounded-2xl bg-status-running/12 text-status-running mb-3">
              <CheckCircle2 className="h-6 w-6" aria-hidden="true" />
            </span>
            <p className="text-[15px] font-semibold text-text-primary">You&apos;re all caught up</p>
            <p className="mt-1 text-xs text-text-dim max-w-[240px]">
              Waiting approvals, finished turns, and agent chats will show up here.
            </p>
          </div>
        ) : (
          <>
            {/* 1. Waiting for user */}
            {showWaiting && grouped.waiting.length > 0 && (
              <section aria-label="Waiting for you" className="space-y-1.5">
                <SectionTitle label="Waiting for you" count={grouped.waiting.length} accent="text-status-waiting" />
                {grouped.waiting.map((s) => (
                  <ActivitySessionCard
                    key={s.id}
                    session={s}
                    badge="Respond"
                    accentClass="border-status-waiting/35 bg-status-waiting/8"
                    badgeClass="bg-status-waiting text-surface-950"
                    onClick={() => onSelectSession(s.id)}
                  />
                ))}
              </section>
            )}

            {/* 2. Unread updates */}
            {showUnread && grouped.unread.length > 0 && (
              <section aria-label="Unread updates" className="space-y-1.5">
                <SectionTitle label="Unread updates" count={grouped.unread.length} accent="text-status-unread" />
                {grouped.unread.map((s) => (
                  <UnreadActivityRow
                    key={s.id}
                    session={s}
                    onSelectSession={onSelectSession}
                    onMarkSessionRead={onMarkSessionRead}
                  />
                ))}
              </section>
            )}

            {/* 3. Running now */}
            {showRunning && grouped.running.length > 0 && (
              <section aria-label="Currently running" className="space-y-1.5">
                <SectionTitle label="Working now" count={grouped.running.length} accent="text-status-running" />
                {grouped.running.map((s) => (
                  <ActivitySessionCard
                    key={s.id}
                    session={s}
                    badge="Open"
                    accentClass="border-status-running/25 bg-surface-850/70"
                    badgeClass="bg-status-running/15 text-status-running"
                    onClick={() => onSelectSession(s.id)}
                  />
                ))}
              </section>
            )}

            {/* 4. Agent Chats mentions & messages */}
            {showHub && grouped.recentHub.length > 0 && (
              <section aria-label="Agent Chats messages" className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <SectionTitle
                    label="Agent Chats"
                    count={hubUnreadCount > 0 ? hubUnreadCount : grouped.recentHub.length}
                    accent="text-brand-400"
                  />
                  <button
                    type="button"
                    onClick={onOpenHub}
                    className="mobile-tap text-xs font-medium text-brand-400 px-2 py-1 rounded-lg active:bg-surface-800 cursor-pointer"
                  >
                    Open Chats ›
                  </button>
                </div>
                <div className="overflow-hidden rounded-2xl border border-surface-700/60 bg-surface-850/70 divide-y divide-surface-700/40">
                  {grouped.recentHub.map((msg) => (
                    <button
                      key={msg.seq}
                      type="button"
                      onClick={onOpenHub}
                      className="mobile-tap flex w-full items-start gap-2.5 px-3 py-2.5 text-left active:bg-surface-800 cursor-pointer"
                    >
                      <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-lg bg-brand-500/15 text-brand-400">
                        <MessageSquare className="h-3.5 w-3.5" aria-hidden="true" />
                      </span>
                      <span className="min-w-0 flex-1">
                        <span className="flex items-center gap-1.5 text-xs">
                          <span className="truncate font-semibold text-text-primary">
                            {msg.from_title || msg.from_id}
                          </span>
                          {msg.to_title && <span className="truncate text-text-dim">→ {msg.to_title}</span>}
                          <span className="ml-auto shrink-0 font-mono text-[10.5px] text-text-muted">
                            {formatRelativeTime(msg.ts)}
                          </span>
                        </span>
                        <span className="mt-0.5 line-clamp-2 text-[13px] text-text-secondary leading-snug">
                          {msg.body}
                        </span>
                      </span>
                    </button>
                  ))}
                </div>
              </section>
            )}

            {/* 5. Recent Errors (collapsible when > 4 in All view) */}
            {showErrors && grouped.errors.length > 0 && (
              <section aria-label="Errored sessions" className="space-y-1.5">
                {filter === "all" && grouped.errors.length > 4 && !errorsExpanded ? (
                  <button
                    type="button"
                    onClick={() => setErrorsExpanded(true)}
                    className="mobile-tap flex w-full min-h-[50px] items-center gap-2.5 rounded-2xl border border-status-error/25 bg-status-error/8 px-3.5 py-2.5 text-left active:bg-status-error/15 cursor-pointer"
                  >
                    <AlertCircle className="h-4 w-4 shrink-0 text-status-error" aria-hidden="true" />
                    <span className="min-w-0 flex-1 text-sm font-medium text-text-primary">
                      {grouped.errors.length} errored sessions
                    </span>
                    <span className="inline-flex items-center gap-1 text-xs text-text-secondary">
                      Inspect
                      <ChevronRight className="h-4 w-4" aria-hidden="true" />
                    </span>
                  </button>
                ) : (
                  <>
                    <div className="flex items-center justify-between">
                      <SectionTitle label="Errors" count={grouped.errors.length} accent="text-status-error" />
                      {filter === "all" && grouped.errors.length > 4 && (
                        <button
                          type="button"
                          onClick={() => setErrorsExpanded(false)}
                          className="mobile-tap inline-flex items-center gap-0.5 text-xs text-text-dim px-2 py-1 rounded-lg active:bg-surface-800 cursor-pointer"
                        >
                          <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                          Collapse
                        </button>
                      )}
                    </div>
                    <div className="space-y-1.5">
                      {grouped.errors.slice(0, filter === "errors" ? 40 : 12).map((s) => (
                        <ErrorActivityRow
                          key={s.id}
                          session={s}
                          readOnly={readOnly}
                          onSelectSession={onSelectSession}
                          onStartSession={onStartSession}
                        />
                      ))}
                    </div>
                  </>
                )}
              </section>
            )}
          </>
        )}
      </div>

      {/* Floating bottom-right Next Waiting jump pill in the thumb arc */}
      {showNextWaitingPill && firstWaiting && (
        <div className="pointer-events-none absolute inset-x-3 bottom-3 z-20 flex justify-end">
          <button
            type="button"
            onClick={() => onSelectSession(firstWaiting.id)}
            data-testid="mobile-activity-next-waiting"
            className="mobile-tap mobile-thumb-glass pointer-events-auto inline-flex min-h-[46px] max-w-[calc(100%-0.5rem)] items-center gap-2 rounded-full border border-status-waiting/45 px-4 py-2 text-xs font-bold text-text-bright shadow-lg active:scale-95 transition-transform cursor-pointer"
          >
            <span
              className="size-2 shrink-0 rounded-full bg-status-waiting mobile-attention-pulse"
              aria-hidden="true"
            />
            <span className="truncate">Next waiting · {firstWaiting.title}</span>
            <ChevronRight className="h-4 w-4 shrink-0 text-status-waiting" aria-hidden="true" />
          </button>
        </div>
      )}
    </div>
  );
});

function SectionTitle({ label, count, accent }: { label: string; count: number; accent: string }) {
  return (
    <div className="flex items-center gap-1.5 px-1 text-[11px] font-semibold uppercase tracking-wider text-text-dim">
      <Sparkles className={`h-3 w-3 ${accent}`} aria-hidden="true" />
      <span>{label}</span>
      <span className="font-mono text-[11px] font-normal text-text-muted tabular-nums">{count}</span>
    </div>
  );
}

function ActivityPill({
  label,
  count,
  active,
  tone = "default",
  onClick,
}: {
  label: string;
  count: number;
  active: boolean;
  tone?: "default" | "waiting" | "unread" | "error";
  onClick: () => void;
}) {
  const style = active
    ? "bg-brand-600/20 text-brand-300 ring-1 ring-brand-500/45 font-semibold"
    : tone === "waiting" && count > 0
      ? "bg-status-waiting/12 text-status-waiting ring-1 ring-status-waiting/35"
      : tone === "unread" && count > 0
        ? "bg-status-unread/12 text-status-unread ring-1 ring-status-unread/35"
        : tone === "error" && count > 0
          ? "bg-status-error/10 text-status-error ring-1 ring-status-error/30"
          : "bg-surface-850 text-text-secondary ring-1 ring-surface-700/60";
  return (
    <button
      type="button"
      role="tab"
      aria-selected={active}
      onClick={onClick}
      className={`mobile-tap shrink-0 inline-flex items-center gap-1.5 min-h-[34px] rounded-full px-3 text-[13px] transition-colors active:scale-95 cursor-pointer ${style}`}
    >
      <span>{label}</span>
      {count > 0 && <span className="font-mono text-[11px] opacity-80 tabular-nums">{count}</span>}
    </button>
  );
}

function SessionAvatar({ session, dotClass }: { session: SessionResponse; dotClass: string }) {
  const icon = getAgentIconUrl(session.tool);
  const name = getAgentDisplayName(session.tool) ?? session.tool;
  return (
    <span className="relative shrink-0">
      {icon ? (
        <img
          src={icon}
          alt=""
          className="size-9 rounded-xl bg-surface-800 object-contain p-1.5 ring-1 ring-surface-700/60"
        />
      ) : (
        <span
          aria-hidden="true"
          className="grid size-9 place-items-center rounded-xl bg-surface-800 text-xs font-bold text-text-primary ring-1 ring-surface-700/60"
        >
          {name.slice(0, 1).toUpperCase()}
        </span>
      )}
      <span
        aria-hidden="true"
        className={`absolute -bottom-0.5 -right-0.5 size-2.5 rounded-full ring-2 ring-surface-900 ${dotClass}`}
      />
    </span>
  );
}

function ActivitySessionCard({
  session,
  badge,
  accentClass,
  badgeClass,
  onClick,
}: {
  session: SessionResponse;
  badge: string;
  accentClass: string;
  badgeClass: string;
  onClick: () => void;
}) {
  const isWaiting = session.status === "Waiting";
  return (
    <button
      type="button"
      onClick={onClick}
      className={`mobile-tap flex w-full min-h-[62px] items-center gap-3 rounded-2xl border px-3 py-2.5 text-left active:scale-[0.99] transition-transform cursor-pointer ${accentClass}`}
    >
      <SessionAvatar
        session={session}
        dotClass={
          isWaiting ? "bg-status-waiting motion-safe:animate-pulse" : "bg-status-running motion-safe:animate-pulse"
        }
      />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-[14.5px] font-semibold text-text-bright">{session.title}</span>
        <span className="block truncate text-xs text-text-secondary">
          {repoBasename(session.main_repo_path || session.project_path)}
          {session.branch ? ` · ${session.branch}` : ""}
        </span>
      </span>
      <span className={`shrink-0 rounded-full px-2.5 py-1 text-xs font-bold ${badgeClass}`}>{badge}</span>
    </button>
  );
}

const UnreadActivityRow = memo(function UnreadActivityRow({
  session,
  onSelectSession,
  onMarkSessionRead,
}: {
  session: SessionResponse;
  onSelectSession: (sessionId: string) => void;
  onMarkSessionRead: (sessionId: string) => void;
}) {
  const swipeActions = useMemo<SwipeRowAction[]>(
    () => [
      {
        id: "mark-read",
        label: "Read",
        ariaLabel: `Swipe mark ${session.title} read`,
        icon: <Check className="h-4 w-4" />,
        tone: "brand",
        testId: "swipe-action-mark-read",
        onAction: () => onMarkSessionRead(session.id),
      },
    ],
    [onMarkSessionRead, session.id, session.title],
  );

  return (
    <MobileSwipeRow roundedClass="rounded-2xl" actions={swipeActions}>
      <div className="flex items-center gap-1 rounded-2xl border border-status-unread/25 bg-surface-850/80 pr-1.5">
        <button
          type="button"
          onClick={() => onSelectSession(session.id)}
          className="mobile-tap flex min-h-[60px] min-w-0 flex-1 items-center gap-3 rounded-2xl px-3 py-2 text-left active:bg-surface-800 cursor-pointer"
        >
          <SessionAvatar session={session} dotClass="bg-status-unread" />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-[14.5px] font-semibold text-text-bright">{session.title}</span>
            <span className="block truncate text-xs text-text-dim">
              {repoBasename(session.main_repo_path || session.project_path)} ·{" "}
              {formatRelativeTime(sessionActivityMs(session))}
            </span>
          </span>
        </button>
        <button
          type="button"
          onClick={() => onMarkSessionRead(session.id)}
          aria-label={`Mark ${session.title} read`}
          className="mobile-tap grid size-10 shrink-0 place-items-center rounded-xl text-text-dim active:bg-surface-800 active:text-text-primary cursor-pointer"
        >
          <Check className="h-4 w-4" aria-hidden="true" />
        </button>
      </div>
    </MobileSwipeRow>
  );
});

const EMPTY_SWIPE_ACTIONS: SwipeRowAction[] = [];

const ErrorActivityRow = memo(function ErrorActivityRow({
  session,
  readOnly,
  onSelectSession,
  onStartSession,
}: {
  session: SessionResponse;
  readOnly: boolean;
  onSelectSession: (sessionId: string) => void;
  onStartSession: (session: SessionResponse) => void;
}) {
  const swipeActions = useMemo<SwipeRowAction[]>(
    () =>
      readOnly
        ? EMPTY_SWIPE_ACTIONS
        : [
            {
              id: "resume",
              label: "Resume",
              ariaLabel: `Swipe resume ${session.title}`,
              icon: <Play className="h-4 w-4 fill-current" />,
              tone: "success",
              testId: "swipe-action-resume",
              onAction: () => onStartSession(session),
            },
          ],
    [onStartSession, readOnly, session],
  );

  return (
    <MobileSwipeRow roundedClass="rounded-2xl" disabled={readOnly} actions={swipeActions}>
      <div className="flex items-center gap-1.5 rounded-2xl border border-surface-700/60 bg-surface-850/60 pr-2">
        <button
          type="button"
          onClick={() => onSelectSession(session.id)}
          className="mobile-tap flex min-h-[56px] min-w-0 flex-1 items-center gap-3 rounded-2xl px-3 py-2 text-left active:bg-surface-800 cursor-pointer"
        >
          <SessionAvatar session={session} dotClass="bg-status-error" />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-[14px] font-medium text-text-primary">{session.title}</span>
            <span className="block truncate text-xs text-text-dim">
              {session.last_error || repoBasename(session.main_repo_path || session.project_path)}
            </span>
          </span>
        </button>
        {!readOnly && (
          <button
            type="button"
            onClick={() => onStartSession(session)}
            aria-label={`Resume ${session.title}`}
            className="mobile-tap inline-flex min-h-[36px] shrink-0 items-center gap-1 rounded-xl bg-brand-600/20 px-2.5 text-xs font-semibold text-brand-300 active:scale-95 cursor-pointer"
          >
            <Play className="h-3 w-3 fill-current" aria-hidden="true" />
            Resume
          </button>
        )}
      </div>
    </MobileSwipeRow>
  );
});
