// @vitest-environment jsdom
//
// Observer-mode UI contract for LiveTerminalView:
// 1. Narrow viewports (<768px) default to non-resizing Observe mode: passes
//    `{ observe: true }` to useLiveTerminal, hides the takeover banner, and
//    shows the compact `[data-live-fit-toggle]` pill.
// 2. Tapping `[data-live-fit-toggle]` opts into "Fit to screen" (`observe: false`)
//    and tapping again returns to "Observe" (`observe: true`).
// 3. Switching sessions resets the opt-in override back to Observe on narrow screens.
// 4. Wide viewports (>=768px) default to normal sizing (`{ observe: false }`),
//    omit the toggle pill, and show the takeover banner when another device owns size.

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionResponse } from "../../lib/types";
import type { LiveTerminalState, UseLiveTerminalOptions } from "../../hooks/useLiveTerminal";

const mocks = vi.hoisted(() => ({
  ensureSession: vi.fn(),
  isWide: false,
  claim: vi.fn(),
  liveState: {
    connected: true,
    reconnecting: false,
    retryCount: 0,
    retryCountdown: 0,
    frame: {
      content: "desktop output\n",
      cols: 160,
      rows: 48,
      history: 10,
      cursor: { x: 0, y: 0 },
      altScreen: false,
      mouse: false,
      mouseSgr: false,
    },
    reading: false,
    isOwner: false,
    ownerKnown: true,
    observing: true,
  } as LiveTerminalState,
  useLiveTerminalCalls: [] as Array<{
    sessionId: string | null;
    wsPath: string;
    options?: UseLiveTerminalOptions;
  }>,
}));

vi.mock("../../lib/api", () => ({
  ensureSession: (id: string, signal?: AbortSignal) => mocks.ensureSession(id, signal),
  ensureTerminal: vi.fn().mockResolvedValue(true),
  pasteImage: vi.fn().mockResolvedValue(null),
}));

vi.mock("../../hooks/useIsWideViewport", () => ({
  useIsWideViewport: () => mocks.isWide,
}));

vi.mock("../../hooks/useIsCoarsePointer", () => ({
  useIsCoarsePointer: () => !mocks.isWide,
}));

vi.mock("../../hooks/useMobileKeyboard", () => ({
  useMobileKeyboard: () => ({
    isMobile: !mocks.isWide,
    keyboardOpen: false,
    keyboardHeight: 0,
    keyboardOcclusion: 0,
    stableViewportHeight: 0,
  }),
}));

vi.mock("../../hooks/useLiveTerminal", () => ({
  useLiveTerminal: (
    sessionId: string | null,
    wsPath = "live-ws",
    _onClipboard?: (text: string) => void,
    options?: UseLiveTerminalOptions,
  ) => {
    mocks.useLiveTerminalCalls.push({ sessionId, wsPath, options });
    return {
      state: mocks.liveState,
      sendData: vi.fn(),
      forwardWheel: vi.fn(),
      forwardButton: vi.fn(),
      sendResize: vi.fn(),
      setWindow: vi.fn(),
      setCadence: vi.fn(),
      enterReading: vi.fn(),
      returnToLive: vi.fn(),
      manualReconnect: vi.fn(),
      claim: mocks.claim,
      maxRetries: 7,
    };
  },
}));

vi.mock("../MobileLiveTerminal", () => ({
  MobileLiveTerminal: ({ inputRef }: { inputRef: React.RefObject<HTMLTextAreaElement | null> }) => (
    <textarea ref={inputRef} data-testid="live-input" />
  ),
}));

import { LiveTerminalView } from "../LiveTerminalView";

function makeSession(id = "s1"): SessionResponse {
  return {
    id,
    title: id,
    project_path: `/tmp/${id}`,
    group_path: "/tmp",
    tool: "claude",
    status: "Running",
    yolo_mode: false,
    created_at: new Date().toISOString(),
    last_accessed_at: null,
    last_error: null,
    branch: null,
    main_repo_path: null,
    is_sandboxed: false,
    has_terminal: true,
    profile: "default",
    workspace_repos: [],
  } as SessionResponse;
}

