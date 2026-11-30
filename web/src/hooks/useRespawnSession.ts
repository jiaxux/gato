import { useEffect, useRef, useState } from "react";

export type RespawnState = "idle" | "retrying" | "ok" | "failed";

interface RespawnSnapshot {
  sessionId: string;
  resetKey: string | null;
  /** Bumped every time an incident or session ends, so a request that outlives
   *  its incident/session can be told apart from the next one even when both
   *  share a resetKey (e.g. `null` or `"unknown"`). */
  incident: number;
  state: RespawnState;
  error: string | null;
}

/** Shared respawn machine for the structured-view recovery banners.
 *  POSTs to `/acp/spawn` (which re-runs the ACP handshake) and tracks the
 *  idle/retrying/ok/failed lifecycle. A fresh `AcpSessionAssigned` or a
 *  `UserPromptSent` clears the recovery banners on the reducer side
 *  (`applyNewTurnResets` and the `AcpSessionAssigned` arm null the
 *  worker-stopped, startup-error, and rate-limit state), so callers only
 *  need to fire `respawn` and reflect `state`/`error`. Extracted so the
 *  WorkerStopped, StartupError, and compat-failure screens share one
 *  implementation instead of three copies. `resetKey` lets callers scope
 *  status to one recovery incident, e.g. a specific rate-limit reset time,
 *  without one render of stale ok or failed state. See #2109.
 *
 *  Any `sessionId` or `resetKey` change ends the incident and drops its stored
 *  status; null additionally means no incident is active. Callers whose key is
 *  not unique per incident (a rate limit with no reported reset keys on a
 *  literal, #3152) rely on that to keep one incident's ok/failed out of the next. */
export function useRespawnSession(sessionId: string, resetKey: string | null = null) {
  const [snapshot, setSnapshot] = useState<RespawnSnapshot>({
    sessionId,
    resetKey,
    incident: 0,
    state: "idle",
    error: null,
  });
  const mountedRef = useRef(true);
  const inFlightIncidentRef = useRef<number | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
      abortRef.current = null;
    };
  }, []);

  useEffect(() => {
    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
    };
  }, [sessionId, resetKey]);

  // Drop a stored status once the session or incident it belongs to is over.
  // Adjusting during render (React's documented pattern for resetting state on
  // a prop change) avoids an extra commit and clears immediately.
  if (sessionId !== snapshot.sessionId || resetKey !== snapshot.resetKey) {
    setSnapshot({ sessionId, resetKey, incident: snapshot.incident + 1, state: "idle", error: null });
  }
  const isCurrent = snapshot.sessionId === sessionId && snapshot.resetKey === resetKey;
  const state = isCurrent ? snapshot.state : "idle";
  const error = isCurrent ? snapshot.error : null;

  const respawn = async (): Promise<boolean> => {
    const activeSessionId = sessionId;
    const activeResetKey = resetKey;
    const activeIncident = isCurrent ? snapshot.incident : snapshot.incident + 1;
    // Double-submit guard for the active incident.
    if (inFlightIncidentRef.current === activeIncident) return false;
    inFlightIncidentRef.current = activeIncident;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    // A request can outlive the session or incident it was started for. Its
    // late completion must not write into the new incident/session.
    const settle = (nextState: RespawnState, nextError: string | null) => {
      if (!mountedRef.current) return;
      setSnapshot((prev) =>
        prev.incident === activeIncident && prev.sessionId === activeSessionId
          ? { sessionId: activeSessionId, resetKey: activeResetKey, incident: activeIncident, state: nextState, error: nextError }
          : prev,
      );
    };
    settle("retrying", null);
    try {
      const res = await fetch(`/api/sessions/${encodeURIComponent(activeSessionId)}/acp/spawn`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({}),
        signal: controller.signal,
      });
      if (controller.signal.aborted) return false;
      if (res.ok) {
        settle("ok", null);
        return true;
      }
      const detail = (await res.text().catch(() => "")).slice(0, 200);
      if (controller.signal.aborted) return false;
      settle("failed", `Server returned ${res.status}. ${detail}`.trim());
      return false;
    } catch (e) {
      if (controller.signal.aborted) return false;
      settle("failed", e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      if (inFlightIncidentRef.current === activeIncident) {
        inFlightIncidentRef.current = null;
      }
      if (abortRef.current === controller) {
        abortRef.current = null;
      }
    }
  };

  return { state, error, respawn };
}
