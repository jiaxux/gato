import { lazy, Suspense, useCallback, useState } from "react";
import { ArrowLeft } from "lucide-react";

import type { NextAttentionTarget } from "./ChatComposer";
import { TerminalSessionStack } from "../TerminalSessionStack";
import { useEdgeSwipe } from "../../hooks/useEdgeSwipe";
import { useMobileKeyboard } from "../../hooks/useMobileKeyboard";
import { safeGetItem, safeSetItem } from "../../lib/safeStorage";
import type { SessionResponse, SessionStatus } from "../../lib/types";

// Keep @assistant-ui/react, Markdown, and Shiki out of the initial cold-load
// bundle (matching StructuredView in App.tsx / MobileMainPane.tsx).
const ChatFeedView = lazy(() => import("./ChatFeedView").then((m) => ({ default: m.ChatFeedView })));

const MODE_KEY = "gato.mobile.agentView";

export type MobileAgentView = "chat" | "terminal";

function readMode(): MobileAgentView {
  return safeGetItem(MODE_KEY) === "terminal" ? "terminal" : "chat";
}

export interface MobileAgentPaneProps {
  session: SessionResponse;
  sessions: SessionResponse[];
  persistent: boolean;
  maxPersistentTerminals: number;
  active: boolean;
  /** Suppress duplicate internal top bar when MobileChannelHeader renders the single 52px header. */
  hideMobileHeader?: boolean;
  /** Controlled Chat vs Terminal mode. Falls back to persisted internal state when omitted. */
  mobileAgentView?: MobileAgentView;
  /** Notified whenever the view mode toggles between chat and terminal. */
  onMobileAgentViewChange?: (mode: MobileAgentView) => void;
  /** Called after a stopped/error session is resumed from the chat composer. */
  onSessionStarted?: (session: SessionResponse) => void;
  /** Thumb `+` action tray & Next-Attention session-hop props forwarded to ChatFeedView. */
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

/** A terminal agent on a phone: its conversation as a chat by default, with
 *  the live terminal one tap away. Sessions without a chat feed show only the
 *  terminal. */
export function MobileAgentPane({
  session,
  sessions,
  persistent,
  maxPersistentTerminals,
  active,
  hideMobileHeader = false,
  mobileAgentView,
  onMobileAgentViewChange,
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
}: MobileAgentPaneProps) {
  const [internalMode, setInternalMode] = useState<MobileAgentView>(readMode);
  const { keyboardOpen } = useMobileKeyboard();
  const mode = mobileAgentView ?? internalMode;

  // Sessions the server reported as having no feed, with their status at the
  // time, so they are not asked again on every visit.
  const [noFeed, setNoFeed] = useState<ReadonlyMap<string, SessionStatus>>(() => new Map());

  const choose = useCallback(
    (next: MobileAgentView) => {
      setInternalMode(next);
      safeSetItem(MODE_KEY, next);
      onMobileAgentViewChange?.(next);
    },
    [onMobileAgentViewChange],
  );
  const showTerminal = useCallback(() => choose("terminal"), [choose]);
  const showChat = useCallback(() => choose("chat"), [choose]);
  const sessionId = session.id;
  const status = session.status;
  const markUnsupported = useCallback(() => {
    setNoFeed((current) => new Map(current).set(sessionId, status));
  }, [sessionId, status]);

  // A session gains a feed once its agent starts a conversation, so ask again
  // when one that had none starts running.
  const markedAt = noFeed.get(sessionId);
  const hasFeed = markedAt === undefined || (status === "Running" && markedAt !== "Running");

  // One-handed left-edge swipe-right from live terminal returns directly to Chat.
  useEdgeSwipe({
    edge: "left",
    enabled: active && hasFeed && mode === "terminal",
    onSwipe: showChat,
    blurOnSwipe: true,
  });

  if (mode === "chat" && hasFeed) {
    return (
      <Suspense fallback={<div className="flex-1 bg-surface-900" />}>
        <ChatFeedView
          key={sessionId}
          session={session}
          active={active}
          onShowTerminal={showTerminal}
          onUnsupported={markUnsupported}
          hideMobileHeader={hideMobileHeader}
          onSessionStarted={onSessionStarted}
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
      </Suspense>
    );
  }

  // When a parent MobileChannelHeader controls Chat/Terminal switching, avoid
  // overlaying a duplicate floating Chat pill over the terminal top-right corner.
  const showFloatingChatButton = hasFeed && !(hideMobileHeader && Boolean(onMobileAgentViewChange));
  // Bottom thumb-zone return pill when header-managed terminal is active.
  const showThumbBackToChat = hasFeed && hideMobileHeader && !keyboardOpen;

  return (
    // Reserve snug home-indicator clearance while keyboard is closed (drops to
    // 0 while the soft keyboard is open so no phantom gap sits above the keys).
    <div
      className="relative flex-1 flex flex-col min-h-0 overflow-hidden"
      style={keyboardOpen ? undefined : { paddingBottom: "max(0px, calc(env(safe-area-inset-bottom, 0px) - 16px))" }}
      data-no-swipe-drawer="true"
    >
      <TerminalSessionStack
        activeSessionId={sessionId}
        sessions={sessions}
        persistent={persistent}
        maxPersistentTerminals={maxPersistentTerminals}
        active={active}
      />
      {showFloatingChatButton && (
        <button
          type="button"
          onClick={showChat}
          data-testid="mobile-show-chat"
          className="absolute right-2 top-2 z-30 flex min-h-9 items-center gap-1.5 rounded-full border border-surface-600 bg-surface-800/95 px-3 text-xs font-semibold text-text-primary shadow-lg active:scale-95 cursor-pointer touch-manipulation"
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden
          >
            <path d="M21 12a8 8 0 0 1-11.6 7.1L4 20l1-4.6A8 8 0 1 1 21 12Z" />
          </svg>
          Chat
        </button>
      )}
      {showThumbBackToChat && (
        <button
          type="button"
          onClick={showChat}
          aria-label="Back to chat"
          data-testid="mobile-thumb-back-to-chat"
          className="mobile-tap mobile-thumb-glass absolute bottom-[4.25rem] left-3 z-30 inline-flex min-h-[44px] items-center gap-1.5 rounded-full border border-surface-600/80 px-3.5 text-xs font-semibold text-text-primary shadow-lg active:scale-95 transition-transform cursor-pointer"
        >
          <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
          <span>Chat</span>
        </button>
      )}
    </div>
  );
}
