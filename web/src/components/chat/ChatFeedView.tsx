import { lazy, memo, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { TextMessagePartProvider } from "@assistant-ui/react";

import { Markdown } from "../acp/Markdown";
import { InlineMediaGallery } from "../InlineMediaAttachments";
import { MediaViewerContext } from "../MediaViewerContext";
import { ChatComposer, type NextAttentionTarget } from "./ChatComposer";

const WebMediaPreviewModal = lazy(() =>
  import("../WebMediaPreviewModal").then((m) => ({ default: m.WebMediaPreviewModal })),
);
import { useSessionFeed } from "../../hooks/useSessionFeed";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { isMobileViewportRootLocked } from "../../hooks/useMobileViewportLock";
import { respondToPermission, sendSessionMessage, type PermissionChoice } from "../../lib/api";
import { getAgentDisplayName, getAgentIconUrl } from "../../lib/agentIcons";
import { writeClipboard } from "../../lib/clipboard";
import {
  buildFeedRows,
  sameMessageText,
  summarizeTools,
  timeLabel,
  type FeedRow,
  type FeedState,
  type FeedTool,
} from "../../lib/chatFeed";
import { safeSetItem } from "../../lib/safeStorage";
import type { SessionResponse } from "../../lib/types";

/** Within this distance of the end, the list counts as "at the bottom" and
 *  follows new messages. */
const BOTTOM_SLACK_PX = 96;
/** Scrolling this close to the top loads older messages. */
const LOAD_OLDER_PX = 240;
/** Vertical touch-drag distance (px) that dismisses an open mobile keyboard. */
const KEYBOARD_DISMISS_DRAG_PX = 12;

interface PendingMessage {
  id: number;
  text: string;
  /** Feed size when it was sent; the echo can only appear at or after it. */
  sentAt: number;
  error: string | null;
}

export interface ChatFeedViewProps {
  session: SessionResponse;
  /** False while another pane covers this one; polling pauses. */
  active: boolean;
  onShowTerminal: () => void;
  /** Called once the server says this session has no feed. */
  onUnsupported: () => void;
  /** When true, suppress the internal top header because MobileChannelHeader renders the single 52px bar. */
  hideMobileHeader?: boolean;
  /** Called after the user resumes a stopped/error session from the composer bar. */
  onSessionStarted?: (session: SessionResponse) => void;
  /** Thumb `+` action tray & Next-Attention session-hop props forwarded to ChatComposer. */
  canUseDiff?: boolean;
  diffCount?: number;
  canUseTerminal?: boolean;
  onOpenDiff?: () => void;
  onOpenFiles?: () => void;
  onOpenPairedTerminal?: () => void;
  onOpenSessionActions?: () => void;
  onOpenChannels?: () => void;
  chatUnreadCount?: number;
  onOpenAgentChat?: () => void;
  nextAttentionSession?: NextAttentionTarget | null;
  onJumpToAttention?: () => void;
}

function readKey(sessionId: string): string {
  return `gato.feed.read.${sessionId}`;
}

/** Feed index of the first item not yet seen on this device, or null. */
function loadUnreadFrom(sessionId: string, feed: FeedState): number | null {
  try {
    const stored = JSON.parse(localStorage.getItem(readKey(sessionId)) ?? "null");
    if (stored?.conversation !== feed.conversation || typeof stored.total !== "number") return null;
    return stored.total < feed.total && stored.total > feed.start ? stored.total : null;
  } catch {
    return null;
  }
}

function saveRead(sessionId: string, feed: FeedState): void {
  safeSetItem(readKey(sessionId), JSON.stringify({ conversation: feed.conversation, total: feed.total }));
}

/** Mark horizontally scrollable code blocks and tables inside the chat feed with
 *  `data-no-swipe-drawer="true"` so horizontal scrolling never triggers the left menu drawer. */
function tagSwipeGuardedBlocks(root: HTMLElement): void {
  const blocks = root.querySelectorAll<HTMLElement>("pre, .acp-table-wrap");
  for (const el of blocks) {
    if (el.dataset.noSwipeDrawer !== "true") {
      el.dataset.noSwipeDrawer = "true";
    }
    const parent = el.parentElement;
    if (
      parent &&
      parent !== root &&
      parent.classList.contains("overflow-x-auto") &&
      parent.dataset.noSwipeDrawer !== "true"
    ) {
      parent.dataset.noSwipeDrawer = "true";
    }
  }
}

/** A terminal agent's conversation as a messaging-app channel: messages
 *  grouped by sender, tool work folded into expandable cards, a Slack-grade
 *  composer with photo uploads & quick chips, and scroll-to-dismiss keyboard. */
export function ChatFeedView({
  session,
  active,
  onShowTerminal,
  onUnsupported,
  hideMobileHeader = false,
  onSessionStarted,
  canUseDiff,
  diffCount,
  canUseTerminal,
  onOpenDiff,
  onOpenFiles,
  onOpenPairedTerminal,
  onOpenSessionActions,
  onOpenChannels,
  chatUnreadCount,
  onOpenAgentChat,
  nextAttentionSession,
  onJumpToAttention,
}: ChatFeedViewProps) {
  const working = session.status === "Running" || session.status === "Starting";
  const waiting = session.status === "Waiting";
  const { supported, feed, offline, loadingOlder, loadOlder, refresh } = useSessionFeed(session.id, active, working);
  const { keyboardOpen, keyboardHeight, viewportHeight } = useMobileKeyboard();
  const effectiveKeyboardHeight = isMobileViewportRootLocked() ? 0 : keyboardHeight;

  const agentName = getAgentDisplayName(session.tool) ?? session.tool;
  const agentIcon = getAgentIconUrl(session.tool);

  const [previewMediaPath, setPreviewMediaPath] = useState<string | null>(null);
  const openMedia = useCallback((mediaPath: string) => {
    setPreviewMediaPath(mediaPath);
  }, []);
  const mediaViewerValue = useMemo(() => ({ sessionId: session.id, onOpenMedia: openMedia }), [session.id, openMedia]);

  useEffect(() => {
    if (supported === false) onUnsupported();
  }, [supported, onUnsupported]);

  // --- scrolling state, shared by sending and the list ----------------------
  const scrollerRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const followRef = useRef(true);
  const [following, setFollowing] = useState(true);
  const olderAnchor = useRef<number | null>(null);
  const lastClientHeightRef = useRef(0);
  const touchActiveRef = useRef(false);
  const lastAtEndAtRef = useRef(0);

  // --- iOS-style scroll-to-dismiss keyboard ---------------------------------
  const touchStartYRef = useRef<number | null>(null);
  const blurredThisTouchRef = useRef(false);

  const handleFeedTouchStart = useCallback((event: React.TouchEvent<HTMLDivElement>) => {
    touchActiveRef.current = true;
    if (event.touches.length !== 1) return;
    touchStartYRef.current = event.touches[0]?.clientY ?? null;
    blurredThisTouchRef.current = false;
  }, []);

  const handleFeedTouchMove = useCallback((event: React.TouchEvent<HTMLDivElement>) => {
    if (blurredThisTouchRef.current || touchStartYRef.current === null || event.touches.length !== 1) return;
    const currentY = event.touches[0]?.clientY;
    if (currentY === undefined) return;
    if (Math.abs(currentY - touchStartYRef.current) > KEYBOARD_DISMISS_DRAG_PX) {
      const activeEl = document.activeElement as HTMLElement | null;
      if (activeEl && (activeEl.tagName === "INPUT" || activeEl.tagName === "TEXTAREA")) {
        activeEl.blur();
      }
      blurredThisTouchRef.current = true;
    }
  }, []);

  const handleFeedTouchEnd = useCallback(() => {
    touchActiveRef.current = false;
    touchStartYRef.current = null;
    blurredThisTouchRef.current = false;
  }, []);

  // Keep `data-no-swipe-drawer="true"` stamped on <pre> and table wrappers,
  // including asynchronously syntax-highlighted Shiki blocks.
  useEffect(() => {
    const content = contentRef.current;
    if (!content) return;
    tagSwipeGuardedBlocks(content);
    if (typeof MutationObserver === "undefined") return;
    const observer = new MutationObserver(() => {
      tagSwipeGuardedBlocks(content);
    });
    observer.observe(content, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, [supported]);

  // --- unread line: fixed when a conversation first loads -------------------
  const [unread, setUnread] = useState<{ conversation: string; from: number | null } | null>(null);
  if (feed && unread?.conversation !== feed.conversation) {
    setUnread({ conversation: feed.conversation, from: loadUnreadFrom(session.id, feed) });
  }

  // --- messages sent from here, shown until the transcript echoes them ------
  const [sent, setSent] = useState<PendingMessage[]>([]);
  const nextPendingId = useRef(1);
  const pending = useMemo(
    () =>
      sent.filter(
        (message) =>
          message.error !== null ||
          !feed?.items.some(
            (item, offset) =>
              feed.start + offset >= message.sentAt &&
              item.kind === "message" &&
              item.role === "user" &&
              sameMessageText(item.text, message.text),
          ),
      ),
    [sent, feed],
  );

  const send = useCallback(
    async (text: string) => {
      const id = nextPendingId.current++;
      setSent((current) => [...current, { id, text, sentAt: feed?.total ?? 0, error: null }]);
      followRef.current = true;
      const error = await sendSessionMessage(session.id, text);
      if (error) {
        setSent((current) => current.map((message) => (message.id === id ? { ...message, error } : message)));
      } else {
        refresh();
      }
    },
    [feed?.total, refresh, session.id],
  );

  const interrupt = useCallback(async () => {
    const error = await sendSessionMessage(session.id, "\x03");
    if (!error) refresh();
    return error;
  }, [refresh, session.id]);

  const handleSessionStarted = useCallback(
    (updated: SessionResponse) => {
      onSessionStarted?.(updated);
      refresh();
    },
    [onSessionStarted, refresh],
  );

  const retry = useCallback(
    (message: PendingMessage) => {
      setSent((current) => current.filter((other) => other.id !== message.id));
      void send(message.text);
    },
    [send],
  );

  // --- scrolling: follow the newest message unless the user scrolled up -----
  const scrollToEnd = useCallback((smooth = false) => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    if (smooth && typeof scroller.scrollTo === "function") {
      scroller.scrollTo({ top: scroller.scrollHeight, behavior: "smooth" });
    } else {
      scroller.scrollTop = scroller.scrollHeight;
    }
    lastClientHeightRef.current = scroller.clientHeight;
    lastAtEndAtRef.current = performance.now();
  }, []);

  const onScroll = useCallback(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    const curClientH = scroller.clientHeight;
    const prevClientH = lastClientHeightRef.current;
    const heightChanged = prevClientH > 0 && Math.abs(curClientH - prevClientH) > 1;
    lastClientHeightRef.current = curClientH;

    // When the iOS keyboard shrinks the scroller container, browsers often fire
    // `scroll` before `ResizeObserver` / React effects can re-pin `scrollTop`.
    // Keep the bottom pin instead of treating the height shrink as a scroll-up.
    if (heightChanged && followRef.current && !touchActiveRef.current) {
      scrollToEnd();
      return;
    }

    const fromEnd = scroller.scrollHeight - scroller.scrollTop - curClientH;
    const atEnd = fromEnd < BOTTOM_SLACK_PX;
    followRef.current = atEnd;
    setFollowing(atEnd);
    if (atEnd) {
      lastAtEndAtRef.current = performance.now();
      // Everything is read once the end is on screen.
      if (feed) saveRead(session.id, feed);
    } else {
      lastAtEndAtRef.current = 0;
    }
    if (scroller.scrollTop < LOAD_OLDER_PX && feed && feed.start > 0 && !loadingOlder) {
      olderAnchor.current = scroller.scrollHeight - scroller.scrollTop;
      loadOlder();
    }
  }, [feed, loadOlder, loadingOlder, scrollToEnd, session.id]);

  // "Today" is judged against when the chat was opened.
  const [now] = useState(() => Date.now());
  const rows = useMemo(() => (feed ? buildFeedRows(feed, now, unread?.from ?? null) : []), [feed, now, unread]);

  useLayoutEffect(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    lastClientHeightRef.current = scroller.clientHeight;
    if (olderAnchor.current != null && !loadingOlder) {
      // Older messages were added above: keep the same ones under the finger.
      scroller.scrollTop = scroller.scrollHeight - olderAnchor.current;
      olderAnchor.current = null;
    } else if (followRef.current) {
      scrollToEnd();
      if (feed && !document.hidden) saveRead(session.id, feed);
    }
  }, [rows, pending, working, loadingOlder, scrollToEnd, feed, session.id]);

  // Code highlighting, images and the keyboard change heights after layout.
  useEffect(() => {
    const content = contentRef.current;
    const scroller = scrollerRef.current;
    if (!content || !scroller || typeof ResizeObserver === "undefined") return;
    lastClientHeightRef.current = scroller.clientHeight;
    const observer = new ResizeObserver(() => {
      const prevH = lastClientHeightRef.current;
      const nextH = scroller.clientHeight;
      const heightChanged = prevH > 0 && Math.abs(nextH - prevH) > 1;
      lastClientHeightRef.current = nextH;
      const recentlyAtEnd = lastAtEndAtRef.current > 0 && performance.now() - lastAtEndAtRef.current < 1000;
      if (followRef.current && !touchActiveRef.current) {
        scrollToEnd();
      } else if (heightChanged && recentlyAtEnd && !touchActiveRef.current) {
        followRef.current = true;
        setFollowing(true);
        scrollToEnd();
      }
    });
    observer.observe(content);
    observer.observe(scroller);
    return () => observer.disconnect();
  }, [scrollToEnd, supported]);

  // Keep the latest message visible right above the composer when the iOS
  // keyboard opens or changes height while following the live tail.
  useLayoutEffect(() => {
    if (!keyboardOpen || touchActiveRef.current) return;
    const recentlyAtEnd = lastAtEndAtRef.current > 0 && performance.now() - lastAtEndAtRef.current < 1000;
    if (!followRef.current && !recentlyAtEnd) return;
    followRef.current = true;
    setFollowing(true);
    scrollToEnd();
    const raf = requestAnimationFrame(() => {
      if (followRef.current && !touchActiveRef.current) scrollToEnd();
    });
    return () => cancelAnimationFrame(raf);
  }, [keyboardOpen, viewportHeight, scrollToEnd]);

  // --- permission prompt ----------------------------------------------------
  const lastItem = feed?.items[feed.items.length - 1];
  // Only a pending tool call can be answered with Allow / Deny. When the agent
  // asked a question instead, those keys would pick one of its options.
  const pendingTool = waiting && lastItem?.kind === "activity" ? lastItem.tools[lastItem.tools.length - 1] : null;
  // An error belongs to the prompt it was about: the tool call it answered.
  const [failedAnswer, setFailedAnswer] = useState<{ tool: FeedTool; error: string } | null>(null);
  const answerError = failedAnswer && failedAnswer.tool === pendingTool ? failedAnswer.error : null;
  const [answering, setAnswering] = useState(false);
  const answer = useCallback(
    async (choice: PermissionChoice) => {
      if (!pendingTool) return;
      setAnswering(true);
      const error = await respondToPermission(session.id, choice);
      setFailedAnswer(error ? { tool: pendingTool, error } : null);
      setAnswering(false);
      refresh();
    },
    [pendingTool, refresh, session.id],
  );

  const hasPendingPermission = Boolean(pendingTool && feed?.permission);

  const statusLine = working
    ? `${agentName} is working…`
    : waiting
      ? "Waiting for you"
      : session.status === "Stopped"
        ? "Stopped"
        : session.status === "Error"
          ? "Stopped with an error"
          : "Idle";

  return (
    <div
      className="flex-1 flex flex-col min-h-0 min-w-0 max-w-full overflow-hidden bg-surface-900 text-text-primary"
      style={effectiveKeyboardHeight > 0 ? { paddingBottom: effectiveKeyboardHeight } : undefined}
      data-testid="chat-feed"
    >
      {!hideMobileHeader && (
        <header className="shrink-0 flex items-center gap-2.5 h-13 pl-3 pr-1.5 border-b border-surface-700/60">
          <Avatar icon={agentIcon} name={agentName} size="sm" />
          <div className="min-w-0 flex-1">
            <div className="truncate text-[15px] font-semibold leading-tight">{session.title}</div>
            <div className="flex items-center gap-1.5 text-xs leading-tight text-text-dim">
              <span
                aria-hidden
                className={`size-1.5 rounded-full ${
                  working
                    ? "bg-status-running"
                    : waiting
                      ? "bg-status-waiting"
                      : session.status === "Error"
                        ? "bg-status-error"
                        : session.status === "Stopped"
                          ? "bg-status-stopped"
                          : "bg-status-idle"
                }`}
              />
              <span className="truncate" data-testid="chat-feed-status">
                {offline ? "Reconnecting…" : statusLine}
              </span>
            </div>
          </div>
          <button
            type="button"
            onClick={onShowTerminal}
            aria-label="Show terminal"
            data-testid="chat-feed-show-terminal"
            className="grid place-items-center size-11 rounded-lg text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
          >
            <TerminalIcon />
          </button>
        </header>
      )}

      {hideMobileHeader && offline && (
        <div
          className="shrink-0 border-b border-status-warning/30 bg-status-warning/10 px-3 py-1 text-center text-xs font-medium text-status-warning"
          data-testid="chat-feed-status"
        >
          Reconnecting…
        </div>
      )}

      <MediaViewerContext.Provider value={mediaViewerValue}>
        <div className="relative z-0 flex-1 min-h-0 min-w-0 overflow-hidden">
          <div
            ref={scrollerRef}
            onScroll={onScroll}
            onTouchStart={handleFeedTouchStart}
            onTouchMove={handleFeedTouchMove}
            onTouchEnd={handleFeedTouchEnd}
            onTouchCancel={handleFeedTouchEnd}
            className="absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-y-contain [-webkit-overflow-scrolling:touch]"
            data-testid="chat-feed-scroller"
          >
            <div ref={contentRef} className="flex min-h-full max-w-full flex-col justify-end pt-3 pb-2">
              {supported === null && <FeedSkeleton />}
              {feed && feed.start === 0 && <ChannelIntro icon={agentIcon} name={agentName} title={session.title} />}
              {loadingOlder && <div className="py-3 text-center text-xs text-text-dim">Loading earlier messages…</div>}
              {rows.map((row) => (
                <Row key={row.key} row={row} sessionId={session.id} agentName={agentName} agentIcon={agentIcon} />
              ))}
              {feed && rows.length === 0 && pending.length === 0 && (
                <p className="px-4 pb-6 text-center text-sm text-text-dim">No messages yet. Say hello.</p>
              )}
              {pending.map((message, index) => (
                <PendingRow
                  key={message.id}
                  sessionId={session.id}
                  message={message}
                  head={index === 0 && lastSender(rows) !== "user"}
                  onRetry={retry}
                />
              ))}
              {working && <TypingRow name={agentName} />}
            </div>
          </div>
          {!following && (
            <button
              type="button"
              onClick={() => scrollToEnd(true)}
              aria-label="Jump to latest"
              data-testid="chat-feed-jump"
              className="absolute bottom-3 right-3 grid place-items-center size-10 rounded-full border border-surface-700 bg-surface-800/95 text-text-primary shadow-lg active:scale-95 cursor-pointer touch-manipulation"
            >
              <ArrowDownIcon />
            </button>
          )}
        </div>
      </MediaViewerContext.Provider>

      {hasPendingPermission && pendingTool && feed?.permission && (
        <PermissionBar
          agentName={agentName}
          tool={pendingTool}
          allowAlways={feed.permission.allow_always}
          busy={answering}
          error={answerError}
          compact={keyboardOpen}
          onAnswer={answer}
          onShowTerminal={onShowTerminal}
        />
      )}
      {waiting && !pendingTool && (
        <div
          className={`relative z-10 shrink-0 flex items-center gap-2.5 border-t border-status-waiting/30 bg-status-waiting/10 px-3.5 text-xs ${
            keyboardOpen ? "py-1.5" : "py-2"
          }`}
        >
          <span aria-hidden className="size-2 shrink-0 rounded-full bg-status-waiting" />
          <span className="min-w-0 flex-1 truncate font-medium text-text-primary">
            {agentName} is waiting for your answer.
          </span>
          <button
            type="button"
            onClick={onShowTerminal}
            className="shrink-0 rounded-lg px-2.5 py-1 font-semibold text-brand-400 active:bg-surface-800 cursor-pointer touch-manipulation"
          >
            Open terminal
          </button>
        </div>
      )}
      <ChatComposer
        sessionId={session.id}
        placeholder={`Message ${session.title}`}
        onSend={send}
        status={session.status}
        lastError={session.last_error}
        hasPendingPermission={hasPendingPermission}
        isSsh={Boolean(session.ssh_host)}
        onShowTerminal={onShowTerminal}
        onInterrupt={interrupt}
        onSessionStarted={handleSessionStarted}
        manageKeyboardLift={false}
        canUseDiff={canUseDiff}
        diffCount={diffCount}
        canUseTerminal={canUseTerminal}
        onOpenDiff={onOpenDiff}
        onOpenFiles={onOpenFiles}
        onOpenPairedTerminal={onOpenPairedTerminal}
        onOpenSessionActions={onOpenSessionActions}
        onOpenChannels={onOpenChannels}
        chatUnreadCount={chatUnreadCount ?? session.chat_unread ?? 0}
        onOpenAgentChat={onOpenAgentChat}
        nextAttentionSession={nextAttentionSession}
        onJumpToAttention={onJumpToAttention}
      />
      {previewMediaPath && (
        <Suspense fallback={null}>
          <WebMediaPreviewModal
            sessionId={session.id}
            mediaPath={previewMediaPath}
            onClose={() => setPreviewMediaPath(null)}
          />
        </Suspense>
      )}
    </div>
  );
}

