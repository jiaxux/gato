// @vitest-environment jsdom
//
// Covers the `loaded` sentinel added for #1351. Without `loaded` the
// session-route gate in App.tsx cannot tell "first fetch still in
// flight" apart from "server confirmed there is no such session,"
// which is why refresh on /session/<id> used to flash the dashboard.

import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useSessions } from "./useSessions";
import * as api from "../lib/api";
import type { SessionResponse } from "../lib/types";

function mockSession(over: Partial<SessionResponse> = {}): SessionResponse {
  return {
    id: "s1",
    title: "Session 1",
    status: "Running",
    ...over,
  } as SessionResponse;
}

function setVisibility(state: DocumentVisibilityState): void {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: state,
  });
  Object.defineProperty(document, "hidden", {
    configurable: true,
    value: state === "hidden",
  });
}

describe("useSessions / loaded sentinel", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("starts loaded=false before the first fetch resolves", () => {
    let resolveFetch: (value: api.SessionsEnvelope | null) => void = () => {};
    vi.spyOn(api, "fetchSessions").mockImplementation(() => new Promise((r) => (resolveFetch = r)));

    const { result } = renderHook(() => useSessions());

    expect(result.current.loaded).toBe(false);
    expect(result.current.sessions).toEqual([]);
    // Resolve the pending promise so the polling effect's cleanup
    // does not leak past this test.
    resolveFetch(null);
  });

  it("flips loaded=true after the first successful fetch", async () => {
    vi.spyOn(api, "fetchSessions").mockResolvedValue({
      sessions: [],
      workspace_ordering: [],
    });

    const { result } = renderHook(() => useSessions());

    await waitFor(() => expect(result.current.loaded).toBe(true));
    expect(result.current.error).toBe(false);
  });

  it("flips loaded=true even when the first fetch returns null", async () => {
    vi.spyOn(api, "fetchSessions").mockResolvedValue(null);

    const { result } = renderHook(() => useSessions());

    await waitFor(() => expect(result.current.loaded).toBe(true));
    // The null branch also flags error/serverDown surfaces; the
    // important contract for #1351 is that `loaded` does not stay
    // stuck at false, so the App.tsx gate can release the placeholder.
    expect(result.current.error).toBe(true);
  });
});

describe("useSessions / mobile polling, wake resync, and structural sharing", () => {
  afterEach(() => {
    setVisibility("visible");
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("preserves array and unchanged row references across identical or partial polls", async () => {
    const fetchSpy = vi
      .spyOn(api, "fetchSessions")
      .mockResolvedValueOnce({
        sessions: [mockSession({ id: "s1", status: "Running" }), mockSession({ id: "s2", status: "Idle" })],
        workspace_ordering: ["ws-1"],
      })
      .mockResolvedValueOnce({
        sessions: [mockSession({ id: "s1", status: "Running" }), mockSession({ id: "s2", status: "Idle" })],
        workspace_ordering: ["ws-1"],
      })
      .mockResolvedValueOnce({
        sessions: [mockSession({ id: "s1", status: "Waiting" }), mockSession({ id: "s2", status: "Idle" })],
        workspace_ordering: ["ws-1"],
      });

    const { result } = renderHook(() => useSessions());
    await waitFor(() => expect(result.current.sessions).toHaveLength(2));
    const firstList = result.current.sessions;
    const firstRow2 = result.current.sessions[1];
    const firstOrdering = result.current.workspaceOrdering;

    // Identical poll -> exact same array and ordering references.
    await act(async () => {
      await result.current.refresh();
    });
    expect(result.current.sessions).toBe(firstList);
    expect(result.current.workspaceOrdering).toBe(firstOrdering);

    // Partial update (only s1 changed) -> s2 retains its exact object reference.
    await act(async () => {
      await result.current.refresh();
    });
    expect(result.current.sessions).not.toBe(firstList);
    expect(result.current.sessions[0]!.status).toBe("Waiting");
    expect(result.current.sessions[1]).toBe(firstRow2);
    expect(result.current.workspaceOrdering).toBe(firstOrdering);
    expect(fetchSpy).toHaveBeenCalledTimes(3);
  });

  it("pauses background polling while hidden and immediately resyncs on visibilitychange and pageshow", async () => {
    vi.useFakeTimers();
    const fetchSpy = vi.spyOn(api, "fetchSessions").mockResolvedValue({
      sessions: [mockSession()],
      workspace_ordering: [],
    });

    const { unmount } = renderHook(() => useSessions());
    await act(async () => {
      await Promise.resolve();
    });
    expect(fetchSpy).toHaveBeenCalledTimes(1);

    // Background the app: timer stops so advancing time produces zero polls.
    act(() => {
      setVisibility("hidden");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(fetchSpy).toHaveBeenCalledTimes(1);

    // Return to foreground: immediate resync + polling resumes.
    act(() => {
      setVisibility("visible");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(fetchSpy).toHaveBeenCalledTimes(2);

    // iOS Safari PWA bfcache / wake pageshow also triggers immediate resync.
    act(() => {
      window.dispatchEvent(new Event("pageshow"));
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(fetchSpy).toHaveBeenCalledTimes(3);

    // Polling timer is active again while visible.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(fetchSpy).toHaveBeenCalledTimes(4);

    unmount();
  });
});
