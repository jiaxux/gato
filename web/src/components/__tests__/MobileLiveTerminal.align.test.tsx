// @vitest-environment jsdom
//
// The agent surface bottom-aligns its screen chat-style (`mt-auto`) so a short
// screen's prompt sits just above the keyboard. The paired host/container
// shells are ordinary terminals and must top-align, so a near-empty bash prompt
// shows at the top of the pane like a normal terminal window rather than
// floating at the bottom. `bottomAlign` toggles that.

import { createRef } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { MobileLiveTerminal } from "../MobileLiveTerminal";
import type { LiveFrame } from "../../hooks/useLiveTerminal";

const webSettingsState = vi.hoisted(() => ({
  settings: { mobileFontSize: 14, desktopFontSize: 14, terminalLineHeight: 1.2 },
}));

vi.mock("../../hooks/useWebSettings", () => ({
  useWebSettings: () => ({ settings: webSettingsState.settings, update: vi.fn() }),
}));

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  webSettingsState.settings = { mobileFontSize: 14, desktopFontSize: 14, terminalLineHeight: 1.2 };
});

beforeAll(() => {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

const frame: LiveFrame = {
  content: "$ \n",
  rows: 3,
  history: 1000,
  cursor: null,
  altScreen: false,
  mouse: false,
  mouseSgr: false,
};

function renderTerm(bottomAlign: boolean) {
  const utils = render(
    <MobileLiveTerminal
      frame={frame}
      connected
      active
      reading={false}
      sendResize={vi.fn()}
      setWindow={vi.fn()}
      setCadence={vi.fn()}
      enterReading={vi.fn()}
      returnToLive={vi.fn()}
      sendData={vi.fn()}
      forwardWheel={vi.fn()}
      forwardButton={vi.fn()}
      ctrlActiveRef={createRef<boolean>() as React.RefObject<boolean>}
      clearCtrl={vi.fn()}
      inputRef={createRef<HTMLTextAreaElement>()}
      onInputFocusChange={vi.fn()}
      bottomAlign={bottomAlign}
      keyboardOpen={false}
    />,
  );
  return utils.container.querySelector("[data-live-content]") as HTMLElement;
}

describe("MobileLiveTerminal screen alignment", () => {
  it("bottom-aligns the agent surface (mt-auto)", () => {
    expect(renderTerm(true).className).toContain("mt-auto");
  });

  it("top-aligns a paired shell like a normal terminal (no mt-auto)", () => {
    expect(renderTerm(false).className).not.toContain("mt-auto");
  });
});

function frameWithLastNonBlank(lastNonBlankIdx: number, totalRows = 35): LiveFrame {
  const rows: string[] = [];
  for (let i = 0; i < totalRows; i++) {
    rows.push(i <= lastNonBlankIdx ? `row-${i}` : "");
  }
  return {
    content: rows.join("\n") + "\n",
    rows: totalRows,
    history: 0,
    cursor: null,
    altScreen: false,
    mouse: false,
    mouseSgr: false,
  };
}

describe("MobileLiveTerminal shrink debounce & reading mode stability", () => {
  it("does not clip regrown rows when lastNonBlankRow drops 30 -> 19 -> 25 before SHRINK_DELAY_MS", () => {
    vi.useFakeTimers();
    const baseProps = {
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
    };

    const { container, rerender } = render(<MobileLiveTerminal {...baseProps} frame={frameWithLastNonBlank(30)} />);
    expect(container.querySelector("[data-live-content]")?.textContent).toContain("row-30");

    // Drop to row 19 (schedules shrink debounce).
    rerender(<MobileLiveTerminal {...baseProps} frame={frameWithLastNonBlank(19)} />);
    act(() => {
      vi.advanceTimersByTime(500);
    });

    // Regrow to row 25 before the 1500ms shrink timer fires.
    rerender(<MobileLiveTerminal {...baseProps} frame={frameWithLastNonBlank(25)} />);

    // Let the shrink timer finish: all 26 rows (0..25) must stay rendered.
    act(() => {
      vi.advanceTimersByTime(1500);
    });

    const content = container.querySelector("[data-live-content]")?.textContent ?? "";
    expect(content).toContain("row-25");
    expect(content).toContain("row-20");
    expect(content).not.toContain("row-26");
  });

  it("stays in reading mode on desktop when lineHeight changes while focused", () => {
    vi.useFakeTimers();
    const returnToLive = vi.fn();
    const inputRef = createRef<HTMLTextAreaElement>();
    const baseProps = {
      frame: frameWithLastNonBlank(10, 12),
      connected: true,
      active: true,
      reading: false,
      sendResize: vi.fn(),
      setWindow: vi.fn(),
      setCadence: vi.fn(),
      enterReading: vi.fn(),
      returnToLive,
      sendData: vi.fn(),
      uploadPastedImage: vi.fn().mockResolvedValue(null),
      forwardWheel: vi.fn(),
      forwardButton: vi.fn(),
      ctrlActiveRef: createRef<boolean>() as React.RefObject<boolean>,
      clearCtrl: vi.fn(),
      inputRef,
      onInputFocusChange: vi.fn(),
      bottomAlign: true,
      keyboardOpen: false,
    };

    const { rerender } = render(<MobileLiveTerminal {...baseProps} />);

    // Focus the hidden textarea (desktop typing session) and flush its initial rAF.
    fireEvent.focus(inputRef.current!);
    act(() => {
      vi.advanceTimersByTime(50);
    });
    returnToLive.mockClear();

    // User enters reading mode while staying focused, then changes terminalLineHeight.
    rerender(<MobileLiveTerminal {...baseProps} reading={true} />);
    webSettingsState.settings = { mobileFontSize: 14, desktopFontSize: 14, terminalLineHeight: 1.5 };
    rerender(<MobileLiveTerminal {...baseProps} reading={true} />);
    act(() => {
      vi.advanceTimersByTime(50);
    });

    // Changing lineHeight must NOT yank the desktop reader out of reading mode.
    expect(returnToLive).not.toHaveBeenCalled();
  });
});