function lastSender(rows: FeedRow[]): "user" | "agent" | null {
  const last = rows[rows.length - 1];
  if (last?.type === "message") return last.role;
  if (last?.type === "activity") return "agent";
  return null;
}

function Avatar({ icon, name, size }: { icon: string | null; name: string; size: "sm" | "md" }) {
  const box = size === "sm" ? "size-8 rounded-lg" : "size-8 rounded-[9px]";
  if (icon) {
    return (
      <img
        src={icon}
        alt=""
        className={`${box} shrink-0 bg-surface-800 object-contain p-1 ring-1 ring-surface-700/50`}
      />
    );
  }
  return (
    <div
      aria-hidden
      className={`${box} shrink-0 grid place-items-center bg-brand-600 text-xs font-semibold text-text-on-brand`}
    >
      {name.slice(0, 1).toUpperCase()}
    </div>
  );
}

/** The start of the conversation, like the top of a new channel. */
function ChannelIntro({ icon, name, title }: { icon: string | null; name: string; title: string }) {
  return (
    <div className="px-4 pb-4 pt-5">
      <Avatar icon={icon} name={name} size="md" />
      <h2 className="mt-2.5 text-lg font-bold tracking-tight">{title}</h2>
      <p className="mt-1 text-sm text-text-dim">This is the very beginning of your conversation with {name}.</p>
    </div>
  );
}

