// Lightweight module-level ACP state cache, sibling subscriptions, and cleanup
// hooks. Kept separate from `hooks/useAcpSession.ts` (and using ONLY type-only
// imports from `lib/acpTypes.ts`) so `App.tsx`, `BackgroundAgentsPanel`, and
// cleanup callers never pull the heavy ACP hook + reducer into the initial
// cold-start entry chunk.

import { useCallback, useSyncExternalStore } from "react";
import { clearScrollState } from "./acpScrollState";
import { clearQueueCount, STORAGE_KEY_PREFIX } from "./acpStateStorage";
import type { AcpState, BackgroundAgent } from "./acpTypes";

export const STATE_CACHE_CAP = 32;

export const stateCache = new Map<string, AcpState>();

// Cleanup hooks registered by sibling modules that hold module-level maps keyed
// by session/toolCall id (e.g. StructuredView's toolCallTimestamp map, shared
// highlight cache). Fired when `clearAcpCache()` drops everything.
const cacheCleanupCallbacks = new Set<() => void>();

export function registerAcpCacheCleanup(cb: () => void): () => void {
  cacheCleanupCallbacks.add(cb);
  return () => {
    cacheCleanupCallbacks.delete(cb);
  };
}

// Cancelers registered by `hooks/useAcpSession.ts` to cancel pending debounced
// localStorage writes when `clearAcpCache` runs.
const persistCancelers = new Set<(sessionId?: string) => void>();

export function registerAcpPersistCanceler(cb: (sessionId?: string) => void): () => void {
  persistCancelers.add(cb);
  return () => {
    persistCancelers.delete(cb);
  };
}

// Lightweight per-session subscription over `stateCache` so sibling components
// (e.g. BackgroundAgentsPanel in a sibling Dock) read derived ACP state without
// opening a second WebSocket.
const stateListeners = new Map<string, Set<() => void>>();

export function notifyAcpStateListeners(sessionId?: string): void {
  if (sessionId === undefined) {
    for (const set of stateListeners.values()) {
      for (const cb of set) cb();
    }
    return;
  }
  const set = stateListeners.get(sessionId);
  if (!set) return;
  for (const cb of set) cb();
}

/** Subscribe to ACP-state changes for `sessionId`. Returns an unsubscribe. */
export function subscribeAcpState(sessionId: string, cb: () => void): () => void {
  let set = stateListeners.get(sessionId);
  if (!set) {
    set = new Set();
    stateListeners.set(sessionId, set);
  }
  set.add(cb);
  return () => {
    const s = stateListeners.get(sessionId);
    if (!s) return;
    s.delete(cb);
    if (s.size === 0) stateListeners.delete(sessionId);
  };
}

/** Non-mutating peek at cached state (no LRU touch; safe in getSnapshot). */
export function peekAcpState(sessionId: string): AcpState | undefined {
  return stateCache.get(sessionId);
}

const EMPTY_BACKGROUND_AGENTS: BackgroundAgent[] = [];

/** Read the live background-agents list for a session. Sibling-safe (no
 *  extra WebSocket); reuses the single subscription <StructuredView>
 *  already holds. Re-renders only when the list reference changes. */
export function useBackgroundAgents(sessionId: string | null): BackgroundAgent[] {
  const subscribe = useCallback(
    (cb: () => void) => (sessionId ? subscribeAcpState(sessionId, cb) : () => {}),
    [sessionId],
  );
  const getSnapshot = useCallback(
    () =>
      sessionId ? (peekAcpState(sessionId)?.backgroundAgents ?? EMPTY_BACKGROUND_AGENTS) : EMPTY_BACKGROUND_AGENTS,
    [sessionId],
  );
  return useSyncExternalStore(subscribe, getSnapshot);
}

export function dropPersistedState(sessionId: string): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.removeItem(STORAGE_KEY_PREFIX + sessionId);
  } catch {
    // ignore
  }
}

export function dropAllPersistedState(): void {
  if (typeof window === "undefined") return;
  try {
    const toRemove: string[] = [];
    for (let i = 0; i < window.localStorage.length; i++) {
      const k = window.localStorage.key(i);
      if (k && k.startsWith(STORAGE_KEY_PREFIX)) toRemove.push(k);
    }
    for (const k of toRemove) window.localStorage.removeItem(k);
  } catch {
    // ignore
  }
}

/** Drop a session's cached state (or the entire cache when called with no
 *  argument). Notifies sibling `useBackgroundAgents` subscribers and removes
 *  persisted state, queue metadata, and scroll state. */
export function clearAcpCache(sessionId?: string): void {
  for (const cancel of persistCancelers) cancel(sessionId);
  if (sessionId === undefined) {
    stateCache.clear();
    dropAllPersistedState();
    clearQueueCount();
    clearScrollState();
    for (const cb of cacheCleanupCallbacks) cb();
    notifyAcpStateListeners();
  } else {
    stateCache.delete(sessionId);
    dropPersistedState(sessionId);
    clearQueueCount(sessionId);
    clearScrollState(sessionId);
    notifyAcpStateListeners(sessionId);
  }
}
