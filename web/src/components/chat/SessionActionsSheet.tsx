import { memo, useCallback, useEffect, useRef } from "react";
import type { ReactNode } from "react";
import { MessageSquare, Server } from "lucide-react";

import { getAgentDisplayName, getAgentIconUrl } from "../../lib/agentIcons";
import { getRemoteMachineLabel } from "../../lib/remoteSession";
import type { SessionResponse, SessionStatus } from "../../lib/types";

const DISMISS_DRAG_PX = 56;

export interface SessionActionsSheetProps {
  open: boolean;
  onClose: () => void;
  session: SessionResponse | null;
  onStart?: (session: SessionResponse) => void | Promise<void>;
  onStop?: (session: SessionResponse) => void | Promise<void>;
  onRestart?: (session: SessionResponse) => void | Promise<void>;
  onPin?: (session: SessionResponse) => void | Promise<void>;
  onArchive?: (session: SessionResponse) => void | Promise<void>;
  onToggleUnread?: (session: SessionResponse) => void | Promise<void>;
  onOpenTerminal?: (session: SessionResponse) => void;
  onOpenDiff?: (session: SessionResponse) => void;
  onOpenFiles?: (session: SessionResponse) => void;
  onOpenPairedTerminal?: (session: SessionResponse) => void;
  onOpenAgentChat?: (session: SessionResponse) => void;
  onDelete?: (session: SessionResponse) => void | Promise<void>;
}

function statusDotClass(status: SessionStatus): string {
  switch (status) {
    case "Running":
      return "bg-status-running";
    case "Waiting":
      return "bg-status-waiting";
    case "Starting":
    case "Creating":
      return "bg-status-starting";
    case "Error":
      return "bg-status-error";
    case "Stopped":
      return "bg-status-stopped";
    default:
      return "bg-status-idle";
  }
}

function statusLabel(status: SessionStatus): string {
  switch (status) {
    case "Running":
      return "Running";
    case "Waiting":
      return "Waiting";
    case "Starting":
      return "Starting";
    case "Error":
      return "Error";
    case "Stopped":
      return "Stopped";
    case "Idle":
      return "Idle";
    default:
      return status;
  }
}

