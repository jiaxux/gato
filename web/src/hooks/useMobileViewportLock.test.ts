// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { isMobileViewportRootLocked, useMobileViewportLock } from "./useMobileViewportLock";

beforeEach(() => {
  window.matchMedia = vi.fn().mockReturnValue({ matches: true }) as unknown as typeof window.matchMedia;
  window.scrollTo = vi.fn();
  Object.defineProperty(window, "innerHeight", { configurable: true, value: 844, writable: true });
  Object.defineProperty(window, "innerWidth", { configurable: true, value: 390, writable: true });
  Object.defineProperty(window, "scrollY", { configurable: true, value: 0, writable: true });
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
    cb(performance.now());
    return 1;
  });
});

afterEach(() => {
  vi.restoreAllMocks();
  delete document.documentElement.dataset.mobileVvActive;
  delete document.documentElement.dataset.mobileVvLocked;
  document.documentElement.style.removeProperty("--mobile-vv-top");
  document.documentElement.style.removeProperty("--mobile-vv-height");
  // @ts-expect-error cleanup
  delete window.visualViewport;
});

describe("useMobileViewportLock", () => {
  it("returns document scrolling to the origin on touch devices", () => {
    Object.defineProperty(window, "scrollY", { configurable: true, value: 120 });
    renderHook(() => useMobileViewportLock());
    expect(window.scrollTo).toHaveBeenCalledWith(0, 0);

    vi.mocked(window.scrollTo).mockClear();
    act(() => window.dispatchEvent(new Event("scroll")));
    expect(window.scrollTo).toHaveBeenCalledWith(0, 0);
  });

  it("does not interfere with desktop document scrolling", () => {
    window.matchMedia = vi.fn().mockReturnValue({ matches: false }) as unknown as typeof window.matchMedia;
    Object.defineProperty(window, "scrollY", { configurable: true, value: 120 });
    renderHook(() => useMobileViewportLock());
    act(() => window.dispatchEvent(new Event("scroll")));
    expect(window.scrollTo).not.toHaveBeenCalled();
    expect(isMobileViewportRootLocked()).toBe(false);
  });

  it("snaps visualViewport scroll shifts back to origin and cleans up listeners", () => {
    const listeners = new Set<() => void>();
    const vv = {
      addEventListener: (_type: string, cb: () => void) => listeners.add(cb),
      removeEventListener: (_type: string, cb: () => void) => listeners.delete(cb),
    };
    Object.defineProperty(window, "visualViewport", { configurable: true, value: vv });
    Object.defineProperty(window, "scrollY", { configurable: true, value: 48 });

    try {
      const { unmount } = renderHook(() => useMobileViewportLock());
      vi.mocked(window.scrollTo).mockClear();

      act(() => listeners.forEach((cb) => cb()));
      expect(window.scrollTo).toHaveBeenCalledWith(0, 0);

      expect(listeners.size).toBe(1);
      unmount();
      expect(listeners.size).toBe(0);
    } finally {
      // @ts-expect-error cleanup
      delete window.visualViewport;
    }
  });

  it("locks #root CSS vars to visualViewport on iOS keyboard open and clears on close", () => {
    const listeners = new Map<string, Set<() => void>>();
    const vv = {
      height: 844,
      offsetTop: 0,
      offsetLeft: 0,
      addEventListener: (type: string, cb: () => void) => {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type)!.add(cb);
      },
      removeEventListener: (type: string, cb: () => void) => {
        listeners.get(type)?.delete(cb);
      },
    };
    Object.defineProperty(window, "visualViewport", { configurable: true, value: vv });

    const { unmount } = renderHook(() => useMobileViewportLock());
    expect(isMobileViewportRootLocked()).toBe(true);
    expect(document.documentElement.dataset.mobileVvActive).toBeUndefined();

    // Keyboard opens and iOS pans visualViewport.offsetTop while window.scrollY remains 0.
    vi.mocked(window.scrollTo).mockClear();
    act(() => {
      vv.height = 450;
      vv.offsetTop = 120;
      listeners.get("resize")?.forEach((cb) => cb());
    });

    expect(window.scrollTo).toHaveBeenCalledWith(0, 0);
    expect(document.documentElement.dataset.mobileVvActive).toBe("true");
    expect(document.documentElement.style.getPropertyValue("--mobile-vv-height")).toBe("450px");
    expect(document.documentElement.style.getPropertyValue("--mobile-vv-top")).toBe("120px");

    // Keyboard closes: returns #root to pure CSS inset: 0 resting state.
    act(() => {
      vv.height = 844;
      vv.offsetTop = 0;
      listeners.get("resize")?.forEach((cb) => cb());
    });

    expect(document.documentElement.dataset.mobileVvActive).toBeUndefined();
    expect(document.documentElement.style.getPropertyValue("--mobile-vv-height")).toBe("");
    expect(document.documentElement.style.getPropertyValue("--mobile-vv-top")).toBe("");

    unmount();
    expect(isMobileViewportRootLocked()).toBe(false);
  });
});
