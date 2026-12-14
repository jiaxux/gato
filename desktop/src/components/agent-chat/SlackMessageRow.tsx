import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  MessageSquare,
  Reply,
  RotateCcw,
  X,
} from "lucide-react";
import type { ChatMessage } from "../../lib/ipc";
import { getToolIconPath } from "../../lib/uiTypes";
import { RichMessageContent } from "../RichMessageContent";
import {
  formatCompactTime,
  formatRelativeTimestamp,
  formatSenderName,
  isHumanMessage,
  kindBadge,
  senderAvatarToneClass,
  senderInitial,
} from "./helpers";
import type { DisplayChatMessage, ThreadCardState } from "./types";

const LONG_MESSAGE_LINE_THRESHOLD = 14;
const LONG_MESSAGE_CHAR_THRESHOLD = 1400;

async function copyText(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below
  }
  try {
    if (typeof document !== "undefined") {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(ta);
      return ok;
    }
  } catch {
    // Ignore
  }
  return false;
}

export const ChatMessageBody = memo(function ChatMessageBody({
  body,
  sessionRoot,
  artifactDir,
  onJumpToMessage,
  onMentionClick,
  onOpenFile,
  onNotify,
}: {
  body: string;
  sessionRoot?: string;
  artifactDir?: string;
  onJumpToMessage: (seq: number) => void;
  onMentionClick?: (mention: string, meta?: { shiftKey?: boolean }) => void;
  onOpenFile?: (path: string) => void;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
}) {
  return (
    <RichMessageContent
      content={body}
      chatTokens
      sessionRoot={sessionRoot}
      artifactDir={artifactDir}
      onJumpToMessage={onJumpToMessage}
      onMentionClick={onMentionClick}
      onOpenFile={onOpenFile}
      onNotify={onNotify}
      className="mt-0.5 text-[13.5px] leading-[1.52]"
    />
  );
});

export interface SlackMessageRowProps {
  msg: DisplayChatMessage;
  isGroupStart: boolean;
  showRecipientPill: boolean;
  senderPeerTool?: string;
  sessionRoot?: string;
  artifactDir?: string;
  parentMessage?: ChatMessage;
  threadReplyCount: number;
  threadParticipants: string[];
  threadState: ThreadCardState;
  isFocusCard: boolean;
  isPinned: boolean;
  canSelectSender: boolean;
  onRegisterRef: (seq: number, node: HTMLElement | null) => void;
  onHoverEnter: (seq: number) => void;
  onHoverLeave: (seq: number) => void;
  onCardClick: (seq: number) => void;
  onJumpToMessage: (seq: number) => void;
  onOpenThread: (rootSeq: number) => void;
  onMentionClick: (mention: string, meta?: { shiftKey?: boolean }) => void;
  onOpenFile: (path: string, sessionRoot?: string) => void;
  onNotify: (message: string, tone?: "info" | "success" | "error") => void;
  onStartReply: (msg: ChatMessage) => void;
  onSelectSession: (id: string) => void;
  onRetryOptimistic?: (clientId: string) => void;
  onDismissOptimistic?: (clientId: string) => void;
}

