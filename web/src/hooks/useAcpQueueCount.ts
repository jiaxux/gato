// Sidebar "N queued" badge data source. Mirrors useHasDraftForSessions
// (acpDrafts.ts) but returns the SUM of queued-prompt counts across
// the given session ids, so a workspace row reflects pending follow-ups
// for any of its sessions. Backed by the acp-state storage pub/sub;
// re-renders the caller only when the relevant counts change.

import { useCallback, useMemo, useSyncExternalStore } from "react";

import { getQueuedCount, subscribeAcpState } from "../lib/acpStateStorage";

function getServerQueuedCount(): number {
  return 0;
}

// Returns the total number of queued structured view follow-up prompts across the
// given session ids. Re-renders the caller only when one of THESE ids'
// counts changes, not on every acp-state write anywhere in the app.
export function useQueuedCountForSessions(sessionIds: readonly string[]): number {
  // Stable join key so getSnapshot returns the same primitive across
  // renders unless the relevant counts actually change; otherwise
  // useSyncExternalStore would tear under React 18's strict checks.
  const ids = sessionIds.join("|");
  const idList = useMemo(() => (ids ? ids.split("|").filter(Boolean) : []), [ids]);
  const subscribe = useMemo(() => {
    const filter = new Set(idList);
    return (cb: () => void) => subscribeAcpState(cb, filter);
  }, [idList]);
  const getSnapshot = useCallback(() => {
    let total = 0;
    for (const id of idList) total += getQueuedCount(id);
    return total;
  }, [idList]);
  return useSyncExternalStore(subscribe, getSnapshot, getServerQueuedCount);
}
