// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";

import { useMobileKeyboard } from "./useMobileKeyboard";

type Listener = (...args: unknown[]) => void;

// A minimal matchMedia stub that lets a test flip `pointer: coarse`.
function stubMatchMedia(initialCoarse: boolean) {
  let matches = initialCoarse;
  const listeners = new Set<Listener>();
  const mql = {
    get matches() {
      return matches;
    },
    media: "(pointer: coarse)",
    addEventListener: (_: string, cb: Listener) => listeners.add(cb),
    removeEventListener: (_: string, cb: Listener) => listeners.delete(cb),
  };
  window.matchMedia = vi.fn().mockReturnValue(mql) as unknown as typeof window.matchMedia;
  return {
    set(next: boolean) {
      matches = next;
      listeners.forEach((cb) => cb());
    },
    listenerCount: () => listeners.size,
  };
}

// A controllable visualViewport. height is mutable; resize/scroll fire the
// registered listeners synchronously.
function stubVisualViewport(initialHeight: number) {
  const listeners = new Map<string, Set<Listener>>();
  const vv = {
    height: initialHeight,
    addEventListener: (type: string, cb: Listener) => {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type)!.add(cb);
    },
    removeEventListener: (type: string, cb: Listener) => {
      listeners.get(type)?.delete(cb);
    },
  };
  Object.defineProperty(window, "visualViewport", {
    configurable: true,
    value: vv,
  });
  return {
    vv,
    setHeight(h: number) {
      vv.height = h;
    },
    fire(type: string) {
      listeners.get(type)?.forEach((cb) => cb());
    },
    listenerCount(type: string) {
      return listeners.get(type)?.size ?? 0;
    },
  };
}

let rafQueue: FrameRequestCallback[] = [];

beforeEach(() => {
  rafQueue = [];
  // Synchronous-but-controlled rAF so polling loops are drainable.
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb: FrameRequestCallback) => {
    rafQueue.push(cb);
    return rafQueue.length;
  });
  vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});
  // Tall layout viewport; keyboard shrinks the visual viewport below it.
  Object.defineProperty(window, "innerHeight", { configurable: true, value: 800, writable: true });
  window.scrollTo = vi.fn();
});

afterEach(() => {
  vi.restoreAllMocks();
  // @ts-expect-error cleanup
  delete window.visualViewport;
});

// Drain the rAF poll queue a bounded number of times.
function drainRaf(rounds = 30) {
  for (let i = 0; i < rounds && rafQueue.length > 0; i++) {
    const next = rafQueue.shift()!;
    next(performance.now());
  }
}

