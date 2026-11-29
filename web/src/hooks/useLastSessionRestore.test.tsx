// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import { MemoryRouter, useLocation, useNavigate } from "react-router-dom";
import type { ReactNode } from "react";

import {
  EXPLICIT_DASHBOARD_KEY,
  LAST_SESSION_KEY,
  useLastSessionRestore,
} from "./useLastSessionRestore";

type Params = {
  activeSessionId: string | null;
  sessions: readonly { id: string }[];
  sessionsLoaded: boolean;
};

function setup(initialEntry: string, initialProps: Params) {
  const wrapper = ({ children }: { children: ReactNode }) => (
    <MemoryRouter initialEntries={[initialEntry]}>{children}</MemoryRouter>
  );
  return renderHook(
    (props: Params) => {
      const location = useLocation();
      const navigate = useNavigate();
      useLastSessionRestore(props);
      return { location, navigate };
    },
    { wrapper, initialProps },
  );
}

/** Drive the `(display-mode: standalone)` check for standalone PWA coverage. */
function stubStandalone(standalone: boolean) {
  vi.stubGlobal(
    "matchMedia",
    vi.fn((query: string) => {
      const matches = query === "(display-mode: standalone)" && standalone;
      return { matches, media: query } as MediaQueryList;
    }),
  );
}

afterEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("useLastSessionRestore", () => {
  it("persists the active session id and clears any explicit-dashboard marker", async () => {
    sessionStorage.setItem(EXPLICIT_DASHBOARD_KEY, "1");
    setup("/session/s1", { activeSessionId: "s1", sessions: [{ id: "s1" }], sessionsLoaded: true });
    await waitFor(() => expect(localStorage.getItem(LAST_SESSION_KEY)).toBe("s1"));
    expect(sessionStorage.getItem(EXPLICIT_DASHBOARD_KEY)).toBeNull();
  });

  it("restores the stored session on a standalone PWA cold launch to the dashboard root", async () => {
    stubStandalone(true);
    localStorage.setItem(LAST_SESSION_KEY, "s1");
    const { result } = setup("/", {
      activeSessionId: null,
      sessions: [{ id: "s1" }],
      sessionsLoaded: true,
    });
    await waitFor(() => expect(result.current.location.pathname).toBe("/session/s1"));
  });

  it("restores the stored session on a regular browser tab cold launch to the dashboard root", async () => {
    stubStandalone(false);
    localStorage.setItem(LAST_SESSION_KEY, "s1");
    const { result } = setup("/", {
      activeSessionId: null,
      sessions: [{ id: "s1" }],
      sessionsLoaded: true,
    });
    await waitFor(() => expect(result.current.location.pathname).toBe("/session/s1"));
  });

  it("stays on the dashboard when this tab explicitly navigated to the dashboard", async () => {
    stubStandalone(false);
    localStorage.setItem(LAST_SESSION_KEY, "s1");
    sessionStorage.setItem(EXPLICIT_DASHBOARD_KEY, "1");
    const { result } = setup("/", {
      activeSessionId: null,
      sessions: [{ id: "s1" }],
      sessionsLoaded: true,
    });
    await waitFor(() => expect(result.current.location.pathname).toBe("/"));
    expect(localStorage.getItem(LAST_SESSION_KEY)).toBe("s1");
  });

  it("drops a stored id that no longer matches a loaded session", async () => {
    localStorage.setItem(LAST_SESSION_KEY, "gone");
    const { result } = setup("/", {
      activeSessionId: null,
      sessions: [{ id: "s1" }],
      sessionsLoaded: true,
    });
    await waitFor(() => expect(localStorage.getItem(LAST_SESSION_KEY)).toBeNull());
    expect(result.current.location.pathname).toBe("/");
  });

  it("does nothing on a cold launch with no stored session", async () => {
    const { result } = setup("/", {
      activeSessionId: null,
      sessions: [{ id: "s1" }],
      sessionsLoaded: true,
    });
    // Give effects a tick; the dashboard stays put and no key is written.
    await waitFor(() => expect(result.current.location.pathname).toBe("/"));
    expect(localStorage.getItem(LAST_SESSION_KEY)).toBeNull();
  });

  it("waits for the sessions list before restoring", async () => {
    localStorage.setItem(LAST_SESSION_KEY, "s1");
    const { result, rerender } = setup("/", {
      activeSessionId: null,
      sessions: [],
      sessionsLoaded: false,
    });
    // Not loaded yet: no redirect.
    expect(result.current.location.pathname).toBe("/");
    rerender({ activeSessionId: null, sessions: [{ id: "s1" }], sessionsLoaded: true });
    await waitFor(() => expect(result.current.location.pathname).toBe("/session/s1"));
  });

  it("does not override a deep link to a session", async () => {
    localStorage.setItem(LAST_SESSION_KEY, "s1");
    const { result } = setup("/session/other", {
      activeSessionId: "other",
      sessions: [{ id: "s1" }, { id: "other" }],
      sessionsLoaded: true,
    });
    await waitFor(() => expect(localStorage.getItem(LAST_SESSION_KEY)).toBe("other"));
    expect(result.current.location.pathname).toBe("/session/other");
  });

  it("clears the stored session and marks explicit dashboard on an in-app return to /", async () => {
    const { result, rerender } = setup("/session/s1", {
      activeSessionId: "s1",
      sessions: [{ id: "s1" }],
      sessionsLoaded: true,
    });
    await waitFor(() => expect(localStorage.getItem(LAST_SESSION_KEY)).toBe("s1"));

    act(() => result.current.navigate("/"));
    rerender({ activeSessionId: null, sessions: [{ id: "s1" }], sessionsLoaded: true });

    await waitFor(() => expect(localStorage.getItem(LAST_SESSION_KEY)).toBeNull());
    expect(sessionStorage.getItem(EXPLICIT_DASHBOARD_KEY)).toBe("1");
    expect(result.current.location.pathname).toBe("/");
  });
});