export const SlackMessageRow = memo(function SlackMessageRow({
  msg,
  isGroupStart,
  showRecipientPill,
  senderPeerTool,
  sessionRoot,
  artifactDir,
  parentMessage,
  threadReplyCount,
  threadParticipants,
  threadState,
  isFocusCard,
  isPinned,
  canSelectSender,
  onRegisterRef,
  onHoverEnter,
  onHoverLeave,
  onCardClick,
  onJumpToMessage,
  onOpenThread,
  onMentionClick,
  onOpenFile,
  onNotify,
  onStartReply,
  onSelectSession,
  onRetryOptimistic,
  onDismissOptimistic,
}: SlackMessageRowProps) {
  const [copied, setCopied] = useState(false);
  const [expandedLong, setExpandedLong] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    };
  }, []);

  const isHuman = isHumanMessage(msg);
  const displaySender = formatSenderName(msg);
  const badge = useMemo(() => kindBadge(msg), [msg]);
  const relativeTs = useMemo(() => formatRelativeTimestamp(msg.ts), [msg.ts]);
  const compactTs = useMemo(() => formatCompactTime(msg.ts), [msg.ts]);
  const senderIcon = useMemo(
    () => (isHuman ? null : getToolIconPath(msg.from_tool || senderPeerTool)),
    [isHuman, msg.from_tool, senderPeerTool],
  );
  const initial = useMemo(
    () => senderInitial(msg.from_title, msg.from_tool, msg.from_id),
    [msg.from_title, msg.from_tool, msg.from_id],
  );

  const lineCount = useMemo(() => msg.body.split("\n").length, [msg.body]);
  const isLongMessage =
    lineCount > LONG_MESSAGE_LINE_THRESHOLD ||
    msg.body.length > LONG_MESSAGE_CHAR_THRESHOLD;

  const rowRef = useCallback(
    (node: HTMLElement | null) => {
      if (msg.seq > 0) {
        onRegisterRef(msg.seq, node);
      }
    },
    [onRegisterRef, msg.seq],
  );

  const handleOpenCardFile = useCallback(
    (path: string) => {
      onOpenFile(path, sessionRoot);
    },
    [onOpenFile, sessionRoot],
  );

  const handleCopy = useCallback(() => {
    void copyText(msg.body).then((ok) => {
      if (ok) {
        setCopied(true);
        onNotify("Copied message", "success");
        if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        copyTimerRef.current = setTimeout(() => setCopied(false), 1500);
      }
    });
  }, [msg.body, onNotify]);

  const inActiveThread = threadState === "active";
  const isDimmed = threadState === "dimmed";
  const isOptimisticPending = msg.optimisticStatus === "sending";
  const isOptimisticFailed = msg.optimisticStatus === "failed";

  const recipientLabel = useMemo(() => {
    if (msg.kind === "broadcast") {
      return msg.to_group ? `#${msg.to_group}` : "#all-agents";
    }
    if (msg.to_id === "human") return "@You";
    if (msg.to_title) {
      return msg.to_title.startsWith("@") || msg.to_title.startsWith("#")
        ? msg.to_title
        : `@${msg.to_title}`;
    }
    return null;
  }, [msg.kind, msg.to_group, msg.to_id, msg.to_title]);

  const parentPreview = useMemo(() => {
    if (!parentMessage) return null;
    const flat = parentMessage.body.replace(/\s+/g, " ").trim();
    return flat.length > 72 ? `${flat.slice(0, 69)}…` : flat;
  }, [parentMessage]);

  return (
    <article
      ref={rowRef}
      onMouseEnter={() => {
        if (msg.seq > 0) onHoverEnter(msg.seq);
      }}
      onMouseLeave={() => {
        if (msg.seq > 0) onHoverLeave(msg.seq);
      }}
      onClick={() => {
        if (msg.seq > 0) onCardClick(msg.seq);
      }}
      data-testid={
        msg.seq > 0
          ? `chat-message-${msg.seq}`
          : `chat-message-pending-${msg.clientId}`
      }
      data-thread-state={threadState}
      data-thread-pinned={isPinned ? "true" : undefined}
      data-group-start={isGroupStart ? "true" : "false"}
      data-optimistic-status={msg.optimisticStatus}
      className={`group/row relative flex gap-2.5 rounded-lg border-l-2 px-3 transition-[opacity,background-color,border-color] duration-150 ${
        isGroupStart ? "mt-2 py-1.5" : "mt-0.5 py-0.5"
      } ${
        isOptimisticFailed
          ? "border-l-[var(--gato-error)] bg-[rgb(var(--gato-error-rgb)/0.08)]"
          : inActiveThread
            ? isFocusCard
              ? "border-l-[var(--gato-accent)] bg-[var(--gato-surface)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.4)]"
              : "border-l-[var(--gato-accent)] bg-[var(--gato-surface)]"
            : isDimmed
              ? "border-l-transparent opacity-50 hover:opacity-80"
              : "border-l-transparent hover:bg-[var(--gato-surface)]"
      } ${isOptimisticPending ? "opacity-75" : ""}`}
    >
      {/* Floating Slack Hover Action Bar (solid opaque, zero blur) */}
      {msg.seq > 0 && (
        <div
          className="pointer-events-none absolute -top-2.5 right-3 z-10 flex items-center gap-0.5 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-elevated)] p-0.5 opacity-0 shadow-sm transition-opacity duration-100 group-hover/row:pointer-events-auto group-hover/row:opacity-100 group-focus-within/row:pointer-events-auto group-focus-within/row:opacity-100"
          onClick={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            onClick={() => onStartReply(msg)}
            aria-label={`Reply to #${msg.seq}`}
            title={`Reply in thread to #${msg.seq}`}
            className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            <Reply className="h-3 w-3" />
            <span className="hidden sm:inline">Reply</span>
          </button>
          {(threadReplyCount > 0 || msg.reply_to != null) && (
            <button
              type="button"
              onClick={() => onOpenThread(msg.seq)}
              aria-label={`View thread for #${msg.seq}`}
              title="View thread"
              className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-accent)] cursor-pointer"
            >
              <MessageSquare className="h-3 w-3" />
            </button>
          )}
          <button
            type="button"
            onClick={handleCopy}
            aria-label={`Copy message #${msg.seq}`}
            title="Copy message"
            className="inline-flex h-6 w-6 items-center justify-center rounded-md text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            {copied ? (
              <Check className="h-3 w-3 text-[var(--gato-running)]" />
            ) : (
              <Copy className="h-3 w-3" />
            )}
          </button>
          {canSelectSender && (
            <button
              type="button"
              onClick={() => onSelectSession(msg.from_id)}
              aria-label={`Jump to session ${displaySender}`}
              title={`Jump to session ${displaySender}`}
              className="inline-flex h-6 w-6 items-center justify-center rounded-md text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-accent)] cursor-pointer"
            >
              <ExternalLink className="h-3 w-3" />
            </button>
          )}
        </div>
      )}

      {/* Left 32px Avatar / Continuation Time Gutter */}
      <div className="w-8 shrink-0 pt-0.5">
        {isGroupStart ? (
          senderIcon ? (
            <span
              data-testid={msg.seq > 0 ? `chat-avatar-${msg.seq}` : undefined}
              className="flex h-8 w-8 items-center justify-center rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)]"
            >
              <img
                src={senderIcon}
                alt=""
                className="h-4 w-4 shrink-0 rounded-sm object-contain"
              />
            </span>
          ) : (
            <span
              data-testid={msg.seq > 0 ? `chat-avatar-${msg.seq}` : undefined}
              aria-hidden="true"
              className={`flex h-8 w-8 items-center justify-center rounded-lg border font-mono text-xs font-bold ${senderAvatarToneClass(
                msg.from_id,
              )}`}
            >
              {initial}
            </span>
          )
        ) : (
          <span className="block pt-1 text-right font-mono text-[9.5px] tabular-nums text-[var(--gato-hint)] opacity-0 transition-opacity group-hover/row:opacity-100">
            {compactTs}
          </span>
        )}
      </div>

      {/* Main Message Column */}
      <div className="min-w-0 flex-1">
        {isGroupStart && (
          <div className="flex flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
            {canSelectSender ? (
              <button
                type="button"
                onClick={(event) => {
                  event.stopPropagation();
                  onSelectSession(msg.from_id);
                }}
                title={`Switch to session ${displaySender}`}
                className="max-w-[180px] truncate text-[13px] font-semibold text-[var(--gato-text)] hover:text-[var(--gato-accent)] hover:underline cursor-pointer"
              >
                {displaySender}
              </button>
            ) : (
              <span
                className={`max-w-[180px] truncate text-[13px] font-semibold ${
                  isHuman ? "text-[var(--gato-accent)]" : "text-[var(--gato-text)]"
                }`}
                title={displaySender}
              >
                {displaySender}
              </span>
            )}

            {/* Tool badge ONLY for agent senders — never render "web"/"desktop" next to You */}
            {!isHuman && (msg.from_tool || senderPeerTool) && (
              <span className="rounded bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[10px] text-[var(--gato-dimmed)] border border-[var(--gato-border-subtle)]">
                {msg.from_tool || senderPeerTool}
              </span>
            )}

            {/* Directional recipient pill */}
            {showRecipientPill && recipientLabel && (
              <span
                data-testid={
                  msg.seq > 0 ? `chat-recipient-${msg.seq}` : undefined
                }
                className="inline-flex items-center gap-0.5 rounded-md bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[10px] text-[var(--gato-dimmed)] border border-[var(--gato-border-subtle)]"
              >
                <span aria-hidden="true" className="text-[var(--gato-hint)]">
                  →
                </span>
                <span className="max-w-[120px] truncate">{recipientLabel}</span>
              </span>
            )}

            {/* Kind pill (ask / broadcast; reply context shown in quote bar below) */}
            {badge && msg.kind !== "reply" && (
              <span
                className={`rounded-full px-1.5 py-[1px] font-mono text-[9.5px] leading-tight ${badge.styleClass}`}
              >
                {badge.label}
              </span>
            )}

            <time
              dateTime={msg.ts}
              title={msg.ts}
              className="font-mono text-[10px] tabular-nums text-[var(--gato-hint)]"
            >
              {relativeTs}
            </time>

            {msg.seq > 0 && (
              <span className="font-mono text-[10px] text-[var(--gato-hint)] opacity-75">
                #{msg.seq}
              </span>
            )}

            {msg.seq > 0 && !msg.delivered && (
              <span className="rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[9.5px] leading-tight text-[var(--gato-hint)]">
                inbox
              </span>
            )}

            {isOptimisticPending && (
              <span
                data-testid="optimistic-sending-indicator"
                className="font-mono text-[10px] text-[var(--gato-dimmed)] animate-pulse"
              >
                Sending…
              </span>
            )}
          </div>
        )}

        {/* Quoted Parent Reply Context */}
        {msg.reply_to != null && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onJumpToMessage(msg.reply_to!);
            }}
            data-testid={`chat-reply-jump-${msg.seq}`}
            title={`Jump to #${msg.reply_to}`}
            aria-label={`Jump to reply target #${msg.reply_to}`}
            className="mt-1 mb-0.5 flex max-w-full items-center gap-1.5 rounded-md border-l-2 border-[var(--gato-running)] bg-[var(--gato-surface)] px-2 py-1 text-left text-[11px] text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            <span
              aria-hidden="true"
              className="shrink-0 font-mono text-[10px] text-[var(--gato-running)]"
            >
              ↳
            </span>
            <span className="shrink-0 font-medium text-[var(--gato-text)]">
              {parentMessage ? formatSenderName(parentMessage) : `#${msg.reply_to}`}
            </span>
            <span className="shrink-0 font-mono text-[10px] text-[var(--gato-hint)]">
              #{msg.reply_to}
            </span>
            {parentPreview && (
              <span className="min-w-0 truncate text-[var(--gato-dimmed)]">
                {parentPreview}
              </span>
            )}
          </button>
        )}

        {/* Rich Body with Graceful Long-Message Folding */}
        <div
          className={
            isLongMessage && !expandedLong
              ? "relative max-h-[260px] overflow-hidden"
              : undefined
          }
        >
          <ChatMessageBody
            body={msg.body}
            sessionRoot={sessionRoot}
            artifactDir={artifactDir}
            onJumpToMessage={onJumpToMessage}
            onMentionClick={onMentionClick}
            onOpenFile={handleOpenCardFile}
            onNotify={onNotify}
          />
        </div>

        {isLongMessage && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              setExpandedLong((prev) => !prev);
            }}
            className="mt-1 inline-flex items-center gap-1 rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2 py-0.5 font-mono text-[10.5px] text-[var(--gato-accent)] transition-colors hover:bg-[var(--gato-hover)] cursor-pointer"
          >
            {expandedLong ? (
              <>
                <ChevronDown className="h-3 w-3" />
                <span>Show less</span>
              </>
            ) : (
              <>
                <ChevronRight className="h-3 w-3" />
                <span>Show more ({lineCount} lines)</span>
              </>
            )}
          </button>
        )}

        {/* Optimistic Continuation Sending / Failed Inline Retry */}
        {!isGroupStart && isOptimisticPending && (
          <div className="mt-0.5 font-mono text-[10px] text-[var(--gato-dimmed)] animate-pulse">
            Sending…
          </div>
        )}

        {isOptimisticFailed && msg.clientId && (
          <div
            role="alert"
            data-testid="optimistic-failed-bar"
            onClick={(e) => e.stopPropagation()}
            className="mt-1.5 flex flex-wrap items-center gap-2 rounded-lg border border-[rgb(var(--gato-error-rgb)/0.4)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-2.5 py-1 text-[11px] text-[var(--gato-error)]"
          >
            <AlertCircle className="h-3.5 w-3.5 shrink-0" />
            <span className="min-w-0 flex-1 truncate">
              {msg.errorMessage || "Failed to send message"}
            </span>
            {onRetryOptimistic && (
              <button
                type="button"
                onClick={() => onRetryOptimistic(msg.clientId!)}
                className="inline-flex items-center gap-1 rounded-md bg-[var(--gato-surface)] px-2 py-0.5 font-mono text-[10.5px] font-semibold text-[var(--gato-text)] border border-[var(--gato-border-subtle)] hover:border-[var(--gato-accent)] cursor-pointer"
              >
                <RotateCcw className="h-3 w-3" />
                <span>Retry</span>
              </button>
            )}
            {onDismissOptimistic && (
              <button
                type="button"
                onClick={() => onDismissOptimistic(msg.clientId!)}
                aria-label="Dismiss failed message"
                className="rounded p-0.5 text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
        )}

        {/* Slack Thread Reply Summary Bar (on thread roots with replies) */}
        {msg.seq > 0 && msg.reply_to == null && threadReplyCount > 0 && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onOpenThread(msg.seq);
            }}
            data-testid={`thread-summary-${msg.seq}`}
            className="mt-1.5 inline-flex items-center gap-2 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2.5 py-1 text-[11px] text-[var(--gato-accent)] transition-colors hover:border-[var(--gato-accent)] hover:bg-[var(--gato-hover)] cursor-pointer"
          >
            <MessageSquare className="h-3 w-3 shrink-0" />
            <span className="font-semibold">
              {threadReplyCount} {threadReplyCount === 1 ? "reply" : "replies"}
            </span>
            {threadParticipants.length > 0 && (
              <span className="truncate text-[var(--gato-dimmed)]">
                {threadParticipants.slice(0, 3).join(", ")}
              </span>
            )}
            <ChevronRight className="h-3 w-3 shrink-0 text-[var(--gato-hint)]" />
          </button>
        )}
      </div>
    </article>
  );
});