function FeedSkeleton() {
  return (
    <div className="space-y-4 px-3.5 pb-4" aria-hidden>
      {[72, 48, 64].map((width) => (
        <div key={width} className="flex gap-2.5">
          <div className="size-8 shrink-0 rounded-[9px] bg-surface-800" />
          <div className="flex-1 space-y-2 pt-1">
            <div className="h-3 w-24 rounded bg-surface-800" />
            <div className="h-3 rounded bg-surface-800/70" style={{ width: `${width}%` }} />
          </div>
        </div>
      ))}
    </div>
  );
}

/** Left gutter that holds the avatar, so grouped rows line up under the name. */
const GUTTER = "w-8 shrink-0";

const Row = memo(function Row({
  row,
  sessionId,
  agentName,
  agentIcon,
}: {
  row: FeedRow;
  sessionId: string;
  agentName: string;
  agentIcon: string | null;
}) {
  switch (row.type) {
    case "day":
      return (
        <div className="my-2 flex items-center gap-3 px-3.5" role="separator">
          <div className="h-px flex-1 bg-surface-700/60" />
          <span className="rounded-full border border-surface-700/60 bg-surface-900 px-2.5 py-0.5 text-[11px] font-semibold text-text-secondary">
            {row.label}
          </span>
          <div className="h-px flex-1 bg-surface-700/60" />
        </div>
      );
    case "unread":
      return (
        <div className="my-1 flex items-center gap-2 pl-3.5" role="separator" data-testid="chat-feed-unread">
          <div className="h-px flex-1 bg-status-error/70" />
          <span className="pr-3.5 text-xs font-semibold text-status-error">New</span>
        </div>
      );
    case "notice":
      return <p className="px-6 py-1.5 text-center text-xs text-text-dim">{row.text}</p>;
    case "message": {
      const isUser = row.role === "user";
      return (
        <Sender
          head={row.head}
          name={isUser ? "You" : agentName}
          icon={isUser ? null : agentIcon}
          ts={row.ts}
          testId={`chat-feed-${row.role}`}
        >
          {isUser ? (
            <div className="min-w-0 max-w-full">
              <div className="mt-0.5 inline-block max-w-full rounded-2xl rounded-tl-md border border-brand-500/20 bg-brand-600/12 px-3 py-1.5">
                <MessageText text={row.text} breaks />
              </div>
              <InlineMediaGallery sessionId={sessionId} text={row.text} />
            </div>
          ) : (
            <div className="min-w-0 max-w-full">
              <MessageText text={row.text} breaks={false} />
              <InlineMediaGallery sessionId={sessionId} text={row.text} />
              <div className="mt-1 flex items-center">
                <CopyMessageButton text={row.text} />
              </div>
            </div>
          )}
        </Sender>
      );
    }
    case "activity":
      return (
        <Sender head={row.head} name={agentName} icon={agentIcon} ts={row.ts} testId="chat-feed-activity">
          <Activity tools={row.tools} />
        </Sender>
      );
  }
});

