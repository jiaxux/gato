import { useCallback, useEffect, useMemo, useRef, useState, type ReactElement } from "react";
import {
  CheckCheck,
  ChevronDown,
  ChevronRight,
  GitBranch,
  Hash,
  MessageSquare,
  MessageSquarePlus,
  RefreshCw,
  Search,
  Users,
  X,
} from "lucide-react";
import type { UseAgentChatUnreadResult } from "../../hooks/useAgentChatUnread";
import {
  fetchChatMessages,
  fetchChatPeers,
  sendChatMessage,
  type ChatKind,
  type ChatMessage,
  type ChatPeerSummary,
  type SendChatMessageRequest,
} from "../../lib/api";
import { getAgentIconUrl } from "../../lib/agentIcons";
import { statusDotClass } from "../../lib/statusDotClass";
import type { SessionResponse } from "../../lib/types";
import {
  AGENT_CHAT_READ_EVENT,
  BROADCAST_TARGET,
  buildMessagePairIndex,
  buildPairParticipant,
  buildThreadIndex,
  channelKeyFor,
  collectPeerMetadataFromMessages,
  computeChannelUnreads,
  deriveDirectConversations,
  deriveGroupChannels,
  dispatchAgentChatMessages,
  filterMessagesForChannel,
  formatRelativeTimestamp,
  formatSenderName,
  handleTouchDismissEnd,
  handleTouchDismissMove,
  handleTouchDismissStart,
  isLiveSessionStatus,
  isWorkingStatus,
  loadReadSeqByChannel,
  mergeLivePeers,
  mergeMessages,
  normalizeChannelKey,
  pairKeyFor,
  resolveComposerRoute,
  saveReadSeqByChannel,
  senderAvatarToneClass,
  senderInitial,
  sortEnrichedPeers,
  type TouchScrollDismissState,
} from "./helpers";
import { MobileChatComposer } from "./MobileChatComposer";
import { MobileChatTimeline } from "./MobileChatTimeline";
import { MobileThreadSheet } from "./MobileThreadSheet";
import type {
  ChannelSelection,
  ComposerFeedback,
  DirectConversationItem,
  DisplayChatMessage,
  EnrichedPeer,
  OptimisticChatMessage,
  PairParticipant,
  ReplyContext,
} from "./types";

const POLL_INTERVAL_MS = 3000;
const MESSAGE_LIMIT = 120;
const QUICK_START_AGENT_LIMIT = 6;

type HubTab = "chats" | "agents" | "channels";

export interface MobileAgentHubProps {
  sessions: SessionResponse[];
  selectedSessionId?: string | null;
  focusSessionId?: string | null;
  onClearFocusSession?: () => void;
  onJumpToSession?: (sessionId: string) => void;
  onChannelOpenChange?: (inChannel: boolean) => void;
  unreadState?: UseAgentChatUnreadResult;
  readOnly?: boolean;
  onClose?: () => void;
}

function DualAgentAvatar({ peerA, peerB }: { peerA: PairParticipant; peerB: PairParticipant }): ReactElement {
  const iconA = getAgentIconUrl(peerA.tool);
  const iconB = getAgentIconUrl(peerB.tool);
  const workingA = isWorkingStatus(peerA.status);
  const workingB = isWorkingStatus(peerB.status);

  return (
    <span className="relative h-11 w-12 shrink-0" aria-hidden="true">
      <span className="absolute top-0 left-0 flex h-8 w-8 items-center justify-center rounded-xl border border-surface-700/80 bg-surface-850">
        {iconA ? (
          <img src={iconA} alt="" className="h-4.5 w-4.5 rounded-sm object-contain" />
        ) : (
          <span
            className={`flex h-full w-full items-center justify-center rounded-xl border font-mono text-xs font-bold ${senderAvatarToneClass(peerA.id)}`}
          >
            {senderInitial(peerA.title, peerA.tool, peerA.id)}
          </span>
        )}
        <span
          className={`absolute -right-0.5 -bottom-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-surface-900 ${statusDotClass(peerA.status)} ${
            workingA ? "animate-pulse" : ""
          }`}
        />
      </span>
      <span className="absolute right-0 bottom-0 flex h-8 w-8 items-center justify-center rounded-xl border border-surface-700/80 bg-surface-850 ring-2 ring-surface-900">
        {iconB ? (
          <img src={iconB} alt="" className="h-4.5 w-4.5 rounded-sm object-contain" />
        ) : (
          <span
            className={`flex h-full w-full items-center justify-center rounded-xl border font-mono text-xs font-bold ${senderAvatarToneClass(peerB.id)}`}
          >
            {senderInitial(peerB.title, peerB.tool, peerB.id)}
          </span>
        )}
        <span
          className={`absolute -right-0.5 -bottom-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-surface-900 ${statusDotClass(peerB.status)} ${
            workingB ? "animate-pulse" : ""
          }`}
        />
      </span>
    </span>
  );
}

function MessageKindCue({ kind }: { kind: ChatKind }): ReactElement | null {
  if (kind === "ask") {
    return (
      <span className="shrink-0 rounded bg-status-waiting/15 px-1 py-[1px] font-mono text-[10px] font-medium text-status-waiting ring-1 ring-status-waiting/30">
        ask
      </span>
    );
  }
  if (kind === "reply") {
    return (
      <span className="shrink-0 rounded bg-status-running/15 px-1 py-[1px] font-mono text-[10px] font-medium text-status-running ring-1 ring-status-running/30">
        reply
      </span>
    );
  }
  return null;
}

