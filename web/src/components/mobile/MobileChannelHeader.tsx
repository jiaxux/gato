import { memo } from "react";
import { ChevronLeft, FileDiff, MessageSquare, MoreHorizontal, Server, Sparkles, Terminal } from "lucide-react";
import { getAgentDisplayName, getAgentIconUrl } from "../../lib/agentIcons";
import { getRemoteMachineLabel } from "../../lib/remoteSession";
import { getStatusDotClass } from "../../lib/session";
import type { RightPanelView } from "../../lib/rightPanelView";
import type { SessionResponse } from "../../lib/types";

export interface MobileChannelHeaderProps {
  session: SessionResponse;
  /** Number of OTHER sessions waiting or unread, shown as a Slack-like badge beside the back chevron. */
  backBadgeCount: number;
  rightPanelView: RightPanelView;
  mobileAgentView: "chat" | "terminal";
  diffCount: number;
  canUseDiff: boolean;
  isOffline?: boolean;
  onBack: () => void;
  onSelectPanel: (view: RightPanelView) => void;
  onToggleAgentView: () => void;
  onOpenActions: () => void;
  onOpenAgentChat?: () => void;
}

function repoBasename(path: string | null | undefined): string {
  if (!path) return "";
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

function statusText(session: SessionResponse, agentName: string, isOffline?: boolean): string {
  if (isOffline) return "Reconnecting…";
  switch (session.status) {
    case "Running":
      return `${agentName} working…`;
    case "Starting":
      return "Starting…";
    case "Waiting":
      return "Waiting for you";
    case "Error":
      return "Error";
    case "Stopped":
      return "Stopped";
    case "Idle":
      return session.dormant ? "Dormant" : "Idle";
    default:
      return session.status;
  }
}

function subViewBadge(view: RightPanelView): string | null {
  if (view === "agent") return null;
  if (view === "diff") return "Diff";
  if (view === "paired") return "Shell";
  if (view === "files") return "Files";
  return "Plugin";
}

/**
 * Single unified 52px Slack-like channel header shown inside an active session on mobile (`< md`).
 * Replaces the stacked desktop TopBar + ChatFeedView header + MobileMainPane back bar.
 */
export const MobileChannelHeader = memo(function MobileChannelHeader({
  session,
  backBadgeCount,
  rightPanelView,
  mobileAgentView,
  diffCount,
  canUseDiff,
  isOffline = false,
  onBack,
  onSelectPanel,
  onToggleAgentView,
  onOpenActions,
  onOpenAgentChat,
}: MobileChannelHeaderProps) {
  const agentName = getAgentDisplayName(session.tool) ?? session.tool;
  const agentIcon = getAgentIconUrl(session.tool);
  const dotClass = getStatusDotClass(session);
  const isWaiting = session.status === "Waiting";
  const isWorking = session.status === "Running" || session.status === "Starting";
  const branchOrRepo = session.branch || repoBasename(session.main_repo_path || session.project_path);
  const remoteMachineLabel = getRemoteMachineLabel(session);
  const subView = subViewBadge(rightPanelView);
  const isStructured = session.view === "structured";
  const isDiffActive = rightPanelView === "diff";
  const isTerminalActive = rightPanelView === "agent" && !isStructured && mobileAgentView === "terminal";
  const chatUnread = session.chat_unread ?? 0;

  const handleBackClick = () => {
    if (rightPanelView !== "agent") {
      onSelectPanel("agent");
      return;
    }
    onBack();
  };

  return (
    <header
      data-testid="mobile-channel-header"
      className="md:hidden shrink-0 mobile-header-bar flex h-[52px] w-full max-w-full min-w-0 overflow-hidden items-center gap-1 px-1.5 z-20"
    >
      {/* Back button with Slack-style unread badge */}
      <button
        type="button"
        onClick={handleBackClick}
        aria-label={rightPanelView !== "agent" ? "Back to conversation" : "Back to channels"}
        data-testid="mobile-channel-back"
        className="mobile-tap inline-flex min-h-[44px] min-w-[44px] shrink-0 items-center justify-center gap-0.5 rounded-xl px-1.5 text-text-secondary active:bg-surface-800 active:scale-95 cursor-pointer"
      >
        <ChevronLeft className="h-5 w-5 shrink-0" strokeWidth={2.2} aria-hidden="true" />
        {rightPanelView === "agent" && backBadgeCount > 0 && (
          <span
            data-testid="mobile-back-unread-badge"
            className="min-w-[18px] h-[18px] px-1 rounded-full bg-brand-500 text-text-on-brand text-[10px] font-bold leading-[18px] text-center tabular-nums"
          >
            {backBadgeCount > 99 ? "99+" : backBadgeCount}
          </span>
        )}
      </button>

      {/* Channel identity — tapping opens session details & actions */}
      <button
        type="button"
        onClick={onOpenActions}
        data-testid="mobile-channel-title-btn"
        aria-label={`${session.title} options`}
        className="mobile-tap flex min-w-0 flex-1 overflow-hidden items-center gap-2 rounded-xl px-1 py-1 text-left active:bg-surface-800/80 cursor-pointer"
      >
        <span className="relative shrink-0">
          {agentIcon ? (
            <img
              src={agentIcon}
              alt=""
              className="size-8 rounded-lg bg-surface-800 object-contain p-1 ring-1 ring-surface-700/60"
            />
          ) : (
            <span
              aria-hidden="true"
              className="grid size-8 place-items-center rounded-lg bg-brand-600 text-xs font-bold text-text-on-brand"
            >
              {agentName.slice(0, 1).toUpperCase()}
            </span>
          )}
          <span
            aria-hidden="true"
            className={`absolute -bottom-0.5 -right-0.5 size-2.5 rounded-full ring-2 ring-surface-900 ${dotClass} ${
              isWaiting || isWorking ? "motion-safe:animate-pulse" : ""
            }`}
          />
        </span>

        <span className="min-w-0 flex-1 overflow-hidden">
          <span className="flex min-w-0 items-center gap-1">
            <span className="min-w-0 truncate text-[15px] font-semibold leading-tight text-text-primary">
              {session.title}
            </span>
            {remoteMachineLabel && (
              <span
                data-testid="mobile-header-remote-badge"
                title={`Remote machine: ${remoteMachineLabel}`}
                className="inline-flex max-w-[4.5rem] shrink-0 items-center gap-0.5 rounded-full border border-accent-500/35 bg-accent-500/12 px-1.5 py-px font-mono text-[10px] font-medium leading-tight text-accent-500"
              >
                <Server className="h-2.5 w-2.5 shrink-0" aria-hidden="true" />
                <span className="truncate">{remoteMachineLabel}</span>
              </span>
            )}
            {subView && (
              <span className="shrink-0 rounded-md bg-brand-500/15 px-1.5 py-0.5 text-[10px] font-semibold text-brand-400">
                {subView}
              </span>
            )}
          </span>
          <span className="block min-w-0 truncate text-[11.5px] leading-tight text-text-dim">
            <span
              className={isWaiting ? "text-status-waiting font-medium" : isWorking ? "text-status-running" : undefined}
            >
              {statusText(session, agentName, isOffline)}
            </span>
            {branchOrRepo && (
              <>
                <span aria-hidden="true"> · </span>
                <span className="font-mono text-[11px]">{branchOrRepo}</span>
              </>
            )}
          </span>
        </span>
      </button>

      {/* Right actions: Agent Chat unread pill, Diff pill, Chat/Terminal 1-tap toggle, More sheet */}
      <div className="flex shrink-0 items-center gap-0.5">
        {chatUnread > 0 && onOpenAgentChat && (
          <button
            type="button"
            onClick={onOpenAgentChat}
            aria-label={`Agent chat, ${chatUnread} unread`}
            data-testid="mobile-header-agent-chat"
            className="group mobile-tap inline-flex min-h-[44px] min-w-[38px] shrink-0 items-center justify-center rounded-xl px-0.5 active:scale-95 cursor-pointer"
          >
            <span className="inline-flex h-[26px] items-center gap-1 rounded-full bg-status-waiting/15 px-2 font-mono text-[11px] font-bold text-status-waiting ring-1 ring-status-waiting/40 tabular-nums transition-colors group-active:bg-status-waiting/25">
              <Sparkles className="h-3 w-3 shrink-0" aria-hidden="true" />
              <span>{chatUnread > 99 ? "99+" : chatUnread}</span>
            </span>
          </button>
        )}

        {canUseDiff && (
          <button
            type="button"
            onClick={() => onSelectPanel(isDiffActive ? "agent" : "diff")}
            aria-label={isDiffActive ? "Close diff" : diffCount > 0 ? `View diff (${diffCount} files)` : "View diff"}
            aria-pressed={isDiffActive}
            data-testid="mobile-header-diff"
            className={`mobile-tap inline-flex min-h-[44px] min-w-[40px] items-center justify-center gap-1 rounded-xl px-2 text-xs font-semibold transition-colors active:scale-95 cursor-pointer ${
              isDiffActive
                ? "bg-brand-500/15 text-brand-400"
                : diffCount > 0
                  ? "text-text-primary active:bg-surface-800"
                  : "text-text-secondary active:bg-surface-800"
            }`}
          >
            <FileDiff className="h-[18px] w-[18px] shrink-0" aria-hidden="true" />
            {diffCount > 0 && (
              <span className="rounded-full bg-surface-800 px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-text-primary ring-1 ring-surface-700/70">
                {diffCount}
              </span>
            )}
          </button>
        )}

        {!isStructured && (
          <button
            type="button"
            onClick={() => {
              if (rightPanelView !== "agent") {
                onSelectPanel("agent");
              } else {
                onToggleAgentView();
              }
            }}
            aria-label={isTerminalActive ? "Switch to chat view" : "Switch to terminal view"}
            aria-pressed={isTerminalActive}
            data-testid="mobile-header-mode-toggle"
            className={`mobile-tap inline-flex min-h-[44px] min-w-[40px] items-center justify-center rounded-xl transition-colors active:scale-95 cursor-pointer ${
              isTerminalActive ? "bg-brand-500/15 text-brand-400" : "text-text-secondary active:bg-surface-800"
            }`}
          >
            {isTerminalActive ? (
              <MessageSquare className="h-[18px] w-[18px]" aria-hidden="true" />
            ) : (
              <Terminal className="h-[18px] w-[18px]" aria-hidden="true" />
            )}
          </button>
        )}

        <button
          type="button"
          onClick={onOpenActions}
          aria-label="Session actions"
          data-testid="mobile-header-actions"
          className="mobile-tap inline-flex min-h-[44px] min-w-[40px] items-center justify-center rounded-xl text-text-secondary active:bg-surface-800 active:scale-95 cursor-pointer"
        >
          <MoreHorizontal className="h-5 w-5" aria-hidden="true" />
        </button>
      </div>
    </header>
  );
});
