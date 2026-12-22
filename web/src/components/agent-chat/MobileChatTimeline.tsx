import {
  lazy,
  memo,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
} from "react";
import {
  AlertCircle,
  ArrowDown,
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Copy,
  ExternalLink,
  Hash,
  MessageSquare,
  RefreshCw,
  Reply,
  RotateCcw,
  X,
} from "lucide-react";
import type { ChatMessage } from "../../lib/api";
import { useIosEdgeSwipeGuard } from "../../hooks/useIosEdgeSwipeGuard";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { getAgentIconUrl } from "../../lib/agentIcons";
import { writeClipboard } from "../../lib/clipboard";
import { extractSingleMediaPath } from "../../lib/media";
import { statusDotClass } from "../../lib/statusDotClass";
import { InlineMediaGallery } from "../InlineMediaAttachments";

const WebMediaPreviewModal = lazy(() =>
  import("../WebMediaPreviewModal").then((m) => ({ default: m.WebMediaPreviewModal })),
);

function resolveMessageMediaSessionId(
  msg: Pick<ChatMessage, "from_id" | "to_id">,
  selectedDmPeer: EnrichedPeer | null,
  selectedPairPeers?: { peerA: PairParticipant; peerB: PairParticipant } | null,
): string | null {
  if (msg.from_id && msg.from_id !== "human") return msg.from_id;
  if (msg.to_id && msg.to_id !== "human") return msg.to_id;
  if (selectedDmPeer?.id && selectedDmPeer.id !== "human") return selectedDmPeer.id;
  if (selectedPairPeers?.peerA.id && selectedPairPeers.peerA.id !== "human") return selectedPairPeers.peerA.id;
  return null;
}
import {
  buildGroupedTimelineEntries,
  formatCompactTime,
  formatRelativeTimestamp,
  formatSenderName,
  handleTouchDismissEnd,
  handleTouchDismissMove,
  handleTouchDismissStart,
  isHumanMessage,
  isWorkingStatus,
  kindBadge,
  senderAvatarToneClass,
  senderInitial,
  tokenizeMessageBody,
  type TouchScrollDismissState,
} from "./helpers";
import type {
  ChannelSelection,
  DisplayChatMessage,
  EnrichedPeer,
  GroupChannelSummary,
  PairParticipant,
  ThreadIndex,
} from "./types";

const LONG_MESSAGE_LINE_THRESHOLD = 14;
const LONG_MESSAGE_CHAR_THRESHOLD = 1400;
const BOTTOM_SLACK_PX = 96;

export interface ChatMessageBodyProps {
  body: string;
  onJumpToMessage: (seq: number) => void;
  onMentionClick?: (mention: string) => void;
  onOpenMedia?: (mediaPath: string) => void;
}

export const ChatMessageBody = memo(function ChatMessageBody({
  body,
  onJumpToMessage,
  onMentionClick,
  onOpenMedia,
}: ChatMessageBodyProps): ReactElement {
  const tokens = useMemo(() => tokenizeMessageBody(body), [body]);
  const nodes: ReactNode[] = tokens.map((tok, index) => {
    switch (tok.kind) {
      case "text":
        return tok.value;
      case "code": {
        const mediaPath = onOpenMedia ? extractSingleMediaPath(tok.value) : null;
        if (mediaPath && onOpenMedia) {
          return (
            <button
              key={index}
              type="button"
              data-chat-token="code"
              data-media-path={mediaPath}
              onClick={(event) => {
                event.stopPropagation();
                onOpenMedia(mediaPath);
              }}
              className="inline-flex items-baseline rounded border border-sky-500/35 bg-sky-500/12 px-1 py-0.5 font-mono text-[0.86em] text-sky-400 underline decoration-sky-400/45 underline-offset-2 active:bg-sky-500/20 cursor-pointer touch-manipulation"
            >
              {tok.value}
            </button>
          );
        }
        return (
          <code
            key={index}
            data-chat-token="code"
            className="rounded border border-surface-700/60 bg-surface-800/80 px-1 py-0.5 font-mono text-[0.86em] text-accent-500"
          >
            {tok.value}
          </code>
        );
      }
      case "command":
        return (
          <span
            key={index}
            data-chat-token="command"
            className="inline-flex items-baseline rounded border border-accent-500/35 bg-accent-500/12 px-1.5 py-0.5 font-mono text-[0.85em] font-medium text-accent-500"
          >
            {tok.value}
          </span>
        );
      case "path": {
        const mediaPath = onOpenMedia ? extractSingleMediaPath(tok.value) : null;
        if (mediaPath && onOpenMedia) {
          return (
            <button
              key={index}
              type="button"
              data-chat-token="path"
              data-media-path={mediaPath}
              onClick={(event) => {
                event.stopPropagation();
                onOpenMedia(mediaPath);
              }}
              className="inline font-mono text-[0.88em] text-sky-400 underline decoration-sky-400/55 underline-offset-2 active:text-sky-300 cursor-pointer touch-manipulation"
            >
              {tok.value}
            </button>
          );
        }
        return (
          <span
            key={index}
            data-chat-token="path"
            className="font-mono text-[0.88em] text-sky-400 underline decoration-sky-400/45 underline-offset-2"
          >
            {tok.value}
          </span>
        );
      }
      case "mention":
        return onMentionClick ? (
          <button
            key={index}
            type="button"
            data-chat-token="mention"
            onClick={(event) => {
              event.stopPropagation();
              onMentionClick(tok.value);
            }}
            className="inline-flex items-baseline rounded-md border border-violet-500/35 bg-violet-500/14 px-1 py-0 font-mono text-[0.88em] font-medium text-violet-400 active:bg-violet-500/25 cursor-pointer touch-manipulation"
          >
            {tok.value}
          </button>
        ) : (
          <span
            key={index}
            data-chat-token="mention"
            className="inline-flex items-baseline rounded-md border border-violet-500/35 bg-violet-500/14 px-1 py-0 font-mono text-[0.88em] font-medium text-violet-400"
          >
            {tok.value}
          </span>
        );
      case "ref":
        return (
          <button
            key={index}
            type="button"
            data-chat-token="ref"
            data-chat-ref={tok.seq}
            onClick={(event) => {
              event.stopPropagation();
              onJumpToMessage(tok.seq);
            }}
            title={`Jump to #${tok.seq}`}
            aria-label={`Jump to message #${tok.seq}`}
            className="inline-flex items-baseline rounded border border-brand-500/40 bg-brand-500/15 px-1 py-0 font-mono text-[0.86em] font-semibold text-brand-400 active:bg-brand-500/25 cursor-pointer touch-manipulation"
          >
            {tok.value}
          </button>
        );
    }
  });

  return (
    <p className="mt-0.5 whitespace-pre-wrap break-words [overflow-wrap:anywhere] text-[15px] leading-[1.48] text-text-primary">
      {nodes}
    </p>
  );
});

