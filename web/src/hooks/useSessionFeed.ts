import { useCallback, useEffect, useRef, useState } from "react";

import { fetchSessionFeed } from "../lib/api";
import { mergeFeedPage, type FeedState } from "../lib/chatFeed";

/** Poll cadence while the agent is producing output, and while it is not. */
const ACTIVE_POLL_MS = 1200;
const IDLE_POLL_MS = 4000;
const PAGE = 60;

export interface SessionFeed {
  /** `null` until the first response; `false` when the session has no feed. */
  supported: boolean | null;
  feed: FeedState | null;
  /** True while the last request failed; the held feed stays on screen. */
  offline: boolean;
  loadingOlder: boolean;
  loadOlder: () => void;
  /** Fetch now instead of waiting for the next poll (after sending). */
  refresh: () => void;
}

/** Keep the newest part of a session's chat feed in sync by polling, and page
 *  backwards on demand. Polls only while `enabled` and the tab is visible.
 *  State is per mount: key the calling component by session. */
export function useSessionFeed(sessionId: string, enabled: boolean, active: boolean): SessionFeed {
  const [supported, setSupported] = useState<boolean | null>(null);
  const [feed, setFeed] = useState<FeedState | null>(null);
  const [offline, setOffline] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const feedRef = useRef<FeedState | null>(null);
  const wake = useRef<() => void>(() => {});
  const activeRef = useRef(active);

  const apply = useCallback((next: FeedState | null) => {
    feedRef.current = next;
    setFeed(next);
  }, []);

  // A status change is the cheapest hint that there is something new.
  // Declared before the polling effect so on mount (and on sessionId/enabled
  // resets, after cleanup resets `wake`) `wake.current` is a no-op and does
  // not queue a duplicate poll behind the initial fetch.
  useEffect(() => {
    activeRef.current = active;
    wake.current();
  }, [active]);

  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let running = false;
    let again = false;

    const poll = async () => {
      if (running) {
        again = true;
        return;
      }
      running = true;
      clearTimeout(timer);
      try {
        const held = feedRef.current;
        // Re-request the last held item: an activity can still gain tools.
        const from = held && held.items.length > 0 ? held.start + held.items.length - 1 : undefined;
        let page = await fetchSessionFeed(
          sessionId,
          from === undefined ? { limit: PAGE } : { from },
          controller.signal,
        );
        // A new conversation (`/clear`) or a rewound one: start from its tail.
        if (page && held && (page.conversation !== held.conversation || page.total < held.start + held.items.length)) {
          page = await fetchSessionFeed(sessionId, { limit: PAGE }, controller.signal);
          apply(null);
        }
        if (controller.signal.aborted) return;
        setOffline(false);
        setSupported(page !== null);
        apply(page ? mergeFeedPage(feedRef.current, page) : null);
      } catch {
        if (controller.signal.aborted) return;
        setOffline(true);
      } finally {
        running = false;
      }
      if (controller.signal.aborted) return;
      if (again) {
        again = false;
        void poll();
      } else if (!document.hidden) {
        timer = setTimeout(poll, activeRef.current ? ACTIVE_POLL_MS : IDLE_POLL_MS);
      }
    };

    wake.current = () => void poll();
    const onVisibility = () => {
      if (!document.hidden) void poll();
    };
    document.addEventListener("visibilitychange", onVisibility);
    void poll();
    return () => {
      controller.abort();
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
      wake.current = () => {};
    };
  }, [sessionId, enabled, apply]);

  const loadOlder = useCallback(() => {
    const held = feedRef.current;
    if (!held || held.start === 0 || loadingOlder) return;
    setLoadingOlder(true);
    fetchSessionFeed(sessionId, { before: held.start, limit: PAGE })
      .then((page) => {
        // Polls may have extended the feed meanwhile; a replaced one no longer
        // connects to this page.
        const current = feedRef.current;
        if (page && current && current.conversation === page.conversation && current.start === held.start) {
          apply(mergeFeedPage(current, { ...page, total: current.total, permission: current.permission }));
        }
      })
      .catch(() => {})
      .finally(() => setLoadingOlder(false));
  }, [sessionId, loadingOlder, apply]);

  const refresh = useCallback(() => wake.current(), []);

  return { supported, feed, offline, loadingOlder, loadOlder, refresh };
}
