import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { fetchChatMessages, type ChatMessage } from "../lib/api";
import {
  AGENT_CHAT_MESSAGES_EVENT,
  AGENT_CHAT_READ_EVENT,
  CHAT_READ_WATERMARKS_STORAGE_KEY,
  computeChannelUnreads,
  loadReadSeqByChannel,
  mergeMessages,
  normalizeChannelKey,
  saveReadSeqByChannel,
} from "../components/agent-chat/helpers";

const POLL_INTERVAL_MS = 12_000;
const MESSAGE_LIMIT = 120;

export interface UseAgentChatUnreadResult {
  unreadCount: number;
  unreadByChannel: Record<string, number>;
  latestMessages: ChatMessage[];
  markChannelRead: (channelId: string) => void;
  markAllRead: () => void;
  refresh: () => void;
}

export function useAgentChatUnread(enabled = true): UseAgentChatUnreadResult {
  const [latestMessages, setLatestMessages] = useState<ChatMessage[]>([]);
  const [readSeqByChannel, setReadSeqByChannel] = useState<Record<string, number>>(() => loadReadSeqByChannel());

  const latestSeqRef = useRef(0);
  const pollInFlightRef = useRef(false);
  const triggerPollRef = useRef<() => void>(() => {});

  // Sync read watermarks across components in the same tab and across tabs.
  useEffect(() => {
    if (typeof window === "undefined") return;

    const handleReadSync = (event: Event) => {
      const detail = (event as CustomEvent<Record<string, number>>).detail;
      if (detail && typeof detail === "object") {
        setReadSeqByChannel((prev) => {
          let changed = false;
          const next: Record<string, number> = { ...prev };
          for (const [rawKey, seq] of Object.entries(detail)) {
            const key = normalizeChannelKey(rawKey);
            if (seq > (next[key] ?? 0)) {
              next[key] = seq;
              changed = true;
            }
          }
          return changed ? next : prev;
        });
      }
    };

    const handleStorage = (event: StorageEvent) => {
      if (event.key !== CHAT_READ_WATERMARKS_STORAGE_KEY) return;
      setReadSeqByChannel(loadReadSeqByChannel());
    };

    const handleMessagesSync = (event: Event) => {
      const detail = (event as CustomEvent<{ messages: ChatMessage[]; latestSeq: number }>).detail;
      if (!detail || !Array.isArray(detail.messages) || detail.messages.length === 0) return;
      if (detail.latestSeq > latestSeqRef.current) {
        latestSeqRef.current = detail.latestSeq;
      }
      setLatestMessages((prev) => mergeMessages(prev, detail.messages));
    };

    window.addEventListener(AGENT_CHAT_READ_EVENT, handleReadSync);
    window.addEventListener("storage", handleStorage);
    window.addEventListener(AGENT_CHAT_MESSAGES_EVENT, handleMessagesSync);

    return () => {
      window.removeEventListener(AGENT_CHAT_READ_EVENT, handleReadSync);
      window.removeEventListener("storage", handleStorage);
      window.removeEventListener(AGENT_CHAT_MESSAGES_EVENT, handleMessagesSync);
    };
  }, []);

  // Poll `/api/chat/messages` gently every 12s while enabled and visible.
  useEffect(() => {
    if (!enabled) {
      triggerPollRef.current = () => {};
      return;
    }

    const controller = new AbortController();
    let cancelled = false;
    let intervalId: number | null = null;

    const isHidden = () => typeof document !== "undefined" && document.hidden;

    const runPoll = () => {
      if (cancelled || pollInFlightRef.current || isHidden()) return;
      pollInFlightRef.current = true;

      void fetchChatMessages({
        sinceSeq: latestSeqRef.current > 0 ? latestSeqRef.current : undefined,
        limit: MESSAGE_LIMIT,
        signal: controller.signal,
      })
        .then((res) => {
          if (cancelled) return;
          if (res.latest_seq > latestSeqRef.current) {
            latestSeqRef.current = res.latest_seq;
          }
          if (res.messages.length > 0) {
            setLatestMessages((prev) => mergeMessages(prev, res.messages));
          }
        })
        .catch(() => {
          // Gentle background badge poll: swallow transient offline errors and retry next tick.
        })
        .finally(() => {
          pollInFlightRef.current = false;
        });
    };

    triggerPollRef.current = runPoll;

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

    const handleVisibilityChange = () => {
      if (cancelled) return;
      if (isHidden()) {
        stopPolling();
      } else {
        startPolling();
        runPoll();
      }
    };

    runPoll();
    startPolling();

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      cancelled = true;
      pollInFlightRef.current = false;
      triggerPollRef.current = () => {};
      stopPolling();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
      controller.abort();
    };
  }, [enabled]);

  const computed = useMemo(
    () => computeChannelUnreads(latestMessages, [], [], readSeqByChannel),
    [latestMessages, readSeqByChannel],
  );

  const readSeqRef = useRef(readSeqByChannel);
  useEffect(() => {
    readSeqRef.current = readSeqByChannel;
  }, [readSeqByChannel]);

  const maxSeqByChannelRef = useRef(computed.maxSeqByChannel);
  useEffect(() => {
    maxSeqByChannelRef.current = computed.maxSeqByChannel;
  }, [computed.maxSeqByChannel]);

  const markChannelRead = useCallback((channelId: string) => {
    const key = normalizeChannelKey(channelId);
    const channelMax = maxSeqByChannelRef.current[key] ?? 0;
    const targetSeq = Math.max(channelMax, key === "all" ? latestSeqRef.current : 0);
    if (targetSeq <= 0) return;

    const current = readSeqRef.current;
    if ((current[key] ?? 0) >= targetSeq) return;
    const next = { ...current, [key]: targetSeq };
    readSeqRef.current = next;
    setReadSeqByChannel(next);
    saveReadSeqByChannel(next);
  }, []);

  const markAllRead = useCallback(() => {
    const globalMax = Math.max(latestSeqRef.current, maxSeqByChannelRef.current.all ?? 0);
    if (globalMax <= 0) return;

    const current = readSeqRef.current;
    let changed = (current.all ?? 0) < globalMax;
    const next: Record<string, number> = { ...current, all: Math.max(current.all ?? 0, globalMax) };
    for (const [key, seq] of Object.entries(maxSeqByChannelRef.current)) {
      if (seq > (next[key] ?? 0)) {
        next[key] = seq;
        changed = true;
      }
    }
    if (!changed) return;
    readSeqRef.current = next;
    setReadSeqByChannel(next);
    saveReadSeqByChannel(next);
  }, []);

  const refresh = useCallback(() => {
    triggerPollRef.current();
  }, []);

  return {
    unreadCount: computed.totalUnread,
    unreadByChannel: computed.unreadByChannel,
    latestMessages,
    markChannelRead,
    markAllRead,
    refresh,
  };
}
