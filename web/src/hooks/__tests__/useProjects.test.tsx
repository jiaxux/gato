// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProjectInfo } from "../../lib/types";

vi.mock("../../lib/api", () => ({
  fetchProjects: vi.fn(),
}));

import { fetchProjects } from "../../lib/api";
import { useProjects } from "../useProjects";

const fetchMock = vi.mocked(fetchProjects);

function makeProject(path: string): ProjectInfo {
  return {
    name: path.split("/").pop() ?? path,
    path,
    profile: "default",
    pinned: true,
    scope: "global",
  } as ProjectInfo;
}

beforeEach(() => {
  fetchMock.mockReset();
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: "visible",
  });
});

afterEach(() => {
  cleanup();
});

describe("useProjects", () => {
  it("deduplicates simultaneous focus and visibilitychange events into one fetch", async () => {
    let resolveWake!: (v: ProjectInfo[]) => void;
    fetchMock
      .mockResolvedValueOnce([makeProject("/repo-a")])
      .mockImplementationOnce(() => new Promise((r) => (resolveWake = r)));

    const { result } = renderHook(() => useProjects());
    await act(async () => {
      await Promise.resolve();
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(result.current.projects).toHaveLength(1);

    // Browser fires both visibilitychange and focus on tab switch.
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
      window.dispatchEvent(new Event("focus"));
    });
    expect(fetchMock).toHaveBeenCalledTimes(2);

    await act(async () => {
      resolveWake([makeProject("/repo-a"), makeProject("/repo-b")]);
      await Promise.resolve();
    });
    expect(result.current.projects).toHaveLength(2);
  });

  it("ignores late responses after unmount", async () => {
    let resolveLate!: (v: ProjectInfo[]) => void;
    fetchMock.mockImplementationOnce(() => new Promise((r) => (resolveLate = r)));

    const { unmount } = renderHook(() => useProjects());
    unmount();

    await act(async () => {
      resolveLate([makeProject("/late")]);
      await Promise.resolve();
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});
