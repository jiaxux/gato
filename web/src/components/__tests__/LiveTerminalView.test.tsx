// @vitest-environment jsdom
//
// Behavioral & regression tests for LiveTerminalView:
// 1. StrictMode Retry issues exactly 1 ensureSession call (no async side
//    effect inside a setState updater).
// 2. Switching sessions mid-retry aborts/drops the stale ensureSession result.
// 3. Inactive persistent pane (active={false}) ignores FOCUS_TERMINAL_EVENT
//    and does not steal the pending focus latch from the active pane.
// 4. Changing surface or terminalIndex re-ensures via ensureKey.

import { StrictMode } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionResponse } from "../../lib/types";
import {
  consumePendingTerminalFocus,
  dispatchFocusTerminal,
  setPendingTerminalFocus,
} from "../../lib/terminalFocus";

const mocks = vi.hoisted(() => ({
  ensureSession: vi.fn(),
  ensureTerminal: vi.fn(),
}));

vi.mock("../../lib/api", () => ({
  ensureSession: (id: string, signal?: AbortSignal) => mocks.ensureSession(id, signal),
  ensureTerminal: (id: string, index?: number, container?: boolean) => mocks.ensureTerminal(id, index, container),
  pasteImage: vi.fn().mockResolvedValue(null),
}));

vi.mock("../../hooks/useLiveTerminal", () => ({
  useLiveTerminal: () => ({
    state: {
      connected: true,
      reconnecting: false,
      retryCount: 0,
      retryCountdown: 0,
      frame: null,
      reading: false,
      isOwner: true,
      ownerKnown: true,
    },
    sendData: vi.fn(),
    forwardWheel: vi.fn(),
    forwardButton: vi.fn(),
    sendResize: vi.fn(),
    setWindow: vi.fn(),
    setCadence: vi.fn(),
    enterReading: vi.fn(),
    returnToLive: vi.fn(),
    manualReconnect: vi.fn(),
    claim: vi.fn(),
    maxRetries: 7,
  }),
}));

vi.mock("../../hooks/useMobileKeyboard", () => ({
  useMobileKeyboard: () => ({
    isMobile: false,
    keyboardOpen: false,
    keyboardHeight: 0,
    keyboardOcclusion: 0,
    stableViewportHeight: 0,
  }),
}));

vi.mock("../../hooks/useIsCoarsePointer", () => ({
  useIsCoarsePointer: () => false,
}));

vi.mock("../MobileLiveTerminal", () => ({
  MobileLiveTerminal: ({
    inputRef,
    active,
  }: {
    inputRef: React.RefObject<HTMLTextAreaElement | null>;
    active: boolean;
  }) => <textarea ref={inputRef} data-testid="live-input" data-active={String(active)} />,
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
  mocks.ensureTerminal.mockReset();
  consumePendingTerminalFocus("agent");
  consumePendingTerminalFocus("paired");
});

afterEach(() => {
  cleanup();
  consumePendingTerminalFocus("agent");
  consumePendingTerminalFocus("paired");
});

describe("LiveTerminalView", () => {
  it("issues exactly 1 ensureSession on Retry under React.StrictMode", async () => {
    mocks.ensureSession.mockResolvedValue({ ok: false, message: "first failure" });

    render(
      <StrictMode>
        <LiveTerminalView session={makeSession("s1")} />
      </StrictMode>,
    );

    await waitFor(() => expect(screen.getByText("first failure")).toBeTruthy());
    mocks.ensureSession.mockClear();
    mocks.ensureSession.mockResolvedValueOnce({ ok: true });

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());
    expect(mocks.ensureSession).toHaveBeenCalledTimes(1);
  });

  it("drops a stale retry result when the session switches mid-retry", async () => {
    let resolveRetryS1: (v: { ok: boolean; message?: string }) => void = () => {};
    let retrySignal: AbortSignal | undefined;

    mocks.ensureSession.mockResolvedValueOnce({ ok: false, message: "s1 failed" });
    const { rerender } = render(<LiveTerminalView session={makeSession("s1")} />);
    await waitFor(() => expect(screen.getByText("s1 failed")).toBeTruthy());

    mocks.ensureSession.mockImplementationOnce((_id: string, signal?: AbortSignal) => {
      retrySignal = signal;
      return new Promise((r) => {
        resolveRetryS1 = r;
      });
    });

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(mocks.ensureSession).toHaveBeenCalledTimes(2));

    // Switch to s2 while s1's retry is still in flight.
    mocks.ensureSession.mockResolvedValueOnce({ ok: true });
    rerender(<LiveTerminalView session={makeSession("s2")} />);
    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());
    expect(retrySignal?.aborted).toBe(true);

    // Stale s1 retry settles with an error; s2 must remain ready.
    await act(async () => {
      resolveRetryS1({ ok: false, message: "late s1 error" });
      await Promise.resolve();
    });
    expect(screen.getByTestId("live-input")).toBeTruthy();
    expect(screen.queryByText("late s1 error")).toBeNull();
  });

  it("keeps inactive persistent panes from handling FOCUS_TERMINAL_EVENT or stealing the focus latch", async () => {
    mocks.ensureSession.mockResolvedValue({ ok: true });
    setPendingTerminalFocus("agent");

    render(
      <>
        <LiveTerminalView session={makeSession("s-hidden")} active={false} />
        <LiveTerminalView session={makeSession("s-active")} active={true} />
      </>,
    );

    const inputs = await screen.findAllByTestId("live-input");
    const hiddenInput = inputs.find((el) => el.getAttribute("data-active") === "false") as HTMLTextAreaElement;
    const activeInput = inputs.find((el) => el.getAttribute("data-active") === "true") as HTMLTextAreaElement;

    // The active pane (not the hidden one) consumed the pending latch.
    expect(document.activeElement).toBe(activeInput);

    // Blur and dispatch Cmd+` focus event: only the active pane should focus.
    activeInput.blur();
    expect(document.activeElement).not.toBe(activeInput);

    act(() => dispatchFocusTerminal("agent"));
    expect(document.activeElement).toBe(activeInput);
    expect(document.activeElement).not.toBe(hiddenInput);
  });

  it("re-ensures when surface or terminalIndex changes for the same session", async () => {
    mocks.ensureTerminal.mockResolvedValue(true);
    const session = makeSession("s1");
    const { rerender } = render(<LiveTerminalView session={session} surface="paired-host" terminalIndex={0} />);

    await waitFor(() => expect(mocks.ensureTerminal).toHaveBeenCalledWith("s1", 0, false));
    await waitFor(() => expect(screen.getByTestId("live-input")).toBeTruthy());

    rerender(<LiveTerminalView session={session} surface="paired-host" terminalIndex={1} />);
    await waitFor(() => expect(mocks.ensureTerminal).toHaveBeenCalledWith("s1", 1, false));

    rerender(<LiveTerminalView session={session} surface="paired-container" terminalIndex={1} />);
    await waitFor(() => expect(mocks.ensureTerminal).toHaveBeenCalledWith("s1", 1, true));
  });
});