interface MobileMessageRowProps {
  msg: DisplayChatMessage;
  isGroupStart: boolean;
  showRecipientPill: boolean;
  senderPeerTool?: string;
  parentMessage?: ChatMessage;
  threadReplyCount: number;
  threadParticipants: string[];
  isHighlighted: boolean;
  actionsOpen: boolean;
  canJumpToSender: boolean;
  readOnly: boolean;
  mediaSessionId: string | null;
  onOpenMedia: (sessionId: string, mediaPath: string) => void;
  onRegisterRef: (seq: number, node: HTMLElement | null) => void;
  onToggleActions: (seq: number) => void;
  onJumpToMessage: (seq: number) => void;
  onOpenThread: (rootSeq: number) => void;
  onStartReply: (msg: ChatMessage) => void;
  onMentionClick: (mention: string) => void;
  onJumpToSession?: (sessionId: string) => void;
  onRetryOptimistic: (clientId: string) => void;
  onDismissOptimistic: (clientId: string) => void;
}

const MobileMessageRow = memo(function MobileMessageRow({
  msg,
  isGroupStart,
  showRecipientPill,
  senderPeerTool,
  parentMessage,
  threadReplyCount,
  threadParticipants,
  isHighlighted,
  actionsOpen,
  canJumpToSender,
  readOnly,
  mediaSessionId,
  onOpenMedia,
  onRegisterRef,
  onToggleActions,
  onJumpToMessage,
  onOpenThread,
  onStartReply,
  onMentionClick,
  onJumpToSession,
  onRetryOptimistic,
  onDismissOptimistic,
}: MobileMessageRowProps) {
  const [expandedLong, setExpandedLong] = useState(false);
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    };
  }, []);

  const isHuman = isHumanMessage(msg);
  const displaySender = formatSenderName(msg);
  const badge = useMemo(() => kindBadge(msg), [msg]);
  const relativeTs = useMemo(() => formatRelativeTimestamp(msg.ts, undefined, true), [msg.ts]);
  const compactTs = useMemo(() => formatCompactTime(msg.ts), [msg.ts]);
  const senderIcon = useMemo(
    () => (isHuman ? null : getAgentIconUrl(msg.from_tool || senderPeerTool)),
    [isHuman, msg.from_tool, senderPeerTool],
  );
  const initial = useMemo(
    () => senderInitial(msg.from_title, msg.from_tool, msg.from_id),
    [msg.from_title, msg.from_tool, msg.from_id],
  );

  const lineCount = useMemo(() => msg.body.split("\n").length, [msg.body]);
  const isLongMessage = lineCount > LONG_MESSAGE_LINE_THRESHOLD || msg.body.length > LONG_MESSAGE_CHAR_THRESHOLD;

  const rowRef = useCallback(
    (node: HTMLElement | null) => {
      if (msg.seq > 0) onRegisterRef(msg.seq, node);
    },
    [msg.seq, onRegisterRef],
  );

  const handleCopy = useCallback(() => {
    void writeClipboard(msg.body).then((ok) => {
      if (ok) {
        setCopied(true);
        if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        copyTimerRef.current = setTimeout(() => setCopied(false), 1500);
      }
    });
  }, [msg.body]);

  const handleOpenRowMedia = useCallback(
    (mediaPath: string) => {
      if (!mediaSessionId) return;
      onOpenMedia(mediaSessionId, mediaPath);
    },
    [mediaSessionId, onOpenMedia],
  );

  const recipientLabel = useMemo(() => {
    if (msg.kind === "broadcast") {
      return msg.to_group ? `#${msg.to_group}` : "#all-agents";
    }
    if (msg.to_id === "human") return "@You";
    if (msg.to_title) {
      return msg.to_title.startsWith("@") || msg.to_title.startsWith("#") ? msg.to_title : `@${msg.to_title}`;
    }
    return null;
  }, [msg.kind, msg.to_group, msg.to_id, msg.to_title]);

  const parentPreview = useMemo(() => {
    if (!parentMessage) return null;
    const flat = parentMessage.body.replace(/\s+/g, " ").trim();
    return flat.length > 64 ? `${flat.slice(0, 61)}…` : flat;
  }, [parentMessage]);

  const isOptimisticPending = msg.optimisticStatus === "sending";
  const isOptimisticFailed = msg.optimisticStatus === "failed";

  return (
    <article
      ref={rowRef}
      onClick={() => {
        if (msg.seq <= 0) return;
        const selection = typeof window !== "undefined" ? window.getSelection()?.toString() : "";
        if (selection) return;
        onToggleActions(msg.seq);
      }}
      data-testid={msg.seq > 0 ? `mobile-chat-message-${msg.seq}` : `mobile-chat-pending-${msg.clientId}`}
      data-group-start={isGroupStart ? "true" : "false"}
      className={`relative flex gap-2.5 px-3.5 transition-colors duration-150 ${
        isGroupStart ? "mt-2.5 py-1.5" : "mt-0.5 py-0.5"
      } ${
        isOptimisticFailed
          ? "bg-status-error/10 border-l-2 border-l-status-error"
          : isHighlighted
            ? "bg-brand-500/12 border-l-2 border-l-brand-500"
            : actionsOpen
              ? "bg-surface-850/90 border-l-2 border-l-surface-600"
              : "border-l-2 border-l-transparent active:bg-surface-850/60"
      } ${isOptimisticPending ? "opacity-70" : ""}`}
    >
      {/* Left 36px Avatar or Compact Time Gutter */}
      <div className="w-9 shrink-0 pt-0.5">
        {isGroupStart ? (
          senderIcon ? (
            <span className="flex h-9 w-9 items-center justify-center rounded-xl border border-surface-700/70 bg-surface-850">
              <img src={senderIcon} alt="" className="h-5 w-5 rounded-sm object-contain" />
            </span>
          ) : (
            <span
              aria-hidden="true"
              className={`flex h-9 w-9 items-center justify-center rounded-xl border font-mono text-sm font-bold ${senderAvatarToneClass(msg.from_id)}`}
            >
              {initial}
            </span>
          )
        ) : (
          <span className="block pt-1 text-right font-mono text-[10px] tabular-nums text-text-dim/70">{compactTs}</span>
        )}
      </div>

      {/* Message Content Column */}
      <div className="min-w-0 flex-1">
        {isGroupStart && (
          <div className="flex flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
            {canJumpToSender && onJumpToSession ? (
              <button
                type="button"
                onClick={(event) => {
                  event.stopPropagation();
                  onJumpToSession(msg.from_id);
                }}
                className="max-w-[175px] truncate text-[14.5px] font-semibold text-text-bright active:text-brand-400 cursor-pointer touch-manipulation"
              >
                {displaySender}
              </button>
            ) : (
              <span
                className={`max-w-[175px] truncate text-[14.5px] font-semibold ${
                  isHuman ? "text-brand-400" : "text-text-bright"
                }`}
              >
                {displaySender}
              </span>
            )}

            {!isHuman && (msg.from_tool || senderPeerTool) && (
              <span className="rounded bg-surface-800 px-1.5 py-[1px] font-mono text-[10px] text-text-dim border border-surface-700/60">
                {msg.from_tool || senderPeerTool}
              </span>
            )}

            {showRecipientPill && recipientLabel && (
              <span className="inline-flex items-center gap-0.5 rounded bg-surface-850 px-1.5 py-[1px] font-mono text-[10px] text-text-secondary border border-surface-700/60">
                <span aria-hidden="true" className="text-text-dim">
                  →
                </span>
                <span className="max-w-[110px] truncate">{recipientLabel}</span>
              </span>
            )}

            {badge && (
              <span className={`rounded-full px-1.5 py-[1px] font-mono text-[10px] leading-tight ${badge.className}`}>
                {badge.label}
              </span>
            )}

            <time dateTime={msg.ts} className="font-mono text-[11px] tabular-nums text-text-dim">
              {relativeTs}
            </time>

            {msg.seq > 0 && <span className="font-mono text-[10px] text-text-dim/75">#{msg.seq}</span>}

            {msg.seq > 0 && !msg.delivered && (
              <span className="rounded-full bg-surface-800 px-1.5 py-[1px] font-mono text-[10px] text-text-dim">
                inbox
              </span>
            )}

            {isOptimisticPending && (
              <span className="font-mono text-[10.5px] text-text-muted animate-pulse">Sending…</span>
            )}
          </div>
        )}

        {/* Quoted Parent Reply Preview */}
        {msg.reply_to != null && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onOpenThread(msg.reply_to!);
            }}
            data-testid={`mobile-reply-quote-${msg.seq}`}
            className="mt-1 mb-0.5 flex max-w-full items-center gap-1.5 rounded-lg border-l-2 border-status-running bg-surface-850 px-2.5 py-1.5 text-left text-xs text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
          >
            <span aria-hidden="true" className="shrink-0 font-mono text-[11px] text-status-running">
              ↳
            </span>
            <span className="shrink-0 font-medium text-text-primary">
              {parentMessage ? formatSenderName(parentMessage) : `#${msg.reply_to}`}
            </span>
            <span className="shrink-0 font-mono text-[10.5px] text-text-dim">#{msg.reply_to}</span>
            {parentPreview && <span className="min-w-0 truncate text-text-muted">{parentPreview}</span>}
          </button>
        )}

        {/* Body with long-message fold */}
        <div className={isLongMessage && !expandedLong ? "relative max-h-[260px] overflow-hidden" : undefined}>
          <ChatMessageBody
            body={msg.body}
            onJumpToMessage={onJumpToMessage}
            onMentionClick={onMentionClick}
            onOpenMedia={mediaSessionId ? handleOpenRowMedia : undefined}
          />
        </div>

        {mediaSessionId && (
          <InlineMediaGallery
            sessionId={mediaSessionId}
            text={msg.body}
            excludeMarkdownImages={false}
            onOpenMedia={handleOpenRowMedia}
          />
        )}

        {isLongMessage && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              setExpandedLong((prev) => !prev);
            }}
            className="mt-1.5 inline-flex min-h-[34px] items-center gap-1 rounded-lg border border-surface-700 bg-surface-850 px-2.5 py-1 font-mono text-xs text-brand-400 active:bg-surface-800 cursor-pointer touch-manipulation"
          >
            {expandedLong ? (
              <>
                <ChevronDown className="h-3.5 w-3.5" />
                <span>Show less</span>
              </>
            ) : (
              <>
                <ChevronRight className="h-3.5 w-3.5" />
                <span>Show more ({lineCount} lines)</span>
              </>
            )}
          </button>
        )}

        {!isGroupStart && isOptimisticPending && (
          <div className="mt-0.5 font-mono text-[10.5px] text-text-muted animate-pulse">Sending…</div>
        )}

        {isOptimisticFailed && msg.clientId && (
          <div
            role="alert"
            data-testid="mobile-optimistic-failed"
            onClick={(e) => e.stopPropagation()}
            className="mt-2 flex flex-wrap items-center gap-2 rounded-xl border border-status-error/40 bg-status-error/12 px-3 py-2 text-xs text-status-error"
          >
            <AlertCircle className="h-4 w-4 shrink-0" />
            <span className="min-w-0 flex-1 truncate">{msg.errorMessage || "Failed to send"}</span>
            <button
              type="button"
              onClick={() => onRetryOptimistic(msg.clientId!)}
              className="inline-flex min-h-[34px] items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2.5 py-1 font-mono text-xs font-semibold text-text-primary active:bg-surface-800 cursor-pointer touch-manipulation"
            >
              <RotateCcw className="h-3.5 w-3.5" />
              <span>Retry</span>
            </button>
            <button
              type="button"
              onClick={() => onDismissOptimistic(msg.clientId!)}
              aria-label="Dismiss failed message"
              className="grid size-8 place-items-center rounded-lg text-text-muted active:bg-surface-800 cursor-pointer touch-manipulation"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        )}

        {/* Slack-style Thread Reply Count Pill */}
        {msg.seq > 0 && msg.reply_to == null && threadReplyCount > 0 && (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              onOpenThread(msg.seq);
            }}
            data-testid={`mobile-thread-pill-${msg.seq}`}
            className="mt-2 inline-flex min-h-[36px] max-w-full items-center gap-2 rounded-xl border border-surface-700/80 bg-surface-850 px-3 py-1.5 text-xs text-brand-400 active:bg-surface-800 cursor-pointer touch-manipulation"
          >
            <MessageSquare className="h-3.5 w-3.5 shrink-0" />
            <span className="shrink-0 font-semibold">
              {threadReplyCount} {threadReplyCount === 1 ? "reply" : "replies"}
            </span>
            {threadParticipants.length > 0 && (
              <span className="truncate text-text-muted">{threadParticipants.slice(0, 3).join(", ")}</span>
            )}
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-text-dim" />
          </button>
        )}

        {/* Tap-to-Reveal Quick Action Bar for Mobile Touch */}
        {actionsOpen && msg.seq > 0 && (
          <div
            onClick={(e) => e.stopPropagation()}
            data-testid={`mobile-msg-actions-${msg.seq}`}
            className="mt-2 flex flex-wrap items-center gap-1.5"
          >
            {!readOnly && (
              <button
                type="button"
                onClick={() => onStartReply(msg)}
                className="inline-flex min-h-[36px] items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-800 px-2.5 py-1 text-xs font-medium text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
              >
                <Reply className="h-3.5 w-3.5 text-brand-400" />
                <span>Reply</span>
              </button>
            )}
            <button
              type="button"
              onClick={() => onOpenThread(msg.seq)}
              className="inline-flex min-h-[36px] items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-800 px-2.5 py-1 text-xs font-medium text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
            >
              <MessageSquare className="h-3.5 w-3.5 text-accent-500" />
              <span>Thread</span>
            </button>
            <button
              type="button"
              onClick={handleCopy}
              className="inline-flex min-h-[36px] items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-800 px-2.5 py-1 text-xs font-medium text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
            >
              {copied ? <Check className="h-3.5 w-3.5 text-status-running" /> : <Copy className="h-3.5 w-3.5" />}
              <span>{copied ? "Copied" : "Copy"}</span>
            </button>
            {canJumpToSender && onJumpToSession && (
              <button
                type="button"
                onClick={() => onJumpToSession(msg.from_id)}
                className="inline-flex min-h-[36px] items-center gap-1.5 rounded-lg border border-surface-700 bg-surface-800 px-2.5 py-1 text-xs font-medium text-text-primary active:bg-surface-700 cursor-pointer touch-manipulation"
              >
                <ExternalLink className="h-3.5 w-3.5 text-brand-400" />
                <span>Session</span>
              </button>
            )}
          </div>
        )}
      </div>
    </article>
  );
});

