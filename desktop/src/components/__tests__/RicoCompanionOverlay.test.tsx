import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  RICO_COMPANION_EXIT_DURATION_MS,
  RICO_COMPANION_HEIGHT_PX,
  RICO_COMPANION_STORAGE_KEY,
  RICO_COMPANION_WIDTH_PX,
  RicoCompanionOverlay,
  loadSavedRicoForever,
  saveRicoForever,
} from "../RicoCompanionOverlay";

function parseTranslate3d(transform: string): { x: number; y: number } {
  const m = /translate3d\(\s*([-\d.]+)px,\s*([-\d.]+)px/.exec(transform);
  if (!m) {
    throw new Error(`Expected translate3d(x, y, 0), got: ${transform}`);
  }
  return { x: Number(m[1]), y: Number(m[2]) };
}

describe("RicoCompanionOverlay", () => {
  let rafQueue: Array<{ id: number; cb: FrameRequestCallback }> = [];
  let nextRafId = 1;
  let nowMs = 1000;
  let origLocalStorage: PropertyDescriptor | undefined;
  let storeMap: Map<string, string>;

  const flushFrames = (count: number, stepMs = 16) => {
    for (let i = 0; i < count; i += 1) {
      nowMs += stepMs;
      const batch = rafQueue.splice(0, rafQueue.length);
      for (const item of batch) {
        item.cb(nowMs);
      }
    }
  };

  beforeEach(() => {
    vi.useFakeTimers();
    rafQueue = [];
    nextRafId = 1;
    nowMs = 1000;
    storeMap = new Map<string, string>();
    origLocalStorage = Object.getOwnPropertyDescriptor(window, "localStorage");
    Object.defineProperty(window, "localStorage", {
      value: {
        get length() {
          return storeMap.size;
        },
        clear() {
          storeMap.clear();
        },
        getItem(k: string) {
          return storeMap.has(k) ? (storeMap.get(k) ?? null) : null;
        },
        key(index: number) {
          return Array.from(storeMap.keys())[index] ?? null;
        },
        removeItem(k: string) {
          storeMap.delete(k);
        },
        setItem(k: string, v: string) {
          storeMap.set(k, String(v));
        },
      } as Storage,
      configurable: true,
      writable: true,
    });

    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      const id = nextRafId++;
      rafQueue.push({ id, cb });
      return id;
    });
    vi.spyOn(window, "cancelAnimationFrame").mockImplementation((id) => {
      rafQueue = rafQueue.filter((item) => item.id !== id);
    });

    Object.defineProperty(window, "innerWidth", { value: 1200, configurable: true });
    Object.defineProperty(window, "innerHeight", { value: 800, configurable: true });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    vi.useRealTimers();
    if (origLocalStorage) {
      Object.defineProperty(window, "localStorage", origLocalStorage);
    }
  });

  it("renders nothing when active is false", () => {
    render(<RicoCompanionOverlay active={false} />);
    expect(screen.queryByTestId("rico-companion-overlay")).toBeNull();
  });

  it("stays visible indefinitely while active (unlike one-shot /gato) and tracks mouse cursor movement & facing direction", () => {
    render(<RicoCompanionOverlay active={true} />);

    const overlay = screen.getByTestId("rico-companion-overlay");
    expect(overlay.className).toContain("pointer-events-none");
    expect(overlay.className).toContain("fixed");
    expect(overlay.className).toContain("z-50");
    expect(screen.getByTestId("rico-companion-sprite").getAttribute("src")).toBe(
      "/icons/rico-walk-sprite.png",
    );
    expect(screen.getByTestId("rico-companion-puff").textContent).toContain("meow");

    // Advance plenty of wall time — Rico stays forever while active=true!
    act(() => {
      vi.advanceTimersByTime(20_000);
      flushFrames(80, 32);
    });
    expect(screen.getByTestId("rico-companion-overlay")).toBeTruthy();

    // Move mouse toward the upper-right of the viewport
    act(() => {
      fireEvent.mouseMove(window, { clientX: 980, clientY: 220 });
      flushFrames(120, 32);
    });

    const actor = screen.getByTestId("rico-companion-actor");
    const posRight = parseTranslate3d(actor.style.transform);
    const centerRightX = posRight.x + RICO_COMPANION_WIDTH_PX / 2;
    const centerRightY = posRight.y + RICO_COMPANION_HEIGHT_PX / 2;

    // Rico should have trotted close to (980, 220) and settled into idle!
    expect(Math.hypot(980 - centerRightX, 220 - centerRightY)).toBeLessThan(85);
    expect(overlay.getAttribute("data-state")).toBe("idle");
    expect(overlay.getAttribute("data-facing")).toBe("right");
    // Once settled in idle, rAF loop sleeps at 0% CPU!
    expect(rafQueue.length).toBe(0);

    // Now move mouse far to the left — Rico wakes up, flips left, and trots across!
    act(() => {
      fireEvent.mouseMove(window, { clientX: 180, clientY: 560 });
      flushFrames(6, 32);
    });
    expect(overlay.getAttribute("data-state")).toBe("tracking");
    expect(overlay.getAttribute("data-facing")).toBe("left");

    act(() => {
      flushFrames(120, 32);
    });
    const posLeft = parseTranslate3d(actor.style.transform);
    const centerLeftX = posLeft.x + RICO_COMPANION_WIDTH_PX / 2;
    const centerLeftY = posLeft.y + RICO_COMPANION_HEIGHT_PX / 2;
    expect(Math.hypot(180 - centerLeftX, 560 - centerLeftY)).toBeLessThan(85);
    expect(overlay.getAttribute("data-state")).toBe("idle");
  });

  it("trots home off-screen and unmounts cleanly when active becomes false (/gato-home)", () => {
    const onGoneHome = vi.fn();
    const { rerender } = render(
      <RicoCompanionOverlay active={true} onGoneHome={onGoneHome} />,
    );

    act(() => {
      fireEvent.mouseMove(window, { clientX: 600, clientY: 400 });
      flushFrames(100, 32);
    });
    expect(screen.getByTestId("rico-companion-overlay")).toBeTruthy();

    // Send Rico home
    rerender(<RicoCompanionOverlay active={false} onGoneHome={onGoneHome} />);
    const overlay = screen.getByTestId("rico-companion-overlay");
    expect(overlay.getAttribute("data-state")).toBe("exiting");
    expect(screen.getByTestId("rico-companion-puff").textContent).toContain("home");

    // Advances to off-screen completion (or failsafe duration)
    act(() => {
      flushFrames(80, 32);
      vi.advanceTimersByTime(RICO_COMPANION_EXIT_DURATION_MS);
    });

    expect(screen.queryByTestId("rico-companion-overlay")).toBeNull();
    expect(onGoneHome).toHaveBeenCalledTimes(1);
  });

  it("cancels exit and returns immediately if re-summoned mid-exit", () => {
    const onGoneHome = vi.fn();
    const { rerender } = render(
      <RicoCompanionOverlay active={true} summonPulse={1} onGoneHome={onGoneHome} />,
    );

    act(() => {
      flushFrames(20, 32);
    });

    // Start going home
    rerender(
      <RicoCompanionOverlay active={false} summonPulse={1} onGoneHome={onGoneHome} />,
    );
    expect(screen.getByTestId("rico-companion-overlay").getAttribute("data-state")).toBe(
      "exiting",
    );

    // Call Rico right back before he leaves!
    rerender(
      <RicoCompanionOverlay active={true} summonPulse={2} onGoneHome={onGoneHome} />,
    );
    expect(screen.getByTestId("rico-companion-overlay").getAttribute("data-state")).toBe(
      "tracking",
    );

    act(() => {
      vi.advanceTimersByTime(RICO_COMPANION_EXIT_DURATION_MS * 2);
    });
    expect(screen.getByTestId("rico-companion-overlay")).toBeTruthy();
    expect(onGoneHome).not.toHaveBeenCalled();
  });

  it("persists and clears forever mode via localStorage helpers", () => {
    expect(loadSavedRicoForever()).toBe(false);
    saveRicoForever(true);
    expect(window.localStorage.getItem(RICO_COMPANION_STORAGE_KEY)).toBe("1");
    expect(loadSavedRicoForever()).toBe(true);
    saveRicoForever(false);
    expect(window.localStorage.getItem(RICO_COMPANION_STORAGE_KEY)).toBeNull();
    expect(loadSavedRicoForever()).toBe(false);
  });

  it("smoothly interpolates turns (continuous scaleX) and decelerates cleanly to rest with zero extra React renders", () => {
    let parentRenders = 0;
    function Harness({ active }: { active: boolean }) {
      parentRenders += 1;
      return <RicoCompanionOverlay active={active} />;
    }

    render(<Harness active={true} />);

    // Settle on the right first
    act(() => {
      fireEvent.mouseMove(window, { clientX: 980, clientY: 320 });
      flushFrames(200, 16);
    });
    const rendersAfterSettle = parentRenders;

    const actor = screen.getByTestId("rico-companion-actor");
    const body = screen.getByTestId("rico-companion-body");
    const overlay = screen.getByTestId("rico-companion-overlay");
    expect(overlay.getAttribute("data-state")).toBe("idle");
    expect(overlay.getAttribute("data-facing")).toBe("right");

    // Sweep cursor far to the left and inspect mid-turn continuous scaleX + smooth deceleration
    act(() => {
      fireEvent.mouseMove(window, { clientX: 180, clientY: 420 });
      flushFrames(4, 16);
    });

    // Mid-turn scaleX should be smoothly transitioning (not a 1-frame +1 -> -1 snap)
    const scaleMatch = /scale\(\s*([-\d.]+),/.exec(body.style.transform);
    expect(scaleMatch).not.toBeNull();
    const midTurnScaleX = Number(scaleMatch![1]);
    expect(midTurnScaleX).toBeGreaterThan(-0.98);
    expect(midTurnScaleX).toBeLessThan(0.98);

    // Sample per-frame speeds as Rico glides smoothly to rest
    const frameSpeeds: number[] = [];
    let prevPos = parseTranslate3d(actor.style.transform);
    for (let i = 0; i < 200; i += 1) {
      act(() => {
        flushFrames(1, 16);
      });
      const nextPos = parseTranslate3d(actor.style.transform);
      frameSpeeds.push(Math.hypot(nextPos.x - prevPos.x, nextPos.y - prevPos.y));
      prevPos = nextPos;
    }

    const peakStep = Math.max(...frameSpeeds);
    const finalStep = frameSpeeds[frameSpeeds.length - 1] ?? 999;
    expect(peakStep).toBeGreaterThan(2.5);
    expect(finalStep).toBeLessThan(0.2); // glides down to near-0 velocity (no hard cliff!)
    expect(overlay.getAttribute("data-state")).toBe("idle");
    expect(overlay.getAttribute("data-facing")).toBe("left");
    // Zero parent React re-renders during the entire 204-frame chase & pawprint trail!
    expect(parentRenders).toBe(rendersAfterSettle);
  });

  it("honors prefers-reduced-motion: reduce across initial summon, re-summon, mid-exit re-summon, and pet clicks (0 rAF frames)", () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn().mockImplementation((query: string) => ({
        matches: query.includes("prefers-reduced-motion"),
        media: query,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    );

    const { rerender } = render(
      <RicoCompanionOverlay active={false} summonPulse={0} />,
    );
    expect(screen.queryByTestId("rico-companion-overlay")).toBeNull();

    // Initial `/gato-forever` (sets active=true AND increments summonPulse in same render)
    rerender(<RicoCompanionOverlay active={true} summonPulse={1} />);
    const overlay = screen.getByTestId("rico-companion-overlay");
    expect(overlay.getAttribute("data-state")).toBe("idle");
    expect(rafQueue.length).toBe(0);

    // Re-summon while already active must NOT start 120fps hop rAF loop
    rerender(<RicoCompanionOverlay active={true} summonPulse={2} />);
    expect(rafQueue.length).toBe(0);
    expect(overlay.getAttribute("data-state")).toBe("idle");

    // Petting Rico via pointerdown directly on his coordinates must NOT start rAF loop
    const actor = screen.getByTestId("rico-companion-actor");
    const pos = parseTranslate3d(actor.style.transform);
    act(() => {
      fireEvent.pointerDown(window, {
        clientX: pos.x + RICO_COMPANION_WIDTH_PX / 2,
        clientY: pos.y + RICO_COMPANION_HEIGHT_PX / 2,
      });
    });
    expect(rafQueue.length).toBe(0);

    // Start reduced-motion exit, then re-summon mid-exit -> restores opacity & stays idle with 0 rAF
    rerender(<RicoCompanionOverlay active={false} summonPulse={2} />);
    expect(overlay.getAttribute("data-state")).toBe("exiting");
    expect(actor.style.opacity).toBe("0");

    rerender(<RicoCompanionOverlay active={true} summonPulse={3} />);
    expect(overlay.getAttribute("data-state")).toBe("idle");
    expect(Number(actor.style.opacity)).toBe(1);
    expect(rafQueue.length).toBe(0);

    vi.unstubAllGlobals();
  });

  it("does not trigger a phantom off-screen hop on initial active: false -> true summon with summonPulse bump", () => {
    const { rerender } = render(
      <RicoCompanionOverlay active={false} summonPulse={0} />,
    );

    rerender(<RicoCompanionOverlay active={true} summonPulse={1} />);
    act(() => {
      flushFrames(1, 16);
    });

    const body = screen.getByTestId("rico-companion-body");
    // On frame 1 of entrance trot (starting off-screen at vx=0), vertical hop offset must be ~0 (no -255 impulse hop!)
    const yMatch = /translate3d\(\s*0,\s*([-\d.]+)px/.exec(body.style.transform);
    expect(yMatch).not.toBeNull();
    expect(Math.abs(Number(yMatch![1]))).toBeLessThan(1.5);
  });
});
