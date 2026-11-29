import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  RICO_WALK_DURATION_MS,
  RicoWalkOverlay,
} from "../RicoWalkOverlay";

describe("RicoWalkOverlay", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("renders nothing when triggerId is 0 or negative", () => {
    const onComplete = vi.fn();
    const { rerender } = render(
      <RicoWalkOverlay triggerId={0} onComplete={onComplete} />,
    );

    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();

    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS * 2);
    });
    expect(onComplete).not.toHaveBeenCalled();

    rerender(<RicoWalkOverlay triggerId={-1} onComplete={onComplete} />);
    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();
  });

  it("renders a pointer-events-none overlay with accessible Rico label when triggerId > 0", () => {
    render(<RicoWalkOverlay triggerId={1} />);

    const overlay = screen.getByTestId("rico-walk-overlay");
    expect(overlay).toBeTruthy();
    expect(overlay.className).toContain("pointer-events-none");
    expect(overlay.className).toContain("bottom-20");
    expect(overlay.className).toContain("z-40");
    expect(overlay.className).toContain("overflow-hidden");
    expect(overlay.getAttribute("aria-label")).toMatch(/rico/i);
    expect(overlay.querySelector("svg")).not.toBeNull();
    const sprite = screen.getByTestId("rico-walk-sprite");
    expect(sprite.getAttribute("src")).toBe("/icons/rico-walk-sprite.png");
    expect(overlay.textContent).toContain("meow");

    const styleTag = overlay.querySelector("style");
    expect(styleTag?.textContent).toContain("@keyframes rico-cameo-track");
    expect(styleTag?.textContent).toContain("@keyframes rico-cameo-frames");
    expect(styleTag?.textContent).toContain("prefers-reduced-motion: reduce");
  });

  it("auto-hides and calls onComplete after RICO_WALK_DURATION_MS (2750ms)", () => {
    expect(RICO_WALK_DURATION_MS).toBe(2750);
    const onComplete = vi.fn();

    render(<RicoWalkOverlay triggerId={1} onComplete={onComplete} />);
    expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();

    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS - 1);
    });
    expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();
    expect(onComplete).not.toHaveBeenCalled();

    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();
    expect(onComplete).toHaveBeenCalledTimes(1);
  });

  it("cleanly resets the timer when re-triggered mid-walk", () => {
    const onComplete = vi.fn();
    const { rerender } = render(
      <RicoWalkOverlay triggerId={1} onComplete={onComplete} />,
    );

    act(() => {
      vi.advanceTimersByTime(1500);
    });
    expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();

    // User triggers /gato again mid-walk -> fresh 2750ms timer starts
    rerender(<RicoWalkOverlay triggerId={2} onComplete={onComplete} />);

    // Advance past the original timer deadline (1500 + 1500 = 3000 > 2750)
    act(() => {
      vi.advanceTimersByTime(1500);
    });
    expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();
    expect(onComplete).not.toHaveBeenCalled();

    // Advance remaining 1250ms to finish the restarted walk
    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS - 1500);
    });
    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();
    expect(onComplete).toHaveBeenCalledTimes(1);
  });

  it("shows again on subsequent triggerId increments or after resetting to 0", () => {
    const onComplete = vi.fn();
    const { rerender } = render(
      <RicoWalkOverlay triggerId={1} onComplete={onComplete} />,
    );

    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS);
    });
    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();
    expect(onComplete).toHaveBeenCalledTimes(1);

    // Incrementing triggerId restarts the cameo
    rerender(<RicoWalkOverlay triggerId={2} onComplete={onComplete} />);
    expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();

    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS);
    });
    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();
    expect(onComplete).toHaveBeenCalledTimes(2);

    // Resetting to 0 then triggering 1 again also works cleanly
    rerender(<RicoWalkOverlay triggerId={0} onComplete={onComplete} />);
    rerender(<RicoWalkOverlay triggerId={1} onComplete={onComplete} />);
    expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();
  });

  it("does not reset the timer if only the onComplete callback reference changes", () => {
    const firstOnComplete = vi.fn();
    const secondOnComplete = vi.fn();
    const { rerender } = render(
      <RicoWalkOverlay triggerId={1} onComplete={firstOnComplete} />,
    );

    act(() => {
      vi.advanceTimersByTime(1000);
    });
    rerender(<RicoWalkOverlay triggerId={1} onComplete={secondOnComplete} />);

    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS - 1000);
    });
    expect(firstOnComplete).not.toHaveBeenCalled();
    expect(secondOnComplete).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();
  });

  it("cleans up the pending timer on unmount without firing onComplete", () => {
    const onComplete = vi.fn();
    const { unmount } = render(
      <RicoWalkOverlay triggerId={1} onComplete={onComplete} />,
    );

    act(() => {
      vi.advanceTimersByTime(500);
    });
    unmount();

    act(() => {
      vi.advanceTimersByTime(RICO_WALK_DURATION_MS);
    });
    expect(onComplete).not.toHaveBeenCalled();
  });
});
