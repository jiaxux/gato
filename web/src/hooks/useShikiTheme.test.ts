// @vitest-environment jsdom
//
// Unit tests for useShikiTheme: ref-counted singleton window listener,
// initial cached-theme hydration, reactive THEME_CHANGED_EVENT updates, and
// cleanup once the last subscriber unmounts.

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_SHIKI_THEME } from "../lib/highlighter";
import { THEME_CHANGED_EVENT, type ResolvedTheme } from "../lib/theme";
import { useShikiTheme } from "./useShikiTheme";

const mockCachedTheme = vi.hoisted(() => ({ current: null as ResolvedTheme | null }));

vi.mock("../lib/theme", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/theme")>();
  return {
    ...actual,
    readCachedResolvedTheme: () => mockCachedTheme.current,
  };
});

function makeTheme(shikiTheme: string, appearance: "dark" | "light" = "dark"): ResolvedTheme {
  return {
    name: shikiTheme,
    source: "builtin",
    appearance,
    web: { cssVars: {} },
    terminal: { cssVars: {} },
    syntax: { shikiTheme },
  };
}

function fireThemeChange(theme: ResolvedTheme) {
  window.dispatchEvent(new CustomEvent<ResolvedTheme>(THEME_CHANGED_EVENT, { detail: theme }));
}

beforeEach(() => {
  mockCachedTheme.current = null;
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("useShikiTheme", () => {
  it("falls back to DEFAULT_SHIKI_THEME and dark appearance when no cached theme exists", () => {
    const { result, unmount } = renderHook(() => useShikiTheme());
    expect(result.current).toEqual({ theme: DEFAULT_SHIKI_THEME, appearance: "dark" });
    unmount();
  });

  it("hydrates from readCachedResolvedTheme on first mount", () => {
    mockCachedTheme.current = makeTheme("github-light", "light");
    const { result, unmount } = renderHook(() => useShikiTheme());
    expect(result.current).toEqual({ theme: "github-light", appearance: "light" });
    unmount();
  });

  it("ref-counts a single THEME_CHANGED_EVENT listener across subscribers and removes it on last unmount", () => {
    const addSpy = vi.spyOn(window, "addEventListener");
    const removeSpy = vi.spyOn(window, "removeEventListener");

    const first = renderHook(() => useShikiTheme());
    const second = renderHook(() => useShikiTheme());

    const added = addSpy.mock.calls.filter(([ev]) => ev === THEME_CHANGED_EVENT);
    expect(added).toHaveLength(1);

    act(() => {
      fireThemeChange(makeTheme("catppuccin-mocha", "dark"));
    });
    expect(first.result.current).toEqual({ theme: "catppuccin-mocha", appearance: "dark" });
    expect(second.result.current).toEqual({ theme: "catppuccin-mocha", appearance: "dark" });

    // Unmounting one subscriber keeps the shared listener active for the other.
    first.unmount();
    expect(removeSpy.mock.calls.filter(([ev]) => ev === THEME_CHANGED_EVENT)).toHaveLength(0);

    act(() => {
      fireThemeChange(makeTheme("github-light", "light"));
    });
    expect(second.result.current).toEqual({ theme: "github-light", appearance: "light" });

    // Unmounting the final subscriber tears down the shared window listener.
    second.unmount();
    expect(removeSpy.mock.calls.filter(([ev]) => ev === THEME_CHANGED_EVENT)).toHaveLength(1);
  });

  it("ignores duplicate theme events and events without detail", () => {
    const renders = vi.fn();
    const { result, unmount } = renderHook(() => {
      renders();
      return useShikiTheme();
    });
    const before = renders.mock.calls.length;

    act(() => {
      window.dispatchEvent(new CustomEvent(THEME_CHANGED_EVENT));
      fireThemeChange(makeTheme(result.current.theme, result.current.appearance));
    });
    expect(renders.mock.calls.length).toBe(before);
    unmount();
  });
});
