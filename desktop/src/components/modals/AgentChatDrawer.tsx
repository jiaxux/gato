import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  ExternalLink,
  GitBranch,
  Hash,
  Maximize2,
  MessageSquare,
  Minimize2,
  Radio,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import {
  gatoIpc,
  type ChatMessage,
  type ChatPeerSummary,
  type SendChatPayload,
} from "../../lib/ipc";
import { getToolIconPath } from "../../lib/uiTypes";
import {
  getGlobalLayoutState,
  getSessionViewState,
  patchGlobalLayout,
  updateSessionViewState,
  type ScrollBookmark,
} from "../../lib/workspaceState";
import {
  BROADCAST_TARGET,
  MAX_RETAINED_MESSAGES,
  buildGroupedTimelineEntries,
  buildSeedPeersFromSessions,
  buildThreadIndex,
  channelKeyFor,
  computeChannelUnreads,
  deriveGroupChannels,
  filterMessagesForChannel,
  formatSenderName,
  isWorkingStatus,
  matchPeerByMention,
  mergeLivePeers,
  mergeMessages,
  peerHandleFor,
  resolveChatFilePath,
  resolveComposerRoute,
  senderInitial,
  senderRailClass,
  statusDotColor,
  tokenizeMessageBody,
  type ChatBodyToken,
  type ThreadIndex,
} from "../agent-chat/helpers";
import { SlackChannelRail } from "../agent-chat/SlackChannelRail";
import { SlackComposer } from "../agent-chat/SlackComposer";
import { ChatMessageBody, SlackMessageRow } from "../agent-chat/SlackMessageRow";
import { SlackThreadPane } from "../agent-chat/SlackThreadPane";
import type {
  AgentChatDrawerSlackProps,
  AgentChatUnreadSummary,
  ChannelSelection,
  ComposerFeedback,
  DisplayChatMessage,
  OptimisticChatMessage,
  ReplyContext,
  ThreadCardState,
} from "../agent-chat/types";

export {
  MAX_RETAINED_MESSAGES,
  buildThreadIndex,
  mergeMessages,
  resolveChatFilePath,
  senderRailClass,
  tokenizeMessageBody,
  ChatMessageBody,
  SlackMessageRow as ChatMessageCard,
};
export type {
  AgentChatDrawerSlackProps,
  AgentChatUnreadSummary,
  ChatBodyToken,
  ThreadCardState,
  ThreadIndex,
};

const MESSAGE_LIMIT = 120;
const POLL_INTERVAL_MS = 3500;
const DEFAULT_DOCKED_COMPACT_WIDTH = 580;
const DEFAULT_DOCKED_WIDE_WIDTH = 880;
const MIN_DOCKED_WIDTH = 440;
const MAX_DOCKED_WIDTH = 1080;