function projectBasename(path: string): string {
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

/** Native iOS-style slide-up action sheet for mobile session triage & pane switching.
 *  Supports backdrop tap, Escape key, and smooth swipe-down dismissal. */
export const SessionActionsSheet = memo(function SessionActionsSheet({
  open,
  onClose,
  session,
  onStart,
  onStop,
  onRestart,
  onPin,
  onArchive,
  onToggleUnread,
  onOpenTerminal,
  onOpenDiff,
  onOpenFiles,
  onOpenPairedTerminal,
  onOpenAgentChat,
  onDelete,
}: SessionActionsSheetProps) {
  const sheetRef = useRef<HTMLDivElement | null>(null);
  const scrollBodyRef = useRef<HTMLDivElement | null>(null);
  const dragStartYRef = useRef<number | null>(null);
  const dragDeltaYRef = useRef(0);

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
    // Only start sheet-dismiss drag when scrolled to the top of the sheet body.
    if (scrollBodyRef.current && scrollBodyRef.current.scrollTop > 0) return;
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

  if (!open || !session) return null;

  const isDead = session.status === "Stopped" || session.status === "Error";
  const isPinned = Boolean(session.pinned_at);
  const isArchived = Boolean(session.archived_at);
  const isUnread = Boolean(session.unread);
  const chatUnread = session.chat_unread ?? 0;
  const agentName = getAgentDisplayName(session.tool) ?? session.tool;
  const agentIcon = getAgentIconUrl(session.tool);
  const repoLabel = projectBasename(session.main_repo_path ?? session.project_path);
  const remoteMachineLabel = getRemoteMachineLabel(session);

  const runAction = (fn?: (s: SessionResponse) => void | Promise<void>) => {
    if (!fn) return;
    onClose();
    void fn(session);
  };

  const hasNavActions = Boolean(onOpenAgentChat || onOpenTerminal || onOpenDiff || onOpenFiles || onOpenPairedTerminal);
  const showStart = isDead && Boolean(onStart);
  const showRestart = Boolean(onRestart) && (!isDead || !onStart);
  const showStop = !isDead && Boolean(onStop);
  const hasLifecycleOrTriage = Boolean(showStart || showRestart || showStop || onPin || onToggleUnread || onArchive);

  return (
    <div
      className="fixed inset-x-0 z-50 flex flex-col justify-end overscroll-none"
      style={{ top: "var(--mobile-vv-top, 0px)", height: "var(--mobile-vv-height, 100%)" }}
      data-no-swipe-drawer="true"
    >
      <div
        className="absolute inset-0 bg-black/55 animate-fade-in"
        onClick={onClose}
        data-testid="session-actions-backdrop"
      />
      <div
        ref={sheetRef}
        onTouchStart={handleTouchStart}
        onTouchMove={handleTouchMove}
        onTouchEnd={handleTouchEnd}
        onTouchCancel={handleTouchEnd}
        className="relative flex max-h-[85%] flex-col rounded-t-2xl border-t border-surface-700/50 bg-surface-900 shadow-2xl animate-sheet-up overscroll-contain pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)]"
        style={{
          paddingBottom: "var(--mobile-nav-bottom-pad, max(0.625rem, calc(env(safe-area-inset-bottom, 0px) - 14px)))",
        }}
        role="dialog"
        aria-modal="true"
        aria-label={`Actions for ${session.title}`}
        data-testid="session-actions-sheet"
      >
        {/* Drag handle */}
        <div className="flex shrink-0 justify-center py-2.5">
          <div className="h-1 w-10 rounded-full bg-surface-500/50" />
        </div>

        {/* Session header */}
        <div className="flex shrink-0 items-center gap-3 border-b border-surface-700/50 px-4 pb-3">
          <div className="relative shrink-0">
            {agentIcon ? (
              <img src={agentIcon} alt="" className="size-10 rounded-xl bg-surface-800 object-contain p-1.5" />
            ) : (
              <div
                aria-hidden
                className="grid size-10 place-items-center rounded-xl bg-brand-600 text-sm font-semibold text-text-on-brand"
              >
                {agentName.slice(0, 1).toUpperCase()}
              </div>
            )}
            <span
              aria-hidden
              className={`absolute -bottom-0.5 -right-0.5 size-3 rounded-full ring-2 ring-surface-900 ${statusDotClass(session.status)}`}
            />
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-1.5">
              <div className="min-w-0 truncate text-[16px] font-semibold leading-tight text-text-primary">
                {session.title}
              </div>
              {remoteMachineLabel && (
                <span
                  data-testid="session-actions-remote-badge"
                  title={`Remote machine: ${remoteMachineLabel}`}
                  className="inline-flex max-w-[7.5rem] shrink-0 items-center gap-1 rounded-full border border-accent-500/35 bg-accent-500/12 px-2 py-0.5 font-mono text-[10.5px] font-medium leading-tight text-accent-500"
                >
                  <Server className="h-2.5 w-2.5 shrink-0" aria-hidden="true" />
                  <span className="truncate">{remoteMachineLabel}</span>
                </span>
              )}
            </div>
            <div className="mt-0.5 flex items-center gap-1.5 text-xs text-text-dim">
              <span className="shrink-0 font-medium text-text-secondary">{statusLabel(session.status)}</span>
              {repoLabel && (
                <>
                  <span aria-hidden>·</span>
                  <span className="truncate font-mono">{repoLabel}</span>
                </>
              )}
              {session.branch && (
                <>
                  <span aria-hidden>·</span>
                  <span className="truncate font-mono text-branch">{session.branch}</span>
                </>
              )}
            </div>
          </div>
        </div>

        {/* Scrollable grouped actions */}
        <div
          ref={scrollBodyRef}
          className="flex-1 overflow-y-auto overscroll-contain px-3 pt-3 pb-2 space-y-2.5 [-webkit-overflow-scrolling:touch]"
        >
          {hasNavActions && (
            <ActionGroup>
              {onOpenAgentChat && (
                <ActionRow
                  icon={<MessageSquare className="h-[18px] w-[18px]" aria-hidden="true" />}
                  label="Agent Chat"
                  hint={
                    chatUnread > 0
                      ? `${chatUnread} unread peer ${chatUnread === 1 ? "message" : "messages"}`
                      : "1-to-1 agent conversations"
                  }
                  badge={chatUnread}
                  testId="session-action-agent-chat"
                  onClick={() => runAction(onOpenAgentChat)}
                />
              )}
              {onOpenTerminal && (
                <ActionRow
                  icon={<TerminalIcon />}
                  label="Open Terminal"
                  hint="Switch to live PTY view"
                  testId="session-action-terminal"
                  onClick={() => runAction(onOpenTerminal)}
                />
              )}
              {onOpenDiff && (
                <ActionRow
                  icon={<DiffIcon />}
                  label="View Diff"
                  hint="Inspect changed files and review"
                  testId="session-action-diff"
                  onClick={() => runAction(onOpenDiff)}
                />
              )}
              {onOpenFiles && (
                <ActionRow
                  icon={<FilesIcon />}
                  label="Browse Files"
                  hint="Explore project files"
                  testId="session-action-files"
                  onClick={() => runAction(onOpenFiles)}
                />
              )}
              {onOpenPairedTerminal && (
                <ActionRow
                  icon={<ShellIcon />}
                  label="Paired Terminal"
                  hint="Open host or container shell"
                  testId="session-action-paired"
                  onClick={() => runAction(onOpenPairedTerminal)}
                />
              )}
            </ActionGroup>
          )}

          {hasLifecycleOrTriage && (
            <ActionGroup>
              {showStart && (
                <ActionRow
                  icon={<PlayIcon />}
                  label={session.status === "Error" ? "Restart / Start Session" : "Resume Session"}
                  hint="Wake up the agent session"
                  tone="brand"
                  testId="session-action-start"
                  onClick={() => runAction(onStart)}
                />
              )}
              {showRestart && (
                <ActionRow
                  icon={<RestartIcon />}
                  label="Restart Session"
                  testId="session-action-restart"
                  onClick={() => runAction(onRestart)}
                />
              )}
              {showStop && (
                <ActionRow
                  icon={<StopIcon />}
                  label="Stop Session"
                  hint="Pause agent and tear down pane"
                  testId="session-action-stop"
                  onClick={() => runAction(onStop)}
                />
              )}
              {onPin && (
                <ActionRow
                  icon={<PinIcon filled={isPinned} />}
                  label={isPinned ? "Unpin" : "Pin to Top"}
                  testId="session-action-pin"
                  onClick={() => runAction(onPin)}
                />
              )}
              {onToggleUnread && (
                <ActionRow
                  icon={<UnreadIcon unread={isUnread} />}
                  label={isUnread ? "Mark as Read" : "Mark as Unread"}
                  testId="session-action-unread"
                  onClick={() => runAction(onToggleUnread)}
                />
              )}
              {onArchive && (
                <ActionRow
                  icon={<ArchiveIcon />}
                  label={isArchived ? "Unarchive" : "Archive"}
                  testId="session-action-archive"
                  onClick={() => runAction(onArchive)}
                />
              )}
            </ActionGroup>
          )}

          {onDelete && (
            <ActionGroup>
              <ActionRow
                icon={<TrashIcon />}
                label="Delete Session"
                tone="danger"
                testId="session-action-delete"
                onClick={() => runAction(onDelete)}
              />
            </ActionGroup>
          )}

          <button
            type="button"
            onClick={onClose}
            data-testid="session-action-cancel"
            className="w-full min-h-[48px] rounded-2xl bg-surface-850 px-4 py-3 text-center text-[15px] font-semibold text-text-primary active:bg-surface-800 active:scale-[0.99] transition-[background-color,transform] duration-100 cursor-pointer touch-manipulation"
          >
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
});

function ActionGroup({ children }: { children: ReactNode }) {
  return (
    <div className="overflow-hidden rounded-2xl border border-surface-700/40 bg-surface-850/90 divide-y divide-surface-700/40">
      {children}
    </div>
  );
}

function ActionRow({
  icon,
  label,
  hint,
  badge,
  tone = "default",
  testId,
  onClick,
}: {
  icon: ReactNode;
  label: string;
  hint?: string;
  badge?: number;
  tone?: "default" | "brand" | "danger";
  testId: string;
  onClick: () => void;
}) {
  const toneClass =
    tone === "danger"
      ? "text-status-error active:bg-status-error/10"
      : tone === "brand"
        ? "text-brand-400 active:bg-brand-600/15"
        : "text-text-primary active:bg-surface-800";

  return (
    <button
      type="button"
      onClick={onClick}
      data-testid={testId}
      className={`flex w-full min-h-[48px] items-center gap-3 px-4 py-2.5 text-left transition-colors duration-100 cursor-pointer touch-manipulation ${toneClass}`}
    >
      <span className="grid size-6 shrink-0 place-items-center opacity-90" aria-hidden>
        {icon}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block text-[15px] font-medium leading-snug">{label}</span>
        {hint && <span className="block text-xs text-text-dim leading-tight">{hint}</span>}
      </span>
      {badge != null && badge > 0 && (
        <span
          data-testid={`${testId}-badge`}
          className="inline-flex h-[22px] min-w-[22px] shrink-0 items-center justify-center rounded-full bg-status-waiting px-1.5 font-mono text-[11px] font-bold text-surface-950 tabular-nums"
        >
          {badge > 99 ? "99+" : badge}
        </span>
      )}
    </button>
  );
}

function TerminalIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="m7.5 9.5 3 2.5-3 2.5M13 14.5h3.5" />
    </svg>
  );
}

function DiffIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M12 3v14M5 10h14M5 20h14" />
    </svg>
  );
}

function FilesIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M4 6a2 2 0 0 1 2-2h4l2 2h6a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6Z" />
    </svg>
  );
}

function ShellIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="m4 17 6-6-6-6M12 19h8" />
    </svg>
  );
}

function PlayIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <polygon points="6 4 20 12 6 20 6 4" />
    </svg>
  );
}

function StopIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <rect x="6" y="6" width="12" height="12" rx="2" />
    </svg>
  );
}

function RestartIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M3 12a9 9 0 1 0 3-6.7L3 8" />
      <path d="M3 3v5h5" />
    </svg>
  );
}

function PinIcon({ filled }: { filled: boolean }) {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill={filled ? "currentColor" : "none"}
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M12 17v5" />
      <path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z" />
    </svg>
  );
}

function UnreadIcon({ unread }: { unread: boolean }) {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      {unread ? (
        <path d="M20 6 9 17l-5-5" />
      ) : (
        <>
          <circle cx="12" cy="12" r="5" fill="currentColor" />
        </>
      )}
    </svg>
  );
}

function ArchiveIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <rect x="3" y="4" width="18" height="4" rx="1" />
      <path d="M5 8v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8" />
      <path d="M10 12h4" />
    </svg>
  );
}

function TrashIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M3 6h18" />
      <path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2" />
      <path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6" />
    </svg>
  );
}