describe("useMobileKeyboard", () => {
  it("reports mobile from an initial coarse pointer", () => {
    stubMatchMedia(true);
    stubVisualViewport(800);
    const { result } = renderHook(() => useMobileKeyboard());
    expect(result.current.isMobile).toBe(true);
    expect(result.current.keyboardOpen).toBe(false);
    expect(result.current.keyboardHeight).toBe(0);
  });

  it("is a no-op on the desktop (fine pointer) path", () => {
    stubMatchMedia(false);
    const ctl = stubVisualViewport(800);
    const { result } = renderHook(() => useMobileKeyboard());
    expect(result.current.isMobile).toBe(false);
    // The viewport effect early-returns, so no resize/scroll listeners are wired.
    expect(ctl.listenerCount("resize")).toBe(0);
    expect(ctl.listenerCount("scroll")).toBe(0);
  });

  it("detects the keyboard opening and measures the bottom inset", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(800);

    const { result } = renderHook(() => useMobileKeyboard());
    expect(result.current.keyboardOpen).toBe(false);

    // Keyboard occludes 300px of the 800px viewport.
    act(() => {
      vp.setHeight(500);
      vp.fire("resize");
      drainRaf();
    });

    expect(result.current.keyboardOpen).toBe(true);
    // padding = innerHeight(800) - vvHeight(500) - safeBottom(0) = 300
    expect(result.current.keyboardHeight).toBe(300);
  });

  it("ignores a small URL-bar nudge (under the 100px threshold)", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(800);

    const { result } = renderHook(() => useMobileKeyboard());

    act(() => {
      vp.setHeight(760); // 40px occlusion, below the keyboard threshold
      vp.fire("resize");
      drainRaf();
    });

    expect(result.current.keyboardOpen).toBe(false);
    expect(result.current.keyboardHeight).toBe(0);
  });

  it("flips back to closed when the keyboard is dismissed", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(800);

    const { result } = renderHook(() => useMobileKeyboard());

    act(() => {
      vp.setHeight(500);
      vp.fire("resize");
      drainRaf();
    });
    expect(result.current.keyboardOpen).toBe(true);

    act(() => {
      vp.setHeight(800);
      vp.fire("resize");
      drainRaf();
    });
    expect(result.current.keyboardOpen).toBe(false);
    expect(result.current.keyboardHeight).toBe(0);
  });

  it("starts polling when a text input gains focus", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(800);

    const { result } = renderHook(() => useMobileKeyboard());

    const input = document.createElement("input");
    document.body.appendChild(input);

    act(() => {
      vp.setHeight(500);
      input.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
      drainRaf();
    });

    expect(result.current.keyboardOpen).toBe(true);
    input.remove();
  });

  it("becomes mobile when matchMedia later reports coarse, then clears on leaving", () => {
    const mq = stubMatchMedia(false);
    stubVisualViewport(800);

    const { result } = renderHook(() => useMobileKeyboard());
    expect(result.current.isMobile).toBe(false);

    act(() => mq.set(true));
    expect(result.current.isMobile).toBe(true);

    act(() => mq.set(false));
    expect(result.current.isMobile).toBe(false);
    expect(result.current.keyboardOpen).toBe(false);
    expect(result.current.keyboardHeight).toBe(0);
  });

  it("removes all viewport listeners on unmount", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(800);
    const docRemove = vi.spyOn(document, "removeEventListener");
    const winRemove = vi.spyOn(window, "removeEventListener");

    const { unmount } = renderHook(() => useMobileKeyboard());
    expect(vp.listenerCount("resize")).toBe(1);
    expect(vp.listenerCount("scroll")).toBe(1);

    unmount();

    expect(vp.listenerCount("resize")).toBe(0);
    expect(vp.listenerCount("scroll")).toBe(0);
    expect(docRemove).toHaveBeenCalledWith("focusin", expect.any(Function));
    expect(docRemove).toHaveBeenCalledWith("focusout", expect.any(Function));
    expect(winRemove).toHaveBeenCalledWith("orientationchange", expect.any(Function));
    expect(winRemove).toHaveBeenCalledWith("scroll", expect.any(Function));
  });

  it("rounds fractional Retina viewport heights to whole CSS pixels", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(874);
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 874, writable: true });

    const { result } = renderHook(() => useMobileKeyboard());
    act(() => {
      vp.setHeight(538.333333);
      vp.fire("resize");
      drainRaf();
    });

    expect(result.current.keyboardOpen).toBe(true);
    expect(result.current.keyboardHeight).toBe(336);
  });

  it("tracks a 120Hz ProMotion keyboard slide across more than 20 frames", () => {
    stubMatchMedia(true);
    const vp = stubVisualViewport(874);
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 874, writable: true });

    const { result } = renderHook(() => useMobileKeyboard());
    act(() => {
      vp.setHeight(850);
      vp.fire("resize");
      // Animate steadily for 28 frames (~233ms at 120Hz) down to 540px.
      for (let i = 1; i <= 28; i++) {
        vp.setHeight(850 - i * 11);
        const next = rafQueue.shift();
        next?.(performance.now());
      }
      drainRaf(10);
    });

    expect(result.current.keyboardOpen).toBe(true);
    expect(result.current.keyboardHeight).toBe(874 - (850 - 28 * 11));
  });

  it("detects iOS Standalone PWA accessory-bar overlap only when innerHeight shrank with vv.height", () => {
    const origUa = Object.getOwnPropertyDescriptor(navigator, "userAgent");
    const origStandalone = Object.getOwnPropertyDescriptor(navigator, "standalone");
    Object.defineProperty(navigator, "userAgent", {
      configurable: true,
      value: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15",
    });
    Object.defineProperty(navigator, "standalone", { configurable: true, value: true });

    try {
      stubMatchMedia(true);
      const vp = stubVisualViewport(852);
      Object.defineProperty(window, "innerHeight", { configurable: true, value: 852, writable: true });

      const { result } = renderHook(() => useMobileKeyboard());
      expect(result.current.iosPwaAccessoryOverlap).toBe(false);

      // Standalone PWA: both innerHeight and vv.height shrink for keys only (layoutGap === 0).
      act(() => {
        Object.defineProperty(window, "innerHeight", { configurable: true, value: 560, writable: true });
        vp.setHeight(560);
        vp.fire("resize");
        drainRaf();
      });
      expect(result.current.keyboardOpen).toBe(true);
      expect(result.current.keyboardHeight).toBe(0);
      expect(result.current.iosPwaAccessoryOverlap).toBe(true);

      // If vv.height already shrunk below innerHeight (e.g. WebKit subtracted accessory bar too), no extra clearance.
      act(() => {
        vp.setHeight(516);
        vp.fire("resize");
        drainRaf();
      });
      expect(result.current.iosPwaAccessoryOverlap).toBe(false);
    } finally {
      if (origUa) Object.defineProperty(navigator, "userAgent", origUa);
      else delete (navigator as unknown as Record<string, unknown>).userAgent;
      if (origStandalone) Object.defineProperty(navigator, "standalone", origStandalone);
      else delete (navigator as unknown as Record<string, unknown>).standalone;
    }
  });
});
