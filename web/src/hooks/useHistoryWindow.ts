import { useCallback, useMemo, useState } from "react";

import type { ActivityRow } from "../lib/acpTypes";
import {
  DEFAULT_HISTORY_WINDOW,
  HISTORY_WINDOW_STEP,
  findLastClearedIndex,
  historyWindow,
  setCachedLastClearedIndex,
} from "../lib/acpHistoryWindow";

export interface HistoryWindowState {
  /** The recent slice of `activity` to render. */
  windowedActivity: ActivityRow[];
  /** True when older rows remain that "Load earlier" would reveal. */
  canLoadEarlier: boolean;
  /** Reveal an additional chunk of older history. */
  loadEarlier: () => void;
}

interface WindowAnchorState {
  sessionId: string;
  /** Initial non-zero activity length captured for this session (or lowered on
   *  retention shrink). Live appends above this length expand `visibleRows`
   *  purely via arithmetic during render — eliminating synchronous render-phase
   *  setState double-renders on every appended row. */
  baseLen: number | null;
  /** Extra rows revealed by explicit `loadEarlier()` calls. */
  extraRows: number;
}

/**
 * Window the structured-view transcript to its most recent rows so a
 * long session does not block first paint, growing on demand via
 * `loadEarlier`. The visible window resets to recent whenever
 * `sessionId` changes (adjust-state-on-prop-change, no effect, per the
 * react-you-might-not-need-an-effect lint). See #2144.
 *
 * The window grows by however many rows are added after first paint
 * (live turns appended at the tail, or an older page prepended at the
 * head) so rows already on screen stay put. Without this the end-anchored
 * `length - visibleRows` start would slide forward on every new turn and
 * fold visible older rows back behind "Load earlier". See #2236.
 */
export function useHistoryWindow(
  sessionId: string,
  activity: ActivityRow[],
  showClearedTurns: boolean,
): HistoryWindowState {
  const [anchor, setAnchor] = useState<WindowAnchorState>(() => ({
    sessionId,
    baseLen: activity.length > 0 ? activity.length : null,
    extraRows: 0,
  }));

  let effectiveBaseLen = anchor.baseLen;
  let effectiveExtraRows = anchor.extraRows;
  if (anchor.sessionId !== sessionId) {
    effectiveBaseLen = activity.length > 0 ? activity.length : null;
    effectiveExtraRows = 0;
    setAnchor({ sessionId, baseLen: effectiveBaseLen, extraRows: 0 });
  } else if (anchor.baseLen === null && activity.length > 0) {
    effectiveBaseLen = activity.length;
    setAnchor((prev) => (prev.sessionId === sessionId && prev.baseLen === null ? { ...prev, baseLen: activity.length } : prev));
  } else if (anchor.baseLen !== null && activity.length < anchor.baseLen) {
    // Rare retention trim: lower the base length so subsequent growth resumes cleanly.
    effectiveBaseLen = activity.length;
    setAnchor((prev) =>
      prev.sessionId === sessionId && prev.baseLen !== null && activity.length < prev.baseLen
        ? { ...prev, baseLen: activity.length }
        : prev,
    );
  }

  // Derive the effective window size arithmetically on every append (zero
  // render-phase setState calls and zero double-renders during streaming).
  const growth = effectiveBaseLen !== null && activity.length > effectiveBaseLen ? activity.length - effectiveBaseLen : 0;
  const visibleRows = DEFAULT_HISTORY_WINDOW + effectiveExtraRows + growth;

  const { start, canLoadEarlier } = useMemo(
    () => historyWindow(activity, visibleRows, showClearedTurns),
    [activity, visibleRows, showClearedTurns],
  );
  const windowedActivity = useMemo(() => {
    if (start === 0) return activity;
    const sliced = activity.slice(start);
    const clearIdx = findLastClearedIndex(activity);
    setCachedLastClearedIndex(sliced, clearIdx >= start ? clearIdx - start : -1);
    return sliced;
  }, [activity, start]);
  const loadEarlier = useCallback(
    () => setAnchor((prev) => ({ ...prev, extraRows: prev.extraRows + HISTORY_WINDOW_STEP })),
    [],
  );
  return { windowedActivity, canLoadEarlier, loadEarlier };
}
