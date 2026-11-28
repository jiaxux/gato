// @vitest-environment jsdom
//
// iPhone 18 Pro / iOS PWA terminal UX invariants:
// - Comfortable 13px default mobile font size & Apple SF Mono stack when no
//   custom mobileFontSize has been saved yet (while honoring explicit saved
//   preferences and keeping desktop font size untouched).
// - Hidden terminal textarea keeps fontSize >= 16px so iOS Safari never auto-zooms.
// - Pinch-to-zoom cancels native 2-finger touchmove, defers tmux resize until
//   gesture end (avoiding SIGWINCH floods), and persists the final size.
// - KeyboardFab & Back-to-live buttons provide >= 44px Apple HIG touch targets.

import { createRef } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MobileLiveTerminal } from "../MobileLiveTerminal";
import { KeyboardFab } from "../KeyboardFab";
import type { LiveFrame } from "../../hooks/useLiveTerminal";

let mockIsCoarse = true;
const mockUpdate = vi.fn();
let mockSettings = { mobileFontSize: 8, desktopFontSize: 14, terminalFontFamily: "" };

vi.mock("../../hooks/useIsCoarsePointer", () => ({
  useIsCoarsePointer: () => mockIsCoarse,
}));

vi.mock("../../hooks/useWebSettings", () => ({
  useWebSettings: () => ({ settings: mockSettings, update: mockUpdate }),
}));

let roCallbacks: Array<() => void> = [];

beforeAll(() => {
  globalThis.ResizeObserver = class {
    private cb: () => void;
    constructor(cb: () => void) {
      this.cb = cb;
    }
    observe() {
      roCallbacks.push(this.cb);
    }
    unobserve() {}
    disconnect() {
      roCallbacks = roCallbacks.filter((c) => c !== this.cb);
    }
  } as unknown as typeof ResizeObserver;

  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get: () => 402 });
  Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => 740 });
});

beforeEach(() => {
  roCallbacks = [];
  mockIsCoarse = true;
  mockSettings = { mobileFontSize: 8, desktopFontSize: 14, terminalFontFamily: "" };
  mockUpdate.mockReset();
  window.localStorage?.removeItem("aoe-web-settings");
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const sampleFrame: LiveFrame = {
  content: "hello from iphone 18 pro\n",
  rows: 24,
  history: 100,
  cursor: { x: 0, y: 0 },
  altScreen: false,
  mouse: false,
  mouseSgr: false,
};

function makeProps(overrides: Partial<React.ComponentProps<typeof MobileLiveTerminal>> = {}) {
  return {
    frame: sampleFrame,
    connected: true,
    active: true,
    reading: false,
    sendResize: vi.fn(),
    setWindow: vi.fn(),
    setCadence: vi.fn(),
    enterReading: vi.fn(),
    returnToLive: vi.fn(),
    sendData: vi.fn(),
    uploadPastedImage: vi.fn().mockResolvedValue(null),
    forwardWheel: vi.fn(),
    forwardButton: vi.fn(),
    ctrlActiveRef: createRef<boolean>() as React.RefObject<boolean>,
    clearCtrl: vi.fn(),
    inputRef: createRef<HTMLTextAreaElement>(),
    onInputFocusChange: vi.fn(),
    bottomAlign: true,
    keyboardOpen: false,
    ...overrides,
  };
}

describe("MobileLiveTerminal iPhone 18 Pro readability & ergonomics", () => {
  it("promotes unsaved legacy 8px default to 13px with SF Mono stack on mobile", () => {
    const { container } = render(<MobileLiveTerminal {...makeProps()} />);
    const scroller = container.querySelector("[data-live-terminal] > div") as HTMLElement;
    expect(scroller.style.fontSize).toBe("13px");
    expect(scroller.style.fontFamily).toContain("SF Mono");
    expect(scroller.style.fontFamily).toContain("JetBrains Mono");
  });

  it("honors an explicit saved 8px mobileFontSize in localStorage", () => {
    window.localStorage.setItem("aoe-web-settings", JSON.stringify({ mobileFontSize: 8 }));
    const { container } = render(<MobileLiveTerminal {...makeProps()} />);
    const scroller = container.querySelector("[data-live-terminal] > div") as HTMLElement;
    expect(scroller.style.fontSize).toBe("8px");
  });

  it("keeps desktop font size and default font stack untouched on fine pointers", () => {
    mockIsCoarse = false;
    const { container } = render(<MobileLiveTerminal {...makeProps()} />);
    const scroller = container.querySelector("[data-live-terminal] > div") as HTMLElement;
    expect(scroller.style.fontSize).toBe("14px");
    expect(scroller.style.fontFamily).toBe("");
  });

  it("keeps the hidden keyboard textarea at >= 16px to prevent iOS Safari focus zoom", () => {
    render(<MobileLiveTerminal {...makeProps()} />);
    const textarea = screen.getByLabelText("Live terminal input") as HTMLTextAreaElement;
    expect(parseFloat(textarea.style.fontSize)).toBeGreaterThanOrEqual(16);
  });

  it("defers tmux resize while pinching and persists the exact final pinched font size", () => {
    vi.useFakeTimers();
    const sendResize = vi.fn();
    const { container } = render(<MobileLiveTerminal {...makeProps({ sendResize })} />);
    const scroller = container.querySelector("[data-live-terminal] > div") as HTMLElement;

    // Initial layout settles once.
    act(() => {
      for (const cb of [...roCallbacks]) cb();
      vi.advanceTimersByTime(200);
    });
    sendResize.mockClear();

    // Start 2-finger pinch (100px apart) and zoom out to 130px (~17px font).
    fireEvent.touchStart(scroller, {
      touches: [
        { clientX: 100, clientY: 200 },
        { clientX: 200, clientY: 200 },
      ],
    });
    fireEvent.touchMove(scroller, {
      touches: [
        { clientX: 85, clientY: 200 },
        { clientX: 215, clientY: 200 },
      ],
    });

    // HUD pill reflects the live pinched size and tmux is NOT flooded mid-pinch.
    expect(container.querySelector("[data-font-size-hud]")?.textContent).toBe("17px");
    act(() => {
      for (const cb of [...roCallbacks]) cb();
      vi.advanceTimersByTime(300);
    });
    expect(sendResize).not.toHaveBeenCalled();

    // End pinch: ONE settled tmux resize fires and 17px is persisted.
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [] });
    act(() => {
      vi.advanceTimersByTime(450);
    });
    expect(sendResize).toHaveBeenCalledTimes(1);
    expect(mockUpdate).toHaveBeenCalledWith({ mobileFontSize: 17 });
  });

  it("gives KeyboardFab and Back-to-live buttons >= 44px Apple HIG hit targets", () => {
    render(
      <>
        <MobileLiveTerminal {...makeProps({ reading: true })} />
        <KeyboardFab keyboardOpen={false} onToggle={vi.fn()} />
      </>,
    );
    const backBtn = screen.getByLabelText("Back to live");
    const fabBtn = screen.getByLabelText("Open keyboard");
    for (const btn of [backBtn, fabBtn]) {
      expect(btn.className).toContain("w-11");
      expect(btn.className).toContain("h-11");
      expect(btn.className).toContain("touch-manipulation");
    }
  });
});
