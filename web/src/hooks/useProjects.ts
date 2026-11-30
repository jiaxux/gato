import { useCallback, useEffect, useRef, useState } from "react";
import { fetchProjects } from "../lib/api";
import type { ProjectInfo } from "../lib/types";

// Registered projects (the pin registry) drive the sidebar's empty-project
// headers and the pin/unpin controls. Unlike sessions (polled every 3s),
// the registry only changes on an explicit pin/unpin, so this fetches once
// on mount, exposes a `refresh()` the mutation handlers call after a
// pin/unpin, and re-fetches on window focus / tab visibility so a pin made
// in the TUI (or another tab) shows up when the user returns here, without
// a constant poll. See #2047.
export function useProjects(): {
  projects: ProjectInfo[];
  refresh: () => Promise<void>;
} {
  const [projects, setProjects] = useState<ProjectInfo[]>([]);
  const mountedRef = useRef(true);
  const reqSeqRef = useRef(0);
  const inFlightRef = useRef(false);

  const load = useCallback(async (force: boolean) => {
    if (!force && inFlightRef.current) return;
    const seq = ++reqSeqRef.current;
    inFlightRef.current = true;
    try {
      const next = await fetchProjects();
      if (mountedRef.current && seq === reqSeqRef.current) {
        setProjects(next);
      }
    } finally {
      if (seq === reqSeqRef.current) {
        inFlightRef.current = false;
      }
    }
  }, []);

  const refresh = useCallback(async () => {
    await load(true);
  }, [load]);

  useEffect(() => {
    mountedRef.current = true;
    void load(true);
    const onWake = () => {
      if (document.visibilityState === "visible") void load(false);
    };
    window.addEventListener("focus", onWake);
    document.addEventListener("visibilitychange", onWake);
    return () => {
      mountedRef.current = false;
      reqSeqRef.current += 1;
      inFlightRef.current = false;
      window.removeEventListener("focus", onWake);
      document.removeEventListener("visibilitychange", onWake);
    };
  }, [load]);

  return { projects, refresh };
}
