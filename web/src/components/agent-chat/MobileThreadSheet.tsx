import { useCallback, useEffect, useRef, useState, type ReactElement } from "react";
import { AlertCircle, MessageSquare, RotateCcw, X } from "lucide-react";
import type { ChatMessage } from "../../lib/api";
import { getAgentIconUrl } from "../../lib/agentIcons";
import {
  formatRelativeTimestamp,
  formatSenderName,
  handleTouchDismissEnd,
  handleTouchDismissMove,
  handleTouchDismissStart,
  isHumanMessage,
  senderAvatarToneClass,
  senderInitial,
  type TouchScrollDismissState,
} from "./helpers";
import { MobileChatComposer } from "./MobileChatComposer";
import { ChatMessageBody } from "./MobileChatTimeline";
import type {
  ChannelSelection,
  ComposerFeedback,
  ComposerRoute,
  DisplayChatMessage,
  EnrichedPeer,
  GroupChannelSummary,
  ReplyContext,
} from "./types";

const DISMISS_DRAG_PX = 56;

export interface MobileThreadSheetProps {
  rootMessage: ChatMessage;
  replies: DisplayChatMessage[];
  channel: ChannelSelection;
  peers: EnrichedPeer[];
  groups: GroupChannelSummary[];
  activePeerCount: number;
  readOnly: boolean;
  feedback: ComposerFeedback | null;
  onSendThreadReply: (targetMessage: ChatMessage, body: string) => void;
  onRetryOptimistic: (clientId: string) => void;
  onDismissOptimistic: (clientId: string) => void;
  onJumpToMessage: (seq: number) => void;
  onClose: () => void;
}

