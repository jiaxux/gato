import { useCallback, useEffect, useMemo, useRef, useState, type ReactElement } from "react";
import {
  CheckCheck,
  ChevronDown,
  ChevronRight,
  GitBranch,
  Hash,
  MessageSquare,
  RefreshCw,
  Search,
  Sparkles,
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
  buildThreadIndex,
  channelKeyFor,
  computeChannelUnreads,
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
  DisplayChatMessage,
  EnrichedPeer,
  OptimisticChatMessage,
  ReplyContext,
} from "./types";

const POLL_INTERVAL_MS = 3000;
const MESSAGE_LIMIT = 120;

export interface MobileAgentHubProps {
  sessions: SessionResponse[];
  selectedSessionId?: string | null;
  onJumpToSession?: (sessionId: string) => void;
  onChannelOpenChange?: (inChannel: boolean) => void;
  unreadState?: UseAgentChatUnreadResult;
  readOnly?: boolean;
  onClose?: () => void;
}

export function MobileAgentHub({
  sessions,
  selectedSessionId = null,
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

  const [activeChannel, setActiveChannel] = useState<ChannelSelection | null>(null);
  const [openThreadRootSeq, setOpenThreadRootSeq] = useState<number | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [showInactivePeers, setShowInactivePeers] = useState(false);
  const [refreshNonce, setRefreshNonce] = useState(0);

  // Composer state
  const [draft, setDraft] = useState("");
  const [composerKind, setComposerKind] = useState<"ask" | "message">("ask");
  const [forceBroadcast, setForceBroadcast] = useState(false);
  const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
  const [replyTargetId, setReplyTargetId] = useState<string | null>(null);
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
    activeChannelRef.current = activeChannel;
  }, [activeChannel]);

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
        for (const [k, seq] of Object.entries(detail)) {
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

  const applyBackendPeers = useCallback((nextPeers: ChatPeerSummary[]) => {
    const fp = JSON.stringify(nextPeers);
    if (fp === peersFpRef.current) return;
    peersFpRef.current = fp;
    setBackendPeers(nextPeers);
  }, []);

  const markChannelReadSeq = useCallback((channelKey: string, seq: number) => {
    if (seq <= 0) return;
    const current = readSeqRef.current;
    if ((current[channelKey] ?? 0) >= seq) {
      unreadStateRef.current?.markChannelRead(channelKey);
      return;
    }
    const next = { ...current, [channelKey]: seq };
    readSeqRef.current = next;
    setReadSeqByChannel(next);
    saveReadSeqByChannel(next);
    unreadStateRef.current?.markChannelRead(channelKey);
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
      for (const m of allMsgs) {
        if (m.seq <= 0) continue;
        if (ch.kind === "all") {
          if (m.seq > maxSeq) maxSeq = m.seq;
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

  // Derived peer, group, and unread structures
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

  // Directory search & inactive collapsing (crucial when user has many stopped/error sessions)
  const normalizedSearch = searchQuery.trim().toLowerCase();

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

    // If all sessions are stopped/error and none have chat history yet, show them directly instead of hiding everything.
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

  const showAllAgentsRow =
    !normalizedSearch || "all-agents".includes(normalizedSearch) || "broadcast".includes(normalizedSearch);

  // Drill-in channel messages (server + optimistic)
  const channelMessages = useMemo<DisplayChatMessage[]>(() => {
    if (!activeChannel) return [];
    const combined: DisplayChatMessage[] = [...messages, ...optimisticMessages];
    return filterMessagesForChannel(combined, activeChannel, peers, false);
  }, [activeChannel, messages, optimisticMessages, peers]);

  const selectedDmPeer = useMemo(
    () => (activeChannel?.kind === "dm" ? (peersById.get(activeChannel.peerId) ?? null) : null),
    [activeChannel, peersById],
  );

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
        composerKind,
        forceBroadcast,
      }),
    [activeChannel, composerKind, draft, forceBroadcast, peers, replyContext, replyTargetId],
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

  // Actions
  const openChannel = useCallback(
    (channel: ChannelSelection) => {
      setActiveChannel(channel);
      setOpenThreadRootSeq(null);
      setReplyContext(null);
      setReplyTargetId(null);
      setForceBroadcast(false);
      setFeedback(null);
      onChannelOpenChange?.(true);

      const key = channelKeyFor(channel);
      const channelMax = unreadComputed.maxSeqByChannel[key] ?? 0;
      const targetSeq = Math.max(channelMax, key === "all" ? latestSeqRef.current : 0);
      if (targetSeq > 0) {
        markChannelReadSeq(key, targetSeq);
      }
    },
    [markChannelReadSeq, onChannelOpenChange, unreadComputed.maxSeqByChannel],
  );

  const handleBackToDirectory = useCallback(() => {
    setActiveChannel(null);
    setOpenThreadRootSeq(null);
    setReplyContext(null);
    setReplyTargetId(null);
    setForceBroadcast(false);
    setFeedback(null);
    onChannelOpenChange?.(false);
  }, [onChannelOpenChange]);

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

    // Direct route (1 or more targets from DM or @mentions)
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
      const targetId =
        targetMessage.from_id !== "human"
          ? targetMessage.from_id
          : (targetMessage.to_id ?? (activeChannel?.kind === "dm" ? activeChannel.peerId : ""));
      const targetTitle = (targetId ? peersById.get(targetId)?.title : undefined) ?? formatSenderName(targetMessage);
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
    [activeChannel, executeOptimisticSend, peersById, readOnly],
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
  const activeChannelKey = activeChannel ? channelKeyFor(activeChannel) : null;
  const currentChannelUnread = activeChannelKey ? (unreadComputed.unreadByChannel[activeChannelKey] ?? 0) : 0;
  const otherUnreadCount = Math.max(0, totalUnread - currentChannelUnread);

  // Drill-In Channel View
  if (activeChannel !== null) {
    return (
      <div
        className="flex h-full min-h-0 flex-1 flex-col overflow-hidden bg-surface-900 text-text-primary"
        data-testid="mobile-agent-hub-channel"
      >
        <MobileChatTimeline
          channel={activeChannel}
          selectedDmPeer={selectedDmPeer}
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

  // Slack iOS Channel & DM Directory View
  const allUnread = unreadComputed.unreadByChannel.all ?? 0;
  const allLatestMsg = unreadComputed.latestMessageByChannel.get("all");

  const renderPeerRow = (peer: EnrichedPeer) => {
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
        key={peer.id}
        type="button"
        onClick={() => openChannel({ kind: "dm", peerId: peer.id })}
        data-testid={`mobile-hub-dm-${peer.id}`}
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
              <span className="sr-only" />
            )}
          </span>
        </span>
      </button>
    );
  };

  return (
    <div
      className="flex h-full min-h-0 flex-1 flex-col overflow-hidden bg-surface-900 text-text-primary"
      data-testid="mobile-agent-hub"
    >
      {/* Top Slack iOS Hub Header */}
      <header className="shrink-0 border-b border-surface-700/60 bg-surface-900 px-4 pt-2.5 pb-3">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2.5">
            <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-xl bg-brand-600/20 text-brand-400 ring-1 ring-brand-500/30">
              <Sparkles className="h-4 w-4" aria-hidden="true" />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h1 className="truncate text-[19px] font-bold tracking-tight text-text-bright">Hub</h1>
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
              aria-label="Refresh hub"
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

        {/* Quick Search / Filter Pill (16px to prevent iOS auto-zoom) */}
        <div className="relative mt-2.5 flex items-center">
          <Search className="pointer-events-none absolute left-3.5 h-4 w-4 text-text-dim" aria-hidden="true" />
          <input
            type="search"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="Jump to channel or agent…"
            aria-label="Filter channels and direct messages"
            data-testid="mobile-hub-search"
            className="h-[44px] w-full rounded-xl border border-surface-700/80 bg-surface-850 pl-10 pr-10 text-[16px] text-text-primary placeholder:text-text-dim outline-none transition-colors focus:border-brand-500"
          />
          {searchQuery && (
            <button
              type="button"
              onClick={() => setSearchQuery("")}
              aria-label="Clear search"
              className="absolute right-1 grid h-9 w-9 place-items-center rounded-lg text-text-muted active:bg-surface-800 cursor-pointer touch-manipulation"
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

      {/* Scrollable Channels & Direct Messages Directory */}
      <div
        onTouchStart={(e) => handleTouchDismissStart(directoryTouchDismissRef.current, e.touches[0]?.clientY)}
        onTouchMove={(e) => handleTouchDismissMove(directoryTouchDismissRef.current, e.touches[0]?.clientY)}
        onTouchEnd={() => handleTouchDismissEnd(directoryTouchDismissRef.current)}
        onTouchCancel={() => handleTouchDismissEnd(directoryTouchDismissRef.current)}
        className={`acp-viewport-scroll min-h-0 flex-1 overflow-y-auto px-2.5 pt-3 space-y-5 ${
          onClose
            ? "pb-[var(--mobile-home-indicator-pad,max(0.75rem,calc(env(safe-area-inset-bottom,0px)-16px)))]"
            : "pb-3"
        }`}
        data-testid="mobile-hub-directory"
      >
        {/* Channels Section */}
        {(showAllAgentsRow || filteredGroups.length > 0) && (
          <section aria-label="Channels">
            <div className="px-3 pb-1.5 text-[11px] font-semibold uppercase tracking-wider text-text-dim">Channels</div>
            <div className="space-y-1">
              {showAllAgentsRow && (
                <button
                  type="button"
                  onClick={() => openChannel({ kind: "all" })}
                  data-testid="mobile-hub-channel-all"
                  className="flex min-h-[58px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors hover:bg-surface-850/50 active:bg-surface-800 cursor-pointer touch-manipulation"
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
                    className="flex min-h-[54px] w-full items-center gap-3 rounded-xl px-3 py-2 text-left transition-colors hover:bg-surface-850/50 active:bg-surface-800 cursor-pointer touch-manipulation"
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
            </div>
          </section>
        )}

        {/* Direct Messages Section */}
        <section aria-label="Direct Messages">
          <div className="flex items-center justify-between px-3 pb-1.5">
            <span className="text-[11px] font-semibold uppercase tracking-wider text-text-dim">Direct Messages</span>
            <span className="font-mono text-[11px] text-text-dim">{visiblePeers.length}</span>
          </div>

          {visiblePeers.length === 0 ? (
            <div className="px-4 py-8 text-center space-y-1.5">
              <MessageSquare className="mx-auto h-6 w-6 text-text-dim/60" aria-hidden="true" />
              <p className="text-sm text-text-muted">
                {peers.length === 0 ? "No active agents yet." : "No matching channels or agents."}
              </p>
            </div>
          ) : (
            <div className="space-y-0.5">{visiblePeers.map(renderPeerRow)}</div>
          )}

          {/* Collapsible Offline / Error Peers (keeps directory crisp with large session fleets) */}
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
                <div className="mt-1 space-y-0.5 opacity-85">{collapsedInactivePeers.map(renderPeerRow)}</div>
              )}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}

export type { ChannelSelection, EnrichedPeer };
