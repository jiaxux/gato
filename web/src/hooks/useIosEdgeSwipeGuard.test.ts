// @vitest-environment jsdom

import { renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { IOS_EDGE_GUARD_PX, useIosEdgeSwipeGuard } from "./useIosEdgeSwipeGuard";

const ORIGINAL_WIDTH = window.innerWidth;

function setWidth(px: number) {
  Object.defineProperty(window, "innerWidth", { value: px, configurable: true, writable: true });
}

function dispatchEdgeTouchStart(
  target: EventTarget,
  points: Array<{ clientX: number; clientY: number }>,
  cancelable = true,
): Event {
  const ev = new Event("touchstart", { bubbles: true, cancelable }) as Event & {
    touches: Array<{ clientX: number; clientY: number }>;
  };
  ev.touches = points;
  target.dispatchEvent(ev);
  return ev;
}

beforeEach(() => {
  setWidth(390);
});

afterEach(() => {
  setWidth(ORIGINAL_WIDTH);
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

describe("useIosEdgeSwipeGuard", () => {
  it("calls preventDefault on non-interactive left-edge and right-edge touchstart (<= 24px)", () => {
    renderHook(() => useIosEdgeSwipeGuard());
    const scroller = document.createElement("div");
    const paragraph = document.createElement("p");
    paragraph.textContent = "Chat message body";
    scroller.appendChild(paragraph);
    document.body.appendChild(scroller);

    const leftEv = dispatchEdgeTouchStart(scroller, [{ clientX: 12, clientY: 320 }]);
    expect(leftEv.defaultPrevented).toBe(true);

    const boundaryLeftEv = dispatchEdgeTouchStart(paragraph.firstChild!, [
      { clientX: IOS_EDGE_GUARD_PX, clientY: 320 },
    ]);
    expect(boundaryLeftEv.defaultPrevented).toBe(true);

    const rightEv = dispatchEdgeTouchStart(scroller, [{ clientX: 390 - IOS_EDGE_GUARD_PX, clientY: 320 }]);
    expect(rightEv.defaultPrevented).toBe(true);
  });

  it("does not call preventDefault when touchstart is outside the 24px edge strips", () => {
    renderHook(() => useIosEdgeSwipeGuard());
    const div = document.createElement("div");
    document.body.appendChild(div);

    const justPastLeft = dispatchEdgeTouchStart(div, [{ clientX: IOS_EDGE_GUARD_PX + 1, clientY: 320 }]);
    expect(justPastLeft.defaultPrevented).toBe(false);

    const center = dispatchEdgeTouchStart(div, [{ clientX: 195, clientY: 320 }]);
    expect(center.defaultPrevented).toBe(false);

    const justBeforeRight = dispatchEdgeTouchStart(div, [{ clientX: 390 - IOS_EDGE_GUARD_PX - 1, clientY: 320 }]);
    expect(justBeforeRight.defaultPrevented).toBe(false);
  });

  it("does not call preventDefault on interactive controls even when clientX <= 24", () => {
    renderHook(() => useIosEdgeSwipeGuard());

    const button = document.createElement("button");
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    const labelText = document.createTextNode("Back");
    button.appendChild(svg);
    button.appendChild(labelText);

    const input = document.createElement("input");
    const textarea = document.createElement("textarea");
    const select = document.createElement("select");
    const link = document.createElement("a");
    link.href = "#";
    const roleBtn = document.createElement("div");
    roleBtn.setAttribute("role", "button");
    const editable = document.createElement("div");
    editable.setAttribute("contenteditable", "true");

    document.body.append(button, input, textarea, select, link, roleBtn, editable);

    for (const target of [button, svg, labelText, input, textarea, select, link, roleBtn, editable]) {
      const ev = dispatchEdgeTouchStart(target, [{ clientX: 10, clientY: 40 }]);
      expect(ev.defaultPrevented).toBe(false);
    }
  });

  it("does nothing on desktop widths (>= 768px), multi-touch, or when disabled", () => {
    const div = document.createElement("div");
    document.body.appendChild(div);

    const { rerender } = renderHook(({ enabled }) => useIosEdgeSwipeGuard(enabled), {
      initialProps: { enabled: false },
    });

    expect(dispatchEdgeTouchStart(div, [{ clientX: 8, clientY: 120 }]).defaultPrevented).toBe(false);

    rerender({ enabled: true });
    expect(
      dispatchEdgeTouchStart(div, [
        { clientX: 8, clientY: 120 },
        { clientX: 40, clientY: 120 },
      ]).defaultPrevented,
    ).toBe(false);

    setWidth(1024);
    expect(dispatchEdgeTouchStart(div, [{ clientX: 8, clientY: 120 }]).defaultPrevented).toBe(false);
  });

  it("ref-counts multiple mounted callers and cleans up the window listener on final unmount", () => {
    const addSpy = vi.spyOn(window, "addEventListener");
    const removeSpy = vi.spyOn(window, "removeEventListener");

    const first = renderHook(() => useIosEdgeSwipeGuard(true));
    const second = renderHook(() => useIosEdgeSwipeGuard(true));

    const touchStartAdds = addSpy.mock.calls.filter(([type]) => type === "touchstart");
    expect(touchStartAdds).toHaveLength(1);
    expect(touchStartAdds[0]?.[2]).toEqual({ passive: false, capture: true });

    const div = document.createElement("div");
    document.body.appendChild(div);

    first.unmount();
    expect(removeSpy.mock.calls.filter(([type]) => type === "touchstart")).toHaveLength(0);
    expect(dispatchEdgeTouchStart(div, [{ clientX: 10, clientY: 200 }]).defaultPrevented).toBe(true);

    second.unmount();
    expect(removeSpy.mock.calls.filter(([type]) => type === "touchstart")).toHaveLength(1);
    expect(dispatchEdgeTouchStart(div, [{ clientX: 10, clientY: 200 }]).defaultPrevented).toBe(false);
  });
});