export function MobileAgentHub({
  sessions,
  selectedSessionId = null,
  focusSessionId = null,
  onClearFocusSession,
  onJumpToSession,
  onChannelOpenChange,
  unreadState,
  readOnly = false,
  onClose,
}: MobileAgentHubProps): ReactElement {
  const [backendPeers, setBackendPeers] = useState<ChatPeerSummary[]>([]);
  const [messages, setMessages] = useState<ChatMessage[]>(() => unreadState?.latestMessages ?? []);
  const [optimisticMessages, setOptimisticMessages] = useState<OptimisticChatMessage[]>([]);
  const [readSeqByChannel, setReadSeqByChannel] = useState<Record<string, number>>(() => loadReadSeqByChannel());
  const [loading, setLoading] = useState(() => (unreadState?.latestMessages.length ?? 0) === 0);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [activeTab, setActiveTab] = useState<HubTab>("chats");
  const [manualChannel, setManualChannel] = useState<ChannelSelection | null>(null);
  const [dismissedFocusSessionId, setDismissedFocusSessionId] = useState<string | null>(null);
  const [prevFocusSessionId, setPrevFocusSessionId] = useState<string | null>(focusSessionId);
  const [openThreadRootSeq, setOpenThreadRootSeq] = useState<number | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [showInactivePeers, setShowInactivePeers] = useState(false);
  const [refreshNonce, setRefreshNonce] = useState(0);

  if (focusSessionId !== prevFocusSessionId) {
    setPrevFocusSessionId(focusSessionId);
    if (dismissedFocusSessionId !== null) {
      setDismissedFocusSessionId(null);
    }
    if (focusSessionId !== null && manualChannel !== null) {
      setManualChannel(null);
    }
  }

  // New Chat bottom-sheet picker state
  const [newChatSheetOpen, setNewChatSheetOpen] = useState(false);
  const [newChatMode, setNewChatMode] = useState<"dm" | "pair">("dm");
  const [newChatSearch, setNewChatSearch] = useState("");
  const [newChatPairFirstId, setNewChatPairFirstId] = useState<string | null>(null);

  // Composer state
  const [draft, setDraft] = useState("");
  const [composerKind, setComposerKind] = useState<"ask" | "message">("ask");
  const [forceBroadcast, setForceBroadcast] = useState(false);
  const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
  const [replyTargetId, setReplyTargetId] = useState<string | null>(null);
  const [pairTargetId, setPairTargetId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<ComposerFeedback | null>(null);

  const composerTextareaRef = useRef<HTMLTextAreaElement>(null);
  const latestSeqRef = useRef<number>(
    unreadState?.latestMessages.reduce((max, m) => (m.seq > max ? m.seq : max), 0) ?? 0,
  );
  const optimisticCounterRef = useRef(1);
  const peersFpRef = useRef("[]");
  const mountedRef = useRef(true);
  const activeChannelRef = useRef<ChannelSelection | null>(null);
  const readSeqRef = useRef<Record<string, number>>(readSeqByChannel);
  const unreadStateRef = useRef(unreadState);
  const onChannelOpenChangeRef = useRef(onChannelOpenChange);
  const directoryTouchDismissRef = useRef<TouchScrollDismissState>({ startY: null, dismissed: false });

  useEffect(() => {
    readSeqRef.current = readSeqByChannel;
  }, [readSeqByChannel]);

  useEffect(() => {
    unreadStateRef.current = unreadState;
  }, [unreadState]);

  useEffect(() => {
    onChannelOpenChangeRef.current = onChannelOpenChange;
  }, [onChannelOpenChange]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      onChannelOpenChangeRef.current?.(false);
    };
  }, []);

  // Listen for read-watermark sync events from sibling components/tabs.
  useEffect(() => {
    if (typeof window === "undefined") return;
    const handleReadSync = (event: Event) => {
      const detail = (event as CustomEvent<Record<string, number>>).detail;
      if (!detail || typeof detail !== "object") return;
      setReadSeqByChannel((prev) => {
        let changed = false;
        const next = { ...prev };
        for (const [rawKey, seq] of Object.entries(detail)) {
          const k = normalizeChannelKey(rawKey);
          if (seq > (next[k] ?? 0)) {
            next[k] = seq;
            changed = true;
          }
        }
        return changed ? next : prev;
      });
    };
    window.addEventListener(AGENT_CHAT_READ_EVENT, handleReadSync);
    return () => window.removeEventListener(AGENT_CHAT_READ_EVENT, handleReadSync);
  }, []);

  // Dismiss New Chat sheet on Escape key.
  useEffect(() => {
    if (!newChatSheetOpen) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setNewChatSheetOpen(false);
      }
    };
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [newChatSheetOpen]);

  const applyBackendPeers = useCallback((nextPeers: ChatPeerSummary[]) => {
    const fp = JSON.stringify(nextPeers);
    if (fp === peersFpRef.current) return;
    peersFpRef.current = fp;
    setBackendPeers(nextPeers);
  }, []);

  const markChannelReadSeq = useCallback((channelKey: string, seq: number) => {
    if (seq <= 0) return;
    const normalizedKey = normalizeChannelKey(channelKey);
    const current = readSeqRef.current;
    if ((current[normalizedKey] ?? 0) >= seq) {
      unreadStateRef.current?.markChannelRead(normalizedKey);
      return;
    }
    const next = { ...current, [normalizedKey]: seq };
    readSeqRef.current = next;
    setReadSeqByChannel(next);
    saveReadSeqByChannel(next);
    unreadStateRef.current?.markChannelRead(normalizedKey);
  }, []);

  // Fetch initial peers + messages and poll incrementally every 3s while visible.
  useEffect(() => {
    const controller = new AbortController();
    let cancelled = false;
    let pollInFlight = false;
    let tickCount = 0;
    let intervalId: number | null = null;

    const isHidden = () => typeof document !== "undefined" && document.hidden;

    const syncActiveChannelRead = (allMsgs: ChatMessage[], latestSeq: number) => {
      const ch = activeChannelRef.current;
      if (!ch) return;
      const key = channelKeyFor(ch);
      let maxSeq = key === "all" ? latestSeq : 0;
      const pairIndex = ch.kind === "pair" ? buildMessagePairIndex(allMsgs) : null;
      for (const m of allMsgs) {
        if (m.seq <= 0) continue;
        if (ch.kind === "all") {
          if (m.seq > maxSeq) maxSeq = m.seq;
        } else if (ch.kind === "pair") {
          const attributed = pairIndex?.get(`seq:${m.seq}`);
          const matchesAttributed = attributed ? pairKeyFor(attributed[0], attributed[1]) === key : false;
          const matchesDirect =
            (m.from_id === ch.peerA && m.to_id === ch.peerB) || (m.from_id === ch.peerB && m.to_id === ch.peerA);
          if ((matchesAttributed || matchesDirect) && m.seq > maxSeq) {
            maxSeq = m.seq;
          }
        } else if (ch.kind === "dm") {
          if ((m.from_id === ch.peerId || m.to_id === ch.peerId) && m.seq > maxSeq) maxSeq = m.seq;
        } else if (m.to_group === ch.groupName && m.seq > maxSeq) {
          maxSeq = m.seq;
        }
      }
      if (maxSeq > 0) markChannelReadSeq(key, maxSeq);
    };

    const runPoll = () => {
      if (cancelled || pollInFlight || isHidden()) return;
      pollInFlight = true;
      tickCount += 1;
      const includePeers = tickCount % 2 === 0;

      const msgPromise = fetchChatMessages({
        sinceSeq: latestSeqRef.current > 0 ? latestSeqRef.current : undefined,
        limit: MESSAGE_LIMIT,
        signal: controller.signal,
      });
      const peersPromise = includePeers
        ? fetchChatPeers({ signal: controller.signal }).catch(() => null)
        : Promise.resolve(null);

      void Promise.all([msgPromise, peersPromise])
        .then(([msgsRes, peersRes]) => {
          if (cancelled) return;
          if (msgsRes.latest_seq > latestSeqRef.current) {
            latestSeqRef.current = msgsRes.latest_seq;
          }
          if (msgsRes.messages.length > 0) {
            setMessages((prev) => mergeMessages(prev, msgsRes.messages));
            dispatchAgentChatMessages(msgsRes.messages, latestSeqRef.current);
            syncActiveChannelRead(msgsRes.messages, latestSeqRef.current);
          }
          if (peersRes) {
            applyBackendPeers(peersRes.peers);
          }
          setLoadError((cur) => (cur === null ? cur : null));
        })
        .catch((reason: unknown) => {
          if (cancelled || (reason as { name?: string }).name === "AbortError") return;
          setLoadError(reason instanceof Error ? reason.message : "Failed to refresh agent chat");
        })
        .finally(() => {
          pollInFlight = false;
        });
    };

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
        runPoll();
      }, POLL_INTERVAL_MS);
    };

    const loadInitial = async () => {
      pollInFlight = true;
      try {
        const [peersRes, msgsRes] = await Promise.all([
          fetchChatPeers({ signal: controller.signal }),
          fetchChatMessages({ limit: MESSAGE_LIMIT, signal: controller.signal }),
        ]);
        if (cancelled) return;
        applyBackendPeers(peersRes.peers);
        if (msgsRes.latest_seq > latestSeqRef.current) {
          latestSeqRef.current = msgsRes.latest_seq;
        }
        setMessages((prev) => mergeMessages(prev, msgsRes.messages));
        dispatchAgentChatMessages(msgsRes.messages, latestSeqRef.current);
        syncActiveChannelRead(msgsRes.messages, latestSeqRef.current);
        setLoadError(null);
      } catch (reason: unknown) {
        if (cancelled || (reason as { name?: string }).name === "AbortError") return;
        setLoadError(reason instanceof Error ? reason.message : "Failed to load agent chat");
      } finally {
        pollInFlight = false;
        if (!cancelled) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    };

    void loadInitial();
    startPolling();

    const handleVisibilityChange = () => {
      if (cancelled) return;
      if (isHidden()) {
        stopPolling();
      } else {
        startPolling();
        runPoll();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      cancelled = true;
      stopPolling();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
      controller.abort();
    };
  }, [refreshNonce, applyBackendPeers, markChannelReadSeq]);

  // Derived peer, group, pair, and unread structures
  const liveSessionIds = useMemo(() => new Set(sessions.map((s) => s.id)), [sessions]);

  const basePeers = useMemo(
    () => mergeLivePeers(sessions, backendPeers, selectedSessionId),
    [sessions, backendPeers, selectedSessionId],
  );

  const groups = useMemo(() => deriveGroupChannels(basePeers, messages), [basePeers, messages]);

  const unreadComputed = useMemo(
    () => computeChannelUnreads(messages, basePeers, groups, readSeqByChannel),
    [messages, basePeers, groups, readSeqByChannel],
  );

  const peers = useMemo(
    () => sortEnrichedPeers(basePeers, unreadComputed.unreadByChannel, unreadComputed.latestSeqByPeer),
    [basePeers, unreadComputed.unreadByChannel, unreadComputed.latestSeqByPeer],
  );

  const peersById = useMemo(() => {
    const map = new Map<string, EnrichedPeer>();
    for (const p of peers) map.set(p.id, p);
    return map;
  }, [peers]);

  const msgMetaById = useMemo(() => collectPeerMetadataFromMessages(messages), [messages]);

  const { pairs: pairConversations, conversations: directConversations } = useMemo(
    () =>
      deriveDirectConversations(
        messages,
        peers,
        unreadComputed.unreadByChannel,
        liveSessionIds,
        unreadComputed.directUnreadByPeer,
      ),
    [messages, peers, unreadComputed.unreadByChannel, liveSessionIds, unreadComputed.directUnreadByPeer],
  );

  const activePeerCount = useMemo(
    () => peers.filter((p) => p.state === "live" || isLiveSessionStatus(p.status)).length,
    [peers],
  );

  const anyPeerWorking = useMemo(() => peers.some((p) => isWorkingStatus(p.status) || p.chatActive), [peers]);

  const allMessagesBySeq = useMemo(() => {
    const map = new Map<number, ChatMessage>();
    for (const m of messages) map.set(m.seq, m);
    return map;
  }, [messages]);

  const threadIndex = useMemo(() => buildThreadIndex(messages), [messages]);

  // Auto-derive focused channel when parent passes `focusSessionId` (e.g. user tapped
  // "Agent Chat" from inside a session, or tapped a `✦ N` pill on Home / Swipe Drawer).
  const autoFocusedChannel = useMemo<ChannelSelection | null>(() => {
    if (!focusSessionId || dismissedFocusSessionId === focusSessionId) return null;
    const matchingPair = pairConversations.find((p) => p.peerA.id === focusSessionId || p.peerB.id === focusSessionId);
    if (matchingPair) {
      return { kind: "pair", peerA: matchingPair.peerA.id, peerB: matchingPair.peerB.id };
    }
    if (!loading) {
      return { kind: "dm", peerId: focusSessionId };
    }
    return null;
  }, [dismissedFocusSessionId, focusSessionId, loading, pairConversations]);

  const activeChannel = manualChannel ?? autoFocusedChannel;
  const activeChannelKey = activeChannel ? channelKeyFor(activeChannel) : null;
  const activeChannelMaxSeq = activeChannelKey ? (unreadComputed.maxSeqByChannel[activeChannelKey] ?? 0) : 0;

  const syncChannelReadExternal = useCallback((channelKey: string | null, channelMaxSeq: number) => {
    if (!channelKey) return;
    const targetSeq = Math.max(channelMaxSeq, channelKey === "all" ? latestSeqRef.current : 0);
    if (targetSeq <= 0) return;
    const current = readSeqRef.current;
    if ((current[channelKey] ?? 0) >= targetSeq) {
      unreadStateRef.current?.markChannelRead(channelKey);
      return;
    }
    const next = { ...current, [channelKey]: targetSeq };
    readSeqRef.current = next;
    saveReadSeqByChannel(next);
    unreadStateRef.current?.markChannelRead(channelKey);
  }, []);

  useEffect(() => {
    activeChannelRef.current = activeChannel;
    onChannelOpenChangeRef.current?.(activeChannel !== null);
    syncChannelReadExternal(activeChannelKey, activeChannelMaxSeq);
  }, [activeChannel, activeChannelKey, activeChannelMaxSeq, syncChannelReadExternal]);

  const effectivePairTargetId = useMemo<string | null>(() => {
    if (activeChannel?.kind !== "pair") return null;
    if (pairTargetId === activeChannel.peerA || pairTargetId === activeChannel.peerB) {
      return pairTargetId;
    }
    const key = pairKeyFor(activeChannel.peerA, activeChannel.peerB);
    const latest = unreadComputed.latestMessageByChannel.get(key);
    if (latest && (latest.from_id === activeChannel.peerA || latest.from_id === activeChannel.peerB)) {
      return latest.from_id;
    }
    return activeChannel.peerA;
  }, [activeChannel, pairTargetId, unreadComputed.latestMessageByChannel]);

  // Actions
  const openChannel = useCallback(
    (channel: ChannelSelection) => {
      setManualChannel(channel);
      setOpenThreadRootSeq(null);
      setReplyContext(null);
      setReplyTargetId(null);
      setPairTargetId(null);
      setForceBroadcast(false);
      setFeedback(null);
      setNewChatSheetOpen(false);
      setNewChatPairFirstId(null);

      const key = channelKeyFor(channel);
      const channelMax = unreadComputed.maxSeqByChannel[key] ?? 0;
      const targetSeq = Math.max(channelMax, key === "all" ? latestSeqRef.current : 0);
      if (targetSeq > 0) {
        markChannelReadSeq(key, targetSeq);
      }
    },
    [markChannelReadSeq, unreadComputed.maxSeqByChannel],
  );

  // Directory search & inactive collapsing
  const normalizedSearch = searchQuery.trim().toLowerCase();

  const filteredConversations = useMemo<DirectConversationItem[]>(() => {
    if (!normalizedSearch) return directConversations;
    return directConversations.filter((item) => {
      const body = item.latestMessage.body;
      const sender = formatSenderName(item.latestMessage);
      if (item.kind === "pair") {
        const hay =
          `${item.pair.peerA.title} ${item.pair.peerB.title} ${item.pair.peerA.tool} ${item.pair.peerB.tool} ${sender} ${body}`.toLowerCase();
        return hay.includes(normalizedSearch);
      }
      const hay = `${item.peer.title} ${item.peer.tool} you direct ${sender} ${body}`.toLowerCase();
      return hay.includes(normalizedSearch);
    });
  }, [directConversations, normalizedSearch]);

  const filteredGroups = useMemo(() => {
    if (!normalizedSearch) return groups;
    return groups.filter((g) => g.name.toLowerCase().includes(normalizedSearch));
  }, [groups, normalizedSearch]);

  const { visiblePeers, collapsedInactivePeers } = useMemo(() => {
    if (normalizedSearch) {
      const matched = peers.filter((p) => {
        const snippet = unreadComputed.latestSnippetByPeer.get(p.id) ?? "";
        const hay = `${p.title} ${p.tool} ${p.branch ?? ""} ${p.group} ${p.status} ${snippet}`.toLowerCase();
        return hay.includes(normalizedSearch);
      });
      return { visiblePeers: matched, collapsedInactivePeers: [] as EnrichedPeer[] };
    }

    const activeOrChatted: EnrichedPeer[] = [];
    const inactiveNoHistory: EnrichedPeer[] = [];

    for (const p of peers) {
      const hasUnread = (unreadComputed.unreadByChannel[`dm:${p.id}`] ?? 0) > 0;
      const hasHistory = (unreadComputed.latestSeqByPeer.get(p.id) ?? 0) > 0;
      const isLive = p.state === "live" || isLiveSessionStatus(p.status);
      if (isLive || hasUnread || hasHistory) {
        activeOrChatted.push(p);
      } else {
        inactiveNoHistory.push(p);
      }
    }

    if (activeOrChatted.length === 0) {
      return { visiblePeers: inactiveNoHistory, collapsedInactivePeers: [] as EnrichedPeer[] };
    }
    return { visiblePeers: activeOrChatted, collapsedInactivePeers: inactiveNoHistory };
  }, [
    normalizedSearch,
    peers,
    unreadComputed.latestSeqByPeer,
    unreadComputed.latestSnippetByPeer,
    unreadComputed.unreadByChannel,
  ]);

  // Live agents shown in the compact "Start a chat" section below conversations on `Chats` tab
  const quickStartAgents = useMemo(() => {
    const live = peers.filter((p) => p.state === "live" || isLiveSessionStatus(p.status));
    const pool = live.length > 0 ? live : peers;
    if (!normalizedSearch) {
      return pool.slice(0, QUICK_START_AGENT_LIMIT);
    }
    return pool
      .filter((p) => `${p.title} ${p.tool} ${p.branch ?? ""} ${p.status}`.toLowerCase().includes(normalizedSearch))
      .slice(0, QUICK_START_AGENT_LIMIT);
  }, [normalizedSearch, peers]);

  const totalLiveStartPool = useMemo(() => {
    const live = peers.filter((p) => p.state === "live" || isLiveSessionStatus(p.status));
    return live.length > 0 ? live.length : peers.length;
  }, [peers]);

  const newChatFilteredPeers = useMemo(() => {
    const q = newChatSearch.trim().toLowerCase();
    const list = q
      ? peers.filter((p) => `${p.title} ${p.tool} ${p.branch ?? ""} ${p.status}`.toLowerCase().includes(q))
      : peers;
    return list;
  }, [newChatSearch, peers]);

  const showAllAgentsRow =
    !normalizedSearch || "all-agents".includes(normalizedSearch) || "broadcast".includes(normalizedSearch);

  // Drill-in channel messages (server + optimistic)
  const channelMessages = useMemo<DisplayChatMessage[]>(() => {
    if (!activeChannel) return [];
    const combined: DisplayChatMessage[] = [...messages, ...optimisticMessages];
    return filterMessagesForChannel(combined, activeChannel, peers, false);
  }, [activeChannel, messages, optimisticMessages, peers]);

  const selectedDmPeer = useMemo<EnrichedPeer | null>(() => {
    if (activeChannel?.kind !== "dm") return null;
    const match = peersById.get(activeChannel.peerId);
    if (match) return match;
    const fallback = msgMetaById.get(activeChannel.peerId);
    return {
      id: activeChannel.peerId,
      title: fallback?.title || activeChannel.peerId,
      tool: fallback?.tool || "",
      status: "inactive",
      state: "inactive",
      group: "",
      path: "",
      is_self: false,
      is_structured: false,
      unread: 0,
      branch: null,
      planSummary: null,
      chatActive: false,
      isLiveSession: false,
    };
  }, [activeChannel, msgMetaById, peersById]);

  const selectedPairPeers = useMemo<{ peerA: PairParticipant; peerB: PairParticipant } | null>(() => {
    if (activeChannel?.kind !== "pair") return null;
    const partA = buildPairParticipant(activeChannel.peerA, peersById, msgMetaById, liveSessionIds);
    const partB = buildPairParticipant(activeChannel.peerB, peersById, msgMetaById, liveSessionIds);
    const [peerA, peerB] = partA.title.localeCompare(partB.title) <= 0 ? [partA, partB] : [partB, partA];
    return { peerA, peerB };
  }, [activeChannel, liveSessionIds, msgMetaById, peersById]);

  const pairTargets = useMemo(() => {
    if (!selectedPairPeers) return undefined;
    return [
      {
        id: selectedPairPeers.peerA.id,
        title: selectedPairPeers.peerA.title,
        tool: selectedPairPeers.peerA.tool,
        status: selectedPairPeers.peerA.status,
      },
      {
        id: selectedPairPeers.peerB.id,
        title: selectedPairPeers.peerB.title,
        tool: selectedPairPeers.peerB.tool,
        status: selectedPairPeers.peerB.status,
      },
    ];
  }, [selectedPairPeers]);

  const selectedGroup = useMemo(
    () => (activeChannel?.kind === "group" ? (groups.find((g) => g.name === activeChannel.groupName) ?? null) : null),
    [activeChannel, groups],
  );

  const composerRoute = useMemo(
    () =>
      resolveComposerRoute({
        selectedChannel: activeChannel ?? { kind: "all" },
        draft,
        peers,
        replyContext,
        replyTargetId,
        pairTargetId: effectivePairTargetId,
        pairParticipants: pairTargets,
        composerKind,
        forceBroadcast,
      }),
    [
      activeChannel,
      composerKind,
      draft,
      effectivePairTargetId,
      forceBroadcast,
      pairTargets,
      peers,
      replyContext,
      replyTargetId,
    ],
  );

  // Thread sheet state
  const activeThreadRoot = useMemo(
    () => (openThreadRootSeq !== null ? (allMessagesBySeq.get(openThreadRootSeq) ?? null) : null),
    [allMessagesBySeq, openThreadRootSeq],
  );

  const activeThreadReplies = useMemo<DisplayChatMessage[]>(() => {
    if (!activeThreadRoot) return [];
    const members = threadIndex.membersByRoot.get(activeThreadRoot.seq);
    const serverReplies = members
      ? Array.from(members)
          .filter((seq) => seq !== activeThreadRoot.seq)
          .map((seq) => allMessagesBySeq.get(seq))
          .filter((m): m is ChatMessage => m !== undefined)
          .sort((a, b) => a.seq - b.seq)
      : [];
    const memberSeqs = new Set<number>([activeThreadRoot.seq, ...serverReplies.map((r) => r.seq)]);
    const optimisticReplies = optimisticMessages.filter((m) => m.reply_to != null && memberSeqs.has(m.reply_to));
    return [...serverReplies, ...optimisticReplies];
  }, [activeThreadRoot, allMessagesBySeq, optimisticMessages, threadIndex.membersByRoot]);

  const handleBackToDirectory = useCallback(() => {
    setManualChannel(null);
    if (focusSessionId) {
      setDismissedFocusSessionId(focusSessionId);
    }
    setOpenThreadRootSeq(null);
    setReplyContext(null);
    setReplyTargetId(null);
    setPairTargetId(null);
    setForceBroadcast(false);
    setFeedback(null);
    onClearFocusSession?.();
  }, [focusSessionId, onClearFocusSession]);

  const handleMarkAllRead = useCallback(() => {
    const globalMax = Math.max(latestSeqRef.current, unreadComputed.maxSeqByChannel.all ?? 0);
    if (globalMax <= 0) return;
    const next: Record<string, number> = {
      ...readSeqRef.current,
      all: Math.max(readSeqRef.current.all ?? 0, globalMax),
    };
    for (const [k, seq] of Object.entries(unreadComputed.maxSeqByChannel)) {
      if (seq > (next[k] ?? 0)) next[k] = seq;
    }
    readSeqRef.current = next;
    setReadSeqByChannel(next);
    saveReadSeqByChannel(next);
    unreadStateRef.current?.markAllRead();
  }, [unreadComputed.maxSeqByChannel]);

  const handleRefresh = useCallback(() => {
    setRefreshing(true);
    setLoadError(null);
    setRefreshNonce((n) => n + 1);
    unreadStateRef.current?.refresh();
  }, []);

  const executeOptimisticSend = useCallback(
    (
      payload: SendChatMessageRequest,
      meta: { toId: string | null; toGroup: string | null; toTitle: string; kind: ChatKind },
    ) => {
      const clientId = `opt-${Date.now()}-${optimisticCounterRef.current++}`;
      const optimistic: OptimisticChatMessage = {
        seq: -optimisticCounterRef.current,
        ts: new Date().toISOString(),
        from_id: "human",
        from_title: "You",
        from_tool: "web",
        to_id: meta.toId,
        to_group: meta.toGroup,
        to_title: meta.toTitle,
        reply_to: payload.reply_to ?? null,
        kind: meta.kind,
        body: payload.body,
        delivered: false,
        clientId,
        optimisticStatus: "sending",
        retryPayload: payload,
      };

      setOptimisticMessages((prev) => [...prev, optimistic]);
      setFeedback(null);

      void sendChatMessage(payload).then((result) => {
        if (!mountedRef.current) return;
        if (!result.ok) {
          const errMsg = result.error ?? "Failed to send message";
          setOptimisticMessages((prev) =>
            prev.map((m) => (m.clientId === clientId ? { ...m, optimisticStatus: "failed", errorMessage: errMsg } : m)),
          );
          setFeedback({ tone: "error", text: errMsg });
          return;
        }

        setOptimisticMessages((prev) => prev.filter((m) => m.clientId !== clientId));

        if (result.message) {
          const created = result.message;
          if (created.seq > latestSeqRef.current) {
            latestSeqRef.current = created.seq;
          }
          setMessages((prev) => mergeMessages(prev, [created]));
          dispatchAgentChatMessages([created], latestSeqRef.current);
          if (activeChannelRef.current) {
            markChannelReadSeq(channelKeyFor(activeChannelRef.current), created.seq);
          }
        }

        if (result.recipients) {
          const delivered = result.recipients.filter((r) => r.delivered).length;
          const total = result.recipients.length;
          setFeedback({
            tone: "success",
            text: total === 0 ? "Broadcast recorded" : `Delivered to ${delivered}/${total}`,
          });
        } else if (result.delivery) {
          setFeedback({
            tone: "success",
            text: result.delivery.woke_waiter
              ? "Woke waiting peer"
              : result.delivery.delivered
                ? "Delivered"
                : "Stored in inbox",
          });
        }

        void fetchChatPeers()
          .then((res) => {
            if (mountedRef.current) applyBackendPeers(res.peers);
          })
          .catch(() => {});
      });
    },
    [applyBackendPeers, markChannelReadSeq],
  );

  const handleSendMain = useCallback(() => {
    if (readOnly) return;
    const trimmed = draft.trim();
    if (!trimmed) return;

    setDraft("");
    setReplyContext(null);
    setReplyTargetId(null);

    if (composerRoute.mode === "reply") {
      executeOptimisticSend(
        {
          to: composerRoute.targetId || undefined,
          body: trimmed,
          kind: "reply",
          reply_to: composerRoute.replyTo,
          deliver: true,
          revive: true,
        },
        {
          toId: composerRoute.targetId || null,
          toGroup: null,
          toTitle: composerRoute.targetTitle,
          kind: "reply",
        },
      );
      return;
    }

    if (composerRoute.mode === "broadcast") {
      const to = composerRoute.groupName ? `@group:${composerRoute.groupName}` : BROADCAST_TARGET;
      executeOptimisticSend(
        {
          to,
          group: composerRoute.groupName,
          body: trimmed,
          kind: "broadcast",
          deliver: true,
          revive: true,
        },
        {
          toId: null,
          toGroup: composerRoute.groupName ?? null,
          toTitle: composerRoute.label,
          kind: "broadcast",
        },
      );
      return;
    }

    // Direct route (1 or more targets from Pair, DM, or @mentions)
    for (const target of composerRoute.targets) {
      executeOptimisticSend(
        {
          to: target.id,
          body: trimmed,
          kind: composerRoute.kind,
          deliver: true,
          revive: true,
        },
        {
          toId: target.id,
          toGroup: null,
          toTitle: target.title,
          kind: composerRoute.kind,
        },
      );
    }
  }, [composerRoute, draft, executeOptimisticSend, readOnly]);

  const handleSendThreadReply = useCallback(
    (targetMessage: ChatMessage, body: string) => {
      if (readOnly) return;
      const fallbackTarget =
        activeChannel?.kind === "dm"
          ? activeChannel.peerId
          : activeChannel?.kind === "pair"
            ? (effectivePairTargetId ?? activeChannel.peerA)
            : "";
      const targetId =
        targetMessage.from_id !== "human" ? targetMessage.from_id : (targetMessage.to_id ?? fallbackTarget);
      const targetTitle =
        (targetId ? (peersById.get(targetId)?.title ?? msgMetaById.get(targetId)?.title) : undefined) ??
        formatSenderName(targetMessage);
      executeOptimisticSend(
        {
          to: targetId || undefined,
          body,
          kind: "reply",
          reply_to: targetMessage.seq,
          deliver: true,
          revive: true,
        },
        {
          toId: targetId || null,
          toGroup: null,
          toTitle: targetTitle,
          kind: "reply",
        },
      );
    },
    [activeChannel, effectivePairTargetId, executeOptimisticSend, msgMetaById, peersById, readOnly],
  );

  const handleRetryOptimistic = useCallback(
    (clientId: string) => {
      const failed = optimisticMessages.find((m) => m.clientId === clientId);
      if (!failed) return;
      setOptimisticMessages((prev) => prev.filter((m) => m.clientId !== clientId));
      executeOptimisticSend(failed.retryPayload, {
        toId: failed.to_id ?? null,
        toGroup: failed.to_group ?? null,
        toTitle: failed.to_title,
        kind: failed.kind,
      });
    },
    [executeOptimisticSend, optimisticMessages],
  );

  const handleDismissOptimistic = useCallback((clientId: string) => {
    setOptimisticMessages((prev) => prev.filter((m) => m.clientId !== clientId));
  }, []);

  const handleOpenThread = useCallback(
    (seq: number) => {
      const rootSeq = threadIndex.rootBySeq.get(seq) ?? seq;
      if (allMessagesBySeq.has(rootSeq)) {
        setOpenThreadRootSeq(rootSeq);
      }
    },
    [allMessagesBySeq, threadIndex.rootBySeq],
  );

  const handleStartReply = useCallback(
    (msg: ChatMessage) => {
      if (readOnly) return;
      setReplyContext({
        seq: msg.seq,
        fromId: msg.from_id,
        fromTitle: formatSenderName(msg),
        preview: msg.body.length > 60 ? `${msg.body.slice(0, 57)}…` : msg.body,
      });
      if (msg.from_id !== "human") {
        setReplyTargetId(msg.from_id);
      } else if (msg.to_id) {
        setReplyTargetId(msg.to_id);
      } else {
        setReplyTargetId(null);
      }
      setFeedback(null);
      composerTextareaRef.current?.focus();
    },
    [readOnly],
  );

  const handleMentionClick = useCallback((rawMention: string) => {
    const clean = rawMention.startsWith("@") ? rawMention : `@${rawMention}`;
    setDraft((prev) => (!prev ? `${clean} ` : /\s$/.test(prev) ? `${prev}${clean} ` : `${prev} ${clean} `));
    composerTextareaRef.current?.focus();
  }, []);

  const totalUnread = unreadComputed.totalUnread;
  const currentChannelUnread = activeChannelKey ? (unreadComputed.unreadByChannel[activeChannelKey] ?? 0) : 0;
  const otherUnreadCount = Math.max(0, totalUnread - currentChannelUnread);

  // Drill-In Conversation / Channel View
  if (activeChannel !== null) {
    return (
      <div
        className="flex h-full min-h-0 flex-1 flex-col overflow-hidden bg-surface-900 text-text-primary"
        data-testid="mobile-agent-hub-channel"
      >
        <MobileChatTimeline
          key={activeChannelKey ?? "channel"}
          channel={activeChannel}
          selectedDmPeer={selectedDmPeer}
          selectedPairPeers={selectedPairPeers}
          selectedGroup={selectedGroup}
          activePeerCount={activePeerCount}
          otherUnreadCount={otherUnreadCount}
          messages={channelMessages}
          allMessagesBySeq={allMessagesBySeq}
          peersById={peersById}
          liveSessionIds={liveSessionIds}
          threadIndex={threadIndex}
          loading={loading}
          refreshing={refreshing}
          loadError={loadError}
          readOnly={readOnly}
          onBack={handleBackToDirectory}
          onRefresh={handleRefresh}
          onClose={onClose}
          onJumpToSession={onJumpToSession}
          onOpenThread={handleOpenThread}
          onStartReply={handleStartReply}
          onMentionClick={handleMentionClick}
          onRetryOptimistic={handleRetryOptimistic}
          onDismissOptimistic={handleDismissOptimistic}
        />

        <MobileChatComposer
          draft={draft}
          onDraftChange={(next) => {
            setDraft(next);
            if (feedback?.tone === "error") setFeedback(null);
          }}
          selectedChannel={activeChannel}
          route={composerRoute}
          peers={peers}
          groups={groups}
          activePeerCount={activePeerCount}
          composerKind={composerKind}
          onComposerKindChange={setComposerKind}
          forceBroadcast={forceBroadcast}
          onForceBroadcastChange={setForceBroadcast}
          replyContext={replyContext}
          onClearReply={() => {
            setReplyContext(null);
            setReplyTargetId(null);
          }}
          feedback={feedback}
          onSend={handleSendMain}
          readOnly={readOnly}
          textareaRef={composerTextareaRef}
          pairTargets={pairTargets}
          selectedPairTargetId={effectivePairTargetId}
          onSelectPairTarget={setPairTargetId}
        />

        {activeThreadRoot && (
          <MobileThreadSheet
            rootMessage={activeThreadRoot}
            replies={activeThreadReplies}
            channel={activeChannel}
            peers={peers}
            groups={groups}
            activePeerCount={activePeerCount}
            readOnly={readOnly}
            feedback={feedback}
            onSendThreadReply={handleSendThreadReply}
            onRetryOptimistic={handleRetryOptimistic}
            onDismissOptimistic={handleDismissOptimistic}
            onJumpToMessage={(seq) => {
              const target = document.querySelector(`[data-testid="mobile-chat-message-${seq}"]`);
              if (target && typeof target.scrollIntoView === "function") {
                target.scrollIntoView({ behavior: "smooth", block: "center" });
              }
            }}
            onClose={() => setOpenThreadRootSeq(null)}
          />
        )}
      </div>
    );
  }

  // Directory View (Chats | Agents | Channels)
  const allUnread = unreadComputed.unreadByChannel.all ?? 0;
  const allLatestMsg = unreadComputed.latestMessageByChannel.get("all");

  const renderPeerRow = (peer: EnrichedPeer, testIdPrefix = "mobile-hub-dm") => {
    const dmKey = `dm:${peer.id}`;
    const unread = unreadComputed.unreadByChannel[dmKey] ?? 0;
    const iconUrl = getAgentIconUrl(peer.tool);
    const working = isWorkingStatus(peer.status);
    const snippet = unreadComputed.latestSnippetByPeer.get(peer.id);
    const latestTs = unreadComputed.latestTsByPeer.get(peer.id);
    const planTitle = peer.planSummary?.current_step_title;
    const isCurrentSession = selectedSessionId === peer.id;

    return (
      <button
        key={`${testIdPrefix}-${peer.id}`}
        type="button"
        onClick={() => openChannel({ kind: "dm", peerId: peer.id })}
        data-testid={`${testIdPrefix}-${peer.id}`}
        aria-label={`${peer.title} (${peer.tool}, ${peer.status})${unread > 0 ? `, ${unread} unread` : ""}`}
        className={`flex min-h-[60px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors active:bg-surface-800 cursor-pointer touch-manipulation ${
          isCurrentSession ? "bg-surface-850/80" : "hover:bg-surface-850/50"
        }`}
      >
        {/* Agent Brand Avatar + Live Status Dot */}
        <span className="relative flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-surface-700/70 bg-surface-850">
          {iconUrl ? (
            <img src={iconUrl} alt="" className="h-5.5 w-5.5 rounded-sm object-contain" />
          ) : (
            <span
              className={`flex h-full w-full items-center justify-center rounded-xl border font-mono text-sm font-bold ${senderAvatarToneClass(peer.id)}`}
            >
              {senderInitial(peer.title, peer.tool, peer.id)}
            </span>
          )}
          <span
            className={`absolute -right-0.5 -bottom-0.5 h-3 w-3 rounded-full ring-2 ring-surface-900 ${statusDotClass(peer.status)} ${
              working ? "animate-pulse" : ""
            }`}
          />
        </span>

        {/* Peer Name, Tool, Snippet & Timestamp */}
        <span className="min-w-0 flex-1">
          <span className="flex items-center justify-between gap-2">
            <span className="flex min-w-0 items-center gap-1.5">
              <span
                className={`truncate text-[15px] leading-snug ${
                  unread > 0 ? "font-bold text-text-bright" : "font-medium text-text-primary"
                }`}
              >
                {peer.title}
              </span>
              <span className="shrink-0 rounded bg-surface-800 px-1.5 py-[1px] font-mono text-[10px] text-text-dim">
                {peer.tool}
              </span>
            </span>
            {latestTs && (
              <span
                className={`shrink-0 font-mono text-[11px] tabular-nums ${
                  unread > 0 ? "font-semibold text-brand-400" : "text-text-dim"
                }`}
              >
                {formatRelativeTimestamp(latestTs, undefined, true)}
              </span>
            )}
          </span>

          <span className="mt-0.5 flex items-center justify-between gap-2">
            <span
              className={`flex min-w-0 flex-1 items-center gap-1 truncate text-[13px] leading-snug ${
                planTitle ? "text-status-running" : unread > 0 ? "font-medium text-text-primary" : "text-text-muted"
              }`}
            >
              {snippet ? (
                <span className="truncate">{snippet}</span>
              ) : planTitle ? (
                <span className="truncate">{planTitle}</span>
              ) : peer.branch ? (
                <>
                  <GitBranch className="h-3 w-3 shrink-0 text-accent-500" aria-hidden="true" />
                  <span className="truncate font-mono text-xs">{peer.branch}</span>
                </>
              ) : (
                <span className="truncate capitalize">{peer.status}</span>
              )}
            </span>

            {unread > 0 ? (
              <span
                data-testid={`mobile-hub-unread-dm-${peer.id}`}
                className="inline-flex h-[22px] min-w-[22px] shrink-0 items-center justify-center rounded-full bg-brand-500 px-1.5 font-mono text-[11px] font-bold text-text-on-brand tabular-nums"
              >
                {unread > 99 ? "99+" : unread}
              </span>
            ) : (
              <ChevronRight className="h-4 w-4 shrink-0 text-text-dim/60" aria-hidden="true" />
            )}
          </span>
        </span>
      </button>
    );
  };

  const renderConversationRow = (item: DirectConversationItem) => {
    const cleanBody = item.latestMessage.body.replace(/\s+/g, " ").trim();
    const senderLabel = formatSenderName(item.latestMessage);

    if (item.kind === "pair") {
      const { pair } = item;
      const isFocusedPair =
        selectedSessionId !== null && (pair.peerA.id === selectedSessionId || pair.peerB.id === selectedSessionId);

      return (
        <button
          key={pair.key}
          type="button"
          onClick={() => openChannel({ kind: "pair", peerA: pair.peerA.id, peerB: pair.peerB.id })}
          data-testid={`mobile-hub-pair-${pair.key}`}
          aria-label={`${pair.peerA.title} and ${pair.peerB.title}${pair.unread > 0 ? `, ${pair.unread} unread` : ""}`}
          className={`flex min-h-[68px] w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left transition-colors active:bg-surface-800 cursor-pointer touch-manipulation ${
            isFocusedPair ? "bg-surface-850/80" : "hover:bg-surface-850/50"
          }`}
        >
          <DualAgentAvatar peerA={pair.peerA} peerB={pair.peerB} />

          <span className="min-w-0 flex-1">
            <span className="flex items-center justify-between gap-2">
              <span
                title={`${pair.peerA.title} ↔ ${pair.peerB.title}`}
                className={`flex min-w-0 items-center gap-1 text-[14.5px] leading-snug ${
                  pair.unread > 0 ? "font-bold text-text-bright" : "font-semibold text-text-primary"
                }`}
              >
                <span className="min-w-0 truncate">{pair.peerA.title}</span>
                <span aria-hidden="true" className="shrink-0 text-brand-400/85">
                  ↔
                </span>
                <span className="min-w-0 truncate">{pair.peerB.title}</span>
              </span>
              <span
                className={`shrink-0 font-mono text-[11px] tabular-nums ${
                  pair.unread > 0 ? "font-semibold text-brand-400" : "text-text-dim"
                }`}
              >
                {formatRelativeTimestamp(pair.latestTs, undefined, true)}
              </span>
            </span>

            <span className="mt-0.5 flex items-center justify-between gap-2">
              <span className="flex min-w-0 flex-1 items-center gap-1.5">
                <MessageKindCue kind={pair.latestMessage.kind} />
                <span
                  className={`min-w-0 flex-1 truncate text-[13px] leading-snug ${
                    pair.unread > 0 ? "font-medium text-text-primary" : "text-text-muted"
                  }`}
                >
                  <span className="font-medium text-text-secondary">{senderLabel}:</span> {cleanBody}
                </span>
              </span>

              {pair.unread > 0 ? (
                <span
                  data-testid={`mobile-hub-unread-${pair.key}`}
                  className="inline-flex h-[22px] min-w-[22px] shrink-0 items-center justify-center rounded-full bg-brand-500 px-1.5 font-mono text-[11px] font-bold text-text-on-brand tabular-nums"
                >
                  {pair.unread > 99 ? "99+" : pair.unread}
                </span>
              ) : (
                <ChevronRight className="h-4 w-4 shrink-0 text-text-dim/60" aria-hidden="true" />
              )}
            </span>
          </span>
        </button>
      );
    }

    // Direct `You ↔ agent` conversation row
    const { peer, unread, latestTs, latestMessage } = item;
    const iconUrl = getAgentIconUrl(peer.tool);
    const working = isWorkingStatus(peer.status);

    return (
      <button
        key={item.key}
        type="button"
        onClick={() => openChannel({ kind: "dm", peerId: peer.id })}
        data-testid={`mobile-hub-chat-dm-${peer.id}`}
        aria-label={`Direct chat with ${peer.title}${unread > 0 ? `, ${unread} unread` : ""}`}
        className={`flex min-h-[64px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors active:bg-surface-800 cursor-pointer touch-manipulation ${
          selectedSessionId === peer.id ? "bg-surface-850/80" : "hover:bg-surface-850/50"
        }`}
      >
        <span className="relative flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-surface-700/70 bg-surface-850">
          {iconUrl ? (
            <img src={iconUrl} alt="" className="h-5.5 w-5.5 rounded-sm object-contain" />
          ) : (
            <span
              className={`flex h-full w-full items-center justify-center rounded-xl border font-mono text-sm font-bold ${senderAvatarToneClass(peer.id)}`}
            >
              {senderInitial(peer.title, peer.tool, peer.id)}
            </span>
          )}
          <span
            className={`absolute -right-0.5 -bottom-0.5 h-3 w-3 rounded-full ring-2 ring-surface-900 ${statusDotClass(peer.status)} ${
              working ? "animate-pulse" : ""
            }`}
          />
        </span>

        <span className="min-w-0 flex-1">
          <span className="flex items-center justify-between gap-2">
            <span className="flex min-w-0 items-center gap-1.5">
              <span
                className={`truncate text-[14.5px] leading-snug ${
                  unread > 0 ? "font-bold text-text-bright" : "font-semibold text-text-primary"
                }`}
              >
                You ↔ {peer.title}
              </span>
            </span>
            <span
              className={`shrink-0 font-mono text-[11px] tabular-nums ${
                unread > 0 ? "font-semibold text-brand-400" : "text-text-dim"
              }`}
            >
              {formatRelativeTimestamp(latestTs, undefined, true)}
            </span>
          </span>

          <span className="mt-0.5 flex items-center justify-between gap-2">
            <span className="flex min-w-0 flex-1 items-center gap-1.5">
              <MessageKindCue kind={latestMessage.kind} />
              <span
                className={`min-w-0 flex-1 truncate text-[13px] leading-snug ${
                  unread > 0 ? "font-medium text-text-primary" : "text-text-muted"
                }`}
              >
                <span className="font-medium text-text-secondary">{senderLabel}:</span> {cleanBody}
              </span>
            </span>

            {unread > 0 ? (
              <span
                data-testid={`mobile-hub-unread-dm-${peer.id}`}
                className="inline-flex h-[22px] min-w-[22px] shrink-0 items-center justify-center rounded-full bg-brand-500 px-1.5 font-mono text-[11px] font-bold text-text-on-brand tabular-nums"
              >
                {unread > 99 ? "99+" : unread}
              </span>
            ) : (
              <ChevronRight className="h-4 w-4 shrink-0 text-text-dim/60" aria-hidden="true" />
            )}
          </span>
        </span>
      </button>
    );
  };

  const tabs: Array<{ id: HubTab; label: string; unread: number }> = [
    { id: "chats", label: "Chats", unread: unreadComputed.chatsUnread },
    { id: "agents", label: "Agents", unread: unreadComputed.agentsUnread },
    { id: "channels", label: "Channels", unread: unreadComputed.channelsUnread },
  ];

  const searchPlaceholder =
    activeTab === "chats"
      ? "Search chats or agents…"
      : activeTab === "agents"
        ? "Search individual agents…"
        : "Filter channels…";

  return (
    <div
      className="relative flex h-full min-h-0 flex-1 flex-col overflow-hidden bg-surface-900 text-text-primary"
      data-testid="mobile-agent-hub"
    >
      {/* Top Agent Chat Header */}
      <header className="shrink-0 border-b border-surface-700/60 bg-surface-900 px-4 pt-2.5 pb-2.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2.5">
            <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-xl bg-brand-600/20 text-brand-400 ring-1 ring-brand-500/30">
              <MessageSquare className="h-4 w-4" aria-hidden="true" />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h1 className="truncate text-[19px] font-bold tracking-tight text-text-bright">Agent Chat</h1>
                {totalUnread > 0 && (
                  <span
                    data-testid="mobile-hub-total-unread"
                    className="inline-flex h-5 min-w-[20px] items-center justify-center rounded-full bg-brand-500 px-1.5 font-mono text-[11px] font-bold text-text-on-brand tabular-nums"
                  >
                    {totalUnread > 99 ? "99+" : totalUnread}
                  </span>
                )}
              </div>
              <p className="text-xs text-text-dim" data-testid="mobile-hub-peer-count">
                {loading && peers.length === 0
                  ? "Connecting to agents…"
                  : directConversations.length > 0
                    ? `${directConversations.length} ${directConversations.length === 1 ? "chat" : "chats"} · ${activePeerCount} active`
                    : `${activePeerCount} active peer${activePeerCount === 1 ? "" : "s"}`}
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-0.5">
            {totalUnread > 0 && (
              <button
                type="button"
                onClick={handleMarkAllRead}
                aria-label="Mark all read"
                title="Mark all read"
                data-testid="mobile-hub-mark-all-read"
                className="grid h-[44px] w-[44px] place-items-center rounded-xl text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
              >
                <CheckCheck className="h-4.5 w-4.5" />
              </button>
            )}
            <button
              type="button"
              onClick={handleRefresh}
              disabled={refreshing}
              aria-label="Refresh agent chat"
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
                <X className="h-5 w-5" />
              </button>
            )}
          </div>
        </div>

        {/* Segmented Control: Chats (default) | Agents | Channels */}
        <div
          role="tablist"
          aria-label="Agent chat sections"
          className="mt-2.5 grid grid-cols-3 gap-1 rounded-xl border border-surface-700/70 bg-surface-850 p-1"
        >
          {tabs.map((tab) => {
            const selected = activeTab === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={selected}
                onClick={() => setActiveTab(tab.id)}
                data-testid={`mobile-hub-tab-${tab.id}`}
                className={`flex min-h-[36px] items-center justify-center gap-1.5 rounded-lg px-2 py-1 text-[13px] transition-colors cursor-pointer touch-manipulation ${
                  selected
                    ? "bg-surface-700/90 font-semibold text-text-bright shadow-sm"
                    : "font-medium text-text-secondary active:bg-surface-800"
                }`}
              >
                <span className="truncate">{tab.label}</span>
                {tab.unread > 0 && (
                  <span
                    data-testid={`mobile-hub-tab-unread-${tab.id}`}
                    className="inline-flex h-[18px] min-w-[18px] shrink-0 items-center justify-center rounded-full bg-brand-500 px-1 font-mono text-[10px] font-bold text-text-on-brand tabular-nums"
                  >
                    {tab.unread > 99 ? "99+" : tab.unread}
                  </span>
                )}
              </button>
            );
          })}
        </div>

        {/* Quick Search / Filter Pill (16px to prevent iOS auto-zoom) */}
        <div className="relative mt-2 flex items-center">
          <Search className="pointer-events-none absolute left-3.5 h-4 w-4 text-text-dim" aria-hidden="true" />
          <input
            type="search"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder={searchPlaceholder}
            aria-label="Filter chats, agents, and channels"
            data-testid="mobile-hub-search"
            className="h-[40px] w-full rounded-xl border border-surface-700/80 bg-surface-850 pl-10 pr-10 text-[16px] text-text-primary placeholder:text-text-dim outline-none transition-colors focus:border-brand-500"
          />
          {searchQuery && (
            <button
              type="button"
              onClick={() => setSearchQuery("")}
              aria-label="Clear search"
              className="absolute right-1 grid h-8 w-8 place-items-center rounded-lg text-text-muted active:bg-surface-800 cursor-pointer touch-manipulation"
            >
              <X className="h-4 w-4" />
            </button>
          )}
        </div>
      </header>

      {loadError && (
        <div className="shrink-0 border-b border-status-error/30 bg-status-error/10 px-4 py-2 text-xs text-status-error">
          {loadError}
        </div>
      )}

      {/* Scrollable Directory Content */}
      <div
        onTouchStart={(e) => handleTouchDismissStart(directoryTouchDismissRef.current, e.touches[0]?.clientY)}
        onTouchMove={(e) => handleTouchDismissMove(directoryTouchDismissRef.current, e.touches[0]?.clientY)}
        onTouchEnd={() => handleTouchDismissEnd(directoryTouchDismissRef.current)}
        onTouchCancel={() => handleTouchDismissEnd(directoryTouchDismissRef.current)}
        className={`acp-viewport-scroll min-h-0 flex-1 overflow-y-auto px-2.5 pt-3 space-y-5 ${
          activeTab === "chats"
            ? onClose
              ? "pb-[calc(4.75rem+var(--mobile-home-indicator-pad,max(0.75rem,calc(env(safe-area-inset-bottom,0px)-16px))))]"
              : "pb-20"
            : onClose
              ? "pb-[var(--mobile-home-indicator-pad,max(0.75rem,calc(env(safe-area-inset-bottom,0px)-16px)))]"
              : "pb-3"
        }`}
        data-testid="mobile-hub-directory"
      >
        {/* TAB 1: CHATS (Default — Individual Agent-to-Agent Pairs & Direct Chats ONLY, zero #all-agents clutter!) */}
        {activeTab === "chats" && (
          <>
            <section aria-label="Conversations">
              {filteredConversations.length > 0 ? (
                <div className="space-y-1">{filteredConversations.map(renderConversationRow)}</div>
              ) : (
                <div className="rounded-2xl border border-surface-700/60 bg-surface-850/45 px-4 py-6 text-center space-y-2">
                  <MessageSquare className="mx-auto h-6 w-6 text-brand-400/80" aria-hidden="true" />
                  <p className="text-sm font-medium text-text-primary">
                    {normalizedSearch ? "No matching conversations." : "No 1-on-1 agent chats yet"}
                  </p>
                  <p className="text-xs text-text-dim">
                    {normalizedSearch
                      ? "Try another agent name or check the Agents tab."
                      : "Tap an active agent below or + New Chat to start an individual conversation."}
                  </p>
                  {!normalizedSearch && unreadComputed.channelsUnread > 0 && (
                    <button
                      type="button"
                      onClick={() => setActiveTab("channels")}
                      className="mt-1 inline-flex min-h-[36px] items-center gap-1.5 rounded-full border border-surface-700 bg-surface-800 px-3 py-1 text-xs font-medium text-brand-400 active:bg-surface-700 cursor-pointer touch-manipulation"
                    >
                      <Hash className="h-3.5 w-3.5" aria-hidden="true" />
                      <span>{unreadComputed.channelsUnread} unread in Channels</span>
                      <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                  )}
                </div>
              )}
            </section>

            {/* Compact "Start a chat" section with active agents */}
            {quickStartAgents.length > 0 && (
              <section aria-label="Start a chat" data-testid="mobile-hub-start-chat">
                <div className="flex items-center justify-between px-3 pb-1.5">
                  <span className="text-[11px] font-semibold uppercase tracking-wider text-text-dim">Start a chat</span>
                  {totalLiveStartPool > quickStartAgents.length && (
                    <button
                      type="button"
                      onClick={() => setActiveTab("agents")}
                      className="inline-flex items-center gap-0.5 text-xs font-medium text-brand-400 active:opacity-75 cursor-pointer touch-manipulation"
                    >
                      <span>See all ({peers.length})</span>
                      <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                  )}
                </div>
                <div className="space-y-0.5">
                  {quickStartAgents.map((peer) => {
                    const iconUrl = getAgentIconUrl(peer.tool);
                    const working = isWorkingStatus(peer.status);
                    return (
                      <button
                        key={peer.id}
                        type="button"
                        onClick={() => openChannel({ kind: "dm", peerId: peer.id })}
                        data-testid={`mobile-hub-start-agent-${peer.id}`}
                        className="flex min-h-[52px] w-full items-center gap-3 rounded-xl px-3 py-1.5 text-left transition-colors hover:bg-surface-850/50 active:bg-surface-800 cursor-pointer touch-manipulation"
                      >
                        <span className="relative flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border border-surface-700/70 bg-surface-850">
                          {iconUrl ? (
                            <img src={iconUrl} alt="" className="h-4.5 w-4.5 rounded-sm object-contain" />
                          ) : (
                            <span
                              className={`flex h-full w-full items-center justify-center rounded-xl border font-mono text-xs font-bold ${senderAvatarToneClass(peer.id)}`}
                            >
                              {senderInitial(peer.title, peer.tool, peer.id)}
                            </span>
                          )}
                          <span
                            className={`absolute -right-0.5 -bottom-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-surface-900 ${statusDotClass(peer.status)} ${
                              working ? "animate-pulse" : ""
                            }`}
                          />
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="flex items-center gap-1.5">
                            <span className="truncate text-[14.5px] font-medium text-text-primary">{peer.title}</span>
                            <span className="shrink-0 rounded bg-surface-800 px-1.5 py-[1px] font-mono text-[10px] text-text-dim">
                              {peer.tool}
                            </span>
                          </span>
                          <span className="flex items-center gap-1 truncate text-xs text-text-dim">
                            {peer.planSummary?.current_step_title ? (
                              <span className="truncate text-status-running">
                                {peer.planSummary.current_step_title}
                              </span>
                            ) : peer.branch ? (
                              <>
                                <GitBranch className="h-3 w-3 shrink-0 text-accent-500" aria-hidden="true" />
                                <span className="truncate font-mono">{peer.branch}</span>
                              </>
                            ) : (
                              <span className="truncate capitalize">{peer.status}</span>
                            )}
                          </span>
                        </span>
                        <span className="shrink-0 rounded-full border border-surface-700 bg-surface-850 px-2.5 py-1 text-xs font-medium text-brand-400">
                          Chat
                        </span>
                      </button>
                    );
                  })}
                </div>
              </section>
            )}
          </>
        )}

        {/* TAB 2: AGENTS (Clean searchable list of individual agents) */}
        {activeTab === "agents" && (
          <section aria-label="Agents" data-testid="mobile-hub-agents-list">
            <div className="flex items-center justify-between px-3 pb-1.5">
              <span className="text-[11px] font-semibold uppercase tracking-wider text-text-dim">
                Individual Agents
              </span>
              <span className="font-mono text-[11px] text-text-dim">{visiblePeers.length}</span>
            </div>

            {visiblePeers.length === 0 ? (
              <div className="px-4 py-8 text-center space-y-1.5">
                <MessageSquare className="mx-auto h-6 w-6 text-text-dim/60" aria-hidden="true" />
                <p className="text-sm text-text-muted">
                  {peers.length === 0 ? "No active agents yet." : "No matching agents."}
                </p>
              </div>
            ) : (
              <div className="space-y-0.5">{visiblePeers.map((peer) => renderPeerRow(peer))}</div>
            )}

            {/* Collapsible Offline / Error Peers */}
            {collapsedInactivePeers.length > 0 && (
              <div className="mt-3">
                <button
                  type="button"
                  onClick={() => setShowInactivePeers((prev) => !prev)}
                  data-testid="mobile-hub-toggle-inactive"
                  className="flex min-h-[48px] w-full items-center justify-between rounded-xl px-3 py-2 text-xs font-medium text-text-muted active:bg-surface-850 cursor-pointer touch-manipulation"
                >
                  <span className="flex items-center gap-1.5">
                    {showInactivePeers ? (
                      <ChevronDown className="h-4 w-4 text-text-dim" />
                    ) : (
                      <ChevronRight className="h-4 w-4 text-text-dim" />
                    )}
                    <span>Offline &amp; Error ({collapsedInactivePeers.length})</span>
                  </span>
                  <span className="font-mono text-[11px] text-text-dim">{showInactivePeers ? "Hide" : "Show"}</span>
                </button>
                {showInactivePeers && (
                  <div className="mt-1 space-y-0.5 opacity-85">
                    {collapsedInactivePeers.map((peer) => renderPeerRow(peer))}
                  </div>
                )}
              </div>
            )}
          </section>
        )}

        {/* TAB 3: CHANNELS (#all-agents and per-group #channels — completely out of the way by default) */}
        {activeTab === "channels" && (
          <section aria-label="Channels" data-testid="mobile-hub-channels-list">
            <div className="px-3 pb-1.5 text-[11px] font-semibold uppercase tracking-wider text-text-dim">
              Broadcast Channels
            </div>
            <div className="space-y-1">
              {showAllAgentsRow && (
                <button
                  type="button"
                  onClick={() => openChannel({ kind: "all" })}
                  data-testid="mobile-hub-channel-all"
                  className="flex min-h-[60px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors hover:bg-surface-850/50 active:bg-surface-800 cursor-pointer touch-manipulation"
                >
                  <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-brand-600/18 text-brand-400 ring-1 ring-brand-500/30">
                    <Hash className="h-5 w-5" aria-hidden="true" />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex items-center justify-between gap-2">
                      <span
                        className={`truncate text-[15px] leading-snug ${
                          allUnread > 0 ? "font-bold text-text-bright" : "font-semibold text-text-primary"
                        }`}
                      >
                        all-agents
                      </span>
                      {allLatestMsg && (
                        <span
                          className={`shrink-0 font-mono text-[11px] tabular-nums ${
                            allUnread > 0 ? "font-semibold text-brand-400" : "text-text-dim"
                          }`}
                        >
                          {formatRelativeTimestamp(allLatestMsg.ts, undefined, true)}
                        </span>
                      )}
                    </span>
                    <span className="mt-0.5 flex items-center justify-between gap-2">
                      <span
                        className={`min-w-0 flex-1 truncate text-[13px] ${
                          allUnread > 0 ? "font-medium text-text-primary" : "text-text-muted"
                        }`}
                      >
                        {allLatestMsg
                          ? `${formatSenderName(allLatestMsg)}: ${allLatestMsg.body.replace(/\s+/g, " ").trim()}`
                          : `Broadcast to ${activePeerCount} active peer${activePeerCount === 1 ? "" : "s"}`}
                      </span>
                      {allUnread > 0 ? (
                        <span
                          data-testid="mobile-hub-unread-all"
                          className="inline-flex h-[22px] min-w-[22px] shrink-0 items-center justify-center rounded-full bg-brand-500 px-1.5 font-mono text-[11px] font-bold text-text-on-brand tabular-nums"
                        >
                          {allUnread > 99 ? "99+" : allUnread}
                        </span>
                      ) : (
                        anyPeerWorking && (
                          <span
                            className="h-2 w-2 shrink-0 rounded-full bg-status-running animate-pulse"
                            title="Agents active"
                          />
                        )
                      )}
                    </span>
                  </span>
                </button>
              )}

              {filteredGroups.map((group) => {
                const gKey = `group:${group.name}`;
                const unread = unreadComputed.unreadByChannel[gKey] ?? 0;
                const latestMsg = unreadComputed.latestMessageByChannel.get(gKey);
                return (
                  <button
                    key={group.name}
                    type="button"
                    onClick={() => openChannel({ kind: "group", groupName: group.name })}
                    data-testid={`mobile-hub-group-${group.name}`}
                    className="flex min-h-[56px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors hover:bg-surface-850/50 active:bg-surface-800 cursor-pointer touch-manipulation"
                  >
                    <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-accent-500/15 text-accent-500 ring-1 ring-accent-500/30">
                      <Hash className="h-4.5 w-4.5" aria-hidden="true" />
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center justify-between gap-2">
                        <span
                          className={`truncate text-[15px] leading-snug ${
                            unread > 0 ? "font-bold text-text-bright" : "font-medium text-text-primary"
                          }`}
                        >
                          {group.name}
                        </span>
                        {latestMsg && (
                          <span className="shrink-0 font-mono text-[11px] tabular-nums text-text-dim">
                            {formatRelativeTimestamp(latestMsg.ts, undefined, true)}
                          </span>
                        )}
                      </span>
                      <span className="mt-0.5 flex items-center justify-between gap-2">
                        <span className="min-w-0 flex-1 truncate text-[13px] text-text-muted">
                          {latestMsg
                            ? `${formatSenderName(latestMsg)}: ${latestMsg.body.replace(/\s+/g, " ").trim()}`
                            : `${group.memberCount} agent${group.memberCount === 1 ? "" : "s"}`}
                        </span>
                        {unread > 0 && (
                          <span className="inline-flex h-[22px] min-w-[22px] shrink-0 items-center justify-center rounded-full bg-brand-500 px-1.5 font-mono text-[11px] font-bold text-text-on-brand tabular-nums">
                            {unread > 99 ? "99+" : unread}
                          </span>
                        )}
                      </span>
                    </span>
                  </button>
                );
              })}

              {!showAllAgentsRow && filteredGroups.length === 0 && (
                <div className="px-4 py-8 text-center text-sm text-text-muted">No matching channels.</div>
              )}
            </div>
          </section>
        )}
      </div>

      {/* Thumb-Zone Bottom-Right `+ New Chat` FAB on Chats tab */}
      {activeTab === "chats" && peers.length > 0 && (
        <button
          type="button"
          onClick={() => {
            setNewChatSearch("");
            setNewChatMode("dm");
            setNewChatPairFirstId(null);
            setNewChatSheetOpen(true);
          }}
          data-testid="mobile-hub-new-chat"
          aria-label="New chat"
          className={`absolute right-4 z-20 inline-flex h-[46px] items-center gap-2 rounded-full bg-brand-600 px-4 text-sm font-semibold text-text-on-brand shadow-lg shadow-black/35 transition-transform active:scale-95 cursor-pointer touch-manipulation ${
            onClose
              ? "bottom-[calc(0.75rem+var(--mobile-home-indicator-pad,max(0.75rem,calc(env(safe-area-inset-bottom,0px)-16px))))]"
              : "bottom-3.5"
          }`}
        >
          <MessageSquarePlus className="h-4.5 w-4.5 shrink-0" aria-hidden="true" />
          <span>New Chat</span>
        </button>
      )}

      {/* Quick Bottom-Sheet Agent Picker (`+ New Chat`) */}
      {newChatSheetOpen && (
        <div
          className="fixed inset-x-0 z-[95] flex flex-col justify-end bg-black/60 animate-fade-in overscroll-none"
          style={{ top: "var(--mobile-vv-top, 0px)", height: "var(--mobile-vv-height, 100%)" }}
          onClick={() => setNewChatSheetOpen(false)}
          data-no-swipe-drawer="true"
          data-testid="mobile-hub-new-chat-backdrop"
        >
          <section
            role="dialog"
            aria-modal="true"
            aria-label="Start a new chat"
            data-testid="mobile-hub-new-chat-sheet"
            onClick={(e) => e.stopPropagation()}
            className="flex max-h-[82%] w-full flex-col overflow-hidden rounded-t-2xl border-t border-surface-700 bg-surface-900 shadow-2xl animate-sheet-up overscroll-contain"
          >
            <div className="flex shrink-0 justify-center pt-2.5 pb-1">
              <span className="h-1 w-10 rounded-full bg-surface-500/55" aria-hidden="true" />
            </div>

            <header className="flex h-[48px] shrink-0 items-center justify-between border-b border-surface-700/60 px-4">
              <div className="flex min-w-0 items-center gap-2">
                <MessageSquarePlus className="h-4 w-4 shrink-0 text-brand-400" aria-hidden="true" />
                <h3 className="truncate text-[15px] font-semibold text-text-bright">New Chat</h3>
              </div>
              <button
                type="button"
                onClick={() => setNewChatSheetOpen(false)}
                aria-label="Close new chat picker"
                className="grid h-[44px] w-[44px] -mr-2 place-items-center rounded-xl text-text-secondary active:bg-surface-800 cursor-pointer touch-manipulation"
              >
                <X className="h-5 w-5" />
              </button>
            </header>

            <div className="shrink-0 space-y-2 border-b border-surface-700/60 px-4 py-2.5">
              {/* Direct Chat vs Agent Pair mode toggle */}
              <div
                role="group"
                aria-label="New chat type"
                className="grid grid-cols-2 gap-1 rounded-xl border border-surface-700/70 bg-surface-850 p-1"
              >
                <button
                  type="button"
                  onClick={() => {
                    setNewChatMode("dm");
                    setNewChatPairFirstId(null);
                  }}
                  aria-pressed={newChatMode === "dm"}
                  data-testid="mobile-hub-new-chat-mode-dm"
                  className={`flex min-h-[34px] items-center justify-center gap-1.5 rounded-lg text-xs transition-colors cursor-pointer touch-manipulation ${
                    newChatMode === "dm"
                      ? "bg-surface-700/90 font-semibold text-text-bright"
                      : "font-medium text-text-secondary"
                  }`}
                >
                  <MessageSquare className="h-3.5 w-3.5" aria-hidden="true" />
                  <span>Direct Chat</span>
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setNewChatMode("pair");
                    setNewChatPairFirstId(null);
                  }}
                  aria-pressed={newChatMode === "pair"}
                  data-testid="mobile-hub-new-chat-mode-pair"
                  className={`flex min-h-[34px] items-center justify-center gap-1.5 rounded-lg text-xs transition-colors cursor-pointer touch-manipulation ${
                    newChatMode === "pair"
                      ? "bg-surface-700/90 font-semibold text-text-bright"
                      : "font-medium text-text-secondary"
                  }`}
                >
                  <Users className="h-3.5 w-3.5" aria-hidden="true" />
                  <span>Agent Pair</span>
                </button>
              </div>

              {newChatMode === "pair" && (
                <p className="text-xs text-text-muted">
                  {newChatPairFirstId
                    ? `Selected ${peersById.get(newChatPairFirstId)?.title ?? newChatPairFirstId} — now pick the second agent.`
                    : "Pick two agents to open their 1-to-1 conversation."}
                </p>
              )}

              <div className="relative flex items-center">
                <Search className="pointer-events-none absolute left-3 h-4 w-4 text-text-dim" aria-hidden="true" />
                <input
                  type="search"
                  value={newChatSearch}
                  onChange={(e) => setNewChatSearch(e.target.value)}
                  placeholder="Find an agent…"
                  aria-label="Filter agents"
                  data-testid="mobile-hub-new-chat-search"
                  className="h-[40px] w-full rounded-xl border border-surface-700/80 bg-surface-850 pl-9 pr-9 text-[16px] text-text-primary placeholder:text-text-dim outline-none focus:border-brand-500"
                />
                {newChatSearch && (
                  <button
                    type="button"
                    onClick={() => setNewChatSearch("")}
                    aria-label="Clear filter"
                    className="absolute right-1 grid h-8 w-8 place-items-center rounded-lg text-text-muted active:bg-surface-800 cursor-pointer touch-manipulation"
                  >
                    <X className="h-4 w-4" />
                  </button>
                )}
              </div>
            </div>

            <div className="acp-viewport-scroll min-h-0 flex-1 overflow-y-auto px-2.5 py-2 pb-[var(--mobile-home-indicator-pad,max(1rem,calc(env(safe-area-inset-bottom,0px)-12px)))] space-y-0.5">
              {newChatFilteredPeers.length === 0 ? (
                <div className="py-8 text-center text-sm text-text-muted">No matching agents.</div>
              ) : (
                newChatFilteredPeers.map((peer) => {
                  const iconUrl = getAgentIconUrl(peer.tool);
                  const isFirst = newChatPairFirstId === peer.id;
                  return (
                    <button
                      key={peer.id}
                      type="button"
                      onClick={() => {
                        if (newChatMode === "dm") {
                          openChannel({ kind: "dm", peerId: peer.id });
                          return;
                        }
                        if (!newChatPairFirstId) {
                          setNewChatPairFirstId(peer.id);
                          return;
                        }
                        if (newChatPairFirstId === peer.id) {
                          setNewChatPairFirstId(null);
                          return;
                        }
                        openChannel({ kind: "pair", peerA: newChatPairFirstId, peerB: peer.id });
                      }}
                      data-testid={`mobile-hub-picker-agent-${peer.id}`}
                      className={`flex min-h-[54px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors active:bg-surface-800 cursor-pointer touch-manipulation ${
                        isFirst ? "bg-brand-600/18 ring-1 ring-brand-500/45" : "hover:bg-surface-850/60"
                      }`}
                    >
                      <span className="relative flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border border-surface-700/70 bg-surface-850">
                        {iconUrl ? (
                          <img src={iconUrl} alt="" className="h-4.5 w-4.5 rounded-sm object-contain" />
                        ) : (
                          <span
                            className={`flex h-full w-full items-center justify-center rounded-xl border font-mono text-xs font-bold ${senderAvatarToneClass(peer.id)}`}
                          >
                            {senderInitial(peer.title, peer.tool, peer.id)}
                          </span>
                        )}
                        <span
                          className={`absolute -right-0.5 -bottom-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-surface-900 ${statusDotClass(peer.status)}`}
                        />
                      </span>
                      <span className="min-w-0 flex-1">
                        <span className="flex items-center gap-1.5">
                          <span className="truncate text-[14.5px] font-medium text-text-bright">{peer.title}</span>
                          <span className="shrink-0 rounded bg-surface-800 px-1.5 py-[1px] font-mono text-[10px] text-text-dim">
                            {peer.tool}
                          </span>
                        </span>
                        <span className="flex items-center gap-1 truncate text-xs text-text-dim">
                          {peer.branch ? (
                            <>
                              <GitBranch className="h-3 w-3 shrink-0 text-accent-500" aria-hidden="true" />
                              <span className="truncate font-mono">{peer.branch}</span>
                            </>
                          ) : (
                            <span className="truncate capitalize">{peer.status}</span>
                          )}
                        </span>
                      </span>
                      {isFirst ? (
                        <span className="shrink-0 rounded-full bg-brand-500/20 px-2 py-0.5 font-mono text-[11px] font-semibold text-brand-400">
                          Agent 1
                        </span>
                      ) : (
                        <ChevronRight className="h-4 w-4 shrink-0 text-text-dim/60" aria-hidden="true" />
                      )}
                    </button>
                  );
                })
              )}
            </div>
          </section>
        </div>
      )}
    </div>
  );
}

export type { ChannelSelection, EnrichedPeer };