beforeEach(() => {
  mocks.ensureSession.mockReset();
  mocks.ensureSession.mockResolvedValue({ ok: true });
  mocks.claim.mockReset();
  mocks.useLiveTerminalCalls.length = 0;
  mocks.isWide = false;
  mocks.liveState = {
    connected: true,
    reconnecting: false,
    retryCount: 0,
    retryCountdown: 0,
    frame: {
      content: "desktop output\n",
      cols: 160,
      rows: 48,
      history: 10,
      cursor: { x: 0, y: 0 },
      altScreen: false,
      mouse: false,
      mouseSgr: false,
    },
    reading: false,
    isOwner: false,
    ownerKnown: true,
    observing: true,
  };
});

afterEach(() => {
  cleanup();
});

describe("LiveTerminalView observer mode", () => {
  it("defaults narrow viewports to Observe mode, hides takeover banner, and toggles Fit to screen", async () => {
    const { container } = render(<LiveTerminalView session={makeSession("s1")} />);
    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());

    // Narrow viewport passes observe: true by default.
    const readyCall = mocks.useLiveTerminalCalls.at(-1);
    expect(readyCall?.sessionId).toBe("s1");
    expect(readyCall?.options).toEqual({ observe: true });

    // Takeover banner is hidden while observing.
    expect(container.querySelector("[data-live-takeover]")).toBeNull();

    // Compact toggle pill renders in Observe state.
    const toggle = container.querySelector("[data-live-fit-toggle]") as HTMLButtonElement | null;
    expect(toggle).not.toBeNull();
    expect(toggle?.textContent).toContain("Observe");
    expect(toggle?.getAttribute("aria-pressed")).toBe("false");
    expect(toggle?.getAttribute("data-observing")).toBe("true");

    // Clicking the pill opts into "Fit to screen" (observe: false).
    mocks.liveState = { ...mocks.liveState, observing: false, isOwner: false };
    fireEvent.click(toggle!);

    expect(mocks.useLiveTerminalCalls.at(-1)?.options).toEqual({ observe: false });
    expect(toggle?.textContent).toContain("Fit to screen");
    expect(toggle?.getAttribute("aria-pressed")).toBe("true");
    expect(toggle?.getAttribute("data-observing")).toBe("false");
    // When not observing and not owner, the takeover banner is eligible to display.
    expect(container.querySelector("[data-live-takeover]")).not.toBeNull();

    // Clicking the pill again returns to Observe mode and hides the takeover banner.
    mocks.liveState = { ...mocks.liveState, observing: true, isOwner: false };
    fireEvent.click(toggle!);

    expect(mocks.useLiveTerminalCalls.at(-1)?.options).toEqual({ observe: true });
    expect(toggle?.textContent).toContain("Observe");
    expect(toggle?.getAttribute("aria-pressed")).toBe("false");
    expect(container.querySelector("[data-live-takeover]")).toBeNull();
  });

  it("resets Fit-to-screen override back to Observe when switching sessions on narrow screens", async () => {
    const { container, rerender } = render(<LiveTerminalView session={makeSession("s1")} />);
    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());

    const toggle = container.querySelector("[data-live-fit-toggle]") as HTMLButtonElement;
    fireEvent.click(toggle);
    expect(mocks.useLiveTerminalCalls.at(-1)?.options).toEqual({ observe: false });

    // Switch to another session: must default safely back to observe: true.
    rerender(<LiveTerminalView session={makeSession("s2")} />);
    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());
    expect(mocks.useLiveTerminalCalls.at(-1)?.sessionId).toBe("s2");
    expect(mocks.useLiveTerminalCalls.at(-1)?.options).toEqual({ observe: true });
  });

  it("defaults wide viewports to non-observing mode, omits toggle pill, and shows takeover banner when non-owner", async () => {
    mocks.isWide = true;
    mocks.liveState = {
      ...mocks.liveState,
      isOwner: false,
      ownerKnown: true,
      observing: false,
    };

    const { container } = render(<LiveTerminalView session={makeSession("s1")} />);
    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());

    expect(mocks.useLiveTerminalCalls.at(-1)?.options).toEqual({ observe: false });
    expect(container.querySelector("[data-live-fit-toggle]")).toBeNull();

    const takeover = container.querySelector("[data-live-takeover]") as HTMLButtonElement | null;
    expect(takeover).not.toBeNull();
    fireEvent.click(takeover!);
    expect(mocks.claim).toHaveBeenCalledTimes(1);
  });
});
