import { useCallback, useEffect, useRef, useState } from "react";
import { getSessionDiffFiles, reportTelemetrySeen } from "../lib/api";
import type { RepoBase, RichDiffFile } from "../lib/types";

const POLL_INTERVAL = 10_000;
const DEFAULT_PER_REPO_BASES: RepoBase[] = [{ base_branch: "main", repo_path: "" }];

interface UseDiffFilesResult {
  files: RichDiffFile[];
  /** One entry per repo whose diff was computed. Single-repo sessions
   *  get a one-element array; workspace sessions get one entry per
   *  workspace member with each repo's default branch. See #1047. */
  perRepoBases: RepoBase[];
  warning: string | null;
  loading: boolean;
  /** Monotonically increasing revision counter; bumps when the file list changes. */
  revision: number;
  refresh: () => void;
}

export function useDiffFiles(sessionId: string | null, enabled: boolean): UseDiffFilesResult {
  const [files, setFiles] = useState<RichDiffFile[]>([]);
  const [perRepoBases, setPerRepoBases] = useState<RepoBase[]>(DEFAULT_PER_REPO_BASES);
  const [warning, setWarning] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [revision, setRevision] = useState(0);
  const lastFilesFpRef = useRef<string | null>(null);
  const lastBasesFpRef = useRef<string | null>(null);
  const lastWarningRef = useRef<string | null | undefined>(undefined);
  const intervalRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const requestIdRef = useRef(0);
  const inFlightRef = useRef(false);
  // Session the `diff_panel` usage signal last fired for, so opening the panel
  // reports once per session rather than on every 10s poll tick or re-render.
  const diffPanelSeenForRef = useRef<string | null>(null);
  // Mirrors `enabled` so fetchFiles can read the current panel state without
  // taking it as a dep (which would tear down and re-run the fetch effects).
  const enabledRef = useRef(enabled);

  const runFetchFiles = useCallback(
    async (force: boolean) => {
      if (!sessionId) return;
      if (!force && inFlightRef.current) return;
      const reqId = ++requestIdRef.current;
      const capturedSessionId = sessionId;
      inFlightRef.current = true;
      try {
        const resp = await getSessionDiffFiles(capturedSessionId);
        // Drop stale responses: another fetch started, or session changed mid-flight
        if (reqId !== requestIdRef.current || capturedSessionId !== sessionId) return;
        if (resp) {
          // Track files, per_repo_bases, and warning fingerprints independently
          // so unchanged slices keep their exact array/object references while
          // ANY change still bumps revision (see #3329).
          const filesFp = JSON.stringify(resp.files);
          const basesFp = JSON.stringify(resp.per_repo_bases);
          const nextWarning = resp.warning ?? null;
          let changed = false;

          if (filesFp !== lastFilesFpRef.current) {
            lastFilesFpRef.current = filesFp;
            setFiles(resp.files);
            changed = true;
          }
          if (basesFp !== lastBasesFpRef.current) {
            lastBasesFpRef.current = basesFp;
            setPerRepoBases(resp.per_repo_bases);
            changed = true;
          }
          if (nextWarning !== lastWarningRef.current) {
            lastWarningRef.current = nextWarning;
            setWarning(nextWarning);
            changed = true;
          }
          if (changed) {
            setRevision((r) => r + 1);
          }
          // The diff list loaded successfully: report diff_panel once per session.
          // Gated on enabledRef so a background fetch fired on session change while
          // the panel is closed does not count, and on the per-session ref so the
          // 10s poll does not re-fire it.
          if (enabledRef.current && diffPanelSeenForRef.current !== capturedSessionId) {
            diffPanelSeenForRef.current = capturedSessionId;
            reportTelemetrySeen("diff_panel");
          }
        }
        setLoading(false);
      } finally {
        if (reqId === requestIdRef.current) {
          inFlightRef.current = false;
        }
      }
    },
    [sessionId],
  );

  const fetchFiles = useCallback(() => runFetchFiles(true), [runFetchFiles]);

  // Keep enabledRef in sync with the latest panel state.
  useEffect(() => {
    enabledRef.current = enabled;
  }, [enabled]);

  // Reset state when sessionId changes (render-time, avoids effect-based setState)
  const [trackedSessionId, setTrackedSessionId] = useState(sessionId);
  if (sessionId !== trackedSessionId) {
    setTrackedSessionId(sessionId);
    setFiles([]);
    setPerRepoBases(DEFAULT_PER_REPO_BASES);
    setWarning(null);
    if (sessionId === null) {
      setLoading(false);
      setRevision(0);
    } else {
      setLoading(true);
    }
  }

  // Fetch on session change; invalidate any in-flight requests.
  useEffect(() => {
    requestIdRef.current += 1;
    inFlightRef.current = false;
    lastFilesFpRef.current = null;
    lastBasesFpRef.current = null;
    lastWarningRef.current = undefined;
    if (!sessionId) return;
    const timer = setTimeout(() => {
      void runFetchFiles(true);
    }, 0);
    return () => {
      clearTimeout(timer);
      requestIdRef.current += 1;
      inFlightRef.current = false;
    };
  }, [sessionId, runFetchFiles]);

  // Poll when enabled and foregrounded; pause timer completely while hidden
  // and immediately resync on iOS PWA wake (visibilitychange/pageshow/online).
  useEffect(() => {
    const isHidden = () => typeof document !== "undefined" && document.visibilityState === "hidden";

    const stopPolling = () => {
      if (intervalRef.current) {
        clearInterval(intervalRef.current);
        intervalRef.current = null;
      }
    };

    const startPolling = () => {
      if (intervalRef.current || !enabled || !sessionId || isHidden()) return;
      intervalRef.current = setInterval(() => {
        if (isHidden()) {
          stopPolling();
          return;
        }
        void runFetchFiles(false);
      }, POLL_INTERVAL);
    };

    stopPolling();
    if (!enabled || !sessionId) {
      return;
    }

    startPolling();

    const onVisChange = () => {
      if (isHidden()) {
        stopPolling();
      } else {
        startPolling();
        void runFetchFiles(false);
      }
    };

    const onWake = () => {
      if (isHidden()) return;
      startPolling();
      void runFetchFiles(false);
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisChange);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("pageshow", onWake);
      window.addEventListener("online", onWake);
    }

    return () => {
      stopPolling();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisChange);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("pageshow", onWake);
        window.removeEventListener("online", onWake);
      }
    };
  }, [enabled, sessionId, runFetchFiles]);

  return {
    files,
    perRepoBases,
    warning,
    loading,
    revision,
    refresh: fetchFiles,
  };
}
