// @vitest-environment jsdom
//
// Unit tests for useIsCoarsePointer: initial matchMedia read, reactive updates
// on media-query `change` events, and listener cleanup on unmount.

import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useIsCoarsePointer } from "./useIsCoarsePointer";

function stubMatchMedia(initialMatches: boolean) {
  let matches = initialMatches;
  const listeners = new Set<() => void>();
  const addEventListener = vi.fn((type: string, cb: () => void) => {
    if (type === "change") listeners.add(cb);
  });
  const removeEventListener = vi.fn((type: string, cb: () => void) => {
    if (type === "change") listeners.delete(cb);
  });

  const mql = {
    get matches() {
      return matches;
    },
    media: "(pointer: coarse)",
    addEventListener,
    removeEventListener,
  };

  vi.stubGlobal(
    "matchMedia",
    vi.fn(() => mql),
  );

  return {
    mql,
    addEventListener,
    removeEventListener,
    setMatches(next: boolean) {
      matches = next;
      for (const cb of [...listeners]) cb();
    },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("useIsCoarsePointer", () => {
  it("reads the initial matchMedia state", () => {
    stubMatchMedia(true);
    const { result, unmount } = renderHook(() => useIsCoarsePointer());
    expect(result.current).toBe(true);
    unmount();
  });

  it("reacts to matchMedia change events and removes the listener on unmount", () => {
    const mm = stubMatchMedia(false);
    const { result, unmount } = renderHook(() => useIsCoarsePointer());
    expect(result.current).toBe(false);
    expect(mm.addEventListener).toHaveBeenCalledWith("change", expect.any(Function));

    act(() => mm.setMatches(true));
    expect(result.current).toBe(true);

    act(() => mm.setMatches(false));
    expect(result.current).toBe(false);

    unmount();
    expect(mm.removeEventListener).toHaveBeenCalledWith("change", expect.any(Function));
  });

  it("returns false cleanly when matchMedia is unavailable", () => {
    vi.stubGlobal("matchMedia", undefined);
    const { result } = renderHook(() => useIsCoarsePointer());
    expect(result.current).toBe(false);
  });
});