export function MobileThreadSheet({
  rootMessage,
  replies,
  channel,
  peers,
  groups,
  activePeerCount,
  readOnly,
  feedback,
  onSendThreadReply,
  onRetryOptimistic,
  onDismissOptimistic,
  onJumpToMessage,
  onClose,
}: MobileThreadSheetProps): ReactElement {
  const [replyDraft, setReplyDraft] = useState("");
  const sheetRef = useRef<HTMLElement>(null);
  const scrollerRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const touchDismissRef = useRef<TouchScrollDismissState>({ startY: null, dismissed: false });
  const dragStartYRef = useRef<number | null>(null);
  const dragStartXRef = useRef<number | null>(null);
  const dragDeltaYRef = useRef(0);

  // Interactive 1:1 swipe-down dismissal from the drag handle/header or when
  // the thread scroller is at the top (matching SessionActionsSheet).
  const handleSheetTouchStart = useCallback((e: React.TouchEvent<HTMLElement>) => {
    if (e.touches.length !== 1) return;
    const t = e.touches[0];
    if (!t) return;
    const target = e.target instanceof HTMLElement ? e.target : null;
    if (target && (target.tagName === "TEXTAREA" || target.tagName === "INPUT")) return;
    const inScroller = Boolean(scrollerRef.current && target && scrollerRef.current.contains(target));
    if (inScroller && scrollerRef.current && scrollerRef.current.scrollTop > 0) return;
    dragStartYRef.current = t.clientY;
    dragStartXRef.current = t.clientX;
    dragDeltaYRef.current = 0;
  }, []);

  const handleSheetTouchMove = useCallback((e: React.TouchEvent<HTMLElement>) => {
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
    if (dy >= DISMISS_DRAG_PX) {
      if (sheet) {
        sheet.style.willChange = "";
        sheet.style.transform = "";
        sheet.style.transition = "";
      }
      textareaRef.current?.blur();
      onClose();
      return;
    }
    if (sheet && dy > 0) {
      sheet.style.transition = "transform 220ms var(--ease-ios-spring, cubic-bezier(0.22, 1, 0.36, 1))";
      sheet.style.transform = "translate3d(0, 0, 0)";
      sheet.style.willChange = "";
    }
  }, [onClose]);

  // Close sheet on Escape key
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose]);

  // Auto-scroll to newest thread reply
  useEffect(() => {
    const raf = window.requestAnimationFrame(() => {
      const el = scrollerRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    });
    return () => window.cancelAnimationFrame(raf);
  }, [replies.length]);

  const replyTarget = replies.filter((r) => r.seq > 0).at(-1) ?? rootMessage;
  const replyContext: ReplyContext = {
    seq: replyTarget.seq,
    fromId: replyTarget.from_id,
    fromTitle: formatSenderName(replyTarget),
    preview: replyTarget.body.slice(0, 60),
  };

  const targetId =
    replyTarget.from_id !== "human"
      ? replyTarget.from_id
      : rootMessage.from_id !== "human"
        ? rootMessage.from_id
        : (replyTarget.to_id ?? rootMessage.to_id ?? (channel.kind === "pair" ? channel.peerA : (peers[0]?.id ?? "")));

  const route: ComposerRoute = {
    mode: "reply",
    targetId,
    targetTitle: replyContext.fromTitle,
    replyTo: replyTarget.seq,
  };

  const handleSend = () => {
    const trimmed = replyDraft.trim();
    if (!trimmed || readOnly) return;
    setReplyDraft("");
    onSendThreadReply(replyTarget, trimmed);
  };

  const renderEntry = (msg: DisplayChatMessage, isRoot: boolean) => {
    const human = isHumanMessage(msg);
    const iconUrl = human ? null : getAgentIconUrl(msg.from_tool);
    const initial = senderInitial(msg.from_title, msg.from_tool, msg.from_id);
    const isPending = msg.optimisticStatus === "sending";
    const isFailed = msg.optimisticStatus === "failed";

    return (
      <div
        key={msg.clientId ?? `thread-seq-${msg.seq}`}
        className={`flex gap-2.5 rounded-xl p-2.5 ${
          isRoot
            ? "border border-surface-700/70 bg-surface-850/90"
            : isFailed
              ? "border border-status-error/40 bg-status-error/10"
              : "bg-surface-900"
        } ${isPending ? "opacity-70" : ""}`}
      >
        <div className="shrink-0 pt-0.5">
          {iconUrl ? (
            <span className="flex h-8 w-8 items-center justify-center rounded-lg border border-surface-700/70 bg-surface-900">
              <img src={iconUrl} alt="" className="h-4.5 w-4.5 rounded-sm object-contain" />
            </span>
          ) : (
            <span
              aria-hidden="true"
              className={`flex h-8 w-8 items-center justify-center rounded-lg border font-mono text-xs font-bold ${senderAvatarToneClass(msg.from_id)}`}
            >
              {initial}
            </span>
          )}
        </div>

        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-baseline gap-1.5">
            <span className={`text-sm font-semibold ${human ? "text-brand-400" : "text-text-bright"}`}>
              {formatSenderName(msg)}
            </span>
            {!human && msg.from_tool && (
              <span className="rounded bg-surface-800 px-1.5 py-[1px] font-mono text-[10px] text-text-dim">
                {msg.from_tool}
              </span>
            )}
            <span className="font-mono text-[11px] tabular-nums text-text-dim">
              {formatRelativeTimestamp(msg.ts, undefined, true)}
            </span>
            {msg.seq > 0 && <span className="font-mono text-[10px] text-text-dim/75">#{msg.seq}</span>}
            {isPending && <span className="font-mono text-[10.5px] text-text-muted animate-pulse">Sending…</span>}
          </div>

          <ChatMessageBody
            body={msg.body}
            onJumpToMessage={(seq) => {
              onClose();
              onJumpToMessage(seq);
            }}
          />

          {isFailed && msg.clientId && (
            <div className="mt-2 flex items-center gap-2 text-xs text-status-error">
              <AlertCircle className="h-3.5 w-3.5 shrink-0" />
              <span className="min-w-0 flex-1 truncate">{msg.errorMessage || "Failed to send"}</span>
              <button
                type="button"
                onClick={() => onRetryOptimistic(msg.clientId!)}
                className="inline-flex min-h-[32px] items-center gap-1 rounded-lg border border-surface-700 bg-surface-900 px-2 py-0.5 font-mono text-xs font-semibold text-text-primary cursor-pointer touch-manipulation"
              >
                <RotateCcw className="h-3 w-3" />
                <span>Retry</span>
              </button>
              <button
                type="button"
                onClick={() => onDismissOptimistic(msg.clientId!)}
                aria-label="Dismiss failed reply"
                className="grid size-7 place-items-center rounded-lg text-text-muted cursor-pointer touch-manipulation"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          )}
        </div>
      </div>
    );
  };

  return (
    <div
      className="fixed inset-x-0 z-[95] flex flex-col justify-end bg-black/60 animate-fade-in overscroll-none"
      style={{ top: "var(--mobile-vv-top, 0px)", height: "var(--mobile-vv-height, 100%)" }}
      onClick={onClose}
      data-no-swipe-drawer="true"
      data-testid="mobile-thread-sheet-backdrop"
    >
      <section
        ref={sheetRef}
        role="dialog"
        aria-modal="true"
        aria-label={`Thread #${rootMessage.seq}`}
        data-testid="mobile-thread-sheet"
        onClick={(e) => e.stopPropagation()}
        onTouchStart={handleSheetTouchStart}
        onTouchMove={handleSheetTouchMove}
        onTouchEnd={handleSheetTouchEnd}
        onTouchCancel={handleSheetTouchEnd}
        className="flex max-h-[88%] w-full flex-col overflow-hidden rounded-t-2xl border-t border-surface-700 bg-surface-900 shadow-2xl animate-sheet-up overscroll-contain"
      >
        {/* Drag Handle */}
        <div data-testid="mobile-thread-drag-handle" className="flex shrink-0 justify-center pt-2.5 pb-1">
          <span className="h-1 w-10 rounded-full bg-surface-500/55" aria-hidden="true" />
        </div>

        {/* Sheet Header */}
        <header className="flex h-[48px] shrink-0 items-center justify-between border-b border-surface-700/60 px-4">
          <div className="flex min-w-0 items-center gap-2">
            <MessageSquare className="h-4 w-4 shrink-0 text-brand-400" aria-hidden="true" />
            <h3 className="truncate text-[15px] font-semibold text-text-bright">Thread</h3>
            <span className="font-mono text-xs text-text-dim">#{rootMessage.seq}</span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close thread"
            data-testid="mobile-thread-close"
            className="grid h-[44px] w-[44px] -mr-2 place-items-center rounded-xl text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        {/* Thread Messages */}
        <div
          ref={scrollerRef}
          onTouchStart={(e) => handleTouchDismissStart(touchDismissRef.current, e.touches[0]?.clientY)}
          onTouchMove={(e) => handleTouchDismissMove(touchDismissRef.current, e.touches[0]?.clientY)}
          onTouchEnd={() => handleTouchDismissEnd(touchDismissRef.current)}
          onTouchCancel={() => handleTouchDismissEnd(touchDismissRef.current)}
          className="acp-viewport-scroll min-h-0 flex-1 overflow-y-auto px-3.5 py-3 space-y-2.5"
        >
          {renderEntry(rootMessage, true)}

          <div className="flex items-center gap-2.5 py-1">
            <span className="font-mono text-[11px] font-medium text-text-dim">
              {replies.length === 0
                ? "No replies yet"
                : `${replies.length} ${replies.length === 1 ? "reply" : "replies"}`}
            </span>
            <span className="h-px flex-1 bg-surface-700/60" />
          </div>

          <div className="space-y-2">{replies.map((reply) => renderEntry(reply, false))}</div>
        </div>

        {/* Inline Thread Composer */}
        <MobileChatComposer
          draft={replyDraft}
          onDraftChange={setReplyDraft}
          selectedChannel={channel}
          route={route}
          peers={peers}
          groups={groups}
          activePeerCount={activePeerCount}
          composerKind="ask"
          onComposerKindChange={() => {}}
          forceBroadcast={false}
          onForceBroadcastChange={() => {}}
          replyContext={replyContext}
          onClearReply={() => {}}
          feedback={feedback}
          onSend={handleSend}
          readOnly={readOnly}
          textareaRef={textareaRef}
          inSheet
        />
      </section>
    </div>
  );
}
