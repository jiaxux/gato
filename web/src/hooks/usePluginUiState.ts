import { useCallback, useEffect, useRef, useState } from "react";
import { fetchPluginUiState, type PluginUiEntry, type PluginUiNotification } from "../lib/api";
import { reportError, reportInfo, reportOpenLink } from "../lib/toastBus";

// Polls the host's plugin UI-state snapshot on the same 3s cadence as the
// session list, so a session and its plugin slots refresh in the same window
// (no separate, tearing-prone clock). Notifications are point-in-time: each
// arrives once, tracked by its monotonic seq, and is pushed to the toast bus.
const POLL_INTERVAL = 3000;
// While a manual pane action is settling, `poke()` drops the cadence to this so
// the worker's re-pushed state (and the revision bump that clears the action's
// spinner) shows up in well under a second instead of waiting a full 3s tick.
const BOOST_INTERVAL = 500;
// How long a single `poke()` keeps the boosted cadence before reverting. Sized
// to outlast a slow (network / rate-limited) GitHub refresh; the action spinner
// has its own hard timeout, so an over-long boost is bounded regardless.
const BOOST_MS = 15000;

/** Map a plugin notification onto the toast bus. The bus only distinguishes
 *  error vs info, so danger/warn tones surface as errors and the rest as info;
 *  the title and optional body are joined into the single-line toast. */
function toast(n: PluginUiNotification): void {
  const message = n.body ? `${n.title}: ${n.body}` : n.title;
  // A notification carrying an href is a worker `ui.open_url`: render it as a
  // click-to-open toast so the open happens on the user's gesture.
  if (n.href) {
    reportOpenLink(message, n.href);
  } else if (n.tone === "danger" || n.tone === "warn") {
    reportError(message);
  } else {
    reportInfo(message);
  }
}

// A poll faster than this shows no refresh indicator: a background fetch that
// settles in tens of milliseconds would otherwise strobe the indicator on and
// off every cadence. Only a poll slow enough to be worth surfacing (network
// latency, a rate-limited GitHub refresh) crosses the threshold and shows.
const REFRESH_INDICATOR_DELAY = 250;

export function usePluginUiState() {
  const [entries, setEntries] = useState<PluginUiEntry[]>([]);
  const [revisions, setRevisions] = useState<Record<string, Record<string, number>>>({});
  const [isRefreshing, setIsRefreshing] = useState(false);
  // Structural fingerprints so identical consecutive polls (including empty
  // `[]` / `{}` when no plugins are installed) preserve array/object identity
  // and avoid cascading re-renders across AppContent every 3s.
  const entriesFpRef = useRef<string>("[]");
  const revisionsFpRef = useRef<string>("{}");
  // Highest notification seq already toasted. Seeded from the first snapshot so
  // a page load does not replay the whole backlog as fresh toasts.
  const lastNotifySeqRef = useRef<number | null>(null);
  // `poke()` reaches into the running poll loop to run a tick now and boost the
  // cadence. The loop publishes its trigger here; poke is otherwise a no-op
  // (e.g. called before the effect mounts).
  const pokeRef = useRef<() => void>(() => {});

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let slowTimer: ReturnType<typeof setTimeout> | null = null;
    let inFlight = false;
    let boostUntil = 0;

    const isHidden = () => typeof document !== "undefined" && document.visibilityState === "hidden";

    const clearPollTimer = () => {
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
    };

    const apply = (notifications: PluginUiNotification[]) => {
      const maxSeq = notifications.reduce((m, n) => Math.max(m, n.seq), 0);
      const seen = lastNotifySeqRef.current;
      // Seed on the first snapshot, and re-seed when maxSeq drops below the
      // watermark: the ring is in-memory and dies with the daemon, so after a
      // restart seqs start low again. Treat that as a fresh ring and adopt the
      // current backlog as seen rather than filtering every new toast out.
      if (seen === null || maxSeq < seen) {
        lastNotifySeqRef.current = maxSeq;
        return;
      }
      for (const n of notifications) {
        if (n.seq > seen) toast(n);
      }
      lastNotifySeqRef.current = Math.max(seen, maxSeq);
    };

    const scheduleNext = () => {
      if (cancelled || isHidden()) return;
      clearPollTimer();
      const delay = Date.now() < boostUntil ? BOOST_INTERVAL : POLL_INTERVAL;
      timer = setTimeout(() => {
        timer = null;
        void tick();
      }, delay);
    };

    // Recursive setTimeout, not setInterval: the next poll is scheduled only
    // after the current one settles, so requests never overlap and a slow
    // response cannot land after a newer one and roll the dashboard back to
    // stale plugin UI. A failed fetch (null) just skips this round.
    const tick = async () => {
      if (inFlight || cancelled || isHidden()) return;
      inFlight = true;
      // Flip the indicator on only once the poll outlasts the threshold, so a
      // fast fetch never shows it. Cleared in finally whether the fetch
      // succeeds, returns null, or the threshold never fires.
      slowTimer = setTimeout(() => {
        if (!cancelled) setIsRefreshing(true);
      }, REFRESH_INDICATOR_DELAY);
      try {
        const state = await fetchPluginUiState();
        if (cancelled || state === null) return;
        if (state.entries.length === 0) {
          if (entriesFpRef.current !== "[]") {
            entriesFpRef.current = "[]";
            setEntries(state.entries);
          }
        } else {
          const nextEntriesFp = JSON.stringify(state.entries);
          if (nextEntriesFp !== entriesFpRef.current) {
            entriesFpRef.current = nextEntriesFp;
            setEntries(state.entries);
          }
        }
        const nextRevisions = state.revisions ?? {};
        if (Object.keys(nextRevisions).length === 0) {
          if (revisionsFpRef.current !== "{}") {
            revisionsFpRef.current = "{}";
            setRevisions(nextRevisions);
          }
        } else {
          const nextRevisionsFp = JSON.stringify(nextRevisions);
          if (nextRevisionsFp !== revisionsFpRef.current) {
            revisionsFpRef.current = nextRevisionsFp;
            setRevisions(nextRevisions);
          }
        }
        apply(state.notifications);
      } finally {
        if (slowTimer) {
          clearTimeout(slowTimer);
          slowTimer = null;
        }
        inFlight = false;
        if (!cancelled) {
          setIsRefreshing(false);
          scheduleNext();
        }
      }
    };

    pokeRef.current = () => {
      boostUntil = Date.now() + BOOST_MS;
      if (inFlight || isHidden()) return;
      clearPollTimer();
      void tick();
    };

    const onVisibilityChange = () => {
      if (isHidden()) {
        clearPollTimer();
      } else {
        clearPollTimer();
        void tick();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }

    if (!isHidden()) {
      void tick();
    }
    return () => {
      cancelled = true;
      pokeRef.current = () => {};
      clearPollTimer();
      if (slowTimer) clearTimeout(slowTimer);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
    };
  }, []);

  const poke = useCallback(() => pokeRef.current(), []);

  return { entries, revisions, isRefreshing, poke };
}