export interface MobileChatTimelineProps {
  channel: ChannelSelection;
  selectedDmPeer: EnrichedPeer | null;
  selectedPairPeers?: { peerA: PairParticipant; peerB: PairParticipant } | null;
  selectedGroup: GroupChannelSummary | null;
  activePeerCount: number;
  otherUnreadCount: number;
  messages: DisplayChatMessage[];
  allMessagesBySeq: Map<number, ChatMessage>;
  peersById: Map<string, EnrichedPeer>;
  liveSessionIds: Set<string>;
  threadIndex: ThreadIndex;
  loading: boolean;
  refreshing: boolean;
  loadError: string | null;
  readOnly: boolean;
  onBack: () => void;
  onRefresh: () => void;
  onClose?: () => void;
  onJumpToSession?: (sessionId: string) => void;
  onOpenThread: (seq: number) => void;
  onStartReply: (msg: ChatMessage) => void;
  onMentionClick: (mention: string) => void;
  onRetryOptimistic: (clientId: string) => void;
  onDismissOptimistic: (clientId: string) => void;
}

export function MobileChatTimeline({
  channel,
  selectedDmPeer,
  selectedPairPeers = null,
  selectedGroup,
  activePeerCount,
  otherUnreadCount,
  messages,
  allMessagesBySeq,
  peersById,
  liveSessionIds,
  threadIndex,
  loading,
  refreshing,
  loadError,
  readOnly,
  onBack,
  onRefresh,
  onClose,
  onJumpToSession,
  onOpenThread,
  onStartReply,
  onMentionClick,
  onRetryOptimistic,
  onDismissOptimistic,
}: MobileChatTimelineProps): ReactElement {
  const containerRef = useRef<HTMLDivElement>(null);
  const scrollerRef = useRef<HTMLDivElement>(null);
  const messageRefs = useRef<Map<number, HTMLElement>>(new Map());
  const stickToBottomRef = useRef(true);
  const lastClientHeightRef = useRef(0);
  const touchActiveRef = useRef(false);
  const lastAtBottomAtRef = useRef(0);
  const touchDismissRef = useRef<TouchScrollDismissState>({ startY: null, dismissed: false });
  const edgeSwipeRef = useRef<{
    tracking: boolean;
    locked: boolean;
    startX: number;
    startY: number;
    startTime: number;
    lastDx: number;
  }>({ tracking: false, locked: false, startX: 0, startY: 0, startTime: 0, lastDx: 0 });
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const [highlightedSeq, setHighlightedSeq] = useState<number | null>(null);
  const [actionsSeq, setActionsSeq] = useState<number | null>(null);
  const [previewMedia, setPreviewMedia] = useState<{ sessionId: string; mediaPath: string } | null>(null);
  const [pairJumpBarOpen, setPairJumpBarOpen] = useState(false);
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const handleOpenMedia = useCallback((sessionId: string, mediaPath: string) => {
    setPreviewMedia({ sessionId, mediaPath });
  }, []);
  useIosEdgeSwipeGuard();
  const { keyboardOpen, viewportHeight } = useMobileKeyboard();

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
    };
  }, []);

  const entries = useMemo(() => buildGroupedTimelineEntries(messages), [messages]);

  const pinToBottomNow = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    lastClientHeightRef.current = el.clientHeight;
    lastAtBottomAtRef.current = performance.now();
  }, []);

  const lastMessageKey = entries[entries.length - 1]?.key ?? "";
  useLayoutEffect(() => {
    if (touchActiveRef.current) return;
    const recentlyAtBottom = lastAtBottomAtRef.current > 0 && performance.now() - lastAtBottomAtRef.current < 1000;
    if (!stickToBottomRef.current && !(keyboardOpen && recentlyAtBottom)) return;
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
    pinToBottomNow();
    const raf = window.requestAnimationFrame(() => {
      if (stickToBottomRef.current && !touchActiveRef.current) {
        pinToBottomNow();
      }
    });
    return () => window.cancelAnimationFrame(raf);
  }, [lastMessageKey, messages.length, keyboardOpen, viewportHeight, pinToBottomNow]);

  // Re-pin to the live tail whenever the container shrinks (e.g. iOS keyboard
  // open) or content grows while following the bottom.
  useEffect(() => {
    const el = scrollerRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    lastClientHeightRef.current = el.clientHeight;
    const observer = new ResizeObserver(() => {
      const prevH = lastClientHeightRef.current;
      const nextH = el.clientHeight;
      const heightChanged = prevH > 0 && Math.abs(nextH - prevH) > 1;
      lastClientHeightRef.current = nextH;
      const recentlyAtBottom = lastAtBottomAtRef.current > 0 && performance.now() - lastAtBottomAtRef.current < 1000;
      if (stickToBottomRef.current && !touchActiveRef.current) {
        pinToBottomNow();
      } else if (heightChanged && recentlyAtBottom && !touchActiveRef.current) {
        stickToBottomRef.current = true;
        setShowJumpBottom(false);
        pinToBottomNow();
      }
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [pinToBottomNow]);

  const handleScroll = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    const curClientH = el.clientHeight;
    const prevClientH = lastClientHeightRef.current;
    const heightChanged = prevClientH > 0 && Math.abs(curClientH - prevClientH) > 1;
    lastClientHeightRef.current = curClientH;

    // Container height shrink (soft keyboard) can fire `scroll` before
    // ResizeObserver runs; preserve bottom pin instead of detaching.
    if (heightChanged && stickToBottomRef.current && !touchActiveRef.current) {
      pinToBottomNow();
      return;
    }

    const dist = el.scrollHeight - el.scrollTop - curClientH;
    const atBottom = dist < BOTTOM_SLACK_PX;
    stickToBottomRef.current = atBottom;
    setShowJumpBottom(!atBottom);
    lastAtBottomAtRef.current = atBottom ? performance.now() : 0;
  }, [pinToBottomNow]);

  const scrollToBottom = useCallback(() => {
    const el = scrollerRef.current;
    if (!el) return;
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
    lastAtBottomAtRef.current = performance.now();
    el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  }, []);

  const handleRegisterRef = useCallback((seq: number, node: HTMLElement | null) => {
    if (node) messageRefs.current.set(seq, node);
    else messageRefs.current.delete(seq);
  }, []);

  const handleJumpToMessage = useCallback((seq: number) => {
    const target = messageRefs.current.get(seq);
    if (target && typeof target.scrollIntoView === "function") {
      target.scrollIntoView({ behavior: "smooth", block: "center" });
    }
    setHighlightedSeq(seq);
    if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
    highlightTimerRef.current = setTimeout(() => setHighlightedSeq(null), 2200);
  }, []);

  const handleToggleActions = useCallback((seq: number) => {
    setActionsSeq((prev) => (prev === seq ? null : seq));
  }, []);

  // Native iOS left-edge swipe-right back to Hub directory so users never need
  // to stretch to the top-left `<` chevron one-handed.
  const clearEdgeTransform = useCallback((animateBack: boolean) => {
    const el = containerRef.current;
    if (!el) return;
    if (animateBack) {
      el.style.transition = "transform 220ms var(--ease-ios-spring, cubic-bezier(0.22, 1, 0.36, 1))";
      el.style.transform = "translate3d(0, 0, 0)";
      el.style.willChange = "";
    } else {
      el.style.transition = "";
      el.style.transform = "";
      el.style.willChange = "";
    }
  }, []);

  const handleEdgeTouchStart = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    if (e.touches.length !== 1) return;
    const t = e.touches[0];
    if (!t || t.clientX > 32) return;
    const target = e.target instanceof HTMLElement ? e.target : null;
    if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT")) {
      return;
    }
    edgeSwipeRef.current = {
      tracking: true,
      locked: false,
      startX: t.clientX,
      startY: t.clientY,
      startTime: performance.now(),
      lastDx: 0,
    };
  }, []);

  const handleEdgeTouchMove = useCallback(
    (e: React.TouchEvent<HTMLDivElement>) => {
      const state = edgeSwipeRef.current;
      if (!state.tracking) return;
      if (e.touches.length !== 1) {
        if (state.locked) clearEdgeTransform(false);
        state.tracking = false;
        state.locked = false;
        return;
      }
      const t = e.touches[0];
      if (!t) return;
      const dx = t.clientX - state.startX;
      const dy = Math.abs(t.clientY - state.startY);
      if (!state.locked) {
        if (dy > 16 && dy >= Math.abs(dx)) {
          state.tracking = false;
          return;
        }
        if (dx > 14 && dx > dy * 1.35) {
          state.locked = true;
          const active = document.activeElement;
          if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
            active.blur();
          }
        } else if (dx < -12) {
          state.tracking = false;
          return;
        } else {
          return;
        }
      }
      state.lastDx = Math.max(0, dx);
      const el = containerRef.current;
      if (el) {
        el.style.transition = "none";
        el.style.willChange = "transform";
        el.style.transform = `translate3d(${Math.min(state.lastDx, 180)}px, 0, 0)`;
      }
    },
    [clearEdgeTransform],
  );

  const handleEdgeTouchEnd = useCallback(() => {
    const state = edgeSwipeRef.current;
    if (!state.tracking) return;
    const wasLocked = state.locked;
    const dx = state.lastDx;
    const elapsed = Math.max(1, performance.now() - state.startTime);
    const velocity = dx / elapsed;
    state.tracking = false;
    state.locked = false;
    state.lastDx = 0;
    if (!wasLocked) return;
    if (dx >= 64 || velocity >= 0.45) {
      clearEdgeTransform(false);
      onBack();
    } else {
      clearEdgeTransform(true);
    }
  }, [clearEdgeTransform, onBack]);

  const dmIconUrl = selectedDmPeer ? getAgentIconUrl(selectedDmPeer.tool) : null;
  const dmCanJump = selectedDmPeer ? liveSessionIds.has(selectedDmPeer.id) : false;
  const pairPeerA = selectedPairPeers?.peerA ?? null;
  const pairPeerB = selectedPairPeers?.peerB ?? null;
  const pairIconA = pairPeerA ? getAgentIconUrl(pairPeerA.tool) : null;
  const pairIconB = pairPeerB ? getAgentIconUrl(pairPeerB.tool) : null;
  const livePairPeers = useMemo(() => {
    const list: PairParticipant[] = [];
    if (pairPeerA && liveSessionIds.has(pairPeerA.id)) list.push(pairPeerA);
    if (pairPeerB && liveSessionIds.has(pairPeerB.id)) list.push(pairPeerB);
    return list;
  }, [liveSessionIds, pairPeerA, pairPeerB]);
  const showRecipientPill = channel.kind !== "dm";

  return (
    <div
      ref={containerRef}
      data-no-swipe-drawer="true"
      onTouchStart={handleEdgeTouchStart}
      onTouchMove={handleEdgeTouchMove}
      onTouchEnd={handleEdgeTouchEnd}
      onTouchCancel={handleEdgeTouchEnd}
      className="flex min-h-0 flex-1 flex-col overflow-hidden"
    >
      {/* Single crisp 52px Channel / Pair / DM Header */}
      <header
        data-testid="mobile-hub-channel-header"
        className="flex h-[52px] shrink-0 items-center gap-1.5 border-b border-surface-700/60 bg-surface-900 px-1.5"
      >
        <button
          type="button"
          onClick={onBack}
          aria-label="Back to Agent Chat"
          data-testid="mobile-hub-back"
          className="inline-flex h-[44px] min-w-[44px] shrink-0 items-center justify-center gap-0.5 rounded-xl px-1.5 text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
        >
          <ChevronLeft className="h-5 w-5 shrink-0" />
          {otherUnreadCount > 0 && (
            <span
              data-testid="mobile-hub-back-unread"
              className="min-w-[18px] h-[18px] rounded-full bg-brand-500 px-1 text-center font-mono text-[10px] font-bold leading-[18px] text-text-on-brand tabular-nums"
            >
              {otherUnreadCount > 99 ? "99+" : otherUnreadCount}
            </span>
          )}
        </button>

        {/* Channel / Pair / DM Identity */}
        <div className="flex min-w-0 flex-1 items-center gap-2.5">
          {channel.kind === "pair" && pairPeerA && pairPeerB ? (
            <>
              <span className="relative h-8 w-10 shrink-0" aria-hidden="true">
                <span className="absolute top-0 left-0 flex h-6 w-6 items-center justify-center rounded-lg border border-surface-700/80 bg-surface-850">
                  {pairIconA ? (
                    <img src={pairIconA} alt="" className="h-3.5 w-3.5 rounded-sm object-contain" />
                  ) : (
                    <span className="font-mono text-[10px] font-bold text-text-secondary">
                      {senderInitial(pairPeerA.title, pairPeerA.tool, pairPeerA.id)}
                    </span>
                  )}
                  <span
                    style={{ width: 8, height: 8 }}
                    className={`absolute -right-0.5 -bottom-0.5 rounded-full ring-1 ring-surface-900 ${statusDotClass(pairPeerA.status)} ${
                      isWorkingStatus(pairPeerA.status) ? "animate-pulse" : ""
                    }`}
                  />
                </span>
                <span className="absolute right-0 bottom-0 flex h-6 w-6 items-center justify-center rounded-lg border border-surface-700/80 bg-surface-850 ring-2 ring-surface-900">
                  {pairIconB ? (
                    <img src={pairIconB} alt="" className="h-3.5 w-3.5 rounded-sm object-contain" />
                  ) : (
                    <span className="font-mono text-[10px] font-bold text-text-secondary">
                      {senderInitial(pairPeerB.title, pairPeerB.tool, pairPeerB.id)}
                    </span>
                  )}
                  <span
                    style={{ width: 8, height: 8 }}
                    className={`absolute -right-0.5 -bottom-0.5 rounded-full ring-1 ring-surface-900 ${statusDotClass(pairPeerB.status)} ${
                      isWorkingStatus(pairPeerB.status) ? "animate-pulse" : ""
                    }`}
                  />
                </span>
              </span>
              <div className="min-w-0 flex-1">
                <h2
                  data-testid="mobile-hub-pair-title"
                  title={`${pairPeerA.title} ↔ ${pairPeerB.title}`}
                  className="flex min-w-0 items-center gap-1 text-[14.5px] font-semibold leading-tight text-text-bright"
                >
                  <span className="min-w-0 truncate">{pairPeerA.title}</span>
                  <span aria-hidden="true" className="shrink-0 text-brand-400">
                    ↔
                  </span>
                  <span className="min-w-0 truncate">{pairPeerB.title}</span>
                </h2>
                <p className="truncate text-xs leading-tight text-text-dim">
                  {messages.length} {messages.length === 1 ? "message" : "messages"}
                  {livePairPeers.length === 2
                    ? " · both live"
                    : livePairPeers.length === 1
                      ? ` · ${livePairPeers[0]!.title} live`
                      : " · history"}
                </p>
              </div>
            </>
          ) : channel.kind === "dm" && selectedDmPeer ? (
            <>
              <span className="relative flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-surface-700/70 bg-surface-850">
                {dmIconUrl ? (
                  <img src={dmIconUrl} alt="" className="h-4.5 w-4.5 rounded-sm object-contain" />
                ) : (
                  <span className="font-mono text-xs font-bold text-text-secondary">
                    {senderInitial(selectedDmPeer.title, selectedDmPeer.tool, selectedDmPeer.id)}
                  </span>
                )}
                <span
                  className={`absolute -right-0.5 -bottom-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-surface-900 ${statusDotClass(selectedDmPeer.status)} ${
                    isWorkingStatus(selectedDmPeer.status) ? "animate-pulse" : ""
                  }`}
                />
              </span>
              <div className="min-w-0 flex-1">
                <h2 className="truncate text-[15px] font-semibold leading-tight text-text-bright">
                  {selectedDmPeer.title}
                </h2>
                <p className="truncate text-xs leading-tight text-text-dim">
                  {selectedDmPeer.tool || "agent"}
                  {selectedDmPeer.branch ? ` · ${selectedDmPeer.branch}` : ` · ${selectedDmPeer.status}`}
                </p>
              </div>
            </>
          ) : channel.kind === "group" ? (
            <>
              <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-accent-500/15 text-accent-500 ring-1 ring-accent-500/30">
                <Hash className="h-4 w-4" aria-hidden="true" />
              </span>
              <div className="min-w-0 flex-1">
                <h2 className="truncate text-[15px] font-semibold leading-tight text-text-bright">
                  #{channel.groupName}
                </h2>
                <p className="truncate text-xs leading-tight text-text-dim">
                  {selectedGroup
                    ? `${selectedGroup.memberCount} agent${selectedGroup.memberCount === 1 ? "" : "s"}`
                    : "Group channel"}
                </p>
              </div>
            </>
          ) : (
            <>
              <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-brand-600/20 text-brand-400 ring-1 ring-brand-500/30">
                <Hash className="h-4 w-4" aria-hidden="true" />
              </span>
              <div className="min-w-0 flex-1">
                <h2 className="truncate text-[15px] font-semibold leading-tight text-text-bright">all-agents</h2>
                <p className="truncate text-xs leading-tight text-text-dim">
                  {activePeerCount} active peer{activePeerCount === 1 ? "" : "s"}
                </p>
              </div>
            </>
          )}
        </div>

        {/* Trailing Actions */}
        <div className="flex shrink-0 items-center gap-0.5">
          {channel.kind === "pair" && livePairPeers.length > 0 && onJumpToSession && (
            <button
              type="button"
              onClick={() => {
                if (livePairPeers.length === 1) {
                  onJumpToSession(livePairPeers[0]!.id);
                } else {
                  setPairJumpBarOpen((prev) => !prev);
                }
              }}
              aria-label={
                livePairPeers.length === 1 ? `Open session ${livePairPeers[0]!.title}` : "Jump to agent session"
              }
              aria-expanded={livePairPeers.length > 1 ? pairJumpBarOpen : undefined}
              title={livePairPeers.length === 1 ? `Jump to ${livePairPeers[0]!.title}` : "Open either agent session"}
              data-testid={livePairPeers.length === 1 ? "mobile-hub-jump-session" : "mobile-hub-pair-jump-trigger"}
              className={`grid h-[44px] w-[44px] place-items-center rounded-xl transition-colors cursor-pointer touch-manipulation ${
                pairJumpBarOpen ? "bg-brand-600/20 text-brand-400" : "text-brand-400 active:bg-surface-800"
              }`}
            >
              <ExternalLink className="h-4.5 w-4.5" />
            </button>
          )}
          {channel.kind === "dm" && selectedDmPeer && dmCanJump && onJumpToSession && (
            <button
              type="button"
              onClick={() => onJumpToSession(selectedDmPeer.id)}
              aria-label={`Open session ${selectedDmPeer.title}`}
              title={`Jump to ${selectedDmPeer.title}`}
              data-testid="mobile-hub-jump-session"
              className="grid h-[44px] w-[44px] place-items-center rounded-xl text-brand-400 active:bg-surface-800 cursor-pointer touch-manipulation"
            >
              <ExternalLink className="h-4.5 w-4.5" />
            </button>
          )}
          <button
            type="button"
            onClick={onRefresh}
            disabled={refreshing}
            aria-label="Refresh channel"
            className="grid h-[44px] w-[44px] place-items-center rounded-xl text-text-secondary active:bg-surface-800 disabled:opacity-40 cursor-pointer touch-manipulation"
          >
            <RefreshCw className={`h-4 w-4 ${refreshing ? "animate-spin" : ""}`} />
          </button>
          {onClose && (
            <button
              type="button"
              onClick={onClose}
              aria-label="Close Agent Chat"
              className="grid h-[44px] w-[44px] place-items-center rounded-xl text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
            >
              <X className="h-4.5 w-4.5" />
            </button>
          )}
        </div>
      </header>

      {/* Expandable 1-tap Jump-to-Session Strip for Pair Conversations */}
      {channel.kind === "pair" && pairJumpBarOpen && livePairPeers.length > 1 && onJumpToSession && (
        <div
          data-testid="mobile-hub-pair-jump-bar"
          className="flex shrink-0 items-center gap-2 border-b border-surface-700/60 bg-surface-850/90 px-3 py-2"
        >
          <span className="shrink-0 font-mono text-[11px] text-text-dim">Open:</span>
          {livePairPeers.map((peer) => {
            const icon = getAgentIconUrl(peer.tool);
            return (
              <button
                key={peer.id}
                type="button"
                onClick={() => {
                  setPairJumpBarOpen(false);
                  onJumpToSession(peer.id);
                }}
                data-testid={`mobile-hub-jump-${peer.id}`}
                className="inline-flex min-h-[38px] min-w-0 flex-1 items-center justify-center gap-1.5 rounded-xl border border-surface-700 bg-surface-900 px-2.5 py-1.5 text-xs font-medium text-text-bright active:bg-surface-800 cursor-pointer touch-manipulation"
              >
                {icon && <img src={icon} alt="" className="h-3.5 w-3.5 shrink-0 rounded-sm object-contain" />}
                <span className="truncate">{peer.title}</span>
                <ExternalLink className="h-3 w-3 shrink-0 text-brand-400" aria-hidden="true" />
              </button>
            );
          })}
        </div>
      )}

      {loadError && (
        <div className="shrink-0 border-b border-status-error/30 bg-status-error/10 px-4 py-2 text-xs text-status-error">
          {loadError}
        </div>
      )}

      {/* Scrollable Timeline */}
      <div className="relative z-0 min-h-0 flex-1 overflow-hidden">
        <div
          ref={scrollerRef}
          onScroll={handleScroll}
          onTouchStart={(e) => {
            touchActiveRef.current = true;
            handleTouchDismissStart(touchDismissRef.current, e.touches[0]?.clientY);
          }}
          onTouchMove={(e) => handleTouchDismissMove(touchDismissRef.current, e.touches[0]?.clientY)}
          onTouchEnd={() => {
            touchActiveRef.current = false;
            handleTouchDismissEnd(touchDismissRef.current);
          }}
          onTouchCancel={() => {
            touchActiveRef.current = false;
            handleTouchDismissEnd(touchDismissRef.current);
          }}
          onClick={(e) => {
            if (e.target === e.currentTarget && actionsSeq !== null) setActionsSeq(null);
          }}
          className="acp-viewport-scroll absolute inset-0 overflow-y-auto pb-3 pt-2"
          aria-label="Channel messages"
          data-testid="mobile-hub-timeline"
        >
          {loading && messages.length === 0 ? (
            <div className="py-16 text-center text-sm text-text-muted">Loading messages…</div>
          ) : entries.length === 0 ? (
            <div className="px-6 py-16 text-center space-y-2">
              <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl bg-surface-850 border border-surface-700/70 text-brand-400">
                {channel.kind === "dm" || channel.kind === "pair" ? (
                  <MessageSquare className="h-6 w-6" />
                ) : (
                  <Hash className="h-6 w-6" />
                )}
              </div>
              <p className="text-sm font-medium text-text-primary">
                {channel.kind === "pair" && pairPeerA && pairPeerB
                  ? `${pairPeerA.title} ↔ ${pairPeerB.title}`
                  : channel.kind === "dm" && selectedDmPeer
                    ? `Start a conversation with ${selectedDmPeer.title}`
                    : channel.kind === "group"
                      ? `No messages in #${channel.groupName} yet`
                      : "No agent chat messages yet"}
              </p>
              <p className="text-xs text-text-dim">
                {channel.kind === "pair"
                  ? "Pick either agent above the composer to message them directly."
                  : channel.kind === "dm"
                    ? "Ask a question or send a note below — the agent will receive it directly."
                    : "Broadcast to all peers or type @name to message a specific agent."}
              </p>
            </div>
          ) : (
            entries.map((entry) => {
              if (entry.kind === "date-divider") {
                return (
                  <div key={entry.key} className="my-3 flex items-center gap-3 px-4">
                    <span className="h-px flex-1 bg-surface-700/60" />
                    <span className="rounded-full border border-surface-700/70 bg-surface-850 px-2.5 py-0.5 font-mono text-[11px] font-medium text-text-muted">
                      {entry.label}
                    </span>
                    <span className="h-px flex-1 bg-surface-700/60" />
                  </div>
                );
              }

              const { msg, isGroupStart } = entry;
              const parentMessage = msg.reply_to != null ? allMessagesBySeq.get(msg.reply_to) : undefined;
              const members = msg.seq > 0 ? threadIndex.membersByRoot.get(msg.seq) : undefined;
              const threadReplyCount = members ? Math.max(0, members.size - 1) : 0;

              const threadParticipants: string[] = [];
              if (members && members.size > 1) {
                const seen = new Set<string>();
                for (const memberSeq of members) {
                  if (memberSeq === msg.seq) continue;
                  const memberMsg = allMessagesBySeq.get(memberSeq);
                  if (!memberMsg) continue;
                  const name = formatSenderName(memberMsg);
                  if (!seen.has(name)) {
                    seen.add(name);
                    threadParticipants.push(name);
                  }
                }
              }

              const senderPeer = peersById.get(msg.from_id);
              const canJumpToSender = !isHumanMessage(msg) && liveSessionIds.has(msg.from_id);
              const mediaSessionId = resolveMessageMediaSessionId(msg, selectedDmPeer, selectedPairPeers);

              return (
                <MobileMessageRow
                  key={entry.key}
                  msg={msg}
                  isGroupStart={isGroupStart}
                  showRecipientPill={showRecipientPill}
                  senderPeerTool={senderPeer?.tool}
                  parentMessage={parentMessage}
                  threadReplyCount={threadReplyCount}
                  threadParticipants={threadParticipants}
                  isHighlighted={highlightedSeq === msg.seq}
                  actionsOpen={actionsSeq === msg.seq}
                  canJumpToSender={canJumpToSender}
                  readOnly={readOnly}
                  mediaSessionId={mediaSessionId}
                  onOpenMedia={handleOpenMedia}
                  onRegisterRef={handleRegisterRef}
                  onToggleActions={handleToggleActions}
                  onJumpToMessage={handleJumpToMessage}
                  onOpenThread={onOpenThread}
                  onStartReply={(m) => {
                    setActionsSeq(null);
                    onStartReply(m);
                  }}
                  onMentionClick={onMentionClick}
                  onJumpToSession={onJumpToSession}
                  onRetryOptimistic={onRetryOptimistic}
                  onDismissOptimistic={onDismissOptimistic}
                />
              );
            })
          )}
        </div>

        {showJumpBottom && (
          <button
            type="button"
            onClick={scrollToBottom}
            aria-label="Jump to latest messages"
            data-testid="mobile-hub-jump-latest"
            className="absolute right-3.5 bottom-3 z-10 inline-flex h-10 items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800/95 px-3 text-xs font-medium text-text-bright shadow-lg active:scale-95 cursor-pointer touch-manipulation"
          >
            <ArrowDown className="h-3.5 w-3.5 text-brand-400" />
            <span>Latest</span>
          </button>
        )}
      </div>

      {previewMedia && (
        <Suspense fallback={null}>
          <WebMediaPreviewModal
            sessionId={previewMedia.sessionId}
            mediaPath={previewMedia.mediaPath}
            onClose={() => setPreviewMedia(null)}
          />
        </Suspense>
      )}
    </div>
  );
}