export function AgentChatDrawer(props: AgentChatDrawerSlackProps) {
  const {
    open,
    profile,
    sessions,
    activeSessionId,
    chatVersion,
    readSeqByChannel,
    onUnreadSummaryChange,
  } = props;

  // Lightweight background unread summary watcher when closed (ONLY active if
  // parent subscribes via `onUnreadSummaryChange` so closed legacy tests do zero IPC).
  // Messages are cached by `(profile, chatVersion)` so routine session polls,
  // session switches, and read-watermark updates recompute purely in memory with zero IPC.
  const lastClosedSummaryRef = useRef<string>("");
  const closedMessagesCacheRef = useRef<{
    cacheKey: string;
    messages: ChatMessage[];
  } | null>(null);

  useEffect(() => {
    if (open) {
      lastClosedSummaryRef.current = "";
      closedMessagesCacheRef.current = null;
      return;
    }
    if (!onUnreadSummaryChange) return;

    const profileKey = profile || "";
    const emit = (totalUnread: number, peerCount: number) => {
      const fp = `${profileKey}:${totalUnread}:${peerCount}`;
      if (fp === lastClosedSummaryRef.current) return;
      lastClosedSummaryRef.current = fp;
      onUnreadSummaryChange({ totalUnread, activePeers: peerCount });
    };

    if (sessions.length === 0) {
      emit(0, 0);
      return;
    }

    const seeded = buildSeedPeersFromSessions(sessions, profile, activeSessionId);
    const activePeers = seeded.filter((p) => p.state === "live").length;
    const emitFromMessages = (messages: ChatMessage[]) => {
      const groups = deriveGroupChannels(seeded, messages);
      const { totalUnread } = computeChannelUnreads(
        messages,
        seeded,
        groups,
        readSeqByChannel ?? {},
      );
      emit(totalUnread, activePeers);
    };

    const fetchKey = `${profileKey}:${chatVersion ?? 0}`;
    if (closedMessagesCacheRef.current?.cacheKey === fetchKey) {
      emitFromMessages(closedMessagesCacheRef.current.messages);
      return;
    }

    let cancelled = false;
    void gatoIpc
      .listChatMessages({
        limit: MESSAGE_LIMIT,
        profile: profile || undefined,
      })
      .then((res) => {
        if (cancelled) return;
        const safeMessages = Array.isArray(res?.messages) ? res.messages : [];
        closedMessagesCacheRef.current = {
          cacheKey: fetchKey,
          messages: safeMessages,
        };
        emitFromMessages(safeMessages);
      })
      .catch(() => {
        if (!cancelled) {
          closedMessagesCacheRef.current = {
            cacheKey: fetchKey,
            messages: [],
          };
          emit(0, activePeers);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [
    open,
    profile,
    sessions,
    activeSessionId,
    chatVersion,
    readSeqByChannel,
    onUnreadSummaryChange,
  ]);

  if (!open) return null;

  return <AgentChatDrawerInner {...props} />;
}

function AgentChatDrawerInner({
  profile: initialProfile,
  sessions,
  activeSessionId,
  chatVersion,
  wideDrawer: wideDrawerProp,
  onWideDrawerChange,
  onClose,
  onSelectSession,
  onNotify,
  docked = false,
  readSeqByChannel,
  onMarkChannelRead,
  onUnreadSummaryChange,
  onOpenAskAgent,
}: AgentChatDrawerSlackProps) {
  const initialSessionViewRef = useRef<
    ReturnType<typeof getSessionViewState> | null | undefined
  >(undefined);
  if (initialSessionViewRef.current === undefined) {
    initialSessionViewRef.current = activeSessionId
      ? getSessionViewState(activeSessionId)
      : null;
  }
  const initialSessionView = initialSessionViewRef.current;

  const initialSeedCount = useMemo(
    () => buildSeedPeersFromSessions(sessions, initialProfile, activeSessionId).length,
    // Only for initial mount seed-count check
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [],
  );

  const [resolvedProfile, setResolvedProfile] = useState<string>(initialProfile);
  const [backendPeers, setBackendPeers] = useState<ChatPeerSummary[]>([]);
  // Active-channel messages from backend (authoritative for current filter epoch)
  const [channelMessages, setChannelMessages] = useState<ChatMessage[]>([]);
  // Profile-wide message cache for instant unread tracking & zero-flash switches
  const [allMessages, setAllMessages] = useState<ChatMessage[]>([]);
  const [optimisticMessages, setOptimisticMessages] = useState<
    OptimisticChatMessage[]
  >([]);
  const [loading, setLoading] = useState<boolean>(initialSeedCount === 0);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [selectedChannel, setSelectedChannel] = useState<ChannelSelection>(() =>
    initialSessionView?.peerChatSelectedPeerId
      ? { kind: "dm", peerId: initialSessionView.peerChatSelectedPeerId }
      : { kind: "all" },
  );
  const selectedPeerId =
    selectedChannel.kind === "dm" ? selectedChannel.peerId : null;

  const [includeBroadcastsInDm, setIncludeBroadcastsInDm] = useState(false);
  const [refreshNonce, setRefreshNonce] = useState(0);
  const [hoveredThreadSeq, setHoveredThreadSeq] = useState<number | null>(null);
  const [pinnedThreadSeq, setPinnedThreadSeq] = useState<number | null>(null);
  const [openThreadRootSeq, setOpenThreadRootSeq] = useState<number | null>(null);

  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");

  const [uncontrolledWide, setUncontrolledWide] = useState<boolean>(
    () => wideDrawerProp ?? Boolean(getGlobalLayoutState().chatDrawerWide),
  );
  const isWideControlled =
    wideDrawerProp !== undefined && onWideDrawerChange !== undefined;
  const wideDrawer = isWideControlled ? wideDrawerProp : uncontrolledWide;

  // Resizable width in docked mode (null -> uses wideDrawer default width)
  const [dockedWidth, setDockedWidth] = useState<number | null>(null);
  const [resizingDocked, setResizingDocked] = useState(false);

  // Default to `ask` in Slack DMs & `@mention` routes so agents reply right here!
  const [composerKind, setComposerKind] = useState<"ask" | "message">("ask");
  const [forceBroadcast, setForceBroadcast] = useState(false);
  const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
  const [replyTargetId, setReplyTargetId] = useState<string | null>(null);
  const [draft, setDraft] = useState<string>(
    () => initialSessionView?.peerChatDraft ?? "",
  );
  const draftRef = useRef<string>(draft);
  draftRef.current = draft;
  const [feedback, setFeedback] = useState<ComposerFeedback | null>(null);
  const [attachOpen, setAttachOpen] = useState(false);

  // Uncontrolled read watermark fallback merged with controlled `readSeqByChannel`
  const [localReadSeqByChannel, setLocalReadSeqByChannel] = useState<
    Record<string, number>
  >({});

  const effectiveReadSeqByChannel = useMemo(() => {
    const merged: Record<string, number> = { ...(readSeqByChannel ?? {}) };
    for (const [key, seq] of Object.entries(localReadSeqByChannel)) {
      merged[key] = Math.max(merged[key] ?? 0, seq);
    }
    return merged;
  }, [readSeqByChannel, localReadSeqByChannel]);

  const dialogRef = useRef<HTMLDivElement>(null);
  const feedRef = useRef<HTMLDivElement>(null);
  const feedContentRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const messageRefs = useRef<Map<number, HTMLElement>>(new Map());
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const latestSeqRef = useRef(0);
  const optimisticCounterRef = useRef(1);
  const stickToBottomRef = useRef<boolean>(
    initialSessionView ? initialSessionView.peerChatScroll.atBottom : true,
  );
  const distFromBottomRef = useRef<number>(
    initialSessionView && !initialSessionView.peerChatScroll.atBottom
      ? initialSessionView.peerChatScroll.offsetFromBottom
      : 0,
  );
  const pendingRestoreScrollRef = useRef<ScrollBookmark | null>(
    initialSessionView && !initialSessionView.peerChatScroll.atBottom
      ? initialSessionView.peerChatScroll
      : null,
  );
  const activeSessionIdRef = useRef<string | null>(activeSessionId);
  activeSessionIdRef.current = activeSessionId;
  const prevActiveSessionIdRef = useRef<string | null>(activeSessionId);
  const selectedChannelRef = useRef<ChannelSelection>(selectedChannel);
  selectedChannelRef.current = selectedChannel;
  const programmaticScrollRef = useRef(false);
  const programmaticClearRafRef = useRef<number | null>(null);
  const lastUserScrollInputAtRef = useRef(0);
  const lastFeedDimsRef = useRef({
    clientWidth: 0,
    clientHeight: 0,
    scrollHeight: 0,
  });
  const backendPeersFpRef = useRef("[]");
  const pinnedThreadSeqRef = useRef<number | null>(null);
  const mountedRef = useRef(true);
  const pollInFlightRef = useRef(false);
  const pendingRefreshRef = useRef(false);
  const pendingIncludePeersRef = useRef(false);
  const filterEpochRef = useRef(0);
  const lastDirectChatEventAtRef = useRef(0);
  const lastSummaryFpRef = useRef("");
  const lastMarkedReadRef = useRef<Record<string, number>>({});

  const liveSessionIds = useMemo(
    () => new Set(sessions.map((s) => s.id)),
    [sessions],
  );

  const sessionById = useMemo(() => {
    const map = new Map<string, (typeof sessions)[number]>();
    for (const s of sessions) map.set(s.id, s);
    return map;
  }, [sessions]);

  const activeSession = useMemo(
    () => (activeSessionId ? sessionById.get(activeSessionId) ?? null : null),
    [activeSessionId, sessionById],
  );

  // Pre-merge peers once for group & unread derivation, then apply live sort
  const basePeers = useMemo(
    () =>
      mergeLivePeers(sessions, backendPeers, initialProfile, activeSessionId),
    [sessions, backendPeers, initialProfile, activeSessionId],
  );

  const groups = useMemo(
    () => deriveGroupChannels(basePeers, allMessages),
    [basePeers, allMessages],
  );

  const {
    unreadByChannel,
    maxSeqByChannel,
    totalUnread,
    latestSnippetByPeer,
    latestSeqByPeer,
  } = useMemo(
    () =>
      computeChannelUnreads(
        allMessages,
        basePeers,
        groups,
        effectiveReadSeqByChannel,
      ),
    [allMessages, basePeers, groups, effectiveReadSeqByChannel],
  );

  const peers = useMemo(
    () =>
      mergeLivePeers(
        sessions,
        backendPeers,
        initialProfile,
        activeSessionId,
        unreadByChannel,
        latestSeqByPeer,
      ),
    [
      sessions,
      backendPeers,
      initialProfile,
      activeSessionId,
      unreadByChannel,
      latestSeqByPeer,
    ],
  );

  const peersRef = useRef(peers);
  peersRef.current = peers;

  const peerById = useMemo(() => {
    const map = new Map<string, (typeof peers)[number]>();
    for (const p of peers) map.set(p.id, p);
    return map;
  }, [peers]);

  const activePeerCount = useMemo(
    () => peers.filter((p) => p.state === "live").length,
    [peers],
  );

  const selectedDmPeer = useMemo(
    () =>
      selectedChannel.kind === "dm"
        ? peerById.get(selectedChannel.peerId) ?? null
        : null,
    [selectedChannel, peerById],
  );

  // Report live profile-wide unread + active peer summary to MainStage / App
  useEffect(() => {
    if (!onUnreadSummaryChange) return;
    const fp = `${totalUnread}:${activePeerCount}`;
    if (fp === lastSummaryFpRef.current) return;
    lastSummaryFpRef.current = fp;
    onUnreadSummaryChange({ totalUnread, activePeers: activePeerCount });
  }, [totalUnread, activePeerCount, onUnreadSummaryChange]);

  // Mark active channel read automatically as soon as it is viewed with messages
  const activeChannelKey = channelKeyFor(selectedChannel);
  useEffect(() => {
    let maxSeq = maxSeqByChannel[activeChannelKey] ?? 0;
    for (const m of channelMessages) {
      if (m.seq > maxSeq) maxSeq = m.seq;
    }
    if (maxSeq <= 0) return;

    const alreadyRead = effectiveReadSeqByChannel[activeChannelKey] ?? 0;
    const lastEmitted = lastMarkedReadRef.current[activeChannelKey] ?? 0;
    if (maxSeq <= alreadyRead && maxSeq <= lastEmitted) return;

    lastMarkedReadRef.current[activeChannelKey] = maxSeq;
    setLocalReadSeqByChannel((prev) =>
      (prev[activeChannelKey] ?? 0) >= maxSeq
        ? prev
        : { ...prev, [activeChannelKey]: maxSeq },
    );
    onMarkChannelRead?.(activeChannelKey, maxSeq);
  }, [
    activeChannelKey,
    channelMessages,
    effectiveReadSeqByChannel,
    maxSeqByChannel,
    onMarkChannelRead,
  ]);

  const applyBackendPeers = useCallback((nextPeers: ChatPeerSummary[]) => {
    const fp = JSON.stringify(nextPeers);
    if (fp === backendPeersFpRef.current) return;
    backendPeersFpRef.current = fp;
    setBackendPeers(nextPeers);
  }, []);

  const applyProgrammaticFeedScroll = useCallback(
    (el: HTMLElement, targetTop: number) => {
      programmaticScrollRef.current = true;
      el.scrollTop = targetTop;
      lastFeedDimsRef.current = {
        clientWidth: el.clientWidth,
        clientHeight: el.clientHeight,
        scrollHeight: el.scrollHeight,
      };
      if (
        typeof window !== "undefined" &&
        typeof window.requestAnimationFrame === "function"
      ) {
        if (programmaticClearRafRef.current !== null) {
          window.cancelAnimationFrame(programmaticClearRafRef.current);
        }
        programmaticClearRafRef.current = window.requestAnimationFrame(() => {
          programmaticClearRafRef.current = null;
          programmaticScrollRef.current = false;
        });
      } else {
        programmaticScrollRef.current = false;
      }
    },
    [],
  );

  const scheduleScrollToBottom = useCallback(() => {
    window.requestAnimationFrame(() => {
      const el = feedRef.current;
      if (el && stickToBottomRef.current) {
        applyProgrammaticFeedScroll(el, el.scrollHeight);
      }
    });
  }, [applyProgrammaticFeedScroll]);

  const scheduleRestoreOrScrollToBottom = useCallback(() => {
    window.requestAnimationFrame(() => {
      const el = feedRef.current;
      if (!el) return;
      const pending = pendingRestoreScrollRef.current;
      if (pending && !pending.atBottom) {
        pendingRestoreScrollRef.current = null;
        stickToBottomRef.current = false;
        distFromBottomRef.current = pending.offsetFromBottom;
        const targetTop = Math.max(
          0,
          el.scrollHeight - el.clientHeight - pending.offsetFromBottom,
        );
        applyProgrammaticFeedScroll(el, targetTop);
        return;
      }
      if (stickToBottomRef.current) {
        applyProgrammaticFeedScroll(el, el.scrollHeight);
      }
    });
  }, [applyProgrammaticFeedScroll]);

  const handleToggleWide = useCallback(() => {
    const next = !wideDrawer;
    setDockedWidth(null);
    if (onWideDrawerChange) {
      onWideDrawerChange(next);
    }
    if (!isWideControlled) {
      setUncontrolledWide(next);
      if (!onWideDrawerChange) {
        patchGlobalLayout({ chatDrawerWide: next });
      }
    }
  }, [isWideControlled, onWideDrawerChange, wideDrawer]);

  // Docked left-edge rAF-throttled drag resize handler with pointercancel & unmount cleanup
  const dockedResizeCleanupRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    return () => {
      dockedResizeCleanupRef.current?.();
      dockedResizeCleanupRef.current = null;
    };
  }, []);

  const handleStartDockedResize = useCallback(
    (event: ReactPointerEvent<HTMLDivElement>) => {
      if (!docked) return;
      event.preventDefault();
      dockedResizeCleanupRef.current?.();

      const startX = event.clientX;
      const startWidth =
        dialogRef.current?.getBoundingClientRect().width ??
        dockedWidth ??
        (wideDrawer ? DEFAULT_DOCKED_WIDE_WIDTH : DEFAULT_DOCKED_COMPACT_WIDTH);
      setResizingDocked(true);

      let rafId: number | null = null;
      let latestClientX = startX;
      let lastWidth = startWidth;

      const computeWidth = (clientX: number): number => {
        const delta = startX - clientX;
        return Math.max(
          MIN_DOCKED_WIDTH,
          Math.min(MAX_DOCKED_WIDTH, Math.round(startWidth + delta)),
        );
      };

      const flushFrame = () => {
        rafId = null;
        const next = computeWidth(latestClientX);
        lastWidth = next;
        setDockedWidth(next);
      };

      const onMove = (moveEvent: PointerEvent) => {
        latestClientX = moveEvent.clientX;
        if (rafId === null) {
          rafId = window.requestAnimationFrame(flushFrame);
        }
      };

      const cleanup = () => {
        if (rafId !== null) {
          window.cancelAnimationFrame(rafId);
          rafId = null;
        }
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onCancel);
        dockedResizeCleanupRef.current = null;
      };

      const onUp = (upEvent: PointerEvent) => {
        const finalWidth = computeWidth(upEvent.clientX) || lastWidth;
        cleanup();
        setDockedWidth(finalWidth);
        setResizingDocked(false);
      };

      const onCancel = () => {
        cleanup();
        setResizingDocked(false);
      };

      dockedResizeCleanupRef.current = cleanup;
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onCancel);
    },
    [docked, dockedWidth, wideDrawer],
  );

  // Hydrate per-session peer chat state whenever `activeSessionId` changes while open
  useEffect(() => {
    if (prevActiveSessionIdRef.current === activeSessionId) return;
    prevActiveSessionIdRef.current = activeSessionId;

    const saved = activeSessionId ? getSessionViewState(activeSessionId) : null;
    const nextPeerId = saved ? saved.peerChatSelectedPeerId : null;
    const nextDraft = saved ? saved.peerChatDraft : "";
    const nextScroll = saved
      ? saved.peerChatScroll
      : { atBottom: true, offsetFromBottom: 0 };

    const nextChannel: ChannelSelection = nextPeerId
      ? { kind: "dm", peerId: nextPeerId }
      : { kind: "all" };
    const channelChanged =
      channelKeyFor(nextChannel) !== channelKeyFor(selectedChannelRef.current);

    setSelectedChannel(nextChannel);
    setDraft(nextDraft);
    setReplyContext(null);
    setReplyTargetId(null);
    setForceBroadcast(false);
    pinnedThreadSeqRef.current = null;
    setPinnedThreadSeq(null);
    setHoveredThreadSeq(null);
    setOpenThreadRootSeq(null);
    setFeedback(null);
    stickToBottomRef.current = nextScroll.atBottom;
    distFromBottomRef.current = nextScroll.atBottom
      ? 0
      : nextScroll.offsetFromBottom;
    pendingRestoreScrollRef.current = nextScroll.atBottom ? null : nextScroll;

    if (!channelChanged) {
      scheduleRestoreOrScrollToBottom();
    }
  }, [activeSessionId, scheduleRestoreOrScrollToBottom]);

  useEffect(() => {
    mountedRef.current = true;
    if (!docked) {
      dialogRef.current?.focus();
    }
    return () => {
      mountedRef.current = false;
      if (
        programmaticClearRafRef.current !== null &&
        typeof window !== "undefined" &&
        typeof window.cancelAnimationFrame === "function"
      ) {
        window.cancelAnimationFrame(programmaticClearRafRef.current);
        programmaticClearRafRef.current = null;
      }
    };
  }, [docked]);

  // Preserve bottom pinning (or reading offset when scrolled up) across resizes
  useEffect(() => {
    const feedEl = feedRef.current;
    const contentEl = feedContentRef.current;
    if ((!feedEl && !contentEl) || typeof ResizeObserver === "undefined") return;

    const syncAfterResize = () => {
      const el = feedRef.current;
      if (!el || el.clientWidth === 0 || el.clientHeight === 0) return;
      const prev = lastFeedDimsRef.current;
      const viewportResized =
        (prev.clientWidth > 0 && el.clientWidth !== prev.clientWidth) ||
        (prev.clientHeight > 0 && el.clientHeight !== prev.clientHeight);

      if (stickToBottomRef.current) {
        applyProgrammaticFeedScroll(el, el.scrollHeight);
        return;
      }
      if (viewportResized) {
        const preservedTop = Math.max(
          0,
          el.scrollHeight - el.clientHeight - distFromBottomRef.current,
        );
        applyProgrammaticFeedScroll(el, preservedTop);
      } else {
        lastFeedDimsRef.current = {
          clientWidth: el.clientWidth,
          clientHeight: el.clientHeight,
          scrollHeight: el.scrollHeight,
        };
      }
    };

    const observer = new ResizeObserver(syncAfterResize);
    if (feedEl) observer.observe(feedEl);
    if (contentEl) observer.observe(contentEl);
    return () => observer.disconnect();
  }, [applyProgrammaticFeedScroll]);

  // Coalesced live incremental refresh — NEVER drops `gato:chat-changed` events
  // arriving while an earlier poll or initial load is in flight!
  const runIncrementalRefreshRef = useRef<(includePeers?: boolean) => Promise<void>>(
    async () => {},
  );

  const runIncrementalRefresh = useCallback(
    async (includePeers = true) => {
      if (!mountedRef.current) return;
      if (pollInFlightRef.current) {
        pendingRefreshRef.current = true;
        if (includePeers) pendingIncludePeersRef.current = true;
        return;
      }
      const epoch = filterEpochRef.current;
      pollInFlightRef.current = true;
      pendingRefreshRef.current = false;
      pendingIncludePeersRef.current = false;
      try {
        const msgPromise = gatoIpc.listChatMessages({
          peerId: selectedPeerId ?? undefined,
          includeBroadcasts: selectedPeerId ? includeBroadcastsInDm : undefined,
          sinceSeq: latestSeqRef.current > 0 ? latestSeqRef.current : undefined,
          limit: MESSAGE_LIMIT,
          profile: initialProfile || undefined,
        });
        const peersPromise = includePeers
          ? gatoIpc
              .listChatPeers(false, initialProfile || undefined)
              .catch(() => null)
          : Promise.resolve(null);

        const [msgsRes, peersRes] = await Promise.all([msgPromise, peersPromise]);
        if (!mountedRef.current || epoch !== filterEpochRef.current) return;

        if (msgsRes.latest_seq > latestSeqRef.current) {
          latestSeqRef.current = msgsRes.latest_seq;
        }
        if (msgsRes.messages.length > 0) {
          setChannelMessages((prev) => mergeMessages(prev, msgsRes.messages));
          setAllMessages((prev) => mergeMessages(prev, msgsRes.messages));
          scheduleScrollToBottom();
        }
        if (peersRes) {
          applyBackendPeers(peersRes.peers);
          if (peersRes.profile) setResolvedProfile(peersRes.profile);
        }
        setLoadError((cur) => (cur === null ? cur : null));
      } catch (err) {
        if (!mountedRef.current || epoch !== filterEpochRef.current) return;
        setLoadError(
          err instanceof Error ? err.message : "Failed to refresh agent chat",
        );
      } finally {
        if (epoch === filterEpochRef.current) {
          pollInFlightRef.current = false;
          if (pendingRefreshRef.current && mountedRef.current) {
            const nextIncludePeers = pendingIncludePeersRef.current;
            pendingRefreshRef.current = false;
            pendingIncludePeersRef.current = false;
            void runIncrementalRefreshRef.current(nextIncludePeers);
          }
        }
      }
    },
    [
      selectedPeerId,
      includeBroadcastsInDm,
      initialProfile,
      applyBackendPeers,
      scheduleScrollToBottom,
    ],
  );
  runIncrementalRefreshRef.current = runIncrementalRefresh;

  // Initial load on open, profile change, peer filter change, or manual refresh +
  // live refresh on `gato:chat-changed` event + calm visibility-aware poll.
  useEffect(() => {
    let cancelled = false;
    const epoch = ++filterEpochRef.current;
    let tickCount = 0;
    let intervalId: number | null = null;
    let unlistenChat: (() => void) | null = null;
    latestSeqRef.current = 0;
    pendingRefreshRef.current = false;
    pendingIncludePeersRef.current = false;

    const isHidden = () =>
      typeof document !== "undefined" && document.visibilityState === "hidden";

    const loadInitial = async () => {
      pollInFlightRef.current = true;
      try {
        const [peersRes, msgsRes] = await Promise.all([
          gatoIpc.listChatPeers(false, initialProfile || undefined),
          gatoIpc.listChatMessages({
            peerId: selectedPeerId ?? undefined,
            includeBroadcasts: selectedPeerId ? includeBroadcastsInDm : undefined,
            limit: MESSAGE_LIMIT,
            profile: initialProfile || undefined,
          }),
        ]);
        if (cancelled || epoch !== filterEpochRef.current) return;
        setResolvedProfile(
          msgsRes.profile || peersRes.profile || initialProfile,
        );
        applyBackendPeers(peersRes.peers);
        const bounded =
          msgsRes.messages.length > MAX_RETAINED_MESSAGES
            ? msgsRes.messages.slice(-MAX_RETAINED_MESSAGES)
            : msgsRes.messages;
        setChannelMessages(bounded);
        setAllMessages((prev) => mergeMessages(prev, bounded));
        latestSeqRef.current = msgsRes.latest_seq;
        setLoadError(null);
        scheduleRestoreOrScrollToBottom();
      } catch (err) {
        if (cancelled || epoch !== filterEpochRef.current) return;
        setLoadError(
          err instanceof Error ? err.message : "Failed to load agent chat",
        );
      } finally {
        if (epoch === filterEpochRef.current) {
          pollInFlightRef.current = false;
          if (!cancelled) {
            setLoading(false);
            setRefreshing(false);
            if (pendingRefreshRef.current && mountedRef.current) {
              const nextIncludePeers = pendingIncludePeersRef.current;
              pendingRefreshRef.current = false;
              pendingIncludePeersRef.current = false;
              void runIncrementalRefreshRef.current(nextIncludePeers);
            }
          }
        }
      }
    };

    void loadInitial();

    // Subscribe directly to Tauri `gato:chat-changed` event for instant refresh.
    try {
      void gatoIpc
        .onChatChanged(() => {
          if (!cancelled) {
            lastDirectChatEventAtRef.current = Date.now();
            void runIncrementalRefreshRef.current(true);
          }
        })
        .then((unlisten) => {
          if (cancelled) {
            unlisten();
          } else {
            unlistenChat = unlisten;
          }
        })
        .catch(() => {
          // Non-Tauri preview or test environment.
        });
    } catch {
      // Ignore if Tauri runtime is unavailable.
    }

    const stopPolling = () => {
      if (intervalId !== null) {
        window.clearInterval(intervalId);
        intervalId = null;
      }
    };

    const startPolling = () => {
      if (intervalId !== null || cancelled || isHidden()) return;
      intervalId = window.setInterval(() => {
        if (isHidden()) {
          stopPolling();
          return;
        }
        tickCount += 1;
        void runIncrementalRefreshRef.current(tickCount % 2 === 0);
      }, POLL_INTERVAL_MS);
    };

    startPolling();

    const handleVisibilityChange = () => {
      if (cancelled) return;
      if (isHidden()) {
        stopPolling();
      } else {
        startPolling();
        void runIncrementalRefreshRef.current(true);
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      cancelled = true;
      filterEpochRef.current += 1;
      stopPolling();
      if (unlistenChat) unlistenChat();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
    };
  }, [
    selectedPeerId,
    includeBroadcastsInDm,
    initialProfile,
    refreshNonce,
    applyBackendPeers,
    scheduleRestoreOrScrollToBottom,
  ]);

  // Refresh immediately whenever the parent store bumps `chatVersion`
  const initialChatVersionRef = useRef(chatVersion);
  useEffect(() => {
    if (chatVersion === initialChatVersionRef.current) return;
    initialChatVersionRef.current = chatVersion;
    if (Date.now() - lastDirectChatEventAtRef.current < 400) return;
    void runIncrementalRefresh(true);
  }, [chatVersion, runIncrementalRefresh]);

  // Compose visible messages for the active channel (server messages + optimistic
  // messages matching current channel + clean 1-on-1 DM filtering + inline search)
  const visibleMessages = useMemo<DisplayChatMessage[]>(() => {
    const filteredServer = filterMessagesForChannel(
      channelMessages,
      selectedChannel,
      peers,
      includeBroadcastsInDm,
    );
    // Avoid transient duplicates if `gato:chat-changed` lands the server message
    // before `sendChatMessage`'s delivery promise resolves.
    const dedupedOptimistic = optimisticMessages.filter((opt) => {
      if (opt.optimisticStatus !== "sending") return true;
      const optMs = new Date(opt.ts).getTime();
      const optBody = opt.body.trim();
      return !filteredServer.some((srv) => {
        if (srv.from_id !== "human") return false;
        if (srv.body.trim() !== optBody) return false;
        if ((srv.to_id ?? null) !== (opt.to_id ?? null)) return false;
        if ((srv.to_group ?? null) !== (opt.to_group ?? null)) return false;
        const srvMs = new Date(srv.ts).getTime();
        return Math.abs(srvMs - optMs) < 30_000;
      });
    });
    const matchingOptimistic = filterMessagesForChannel(
      dedupedOptimistic,
      selectedChannel,
      peers,
      includeBroadcastsInDm,
    );
    const combined: DisplayChatMessage[] = [
      ...filteredServer,
      ...matchingOptimistic,
    ];

    const q = searchQuery.trim().toLowerCase();
    if (!q) return combined;
    return combined.filter((m) => {
      const sender = formatSenderName(m).toLowerCase();
      const target = (m.to_title || m.to_group || "").toLowerCase();
      return (
        m.body.toLowerCase().includes(q) ||
        sender.includes(q) ||
        target.includes(q) ||
        (m.seq > 0 && `#${m.seq}`.includes(q))
      );
    });
  }, [
    channelMessages,
    optimisticMessages,
    selectedChannel,
    peers,
    includeBroadcastsInDm,
    searchQuery,
  ]);

  const timelineEntries = useMemo(
    () => buildGroupedTimelineEntries(visibleMessages),
    [visibleMessages],
  );

  const messageBySeq = useMemo(() => {
    const map = new Map<number, ChatMessage>();
    for (const m of allMessages) map.set(m.seq, m);
    for (const m of channelMessages) map.set(m.seq, m);
    return map;
  }, [allMessages, channelMessages]);

  const activeThreadSeq = pinnedThreadSeq ?? hoveredThreadSeq;
  const threadIndex = useMemo(
    () => buildThreadIndex(channelMessages),
    [channelMessages],
  );

  const activeThreadSet = useMemo(() => {
    if (activeThreadSeq === null) return null;
    const rootSeq =
      threadIndex.rootBySeq.get(activeThreadSeq) ?? activeThreadSeq;
    return (
      threadIndex.membersByRoot.get(rootSeq) ??
      new Set<number>([activeThreadSeq])
    );
  }, [threadIndex, activeThreadSeq]);

  const openThreadData = useMemo(() => {
    if (openThreadRootSeq === null) return null;
    const resolvedRoot =
      threadIndex.rootBySeq.get(openThreadRootSeq) ?? openThreadRootSeq;
    const rootMessage = messageBySeq.get(resolvedRoot);
    if (!rootMessage) return null;
    const memberSeqs = threadIndex.membersByRoot.get(resolvedRoot);
    const replies = Array.from(memberSeqs ?? [])
      .filter((s) => s !== resolvedRoot)
      .map((s) => messageBySeq.get(s))
      .filter((m): m is ChatMessage => Boolean(m))
      .sort((a, b) => a.seq - b.seq);
    return { rootMessage, replies };
  }, [openThreadRootSeq, threadIndex, messageBySeq]);

  const composerRoute = useMemo(
    () =>
      resolveComposerRoute({
        selectedChannel,
        draft,
        peers,
        replyContext,
        replyTargetId,
        composerKind,
        forceBroadcast,
      }),
    [
      selectedChannel,
      draft,
      peers,
      replyContext,
      replyTargetId,
      composerKind,
      forceBroadcast,
    ],
  );

  // Live typing / working presence banner driven directly from `sessions` (0ms lag!)
  const presenceBanner = useMemo(() => {
    if (selectedChannel.kind === "dm" && selectedDmPeer) {
      if (isWorkingStatus(selectedDmPeer.status)) {
        const step = selectedDmPeer.planSummary?.current_step_title;
        const progress =
          selectedDmPeer.planSummary && selectedDmPeer.planSummary.total > 0
            ? `Step ${selectedDmPeer.planSummary.completed}/${selectedDmPeer.planSummary.total}`
            : null;
        return {
          tone: "working" as const,
          text: `${selectedDmPeer.title} is working…`,
          detail: step ? (progress ? `${progress}: ${step}` : step) : null,
          focusPeerId: selectedDmPeer.isLiveSession ? selectedDmPeer.id : null,
        };
      }
      if (selectedDmPeer.status.toLowerCase() === "waiting") {
        return {
          tone: "waiting" as const,
          text: `${selectedDmPeer.title} is waiting for input`,
          detail: null,
          focusPeerId: selectedDmPeer.isLiveSession ? selectedDmPeer.id : null,
        };
      }
      return null;
    }

    const scopePeers =
      selectedChannel.kind === "group"
        ? peers.filter((p) => p.group?.trim() === selectedChannel.groupName)
        : peers;
    const workingPeers = scopePeers.filter((p) => isWorkingStatus(p.status));
    if (workingPeers.length === 0) return null;
    if (workingPeers.length === 1) {
      const p = workingPeers[0]!;
      return {
        tone: "working" as const,
        text: `${p.title} is working…`,
        detail: p.planSummary?.current_step_title ?? null,
        focusPeerId: p.isLiveSession ? p.id : null,
      };
    }
    const names = workingPeers.slice(0, 3).map((p) => p.title);
    const suffix =
      workingPeers.length > 3 ? ` +${workingPeers.length - 3}` : "";
    return {
      tone: "working" as const,
      text: `${names.join(", ")}${suffix} are working…`,
      detail: null,
      focusPeerId: null,
    };
  }, [selectedChannel, selectedDmPeer, peers]);

  const resolveMessageRoot = useCallback(
    (msg: ChatMessage): string | undefined => {
      const senderSession = sessionById.get(msg.from_id);
      const senderPeer = peerById.get(msg.from_id);
      return (
        senderSession?.project_path ||
        senderPeer?.path ||
        activeSession?.project_path ||
        undefined
      );
    },
    [sessionById, peerById, activeSession?.project_path],
  );

  const resolveMessageArtifactDir = useCallback(
    (msg: ChatMessage): string | undefined => {
      const senderSession = sessionById.get(msg.from_id);
      return senderSession?.artifact_dir || activeSession?.artifact_dir || undefined;
    },
    [sessionById, activeSession?.artifact_dir],
  );

  const handleOpenFileFromMessage = useCallback(
    (rawPath: string, messageRoot?: string) => {
      const resolved = resolveChatFilePath(
        rawPath,
        messageRoot ?? activeSession?.project_path,
      );
      if (!resolved) return;
      const isWebUrl = /^https?:\/\//i.test(resolved);
      void gatoIpc
        .openExternal(resolved, isWebUrl ? "browser" : "finder")
        .catch(() => {
          onNotify(`Could not open ${rawPath}`, "error");
        });
    },
    [activeSession?.project_path, onNotify],
  );

  const handleRegisterMessageRef = useCallback(
    (seq: number, node: HTMLElement | null) => {
      if (node) messageRefs.current.set(seq, node);
      else messageRefs.current.delete(seq);
    },
    [],
  );

  const handleCardMouseEnter = useCallback((seq: number) => {
    if (pinnedThreadSeqRef.current !== null) return;
    setHoveredThreadSeq(seq);
  }, []);

  const handleCardMouseLeave = useCallback((seq: number) => {
    if (pinnedThreadSeqRef.current !== null) return;
    setHoveredThreadSeq((cur) => (cur === seq ? null : cur));
  }, []);

  const handleJumpToMessage = useCallback((seq: number) => {
    pinnedThreadSeqRef.current = seq;
    setPinnedThreadSeq(seq);
    setHoveredThreadSeq(null);
    const target = messageRefs.current.get(seq);
    if (target && typeof target.scrollIntoView === "function") {
      target.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, []);

  const handleCardClick = useCallback((seq: number) => {
    const selection =
      typeof window !== "undefined" ? window.getSelection()?.toString() : "";
    if (selection) return;
    const next = pinnedThreadSeqRef.current === seq ? null : seq;
    pinnedThreadSeqRef.current = next;
    setPinnedThreadSeq(next);
    setHoveredThreadSeq(null);
  }, []);

  const handleOpenThread = useCallback(
    (seq: number) => {
      const rootSeq = threadIndex.rootBySeq.get(seq) ?? seq;
      setOpenThreadRootSeq(rootSeq);
      pinnedThreadSeqRef.current = rootSeq;
      setPinnedThreadSeq(rootSeq);
      setHoveredThreadSeq(null);
    },
    [threadIndex],
  );

  const handleDraftChange = useCallback((next: string) => {
    draftRef.current = next;
    setDraft(next);
    const sid = activeSessionIdRef.current;
    if (sid) {
      updateSessionViewState(sid, { peerChatDraft: next });
    }
    setFeedback((cur) => (cur?.tone === "error" ? null : cur));
  }, []);

  const handleInsertMentionInDraft = useCallback(
    (mentionText: string) => {
      const clean = mentionText.startsWith("@")
        ? mentionText
        : `@${mentionText}`;
      const prev = draftRef.current;
      const next = !prev
        ? `${clean} `
        : /\s$/.test(prev)
          ? `${prev}${clean} `
          : `${prev} ${clean} `;
      handleDraftChange(next);
      window.setTimeout(() => {
        textareaRef.current?.focus();
      }, 0);
    },
    [handleDraftChange],
  );

  const handleSelectChannel = useCallback(
    (nextChannel: ChannelSelection) => {
      const nextKey = channelKeyFor(nextChannel);
      const curKey = channelKeyFor(selectedChannelRef.current);
      if (nextKey === curKey) return;

      setSelectedChannel(nextChannel);
      setForceBroadcast(false);
      pinnedThreadSeqRef.current = null;
      setPinnedThreadSeq(null);
      setHoveredThreadSeq(null);
      setOpenThreadRootSeq(null);
      setLoadError(null);
      stickToBottomRef.current = true;
      distFromBottomRef.current = 0;
      pendingRestoreScrollRef.current = null;

      // Seed visible messages instantly from `allMessages` cache -> ZERO flash!
      if (allMessages.length > 0) {
        setChannelMessages(
          filterMessagesForChannel(
            allMessages,
            nextChannel,
            peersRef.current,
            includeBroadcastsInDm,
          ),
        );
      }

      const nextPeerId = nextChannel.kind === "dm" ? nextChannel.peerId : null;
      const sid = activeSessionIdRef.current;
      if (sid) {
        updateSessionViewState(sid, {
          peerChatSelectedPeerId: nextPeerId,
          peerChatScroll: { atBottom: true, offsetFromBottom: 0 },
          peerChatTarget: nextPeerId ?? BROADCAST_TARGET,
        });
      }
    },
    [allMessages, includeBroadcastsInDm],
  );

  const handleMentionClick = useCallback(
    (mention: string, meta?: { shiftKey?: boolean }) => {
      if (meta?.shiftKey) {
        handleInsertMentionInDraft(mention);
        return;
      }
      const clean = mention.trim().replace(/^@/, "").toLowerCase();
      if (clean === "all") {
        handleSelectChannel({ kind: "all" });
        return;
      }
      if (clean.startsWith("group:") && clean.length > 6) {
        handleSelectChannel({ kind: "group", groupName: mention.trim().slice(7) });
        return;
      }
      const matched = matchPeerByMention(mention, peersRef.current);
      if (matched) {
        const alreadyInDm =
          selectedChannelRef.current.kind === "dm" &&
          selectedChannelRef.current.peerId === matched.id;
        if (alreadyInDm) {
          handleInsertMentionInDraft(`@${peerHandleFor(matched)}`);
        } else {
          handleSelectChannel({ kind: "dm", peerId: matched.id });
        }
      } else {
        handleInsertMentionInDraft(mention);
      }
    },
    [handleInsertMentionInDraft, handleSelectChannel],
  );

  const handleStartReply = useCallback((msg: ChatMessage) => {
    setReplyContext({
      seq: msg.seq,
      fromId: msg.from_id,
      fromTitle: formatSenderName(msg),
      preview: msg.body.length > 60 ? `${msg.body.slice(0, 57)}…` : msg.body,
    });
    if (msg.from_id && msg.from_id !== "human") {
      setReplyTargetId(msg.from_id);
    } else if (msg.to_id && msg.to_id !== "human") {
      setReplyTargetId(msg.to_id);
    } else {
      const currentPeers = peersRef.current;
      setReplyTargetId(currentPeers[0]?.id ?? null);
    }
    setFeedback(null);
    textareaRef.current?.focus();
  }, []);

  const handleComposerKindChange = useCallback((nextKind: "ask" | "message") => {
    setComposerKind(nextKind);
    const sid = activeSessionIdRef.current;
    if (sid) {
      updateSessionViewState(sid, { peerChatKind: nextKind });
    }
  }, []);

  const handleSelectSession = useCallback(
    (id: string) => {
      onSelectSession(id);
    },
    [onSelectSession],
  );

  // Execute one optimistic send & reconcile with server response (or mark failed)
  const dispatchOptimisticPayload = useCallback(
    (
      clientId: string,
      payload: SendChatPayload,
      targetTool?: string,
    ) => {
      void gatoIpc
        .sendChatMessage(payload)
        .then((result) => {
          if (!mountedRef.current) return;
          setOptimisticMessages((prev) =>
            prev.filter((m) => m.clientId !== clientId),
          );

          if (result.message) {
            const created = result.message;
            if (created.seq > latestSeqRef.current) {
              latestSeqRef.current = created.seq;
            }
            setAllMessages((prev) => mergeMessages(prev, [created]));
            const curChannel = selectedChannelRef.current;
            const matchesCurrent =
              filterMessagesForChannel(
                [created],
                curChannel,
                peersRef.current,
                includeBroadcastsInDm,
              ).length > 0;
            if (matchesCurrent) {
              setChannelMessages((prev) => mergeMessages(prev, [created]));
              scheduleScrollToBottom();
            }
          }

          if (result.recipients) {
            const deliveredCount = result.recipients.filter(
              (r) => r.delivered,
            ).length;
            const total = result.recipients.length;
            const seqLabel = result.message ? `#${result.message.seq}` : "";
            const text =
              total === 0
                ? `Broadcast ${seqLabel} recorded (no active peers)`
                : `Broadcast ${seqLabel} delivered to ${deliveredCount}/${total} peer${total === 1 ? "" : "s"}`;
            setFeedback({ tone: "success", text });
            onNotify(text, "success");
          } else if (result.delivery) {
            const seqLabel = result.message ? `#${result.message.seq}` : "";
            const detail = result.delivery.woke_waiter
              ? "woke waiting peer"
              : result.delivery.note
                ? result.delivery.note
                : result.delivery.delivered
                  ? "delivered"
                  : "stored in inbox";
            setFeedback({
              tone: "success",
              text: `Sent ${seqLabel} — ${detail}`,
            });
          } else {
            setFeedback({ tone: "success", text: "Message sent" });
          }

          void gatoIpc
            .listChatPeers(false, initialProfile || undefined)
            .then((res) => {
              if (mountedRef.current) applyBackendPeers(res.peers);
            })
            .catch(() => {});
        })
        .catch((err) => {
          if (!mountedRef.current) return;
          const msg =
            err instanceof Error ? err.message : "Failed to send chat message";
          setOptimisticMessages((prev) =>
            prev.map((m) =>
              m.clientId === clientId
                ? { ...m, optimisticStatus: "failed", errorMessage: msg }
                : m,
            ),
          );
          setFeedback({ tone: "error", text: msg });
          onNotify(msg, "error", targetTool);
        });
    },
    [
      applyBackendPeers,
      includeBroadcastsInDm,
      initialProfile,
      onNotify,
      scheduleScrollToBottom,
    ],
  );

  const handleSend = useCallback(() => {
    const trimmed = draftRef.current.trim();
    if (!trimmed) return;

    const route = resolveComposerRoute({
      selectedChannel: selectedChannelRef.current,
      draft: trimmed,
      peers: peersRef.current,
      replyContext,
      replyTargetId,
      composerKind,
      forceBroadcast,
    });

    // Clear composer immediately & keep textarea enabled for fluid Slack typing!
    draftRef.current = "";
    setDraft("");
    setReplyContext(null);
    setReplyTargetId(null);
    setForceBroadcast(false);
    setFeedback(null);
    stickToBottomRef.current = true;
    distFromBottomRef.current = 0;
    pendingRestoreScrollRef.current = null;

    const sid = activeSessionIdRef.current;
    if (sid) {
      updateSessionViewState(
        sid,
        {
          peerChatDraft: "",
          peerChatScroll: { atBottom: true, offsetFromBottom: 0 },
        },
        { immediate: true },
      );
    }

    const nowIso = new Date().toISOString();
    const dispatches: Array<{
      optimistic: OptimisticChatMessage;
      payload: SendChatPayload;
      targetTool?: string;
    }> = [];

    if (route.mode === "reply") {
      const counter = optimisticCounterRef.current++;
      const clientId = `opt-${counter}`;
      const payload: SendChatPayload = {
        to: route.targetId || undefined,
        body: trimmed,
        kind: "reply",
        reply_to: route.replyTo,
        deliver: true,
        revive: true,
        profile: initialProfile || undefined,
      };
      dispatches.push({
        payload,
        targetTool: peerById.get(route.targetId)?.tool,
        optimistic: {
          seq: -counter,
          ts: nowIso,
          from_id: "human",
          from_title: "You",
          from_tool: "desktop",
          to_id: route.targetId || null,
          to_group: null,
          to_title: route.targetTitle,
          reply_to: route.replyTo,
          kind: "reply",
          body: trimmed,
          delivered: false,
          clientId,
          optimisticStatus: "sending",
          retryPayload: payload,
        },
      });
    } else if (route.mode === "direct") {
      for (const target of route.targets) {
        const counter = optimisticCounterRef.current++;
        const clientId = `opt-${counter}`;
        const payload: SendChatPayload = {
          to: target.id,
          body: trimmed,
          kind: route.kind,
          deliver: true,
          revive: true,
          profile: initialProfile || undefined,
        };
        dispatches.push({
          payload,
          targetTool: target.tool,
          optimistic: {
            seq: -counter,
            ts: nowIso,
            from_id: "human",
            from_title: "You",
            from_tool: "desktop",
            to_id: target.id,
            to_group: null,
            to_title: target.title,
            reply_to: null,
            kind: route.kind,
            body: trimmed,
            delivered: false,
            clientId,
            optimisticStatus: "sending",
            retryPayload: payload,
          },
        });
      }
    } else {
      const counter = optimisticCounterRef.current++;
      const clientId = `opt-${counter}`;
      const payload: SendChatPayload = {
        to: route.groupName ? undefined : BROADCAST_TARGET,
        group: route.groupName,
        body: trimmed,
        kind: "broadcast",
        deliver: true,
        revive: true,
        profile: initialProfile || undefined,
      };
      dispatches.push({
        payload,
        optimistic: {
          seq: -counter,
          ts: nowIso,
          from_id: "human",
          from_title: "You",
          from_tool: "desktop",
          to_id: null,
          to_group: route.groupName ?? null,
          to_title: route.groupName ? `@group:${route.groupName}` : "@all",
          reply_to: null,
          kind: "broadcast",
          body: trimmed,
          delivered: false,
          clientId,
          optimisticStatus: "sending",
          retryPayload: payload,
        },
      });
    }

    setOptimisticMessages((prev) => [
      ...prev,
      ...dispatches.map((d) => d.optimistic),
    ]);
    scheduleScrollToBottom();

    for (const d of dispatches) {
      dispatchOptimisticPayload(d.optimistic.clientId, d.payload, d.targetTool);
    }
  }, [
    composerKind,
    dispatchOptimisticPayload,
    forceBroadcast,
    initialProfile,
    peerById,
    replyContext,
    replyTargetId,
    scheduleScrollToBottom,
  ]);

  const handleRetryOptimistic = useCallback(
    (clientId: string) => {
      const found = optimisticMessages.find((m) => m.clientId === clientId);
      if (!found) return;
      setOptimisticMessages((prev) =>
        prev.map((m) =>
          m.clientId === clientId
            ? { ...m, optimisticStatus: "sending", errorMessage: undefined }
            : m,
        ),
      );
      setFeedback(null);
      dispatchOptimisticPayload(
        clientId,
        found.retryPayload,
        found.to_id ? peerById.get(found.to_id)?.tool : undefined,
      );
    },
    [dispatchOptimisticPayload, optimisticMessages, peerById],
  );

  const handleDismissOptimistic = useCallback((clientId: string) => {
    setOptimisticMessages((prev) =>
      prev.filter((m) => m.clientId !== clientId),
    );
  }, []);

  const handleFeedScroll = () => {
    if (programmaticScrollRef.current) return;
    const el = feedRef.current;
    if (!el || el.clientHeight === 0) return;

    const prev = lastFeedDimsRef.current;
    const userScrolling = Date.now() - lastUserScrollInputAtRef.current < 250;
    const viewportResized =
      (prev.clientWidth > 0 && el.clientWidth !== prev.clientWidth) ||
      (prev.clientHeight > 0 && el.clientHeight !== prev.clientHeight);
    const contentChanged =
      prev.scrollHeight > 0 && el.scrollHeight !== prev.scrollHeight;

    if ((viewportResized || contentChanged) && !userScrolling) {
      if (stickToBottomRef.current) {
        applyProgrammaticFeedScroll(el, el.scrollHeight);
        return;
      }
      if (viewportResized) {
        const preservedTop = Math.max(
          0,
          el.scrollHeight - el.clientHeight - distFromBottomRef.current,
        );
        applyProgrammaticFeedScroll(el, preservedTop);
        return;
      }
      lastFeedDimsRef.current = {
        clientWidth: el.clientWidth,
        clientHeight: el.clientHeight,
        scrollHeight: el.scrollHeight,
      };
      distFromBottomRef.current = Math.max(
        0,
        el.scrollHeight - el.scrollTop - el.clientHeight,
      );
      return;
    }

    lastFeedDimsRef.current = {
      clientWidth: el.clientWidth,
      clientHeight: el.clientHeight,
      scrollHeight: el.scrollHeight,
    };
    const distFromBottom = Math.max(
      0,
      el.scrollHeight - el.scrollTop - el.clientHeight,
    );
    distFromBottomRef.current = distFromBottom;
    stickToBottomRef.current = distFromBottom < 80;
    pendingRestoreScrollRef.current = null;
    const sid = activeSessionIdRef.current;
    if (sid) {
      updateSessionViewState(sid, {
        peerChatScroll: {
          atBottom: stickToBottomRef.current,
          offsetFromBottom: stickToBottomRef.current
            ? 0
            : Math.round(distFromBottom),
        },
      });
    }
  };

  const handleRefresh = () => {
    setRefreshing(true);
    setLoadError(null);
    setRefreshNonce((n) => n + 1);
  };

  const onPanelKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!docked) {
      event.stopPropagation();
    }
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "f") {
      event.preventDefault();
      event.stopPropagation();
      setSearchOpen(true);
      window.setTimeout(() => searchInputRef.current?.focus(), 0);
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (attachOpen) {
        setAttachOpen(false);
        textareaRef.current?.focus();
        return;
      }
      if (searchOpen) {
        setSearchOpen(false);
        setSearchQuery("");
        return;
      }
      if (openThreadRootSeq !== null) {
        setOpenThreadRootSeq(null);
        return;
      }
      if (pinnedThreadSeqRef.current !== null) {
        pinnedThreadSeqRef.current = null;
        setPinnedThreadSeq(null);
        setHoveredThreadSeq(null);
        return;
      }
      onClose();
    }
  };

  const effectiveDockedWidth =
    dockedWidth ??
    (wideDrawer ? DEFAULT_DOCKED_WIDE_WIDTH : DEFAULT_DOCKED_COMPACT_WIDTH);
  const railCompact = docked
    ? effectiveDockedWidth < 720
    : !wideDrawer;

  const onlineAvatars = useMemo(
    () => peers.filter((p) => p.state === "live").slice(0, 5),
    [peers],
  );

  const panelBody = (
    <div
      ref={dialogRef}
      role={docked ? "region" : "dialog"}
      aria-modal={docked ? undefined : "true"}
      aria-labelledby="agent-chat-title"
      tabIndex={-1}
      onKeyDown={onPanelKeyDown}
      onMouseDown={docked ? undefined : (event) => event.stopPropagation()}
      data-drawer-wide={wideDrawer ? "true" : "false"}
      data-docked={docked ? "true" : "false"}
      data-testid="agent-chat-drawer"
      style={docked ? { width: `${effectiveDockedWidth}px` } : undefined}
      className={
        docked
          ? `relative flex h-full shrink-0 overflow-hidden border-l border-[var(--glass-edge)] bg-[var(--gato-bg)] outline-none ${
              resizingDocked ? "select-none" : "transition-[width] duration-150"
            }`
          : `liquid-glass-menu my-2 mr-2 flex h-[calc(100%-16px)] overflow-hidden rounded-2xl bg-[var(--gato-bg)] outline-none transition-[width,max-width] duration-200 ${
              wideDrawer ? "w-[min(94vw,980px)]" : "w-[min(92vw,660px)]"
            }`
      }
    >
      {/* Left-edge Resize Handle (docked native workspace mode) */}
      {docked && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize Agent Chat panel"
          data-testid="agent-chat-resize-handle"
          onPointerDown={handleStartDockedResize}
          onDoubleClick={() => setDockedWidth(null)}
          title="Drag to resize · Double-click to reset width"
          className="absolute inset-y-0 left-0 z-20 w-1.5 -translate-x-0.5 cursor-col-resize transition-colors hover:bg-[var(--gato-accent)]"
        />
      )}

      {/* Left Mini-Rail: Channels + Direct Messages */}
      <SlackChannelRail
        profile={resolvedProfile}
        peers={peers}
        groups={groups}
        activePeerCount={activePeerCount}
        loading={loading}
        selectedChannel={selectedChannel}
        unreadByChannel={unreadByChannel}
        latestSnippetByPeer={latestSnippetByPeer}
        liveSessionIds={liveSessionIds}
        compact={railCompact}
        onSelectChannel={handleSelectChannel}
        onSelectSession={handleSelectSession}
        onOpenAskAgent={onOpenAskAgent}
      />

      {/* Center Column: Channel Header + Grouped Slack Stream + Presence + Composer */}
      <div className="flex min-w-0 flex-1 flex-col bg-[var(--gato-bg)]">
        {/* Stream Header */}
        <header className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--glass-edge)] bg-[var(--gato-bg)] px-4 py-2.5">
          <div className="min-w-0 flex-1">
            {selectedChannel.kind === "all" ? (
              <div className="flex items-center gap-2">
                <Hash
                  className="h-4 w-4 shrink-0 text-[var(--gato-accent)]"
                  aria-hidden="true"
                />
                <h2
                  id="agent-chat-title"
                  className="truncate text-sm font-semibold text-[var(--gato-text)]"
                >
                  all-agents
                </h2>
                {onlineAvatars.length > 0 && (
                  <div className="hidden md:flex items-center -space-x-1 pl-1">
                    {onlineAvatars.map((p) => {
                      const icon = getToolIconPath(p.tool);
                      return (
                        <button
                          key={p.id}
                          type="button"
                          onClick={() =>
                            handleSelectChannel({ kind: "dm", peerId: p.id })
                          }
                          title={`DM @${p.title} (${p.status})`}
                          className="relative flex h-5 w-5 items-center justify-center rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] hover:z-10 hover:border-[var(--gato-accent)] cursor-pointer"
                        >
                          {icon ? (
                            <img
                              src={icon}
                              alt=""
                              className="h-3 w-3 rounded-sm object-contain"
                            />
                          ) : (
                            <span className="font-mono text-[8.5px] font-bold text-[var(--gato-dimmed)]">
                              {senderInitial(p.title, p.tool, p.id)}
                            </span>
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            ) : selectedChannel.kind === "dm" ? (
              <div className="flex flex-wrap items-center gap-1.5">
                <span
                  className={`h-2 w-2 shrink-0 rounded-full ${
                    isWorkingStatus(selectedDmPeer?.status) ? "animate-pulse" : ""
                  }`}
                  style={{
                    backgroundColor: statusDotColor(
                      selectedDmPeer?.status ?? "Idle",
                    ),
                  }}
                />
                <h2
                  id="agent-chat-title"
                  className="truncate text-sm font-semibold text-[var(--gato-text)]"
                >
                  {selectedDmPeer?.title ?? selectedChannel.peerId}
                </h2>
                {selectedDmPeer?.tool && (
                  <span className="rounded bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[10px] text-[var(--gato-dimmed)] border border-[var(--gato-border-subtle)]">
                    {selectedDmPeer.tool}
                  </span>
                )}
                {selectedDmPeer?.branch && (
                  <span className="hidden sm:inline-flex items-center gap-1 rounded bg-[var(--gato-surface)] px-1.5 py-[1px] font-mono text-[10px] text-[var(--gato-branch)] border border-[var(--gato-border-subtle)]">
                    <GitBranch className="h-2.5 w-2.5" aria-hidden="true" />
                    <span className="max-w-[110px] truncate">
                      {selectedDmPeer.branch}
                    </span>
                  </span>
                )}
                <button
                  type="button"
                  data-testid="dm-broadcast-toggle"
                  aria-pressed={includeBroadcastsInDm}
                  onClick={() => setIncludeBroadcastsInDm((v) => !v)}
                  title={
                    includeBroadcastsInDm
                      ? "Showing direct messages + #all broadcasts — click for 1-on-1 only"
                      : "Showing 1-on-1 direct messages — click to also include #all broadcasts"
                  }
                  className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono text-[10px] transition-colors cursor-pointer ${
                    includeBroadcastsInDm
                      ? "bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]"
                      : "border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <Radio className="h-2.5 w-2.5" />
                  <span>{includeBroadcastsInDm ? "+ #all" : "Direct"}</span>
                </button>
                {liveSessionIds.has(selectedChannel.peerId) && (
                  <button
                    type="button"
                    onClick={() => handleSelectSession(selectedChannel.peerId)}
                    title={`Jump to ${selectedDmPeer?.title ?? "session"}`}
                    className="inline-flex items-center gap-1 rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2 py-0.5 text-[10.5px] font-medium text-[var(--gato-text)] transition-colors hover:border-[var(--gato-accent)] hover:text-[var(--gato-accent)] cursor-pointer"
                  >
                    <ExternalLink className="h-2.5 w-2.5" />
                    <span>Jump</span>
                  </button>
                )}
              </div>
            ) : (
              <div className="flex items-center gap-1.5">
                <Hash
                  className="h-4 w-4 shrink-0 text-[var(--gato-branch)]"
                  aria-hidden="true"
                />
                <h2
                  id="agent-chat-title"
                  className="truncate text-sm font-semibold text-[var(--gato-text)]"
                >
                  {selectedChannel.groupName}
                </h2>
              </div>
            )}

            {/* Compact subtitle / pinned thread chip */}
            <div className="mt-0.5 flex flex-wrap items-center gap-2 text-[11px] text-[var(--gato-dimmed)]">
              {selectedChannel.kind === "all" ? (
                <span className="truncate">
                  Live agent activity &amp; broadcasts
                </span>
              ) : selectedChannel.kind === "dm" ? (
                <span className="truncate">
                  {selectedDmPeer?.planSummary?.current_step_title ||
                    (includeBroadcastsInDm
                      ? "Direct messages + #all broadcasts"
                      : "1-on-1 direct messages")}
                </span>
              ) : (
                <span className="truncate">Group channel</span>
              )}

              {pinnedThreadSeq !== null && (
                <button
                  type="button"
                  onClick={() => {
                    pinnedThreadSeqRef.current = null;
                    setPinnedThreadSeq(null);
                    setHoveredThreadSeq(null);
                  }}
                  className="inline-flex items-center gap-1 rounded-full bg-[rgb(var(--gato-accent-rgb)/0.18)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-accent)] hover:bg-[rgb(var(--gato-accent-rgb)/0.28)] cursor-pointer"
                >
                  <span>Thread #{pinnedThreadSeq}</span>
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </div>
          </div>

          {/* Right Header Controls */}
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              onClick={() => {
                setSearchOpen((prev) => {
                  const next = !prev;
                  if (!next) setSearchQuery("");
                  else window.setTimeout(() => searchInputRef.current?.focus(), 0);
                  return next;
                });
              }}
              aria-pressed={searchOpen}
              aria-label="Search chat messages"
              title="Search messages (⌘F)"
              className={`flex h-7 w-7 items-center justify-center rounded-lg border transition-colors cursor-pointer ${
                searchOpen
                  ? "border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)]"
                  : "border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <Search className="h-3.5 w-3.5" />
            </button>

            <button
              type="button"
              onClick={handleToggleWide}
              aria-pressed={wideDrawer}
              aria-label={
                wideDrawer ? "Compact drawer width" : "Expand drawer width"
              }
              title={
                wideDrawer
                  ? "Compact drawer width"
                  : "Expand drawer width"
              }
              className={`inline-flex h-7 items-center gap-1 rounded-lg border px-2 text-[11px] font-medium transition-colors cursor-pointer ${
                wideDrawer
                  ? "border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)]"
                  : "border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              {wideDrawer ? (
                <>
                  <Minimize2 className="h-3.5 w-3.5" />
                  <span className="hidden lg:inline">Compact</span>
                </>
              ) : (
                <>
                  <Maximize2 className="h-3.5 w-3.5" />
                  <span className="hidden lg:inline">Wide</span>
                </>
              )}
            </button>

            <button
              type="button"
              onClick={handleRefresh}
              disabled={refreshing}
              className="flex h-7 w-7 items-center justify-center rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] transition-colors hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
              title="Refresh chat"
              aria-label="Refresh chat"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${refreshing ? "animate-spin" : ""}`}
              />
            </button>

            <button
              type="button"
              onClick={onClose}
              className="flex h-7 w-7 items-center justify-center rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] text-[var(--gato-dimmed)] transition-colors hover:text-[var(--gato-text)] cursor-pointer"
              title="Close Agent Chat (Esc)"
              aria-label="Close Agent Chat"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        </header>

        {/* Inline In-Chat Search Bar */}
        {searchOpen && (
          <div
            data-testid="agent-chat-search-bar"
            className="flex shrink-0 items-center gap-2 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-4 py-1.5"
          >
            <Search className="h-3.5 w-3.5 shrink-0 text-[var(--gato-dimmed)]" />
            <input
              ref={searchInputRef}
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={
                selectedChannel.kind === "dm"
                  ? `Search messages with @${selectedDmPeer?.title ?? selectedChannel.peerId}…`
                  : selectedChannel.kind === "group"
                    ? `Search messages in #${selectedChannel.groupName}…`
                    : "Search messages in #all-agents…"
              }
              aria-label="Filter chat messages"
              className="min-w-0 flex-1 bg-transparent text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
            />
            {searchQuery.trim() && (
              <span
                data-testid="agent-chat-search-count"
                className="shrink-0 font-mono text-[10.5px] text-[var(--gato-dimmed)] tabular-nums"
              >
                {visibleMessages.length}{" "}
                {visibleMessages.length === 1 ? "match" : "matches"}
              </span>
            )}
            <button
              type="button"
              onClick={() => {
                setSearchQuery("");
                setSearchOpen(false);
              }}
              aria-label="Close search"
              className="rounded p-0.5 text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}

        {/* Error banner */}
        {loadError && (
          <div
            role="alert"
            className="shrink-0 border-b border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-4 py-2 text-xs text-[var(--gato-error)]"
          >
            {loadError}
          </div>
        )}

        {/* Scrollable Message Stream (+ Optional Side Thread Pane) */}
        <div className="flex min-h-0 flex-1 overflow-hidden">
          <main
            ref={feedRef}
            onScroll={handleFeedScroll}
            onWheel={() => {
              lastUserScrollInputAtRef.current = Date.now();
            }}
            onTouchStart={() => {
              lastUserScrollInputAtRef.current = Date.now();
            }}
            onPointerDown={() => {
              lastUserScrollInputAtRef.current = Date.now();
            }}
            onClick={(event) => {
              if (
                (event.target === event.currentTarget ||
                  event.target === feedContentRef.current) &&
                pinnedThreadSeqRef.current !== null
              ) {
                pinnedThreadSeqRef.current = null;
                setPinnedThreadSeq(null);
                setHoveredThreadSeq(null);
              }
            }}
            className="gato-chat-scroll min-h-0 flex-1 overflow-y-auto px-2 py-2.5"
            aria-label="Agent chat messages"
          >
            <div ref={feedContentRef} className="pb-2">
              {loading && visibleMessages.length === 0 ? (
                <div className="py-12 text-center text-sm text-[var(--gato-dimmed)]">
                  Loading chat history…
                </div>
              ) : visibleMessages.length === 0 ? (
                <div className="space-y-1.5 py-12 text-center">
                  <MessageSquare className="mx-auto mb-2 h-7 w-7 text-[var(--gato-hint)] opacity-60" />
                  <p className="text-sm text-[var(--gato-dimmed)]">
                    {searchQuery.trim()
                      ? `No messages matching "${searchQuery.trim()}".`
                      : selectedChannel.kind === "dm"
                        ? `Start a direct conversation with @${selectedDmPeer?.title ?? selectedChannel.peerId}.`
                        : selectedChannel.kind === "group"
                          ? `No messages in #${selectedChannel.groupName} yet.`
                          : "No agent chat messages yet."}
                  </p>
                  {!searchQuery.trim() && (
                    <p className="font-mono text-[11px] text-[var(--gato-hint)]">
                      Type below, use{" "}
                      <span className="text-[var(--gato-accent)]">@agent</span>{" "}
                      to route directly, or run{" "}
                      <span className="text-[var(--gato-accent)]">
                        gato chat send &lt;peer&gt; &quot;...&quot;
                      </span>
                    </p>
                  )}
                </div>
              ) : (
                timelineEntries.map((entry) => {
                  if (entry.kind === "date-divider") {
                    return (
                      <div
                        key={entry.key}
                        data-testid="chat-date-divider"
                        className="my-2.5 flex items-center gap-3 px-2"
                      >
                        <span className="h-px flex-1 bg-[var(--gato-border-subtle)]" />
                        <span className="rounded-full border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2.5 py-0.5 font-mono text-[10px] font-medium text-[var(--gato-dimmed)]">
                          {entry.label}
                        </span>
                        <span className="h-px flex-1 bg-[var(--gato-border-subtle)]" />
                      </div>
                    );
                  }

                  const { msg, isGroupStart } = entry;
                  const inActiveThread =
                    activeThreadSet !== null && activeThreadSet.has(msg.seq);
                  const threadState: ThreadCardState =
                    activeThreadSet === null
                      ? "idle"
                      : inActiveThread
                        ? "active"
                        : "dimmed";
                  const senderPeer = peerById.get(msg.from_id);
                  const parentMessage =
                    msg.reply_to != null
                      ? messageBySeq.get(msg.reply_to)
                      : undefined;

                  const memberSeqs =
                    msg.seq > 0 && msg.reply_to == null
                      ? threadIndex.membersByRoot.get(msg.seq)
                      : undefined;
                  const threadReplyCount = memberSeqs
                    ? Math.max(0, memberSeqs.size - 1)
                    : 0;
                  const threadParticipants: string[] = [];
                  if (memberSeqs && threadReplyCount > 0) {
                    const seenNames = new Set<string>();
                    for (const s of memberSeqs) {
                      if (s === msg.seq) continue;
                      const replyMsg = messageBySeq.get(s);
                      if (!replyMsg) continue;
                      const name = formatSenderName(replyMsg);
                      if (!seenNames.has(name)) {
                        seenNames.add(name);
                        threadParticipants.push(name);
                      }
                    }
                  }

                  const showRecipientPill =
                    selectedChannel.kind !== "dm" ||
                    (msg.to_id !== selectedChannel.peerId &&
                      msg.from_id !== selectedChannel.peerId);

                  return (
                    <SlackMessageRow
                      key={entry.key}
                      msg={msg}
                      isGroupStart={isGroupStart}
                      showRecipientPill={showRecipientPill}
                      senderPeerTool={senderPeer?.tool}
                      sessionRoot={resolveMessageRoot(msg)}
                      artifactDir={resolveMessageArtifactDir(msg)}
                      parentMessage={parentMessage}
                      threadReplyCount={threadReplyCount}
                      threadParticipants={threadParticipants}
                      threadState={threadState}
                      isFocusCard={activeThreadSeq === msg.seq}
                      isPinned={pinnedThreadSeq === msg.seq}
                      canSelectSender={liveSessionIds.has(msg.from_id)}
                      onRegisterRef={handleRegisterMessageRef}
                      onHoverEnter={handleCardMouseEnter}
                      onHoverLeave={handleCardMouseLeave}
                      onCardClick={handleCardClick}
                      onJumpToMessage={handleJumpToMessage}
                      onOpenThread={handleOpenThread}
                      onMentionClick={handleMentionClick}
                      onOpenFile={handleOpenFileFromMessage}
                      onNotify={onNotify}
                      onStartReply={handleStartReply}
                      onSelectSession={handleSelectSession}
                      onRetryOptimistic={handleRetryOptimistic}
                      onDismissOptimistic={handleDismissOptimistic}
                    />
                  );
                })
              )}
            </div>
          </main>

          {/* Optional Slide-in Thread Detail Pane */}
          {openThreadData && (
            <SlackThreadPane
              rootMessage={openThreadData.rootMessage}
              replies={openThreadData.replies}
              resolveMessageRoot={resolveMessageRoot}
              resolveMessageArtifactDir={resolveMessageArtifactDir}
              onJumpToMessage={handleJumpToMessage}
              onMentionClick={handleMentionClick}
              onOpenFile={handleOpenFileFromMessage}
              onNotify={onNotify}
              onReplyInThread={handleStartReply}
              onClose={() => setOpenThreadRootSeq(null)}
            />
          )}
        </div>

        {/* Live Agent Presence / Activity Footer */}
        {presenceBanner && (
          <div
            data-testid="agent-chat-presence-footer"
            className="flex shrink-0 items-center justify-between gap-2 border-t border-[var(--gato-border-subtle)] bg-[var(--gato-sidebar-bg)] px-4 py-1 text-[11px]"
          >
            <div className="flex min-w-0 items-center gap-2">
              {presenceBanner.tone === "working" ? (
                <span
                  aria-hidden="true"
                  className="inline-flex items-center gap-0.5"
                >
                  <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-running)] animate-pulse" />
                  <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-running)] animate-pulse [animation-delay:150ms]" />
                  <span className="h-1.5 w-1.5 rounded-full bg-[var(--gato-running)] animate-pulse [animation-delay:300ms]" />
                </span>
              ) : (
                <span
                  aria-hidden="true"
                  className="h-2 w-2 rounded-full bg-[var(--gato-waiting)]"
                />
              )}
              <span className="truncate font-medium text-[var(--gato-text)]">
                {presenceBanner.text}
              </span>
              {presenceBanner.detail && (
                <span className="hidden sm:inline truncate font-mono text-[10.5px] text-[var(--gato-dimmed)]">
                  ({presenceBanner.detail})
                </span>
              )}
            </div>
            {presenceBanner.focusPeerId && (
              <button
                type="button"
                onClick={() => handleSelectSession(presenceBanner.focusPeerId!)}
                className="shrink-0 font-mono text-[10.5px] text-[var(--gato-accent)] hover:underline cursor-pointer"
              >
                Focus session
              </button>
            )}
          </div>
        )}

        {/* Native Slack Composer */}
        <SlackComposer
          draft={draft}
          onDraftChange={handleDraftChange}
          selectedChannel={selectedChannel}
          route={composerRoute}
          peers={peers}
          groups={groups}
          activePeerCount={activePeerCount}
          activeSession={activeSession}
          composerKind={composerKind}
          onComposerKindChange={handleComposerKindChange}
          forceBroadcast={forceBroadcast}
          onForceBroadcastChange={setForceBroadcast}
          replyContext={replyContext}
          onClearReply={() => {
            setReplyContext(null);
            setReplyTargetId(null);
          }}
          feedback={feedback}
          attachOpen={attachOpen}
          onAttachOpenChange={setAttachOpen}
          onSend={handleSend}
          textareaRef={textareaRef}
        />
      </div>
    </div>
  );

  if (docked) {
    return panelBody;
  }

  return (
    <div
      className="fixed inset-0 z-[90] flex justify-end bg-[var(--glass-backdrop)]"
      onMouseDown={onClose}
      data-testid="agent-chat-backdrop"
    >
      {panelBody}
    </div>
  );
}

export default AgentChatDrawer;
