// @vitest-environment jsdom
//
// End-to-end keyboard-proxy isolation across MobileMainPane ->
// TerminalSessionStack + PairedShellPane -> LiveTerminalView ->
// MobileLiveTerminal. Opening `view="paired"` mounts the paired shell;
// returning to `view="agent"` must deactivate Paired so `[data-keyboard-proxy]`
// keydown and beforeinput events route solely to Agent (never duplicated and
// never hijacked by the hidden Paired shell).

import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, waitFor } from "@testing-library/react";
import type { SessionResponse } from "../../lib/types";
import type { useDiffComments } from "../../hooks/useDiffComments";
import { deliverMobileKeyboardProxyInput } from "../../lib/mobileKeyboardProxy";

const sendByRoute = vi.hoisted(() => ({
  agent: vi.fn(),
  paired: vi.fn(),
}));

vi.mock("../../lib/api", () => ({
  ensureSession: vi.fn().mockResolvedValue({ ok: true }),
  ensureTerminal: vi.fn().mockResolvedValue(true),
  pasteImage: vi.fn().mockResolvedValue(null),
}));

vi.mock("../../hooks/useLiveTerminal", () => ({
  useLiveTerminal: (_sessionId: string | null, wsPath = "live-ws") => {
    const sendData = wsPath.startsWith("live-ws") ? sendByRoute.agent : sendByRoute.paired;
    return {
      state: {
        connected: true,
        reconnecting: false,
        retryCount: 0,
        retryCountdown: 0,
        frame: {
          content: "ready\n",
          rows: 10,
          history: 0,
          cursor: { x: 0, y: 0 },
          altScreen: false,
          mouse: false,
          mouseSgr: false,
        },
        reading: false,
        isOwner: true,
        ownerKnown: true,
      },
      sendData,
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
    };
  },
}));

vi.mock("../../hooks/useMobileKeyboard", () => ({
  useMobileKeyboard: () => ({
    isMobile: true,
    keyboardOpen: false,
    keyboardHeight: 0,
    keyboardOcclusion: 0,
    stableViewportHeight: 0,
  }),
}));

vi.mock("../../hooks/useIsCoarsePointer", () => ({
  useIsCoarsePointer: () => true,
}));

vi.mock("../../hooks/useWebSettings", () => ({
  useWebSettings: () => ({
    settings: { mobileFontSize: 13, desktopFontSize: 14, terminalFontFamily: "" },
    update: vi.fn(),
  }),
}));

import { MobileMainPane } from "../MobileMainPane";

beforeAll(() => {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

let proxy: HTMLTextAreaElement;

beforeEach(() => {
  sendByRoute.agent.mockReset();
  sendByRoute.paired.mockReset();
  proxy = document.createElement("textarea");
  proxy.dataset.keyboardProxy = "";
  document.body.appendChild(proxy);
});

afterEach(() => {
  cleanup();
  proxy.remove();
});

function makeSession(): SessionResponse {
  return {
    id: "s1",
    title: "t",
    project_path: "/tmp/t",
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

const dummyComments = {
  count: 0,
  comments: [],
  introDraft: "",
  outroDraft: "",
  clearAfterSend: true,
  setIntroDraft: vi.fn(),
  setOutroDraft: vi.fn(),
  setClearAfterSend: vi.fn(),
  clearComments: vi.fn(),
} as unknown as ReturnType<typeof useDiffComments>;

function propsFor(view: "agent" | "paired", pairedMounted: boolean): Parameters<typeof MobileMainPane>[0] {
  const s = makeSession();
  return {
    view,
    pluginPanes: [],
    onBackToAgent: vi.fn(),
    pairedMounted,
    activeSession: s,
    activeSessionId: s.id,
    sessions: [s],
    webSettings: { persistentTerminals: true, maxPersistentTerminals: 3 },
    selectedFilePath: null,
    selectedRepoName: undefined,
    selectedFileLine: undefined,
    revision: 0,
    diffFiles: [],
    perRepoBases: [],
    warning: null,
    diffFilesLoading: false,
    onSelectFile: vi.fn(),
    onOpenFileRef: vi.fn(),
    onCloseFile: vi.fn(),
    onDiffRefresh: vi.fn(),
    commentsEnabled: false,
    commentSendEnabled: false,
    commentSendDisabledReason: "",
    diffComments: dummyComments,
    commentsIsMultiRepo: false,
    sendDialogOpen: false,
    onOpenSendDialog: vi.fn(),
    onCloseSendDialog: vi.fn(),
    onClearSelectedFile: vi.fn(),
    mobileAgentView: "terminal",
  };
}

describe("MobileMainPane keyboard-proxy isolation", () => {
  it("routes proxy keydown and beforeinput solely to Agent after visiting Paired and returning", async () => {
    const { container, rerender } = render(<MobileMainPane {...propsFor("agent", false)} />);
    await waitFor(() => expect(container.querySelectorAll("[data-live-terminal]")).toHaveLength(1));

    // Open paired shell so both Agent and Paired remain mounted.
    rerender(<MobileMainPane {...propsFor("paired", true)} />);
    await waitFor(() => expect(container.querySelectorAll("[data-live-terminal]")).toHaveLength(2));

    // While in Paired view, proxy input routes ONLY to Paired.
    proxy.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    deliverMobileKeyboardProxyInput({ inputType: "insertText", data: "ls", isComposing: false });
    expect(sendByRoute.paired).toHaveBeenCalledWith("\r");
    expect(sendByRoute.paired).toHaveBeenCalledWith("ls");
    expect(sendByRoute.agent).not.toHaveBeenCalled();

    sendByRoute.agent.mockClear();
    sendByRoute.paired.mockClear();

    // Return to Agent view: proxy input must route SOLELY to Agent (not duplicated, not hijacked).
    rerender(<MobileMainPane {...propsFor("agent", true)} />);
    proxy.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    deliverMobileKeyboardProxyInput({ inputType: "insertText", data: "hi", isComposing: false });

    expect(sendByRoute.agent).toHaveBeenCalledTimes(2);
    expect(sendByRoute.agent).toHaveBeenNthCalledWith(1, "\r");
    expect(sendByRoute.agent).toHaveBeenNthCalledWith(2, "hi");
    expect(sendByRoute.paired).not.toHaveBeenCalled();
  });
});
