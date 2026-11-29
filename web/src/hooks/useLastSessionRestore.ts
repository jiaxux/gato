import { useEffect } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { safeGetItem, safeRemoveItem, safeSetItem } from "../lib/safeStorage";

// Device-local id of the last session the user had open, so reopening or
// reloading the app returns straight to the conversation instead of dropping
// back to the dashboard (#2103). Not registered in webUiSync: sessions and
// worktrees are host-specific, so syncing this across devices would redirect to
// ids that don't exist locally.
export const LAST_SESSION_KEY = "aoe-last-session-id";

// Per-tab guard set when the user explicitly navigates back to the dashboard
// ("/"). Stored in sessionStorage so:
//   1. Reloading "/" in a tab where the user chose the dashboard stays on "/",
//      even if another tab opened a session and updated LAST_SESSION_KEY.
//   2. Closing and reopening the browser/PWA starts a fresh sessionStorage and
//      restores LAST_SESSION_KEY straight back into the conversation.
export const EXPLICIT_DASHBOARD_KEY = "aoe-explicit-dashboard";

function getSessionStorage(): Storage | null {
  const ss = (globalThis as { sessionStorage?: Storage }).sessionStorage;
  return ss ?? null;
}

function safeSessionGetItem(key: string): string | null {
  const storage = getSessionStorage();
  if (!storage) return null;
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

function safeSessionSetItem(key: string, value: string): void {
  const storage = getSessionStorage();
  if (!storage) return;
  try {
    storage.setItem(key, value);
  } catch {
    // private mode or storage disabled; non-fatal
  }
}

function safeSessionRemoveItem(key: string): void {
  const storage = getSessionStorage();
  if (!storage) return;
  try {
    storage.removeItem(key);
  } catch {
    // private mode or storage disabled; non-fatal
  }
}

/**
 * Remember the active session and restore it on cold launches / reloads in both
 * regular browser tabs and installed PWAs.
 *
 * Persists the active session id whenever it changes and, on a cold entry at
 * the dashboard root ("/", `location.key === "default"`), immediately redirects
 * back to that session once sessions have loaded — unless this tab explicitly
 * navigated to the dashboard (tracked via `sessionStorage`). An in-app return
 * to "/" (`location.key !== "default"`) clears `LAST_SESSION_KEY` and marks
 * `EXPLICIT_DASHBOARD_KEY`, so reloading that dashboard tab stays put while a
 * brand-new tab/relaunch jumps straight back to the last conversation. A stored
 * id that no longer matches a loaded session is dropped.
 */
export function useLastSessionRestore(params: {
  activeSessionId: string | null;
  sessions: readonly { id: string }[];
  sessionsLoaded: boolean;
}): void {
  const { activeSessionId, sessions, sessionsLoaded } = params;
  const navigate = useNavigate();
  const location = useLocation();

  useEffect(() => {
    if (activeSessionId) {
      safeSetItem(LAST_SESSION_KEY, activeSessionId);
      safeSessionRemoveItem(EXPLICIT_DASHBOARD_KEY);
    } else if (location.pathname === "/" && location.key !== "default") {
      safeRemoveItem(LAST_SESSION_KEY);
      safeSessionSetItem(EXPLICIT_DASHBOARD_KEY, "1");
    }
  }, [activeSessionId, location.pathname, location.key]);

  useEffect(() => {
    // Restore reacts to router state (cold-launch URL, back/forward, deep links,
    // push-driven navigation), not a single DOM event, so it must be an effect.
    // The rule misreads the hook's params as component props and the navigate as
    // passing data to a parent; neither applies to a router-state reactor.
    /* eslint-disable react-you-might-not-need-an-effect/no-event-handler */
    if (
      location.key !== "default" ||
      activeSessionId ||
      location.pathname !== "/" ||
      !sessionsLoaded ||
      safeSessionGetItem(EXPLICIT_DASHBOARD_KEY) === "1"
    ) {
      return;
    }
    /* eslint-enable react-you-might-not-need-an-effect/no-event-handler */
    const saved = safeGetItem(LAST_SESSION_KEY);
    if (!saved) return;
    // eslint-disable-next-line react-you-might-not-need-an-effect/no-pass-data-to-parent
    if (sessions.some((s) => s.id === saved)) {
      navigate(`/session/${encodeURIComponent(saved)}`, { replace: true });
    } else {
      safeRemoveItem(LAST_SESSION_KEY);
    }
  }, [location.key, location.pathname, activeSessionId, sessionsLoaded, sessions, navigate]);
}
