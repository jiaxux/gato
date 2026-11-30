import { useCallback, useEffect, useRef, useState } from "react";
import type { SessionResponse } from "../lib/types";
import { fetchSessions, type SessionsEnvelope } from "../lib/api";
import { setServerDown } from "../lib/connectionState";

const POLL_INTERVAL = 3000;
// How long after a local drag we treat the client's ordering as
// authoritative. The PUT typically lands in <1s and the poll runs
// every 3s, so 4s is comfortably above both. Past this window the
// server's value wins again, which is how a remote drag on another
// device propagates back to us.
const LOCAL_ORDERING_WINDOW_MS = 4000;

export function useSessions() {
  const [sessions, setSessions] = useState<SessionResponse[]>([]);
  const [workspaceOrdering, setWorkspaceOrdering] = useState<string[]>([]);
  const [error, setError] = useState(false);
  // True once the first fetch attempt resolves (success or failure). Lets
  // callers distinguish "still loading" from "list confirmed empty / no
  // such session," which matters for refresh on `/session/<id>` where an
  // empty `sessions` array during initial paint otherwise indistinguishably
  // collapses to the dashboard fallback. See #1351.
  const [loaded, setLoaded] = useState(false);
  const intervalRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const lastLocalOrderingAtRef = useRef<number>(0);
  const sessionCacheRef = useRef<Map<string, { fp: string; item: SessionResponse }>>(new Map());
  const prevSessionsRef = useRef<SessionResponse[]>([]);
  const lastOrderingFpRef = useRef<string>("");
  const requestIdRef = useRef<number>(0);
  const pollInFlightRef = useRef<boolean>(false);

  // Evict only the mutated session's structural-sharing entry (or all when
  // omitted) so the N-1 unchanged sessions keep their object identities across
  // the next poll instead of re-rendering every memoized sidebar row.
  const invalidateSessionCache = useCallback((id?: string) => {
    if (id === undefined) {
      sessionCacheRef.current.clear();
    } else {
      sessionCacheRef.current.delete(id);
    }
    prevSessionsRef.current = [];
  }, []);

  const injectSession = useCallback(
    (session: SessionResponse) => {
      invalidateSessionCache(session.id);
      setSessions((prev) => {
        if (prev.some((s) => s.id === session.id)) return prev;
        return [session, ...prev];
      });
    },
    [invalidateSessionCache],
  );

  const markLocalOrderingUpdate = useCallback(() => {
    lastLocalOrderingAtRef.current = Date.now();
    lastOrderingFpRef.current = "";
  }, []);

  const applyResult = useCallback((data: SessionsEnvelope | null) => {
    if (data !== null) {
      // Structural sharing per session row: unchanged rows preserve their
      // exact object reference (preventing memoized sidebar rows from
      // re-rendering), and if the whole list is unchanged the array reference
      // itself is preserved so downstream memos/effects bail out completely.
      const prevCache = sessionCacheRef.current;
      const prevList = prevSessionsRef.current;
      const nextCache = new Map<string, { fp: string; item: SessionResponse }>();
      const reconciled: SessionResponse[] = new Array(data.sessions.length);
      let anyChanged = data.sessions.length !== prevList.length;

      for (let i = 0; i < data.sessions.length; i++) {
        const incoming = data.sessions[i]!;
        const fp = JSON.stringify(incoming);
        const cached = prevCache.get(incoming.id);
        const item = cached && cached.fp === fp ? cached.item : incoming;
        reconciled[i] = item;
        nextCache.set(incoming.id, { fp, item });
        if (!anyChanged && prevList[i] !== item) {
          anyChanged = true;
        }
      }

      sessionCacheRef.current = nextCache;
      if (anyChanged) {
        prevSessionsRef.current = reconciled;
        setSessions(reconciled);
      }

      // Drop the server's ordering while a recent local drag is still
      // settling. Without this guard, a poll that fires between our
      // optimistic setState and the PUT landing can read the file in
      // its pre-drag state and revert the row to its old slot.
      if (Date.now() - lastLocalOrderingAtRef.current > LOCAL_ORDERING_WINDOW_MS) {
        const orderingFp = JSON.stringify(data.workspace_ordering);
        if (orderingFp !== lastOrderingFpRef.current) {
          lastOrderingFpRef.current = orderingFp;
          setWorkspaceOrdering(data.workspace_ordering);
        }
      }
      setError(false);
      setServerDown(false);
    } else {
      setError(true);
      setServerDown(true);
    }
    setLoaded(true);
  }, []);

  const runFetch = useCallback(
    async (force: boolean) => {
      if (!force && pollInFlightRef.current) return;
      const reqId = ++requestIdRef.current;
      pollInFlightRef.current = true;
      try {
        const data = await fetchSessions();
        if (reqId !== requestIdRef.current) return;
        applyResult(data);
      } finally {
        if (reqId === requestIdRef.current) {
          pollInFlightRef.current = false;
        }
      }
    },
    [applyResult],
  );

  const refresh = useCallback(async () => {
    await runFetch(true);
  }, [runFetch]);

  useEffect(() => {
    const isHidden = () => typeof document !== "undefined" && document.visibilityState === "hidden";

    const stopPolling = () => {
      if (intervalRef.current) {
        clearInterval(intervalRef.current);
        intervalRef.current = null;
      }
    };

    const startPolling = () => {
      if (intervalRef.current || isHidden()) return;
      intervalRef.current = setInterval(() => {
        if (isHidden()) {
          stopPolling();
          return;
        }
        void runFetch(false);
      }, POLL_INTERVAL);
    };

    void runFetch(true);
    startPolling();

    const onVisChange = () => {
      if (isHidden()) {
        // Fully stop the timer while backgrounded (screen locked / app switched)
        // so the iOS PWA wakes zero times in the background.
        stopPolling();
      } else {
        startPolling();
        void runFetch(false);
      }
    };

    const onWake = () => {
      if (isHidden()) return;
      startPolling();
      void runFetch(false);
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisChange);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("pageshow", onWake);
      window.addEventListener("online", onWake);
    }

    return () => {
      // Invalidate any in-flight request so unmounted cleanup doesn't apply.
      requestIdRef.current += 1;
      pollInFlightRef.current = false;
      stopPolling();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisChange);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("pageshow", onWake);
        window.removeEventListener("online", onWake);
      }
    };
  }, [runFetch]);

  const setSessionStatus = useCallback(
    (id: string, status: SessionResponse["status"]) => {
      invalidateSessionCache(id);
      setSessions((prev) => {
        const idx = prev.findIndex((s) => s.id === id);
        if (idx === -1 || prev[idx]!.status === status) return prev;
        const next = prev.slice();
        next[idx] = { ...prev[idx]!, status };
        return next;
      });
    },
    [invalidateSessionCache],
  );

  // Replace a single session with a fresh server snapshot (e.g. the response
  // from a trash/restore/archive PATCH) so the UI re-buckets immediately
  // instead of waiting for the next poll. No-op if the id isn't present.
  // See #2489.
  const applySession = useCallback(
    (session: SessionResponse) => {
      invalidateSessionCache(session.id);
      setSessions((prev) => {
        const idx = prev.findIndex((s) => s.id === session.id);
        if (idx === -1) return prev;
        const next = prev.slice();
        next[idx] = session;
        return next;
      });
    },
    [invalidateSessionCache],
  );

  return {
    sessions,
    workspaceOrdering,
    setWorkspaceOrdering,
    markLocalOrderingUpdate,
    error,
    loaded,
    refresh,
    injectSession,
    setSessionStatus,
    applySession,
  };
}