function Sender({
  head,
  name,
  icon,
  ts,
  testId,
  children,
}: {
  head: boolean;
  name: string;
  icon: string | null;
  ts: number | null;
  testId: string;
  children: ReactNode;
}) {
  return (
    <div className={`flex max-w-full gap-2.5 px-3.5 ${head ? "pt-2.5" : "pt-0.5"} pb-0.5`} data-testid={testId}>
      {head ? <Avatar icon={icon} name={name} size="md" /> : <div className={GUTTER} />}
      <div className="min-w-0 max-w-full flex-1">
        {head && (
          <div className="mb-0.5 flex items-baseline gap-2 leading-tight">
            <span className="text-[14px] font-bold text-text-primary">{name}</span>
            {ts != null && <time className="text-[11px] text-text-dim">{timeLabel(ts)}</time>}
          </div>
        )}
        {children}
      </div>
    </div>
  );
}

const MessageText = memo(function MessageText({ text, breaks }: { text: string; breaks: boolean }) {
  return (
    <div className="chat-feed-text min-w-0 max-w-full break-words text-[15px] leading-[1.46] select-text [&_pre]:max-w-full [&_pre]:overflow-x-auto [&_pre]:rounded-lg [&_code]:break-words [&_pre_code]:break-normal [&_.acp-table-wrap]:max-w-full [&_.acp-table-wrap]:overflow-x-auto [&_img]:max-w-full [&_img]:rounded-lg">
      <TextMessagePartProvider text={text}>
        <Markdown text={text} breaks={breaks} />
      </TextMessagePartProvider>
    </div>
  );
});

function CopyMessageButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(
    () => () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    },
    [],
  );

  const handleCopy = useCallback(async () => {
    const ok = await writeClipboard(text);
    if (!ok) return;
    setCopied(true);
    if (timerRef.current) clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => setCopied(false), 1800);
  }, [text]);

  return (
    <button
      type="button"
      onClick={() => void handleCopy()}
      aria-label={copied ? "Copied message" : "Copy message"}
      data-testid="chat-feed-copy"
      className={`-ml-1.5 inline-flex min-h-7 items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition-colors cursor-pointer touch-manipulation ${
        copied
          ? "text-status-running bg-status-running/10"
          : "text-text-dim hover:text-text-secondary active:bg-surface-800"
      }`}
    >
      {copied ? <CheckIcon /> : <CopyIcon />}
      <span>{copied ? "Copied" : "Copy"}</span>
    </button>
  );
}

/** Tool calls folded into a compact expandable card; tap to inspect full details without truncation. */
function Activity({ tools }: { tools: FeedTool[] }) {
  const [open, setOpen] = useState(false);
  const failed = tools.filter((tool) => tool.failed).length;
  return (
    <div className="my-1 max-w-full">
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="flex min-h-9 max-w-full items-center gap-1.5 rounded-xl border border-surface-700/60 bg-surface-850/85 px-2.5 py-1.5 text-left text-xs text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
      >
        <ChevronIcon open={open} />
        <span className="truncate font-medium">{summarizeTools(tools)}</span>
        {failed > 0 && (
          <span className="shrink-0 rounded-full bg-status-error/15 px-1.5 py-0.5 text-[11px] font-semibold text-status-error">
            · {failed} failed
          </span>
        )}
      </button>
      {open && (
        <ul className="mt-1.5 space-y-1.5">
          {tools.map((tool, index) => (
            <li
              key={index}
              className={`rounded-xl border px-2.5 py-2 text-xs ${
                tool.failed ? "border-status-error/40 bg-status-error/5" : "border-surface-700/50 bg-surface-850/60"
              }`}
            >
              <div className="flex items-center gap-2">
                <span className={`font-mono font-semibold ${tool.failed ? "text-status-error" : "text-text-primary"}`}>
                  {tool.name}
                </span>
                {tool.failed && (
                  <span className="rounded bg-status-error/15 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-status-error">
                    Failed
                  </span>
                )}
              </div>
              {tool.detail && (
                <div className="mt-1 max-w-full whitespace-pre-wrap break-words font-mono text-[12px] leading-snug text-text-secondary select-text">
                  {tool.detail}
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function PendingRow({
  sessionId,
  message,
  head,
  onRetry,
}: {
  sessionId: string;
  message: PendingMessage;
  head: boolean;
  onRetry: (message: PendingMessage) => void;
}) {
  return (
    <Sender head={head} name="You" icon={null} ts={null} testId="chat-feed-pending">
      <div
        className={`mt-0.5 inline-block max-w-full rounded-2xl rounded-tl-md border border-brand-500/20 bg-brand-600/12 px-3 py-1.5 whitespace-pre-wrap break-words text-[15px] ${
          message.error ? "" : "opacity-60"
        }`}
      >
        {message.text}
      </div>
      <InlineMediaGallery sessionId={sessionId} text={message.text} />
      {message.error && (
        <div className="mt-1 flex items-center gap-2 text-xs text-status-error">
          <span className="min-w-0 truncate">Not sent: {message.error}</span>
          <button
            type="button"
            onClick={() => onRetry(message)}
            className="shrink-0 rounded px-2 py-1 font-semibold underline cursor-pointer touch-manipulation"
          >
            Retry
          </button>
        </div>
      )}
    </Sender>
  );
}

function TypingRow({ name }: { name: string }) {
  return (
    <div className="flex items-center gap-2 px-3.5 pb-1 pt-2 text-xs text-text-dim" data-testid="chat-feed-typing">
      <span className="chat-typing-dots" aria-hidden>
        <i />
        <i />
        <i />
      </span>
      <span>
        <span className="font-semibold text-text-secondary">{name}</span> is working…
      </span>
    </div>
  );
}

function PermissionBar({
  agentName,
  tool,
  allowAlways,
  busy,
  error,
  compact = false,
  onAnswer,
  onShowTerminal,
}: {
  agentName: string;
  tool: FeedTool;
  allowAlways: boolean;
  busy: boolean;
  error: string | null;
  compact?: boolean;
  onAnswer: (choice: PermissionChoice) => void;
  onShowTerminal: () => void;
}) {
  const button = `${compact ? "min-h-9" : "min-h-11"} flex-1 rounded-xl px-3 text-[15px] font-semibold cursor-pointer touch-manipulation disabled:opacity-50 active:scale-[0.98] transition-transform`;
  return (
    <div
      className={`relative z-10 shrink-0 border-t border-status-waiting/35 bg-surface-850 px-3.5 ${
        compact ? "py-2" : "pb-2.5 pt-2.5"
      }`}
      data-testid="chat-feed-permission"
    >
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1 text-sm leading-snug">
          <span className="font-semibold text-text-primary">{agentName} needs permission</span>
          <span
            className={`mt-0.5 block ${compact ? "line-clamp-2" : "line-clamp-3"} whitespace-pre-wrap break-words font-mono text-xs text-text-secondary`}
          >
            {tool.name}
            {tool.detail && `: ${tool.detail}`}
          </span>
        </div>
        <button
          type="button"
          onClick={onShowTerminal}
          className="min-h-11 shrink-0 rounded-lg px-2.5 text-sm font-semibold text-brand-400 active:bg-surface-800 cursor-pointer touch-manipulation"
        >
          View
        </button>
      </div>
      {error && <p className="mt-1 text-xs text-status-error">{error}</p>}
      <div className="mt-2.5 flex gap-2">
        <button
          type="button"
          disabled={busy}
          onClick={() => onAnswer("deny")}
          className={`${button} border border-surface-600 bg-surface-900 text-text-primary active:bg-surface-800`}
        >
          Deny
        </button>
        {allowAlways && (
          <button
            type="button"
            disabled={busy}
            onClick={() => onAnswer("allow_always")}
            className={`${button} border border-surface-600 bg-surface-900 text-text-primary active:bg-surface-800`}
          >
            Always
          </button>
        )}
        <button
          type="button"
          disabled={busy}
          onClick={() => onAnswer("allow")}
          className={`${button} bg-brand-600 text-text-on-brand`}
        >
          Allow
        </button>
      </div>
    </div>
  );
}

function TerminalIcon() {
  return (
    <svg
      width="20"
      height="20"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="m7.5 9.5 3 2.5-3 2.5M13 14.5h3.5" />
    </svg>
  );
}

function ArrowDownIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <path d="M12 5v14M6 13l6 6 6-6" />
    </svg>
  );
}

function ChevronIcon({ open }: { open: boolean }) {
  return (
    <svg
      width="12"
      height="12"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
      className={`shrink-0 transition-transform ${open ? "rotate-90" : ""}`}
    >
      <path d="m9 6 6 6-6 6" />
    </svg>
  );
}

function CopyIcon() {
  return (
    <svg
      width="13"
      height="13"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect x="9" y="9" width="13" height="13" rx="2" />
      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
    </svg>
  );
}

function CheckIcon() {
  return (
    <svg
      width="13"
      height="13"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <path d="M20 6 9 17l-5-5" />
    </svg>
  );
}
