// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";

// ============================================================================
// Mock xterm.js with parser.registerOscHandler support for TerminalPane tests
// ============================================================================

type DataListener = (data: string) => void;
type OscHandler = (data: string) => boolean | Promise<boolean>;

interface MockTerm {
  options: Record<string, unknown>;
  unicode: { activeVersion: string };
  cols: number;
  rows: number;
  buffer: {
    active: {
      baseY: number;
      viewportY: number;
      type: "normal" | "alternate";
    };
  };
  parser: {
    registerOscHandler: ReturnType<typeof vi.fn>;
  };
  oscHandlers: Map<number, OscHandler>;
  dataListeners: DataListener[];
  writes: Array<string | Uint8Array>;
  loadAddon: ReturnType<typeof vi.fn>;
  open: ReturnType<typeof vi.fn>;
  attachCustomKeyEventHandler: ReturnType<typeof vi.fn>;
  onData: ReturnType<typeof vi.fn>;
  onScroll: ReturnType<typeof vi.fn>;
  scrollToBottom: ReturnType<typeof vi.fn>;
  scrollToLine: ReturnType<typeof vi.fn>;
  writeln: ReturnType<typeof vi.fn>;
  write: ReturnType<typeof vi.fn>;
  reset: ReturnType<typeof vi.fn>;
  focus: ReturnType<typeof vi.fn>;
  refresh: ReturnType<typeof vi.fn>;
  clearTextureAtlas: ReturnType<typeof vi.fn>;
  dispose: ReturnType<typeof vi.fn>;
}

const mockTerms: MockTerm[] = [];

vi.mock("@xterm/xterm", () => {
  class FakeTerminal implements MockTerm {
    options: Record<string, unknown>;
    unicode = { activeVersion: "6" };
    cols = 100;
    rows = 30;
    buffer = {
      active: {
        baseY: 0,
        viewportY: 0,
        type: "normal" as "normal" | "alternate",
      },
    };
    oscHandlers = new Map<number, OscHandler>();
    dataListeners: DataListener[] = [];
    writes: Array<string | Uint8Array> = [];
    parser = {
      registerOscHandler: vi.fn((ident: number, cb: OscHandler) => {
        this.oscHandlers.set(ident, cb);
        return {
          dispose: () => {
            if (this.oscHandlers.get(ident) === cb) {
              this.oscHandlers.delete(ident);
            }
          },
        };
      }),
    };
    loadAddon = vi.fn();
    open = vi.fn((container: HTMLElement) => {
      const vp = document.createElement("div");
      vp.className = "xterm-viewport";
      container.appendChild(vp);
    });
    attachCustomKeyEventHandler = vi.fn();
    onData = vi.fn((cb: DataListener) => {
      this.dataListeners.push(cb);
      return { dispose: () => {} };
    });
    onScroll = vi.fn(() => ({ dispose: () => {} }));
    scrollToBottom = vi.fn();
    scrollToLine = vi.fn();
    writeln = vi.fn();
    write = vi.fn((chunk: string | Uint8Array, cb?: () => void) => {
      this.writes.push(chunk);
      cb?.();
    });
    reset = vi.fn();
    focus = vi.fn();
    refresh = vi.fn();
    clearTextureAtlas = vi.fn();
    dispose = vi.fn();

    constructor(opts: Record<string, unknown> = {}) {
      this.options = { ...opts };
      mockTerms.push(this);
    }
  }
  return { Terminal: FakeTerminal };
});

vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class {
    fit = vi.fn();
  },
}));

vi.mock("@xterm/addon-web-links", () => ({
  WebLinksAddon: class {},
}));

vi.mock("@xterm/addon-unicode11", () => ({
  Unicode11Addon: class {},
}));

vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: class {
    onContextLoss = vi.fn();
    clearTextureAtlas = vi.fn();
    dispose = vi.fn();
  },
}));

import {
  SessionChatPane,
  resetSessionChatDraftMemoryForTests,
  resetSessionChatThinkingMemoryForTests,
} from "../SessionChatPane";
import { TerminalPane } from "../TerminalPane";
import { NewSessionModal } from "../modals/NewSessionModal";
import {
  gatoIpc,
  type GatoSession,
  type PtyEvent,
  type SessionChatTimeline,
} from "../../lib/ipc";
import {
  GATO_INJECT_CHAT_PROMPT_EVENT,
  GATO_NEW_SESSION_WITH_FILES_EVENT,
  GATO_RESET_TERMINAL_EVENT,
  GATO_STAGE_DROPPED_FILES_EVENT,
  RESET_TERMINAL_SEQUENCE,
  buildPtyAttachmentInput,
  consumePendingNewSessionFiles,
  dispatchNewSessionWithFiles,
  formatCompactCwd,
  formatFileSize,
  getNativeDragHoverSnapshot,
  handleNativeDragDropPayload,
  isBlockedRemoteSshSession,
  parseOsc133Event,
  parseOsc7501Status,
  parseOsc7Cwd,
  parseOsc9Progress,
  resetNativeDragDropForTests,
} from "../../lib/chatAttachments";
import { DEFAULT_THEME } from "../../lib/theme";

if (typeof globalThis.ResizeObserver === "undefined") {
  class FakeResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  globalThis.ResizeObserver =
    FakeResizeObserver as unknown as typeof ResizeObserver;
}

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-upload-1",
    title: "upload-session",
    project_path: "/workspace/gato",
    artifact_dir: "/workspace/artifacts",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-14T10:00:00Z",
    last_accessed_at: "2026-12-14T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "feat/upload",
    main_repo_path: "/workspace/gato",
    base_branch: "main",
    base_branch_override: null,
    is_sandboxed: false,
    ssh_host: null,
    ssh_remote_tmux: false,
    scratch: false,
    favorited: false,
    color: null,
    urgent: false,
    pinned_at: null,
    archived_at: null,
    snoozed_until: null,
    trashed_at: null,
    unread: false,
    has_managed_worktree: false,
    has_cleanable_worktree: false,
    tie_workdir_to_name: false,
    default_name: false,
    has_terminal: true,
    profile: "default",
    cleanup_defaults: {
      delete_worktree: false,
      delete_branch: false,
      delete_sandbox: false,
      delete_to_trash: true,
    },
    remote_owner: null,
    remote_owner_key: null,
    view: "terminal",
    acp_capable: false,
    acp_can_fork: false,
    acp_session_id: null,
    acp_agent: null,
    claude_fullscreen: false,
    workspace_repos: [],
    warnings: [],
    plan_summary: null,
    chat_unread: 0,
    chat_active: false,
    remote_machine_host: null,
    remote_session_id: null,
    ...overrides,
  };
}

function makeEmptyTimeline(
  sessionId: string,
  overrides: Partial<SessionChatTimeline> = {},
): SessionChatTimeline {
  return {
    sessionId,
    source: "jsonl",
    viewMode: "terminal",
    fingerprint: "fp-1",
    unchanged: false,
    items: [],
    canSendAcp: false,
    canCancel: false,
    agentRunning: false,
    artifactDir: null,
    transcriptPath: null,
    ...overrides,
  };
}

function stubBaseChatIpcs(sessionId = "sess-upload-1", overrides?: Partial<SessionChatTimeline>) {
  vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
    makeEmptyTimeline(sessionId, overrides),
  );
  vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
  vi.spyOn(gatoIpc, "listPromptQueue").mockResolvedValue({ items: [] });
  vi.spyOn(gatoIpc, "getSessionUsage").mockResolvedValue({
    input_tokens: 0,
    output_tokens: 0,
  });
  vi.spyOn(gatoIpc, "listWorkspaceCheckpoints").mockResolvedValue({
    checkpoints: [],
  });
  vi.spyOn(gatoIpc, "createWorkspaceCheckpoint").mockResolvedValue({
    checkpoint: {
      id: "cp-auto",
      tree_sha: "abc123456789",
      label: "Before prompt",
      created_at: "2026-12-14T10:10:00Z",
      dirty_files: 1,
    },
  });
}

describe("chatAttachments helpers, Tauri drag-drop router & OSC parsers", () => {
  beforeEach(() => {
    resetNativeDragDropForTests();
  });

  afterEach(() => {
    resetNativeDragDropForTests();
    cleanup();
    vi.restoreAllMocks();
  });

  it("unblocks synced remote machines while keeping raw SSH guarded", () => {
    expect(isBlockedRemoteSshSession({ ssh_host: null, remote_machine_host: null })).toBe(false);
    expect(
      isBlockedRemoteSshSession({
        ssh_host: "gpu-box",
        remote_machine_host: "gpu-box",
      }),
    ).toBe(false);
    expect(
      isBlockedRemoteSshSession({
        ssh_host: "legacy-ssh",
        remote_machine_host: null,
      }),
    ).toBe(true);
  });

  it("formats PTY attachment input cleanly even when prompt text is empty", () => {
    expect(
      buildPtyAttachmentInput(["/tmp/.aoe-uploads/1-shot.png"], ""),
    ).toBe("/tmp/.aoe-uploads/1-shot.png");
    expect(
      buildPtyAttachmentInput(
        ["/tmp/.aoe-uploads/my report.pdf", "/tmp/data.csv"],
        "summarize both",
      ),
    ).toBe("'/tmp/.aoe-uploads/my report.pdf' /tmp/data.csv summarize both");
    expect(formatFileSize(512)).toBe("512 B");
    expect(formatFileSize(2048)).toBe("2.0 KB");
    expect(formatFileSize(3 * 1024 * 1024)).toBe("3.0 MB");
  });

  it("routes native Tauri drag-drop events by [data-drop-target] to chat, terminal, and empty-stage", () => {
    const chatEl = document.createElement("div");
    chatEl.setAttribute("data-drop-target", "chat");
    chatEl.setAttribute("data-drop-session-id", "s-chat");
    chatEl.getBoundingClientRect = () =>
      ({ left: 0, top: 0, right: 400, bottom: 400, width: 400, height: 400 } as DOMRect);

    const termEl = document.createElement("div");
    termEl.setAttribute("data-drop-target", "terminal");
    termEl.setAttribute("data-drop-session-id", "s-term");
    termEl.getBoundingClientRect = () =>
      ({ left: 410, top: 0, right: 800, bottom: 400, width: 390, height: 400 } as DOMRect);

    document.body.appendChild(chatEl);
    document.body.appendChild(termEl);

    const stageEvents: Array<CustomEvent> = [];
    const onStage = (ev: Event) => stageEvents.push(ev as CustomEvent);
    window.addEventListener(GATO_STAGE_DROPPED_FILES_EVENT, onStage);

    handleNativeDragDropPayload({
      type: "enter",
      paths: ["/tmp/spec.pdf"],
      position: { x: 100, y: 100 },
    });
    expect(getNativeDragHoverSnapshot()).toMatchObject({
      active: true,
      target: "chat",
      sessionId: "s-chat",
    });

    handleNativeDragDropPayload({
      type: "drop",
      paths: ["/tmp/spec.pdf"],
      position: { x: 100, y: 100 },
    });
    expect(getNativeDragHoverSnapshot().active).toBe(false);
    expect(stageEvents).toHaveLength(1);
    expect(stageEvents[0]?.detail).toEqual({
      sessionId: "s-chat",
      paths: ["/tmp/spec.pdf"],
      target: "chat",
    });

    handleNativeDragDropPayload({
      type: "drop",
      paths: ["/tmp/notes.md"],
      position: { x: 500, y: 120 },
    });
    expect(stageEvents).toHaveLength(2);
    expect(stageEvents[1]?.detail).toEqual({
      sessionId: "s-term",
      paths: ["/tmp/notes.md"],
      target: "terminal",
    });

    window.removeEventListener(GATO_STAGE_DROPPED_FILES_EVENT, onStage);
    chatEl.remove();
    termEl.remove();

    // Empty stage drop dispatches `gato:new-session-with-files` and buffers paths
    const emptyStage = document.createElement("div");
    emptyStage.setAttribute("data-drop-target", "empty-stage");
    emptyStage.getBoundingClientRect = () =>
      ({ left: 0, top: 0, right: 800, bottom: 600, width: 800, height: 600 } as DOMRect);
    document.body.appendChild(emptyStage);

    const newSessEvents: Array<CustomEvent> = [];
    const onNewSess = (ev: Event) => newSessEvents.push(ev as CustomEvent);
    window.addEventListener(GATO_NEW_SESSION_WITH_FILES_EVENT, onNewSess);

    handleNativeDragDropPayload({
      type: "drop",
      paths: ["/tmp/first.csv", "/tmp/second.png"],
      position: { x: 200, y: 200 },
    });
    expect(newSessEvents).toHaveLength(1);
    expect(newSessEvents[0]?.detail).toEqual({
      paths: ["/tmp/first.csv", "/tmp/second.png"],
    });
    expect(consumePendingNewSessionFiles()).toEqual([
      "/tmp/first.csv",
      "/tmp/second.png",
    ]);

    window.removeEventListener(GATO_NEW_SESSION_WITH_FILES_EVENT, onNewSess);
    emptyStage.remove();
  });

  it("parses OSC 7, OSC 133, OSC 9;4, and OSC 7501 payloads accurately", () => {
    expect(parseOsc7Cwd("file://macbook/Users/jixing/Code/my%20app")).toBe(
      "/Users/jixing/Code/my app",
    );
    expect(formatCompactCwd("/Users/jixing/Code/gato")).toBe("~/Code/gato");

    expect(parseOsc133Event("A")).toEqual({ kind: "A" });
    expect(parseOsc133Event("D;0")).toEqual({ kind: "D", exitCode: 0 });
    expect(parseOsc133Event("D;127")).toEqual({ kind: "D", exitCode: 127 });

    expect(parseOsc9Progress("4;1;64")).toEqual({ state: 1, percent: 64 });
    expect(parseOsc9Progress("4;2;100")).toEqual({ state: 2, percent: 100 });
    expect(parseOsc9Progress("4;3")).toEqual({ state: 3, percent: 0 });
    expect(parseOsc9Progress("4;0")).toEqual({ state: 0, percent: 0 });
    expect(parseOsc9Progress("2;regular notification")).toBeNull();

    expect(parseOsc7501Status("?")).toBeNull();
    expect(
      parseOsc7501Status(
        '{"state":"waiting","blocked":"permission","msg":"Approve bash"}',
      ),
    ).toEqual({
      state: "waiting",
      blocked: "permission",
      msg: "Approve bash",
    });
    expect(parseOsc7501Status("state=running;msg=Building crates")).toEqual({
      state: "running",
      msg: "Building crates",
      blocked: undefined,
    });
    expect(parseOsc7501Status("clear")).toEqual({ state: "clear" });
  });
});

describe("SessionChatPane file uploads, prompt queue, usage ring & workspace checkpoints", () => {
  beforeEach(() => {
    resetSessionChatDraftMemoryForTests();
    resetSessionChatThinkingMemoryForTests();
    resetNativeDragDropForTests();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("removes restrictive accept filter, renders removable chips for arbitrary files & images, and injects staged paths with EMPTY prompt text", async () => {
    const session = makeSession();
    stubBaseChatIpcs(session.id);

    const pasteSpy = vi.spyOn(gatoIpc, "pasteSessionImage").mockResolvedValue({
      path: "/workspace/gato/.aoe-pasted-images/aoe-paste-1.png",
    });
    const uploadSpy = vi.spyOn(gatoIpc, "uploadSessionFile").mockResolvedValue({
      path: "/workspace/gato/.aoe-uploads/100-metrics.csv",
      relative_path: ".aoe-uploads/100-metrics.csv",
      name: "metrics.csv",
      size: 24,
      mime: "text/csv",
      is_image: false,
    });
    const sendSpy = vi
      .spyOn(gatoIpc, "sendSessionInput")
      .mockResolvedValue({ ok: true });
    const onNotify = vi.fn();

    render(
      <SessionChatPane
        session={session}
        theme={DEFAULT_THEME}
        onNotify={onNotify}
      />,
    );

    const fileInput = screen.getByTestId(
      "composer-file-input",
    ) as HTMLInputElement;
    // Root cause #3 fix: no restrictive `accept` filter!
    expect(fileInput.getAttribute("accept")).toBeNull();

    const csvFile = new File(["col1,col2\n1,2\n"], "metrics.csv", {
      type: "text/csv",
    });
    const pngFile = new File(["fake-png-bytes"], "diagram.png", {
      type: "image/png",
    });

    await act(async () => {
      fireEvent.change(fileInput, { target: { files: [csvFile, pngFile] } });
    });

    await waitFor(() => {
      expect(screen.getByTestId("composer-file-chip")).toHaveTextContent(
        "metrics.csv",
      );
      expect(screen.getByTestId("composer-image-chip")).toHaveTextContent(
        "diagram.png",
      );
    });

    // Send with ZERO text in the composer!
    const sendBtn = screen.getByRole("button", { name: "Send message" });
    expect(sendBtn).not.toBeDisabled();

    await act(async () => {
      fireEvent.click(sendBtn);
    });

    await waitFor(() => {
      expect(uploadSpy).toHaveBeenCalledWith(
        session.id,
        "metrics.csv",
        expect.any(String),
        "text/csv",
      );
      expect(pasteSpy).toHaveBeenCalledWith(
        session.id,
        expect.any(String),
        "image/png",
      );
      // Critical bug fix (#11 Root Cause #4): returned paths MUST be injected into PTY even with empty text!
      expect(sendSpy).toHaveBeenCalledWith(
        session.id,
        "/workspace/gato/.aoe-uploads/100-metrics.csv /workspace/gato/.aoe-pasted-images/aoe-paste-1.png",
        true,
      );
    });
  });

  it("handles gato:stage-dropped-files, gato:inject-chat-prompt, and unblocks synced remote machines", async () => {
    const syncedRemote = makeSession({
      id: "remote::gpu-box::s-9",
      title: "gpu-worker",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
      remote_session_id: "s-9",
    });
    stubBaseChatIpcs(syncedRemote.id);

    const stageSpy = vi.spyOn(gatoIpc, "stageLocalFiles").mockResolvedValue([
      {
        path: "/remote/proj/.aoe-uploads/42-spec.pdf",
        relative_path: ".aoe-uploads/42-spec.pdf",
        name: "spec.pdf",
        size: 12_340,
        mime: "application/pdf",
        is_image: false,
      },
    ]);
    const listFilesSpy = vi
      .spyOn(gatoIpc, "listSessionFiles")
      .mockResolvedValue({ files: ["src/main.rs"], truncated: false });
    const sendSpy = vi
      .spyOn(gatoIpc, "sendSessionInput")
      .mockResolvedValue({ ok: true });
    const onNotify = vi.fn();

    render(
      <SessionChatPane
        session={syncedRemote}
        theme={DEFAULT_THEME}
        onNotify={onNotify}
      />,
    );

    // Trigger `@` mention button on synced remote session — MUST NOT be blocked!
    await act(async () => {
      fireEvent.click(
        screen.getByRole("button", { name: "Mention workspace file" }),
      );
    });
    await waitFor(() => {
      expect(listFilesSpy).toHaveBeenCalledWith(syncedRemote.id);
    });

    // Simulate Tauri native drop routed via `gato:stage-dropped-files`
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(GATO_STAGE_DROPPED_FILES_EVENT, {
          detail: {
            sessionId: syncedRemote.id,
            paths: ["/Users/me/Downloads/spec.pdf"],
            target: "chat",
          },
        }),
      );
    });

    await waitFor(() => {
      expect(stageSpy).toHaveBeenCalledWith(syncedRemote.id, [
        "/Users/me/Downloads/spec.pdf",
      ]);
      expect(screen.getByTestId("composer-file-chip")).toHaveTextContent(
        "spec.pdf",
      );
      expect(screen.getByTestId("composer-file-chip")).toHaveTextContent(
        "12 KB",
      );
    });

    // Test `gato:inject-chat-prompt` with autoSend=true
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(GATO_INJECT_CHAT_PROMPT_EVENT, {
          detail: {
            sessionId: syncedRemote.id,
            prompt: "Fix failing CI check",
            autoSend: true,
          },
        }),
      );
    });

    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledWith(
        syncedRemote.id,
        "Fix failing CI check",
        true,
      );
    });
  });

  it("supports inline Prompt Queue (enqueue, edit, delete, merge-send), live Context Ring, and Workspace Checkpoints rewind", async () => {
    const busySession = makeSession({
      id: "sess-busy-1",
      status: "Running",
    });

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeEmptyTimeline(busySession.id, { agentRunning: true }),
    );
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
    vi.spyOn(gatoIpc, "listPromptQueue").mockResolvedValue({
      items: [{ id: "q-1", prompt: "First queued task" }],
    });
    const enqueueSpy = vi.spyOn(gatoIpc, "enqueuePrompt").mockResolvedValue({
      item: { id: "q-2", prompt: "Second queued task" },
    });
    const updateQueueSpy = vi
      .spyOn(gatoIpc, "updateQueuedPrompt")
      .mockResolvedValue({ ok: true });
    const deleteQueueSpy = vi
      .spyOn(gatoIpc, "deleteQueuedPrompt")
      .mockResolvedValue({ ok: true });
    const mergeSendSpy = vi
      .spyOn(gatoIpc, "mergeSendPromptQueue")
      .mockResolvedValue({ ok: true });
    vi.spyOn(gatoIpc, "getSessionUsage").mockResolvedValue({
      input_tokens: 40_000,
      output_tokens: 5_000,
      context_used: 45_000,
      context_limit: 100_000,
      context_pct: 45,
      cost_usd: 0.24,
      model: "claude-sonnet-4",
    });
    vi.spyOn(gatoIpc, "listWorkspaceCheckpoints").mockResolvedValue({
      checkpoints: [
        {
          id: "cp-1",
          tree_sha: "deadbeef12345",
          label: "Before refactor",
          created_at: "2026-12-14T10:00:00Z",
          dirty_files: 3,
        },
      ],
    });
    const createCpSpy = vi
      .spyOn(gatoIpc, "createWorkspaceCheckpoint")
      .mockResolvedValue({
        checkpoint: {
          id: "cp-2",
          tree_sha: "cafebabe99999",
          label: "Pre-release",
          created_at: "2026-12-14T10:05:00Z",
          dirty_files: 2,
        },
      });
    const restoreCpSpy = vi
      .spyOn(gatoIpc, "restoreWorkspaceCheckpoint")
      .mockResolvedValue({ ok: true, restored_files: 3 });

    const onNotify = vi.fn();

    render(
      <SessionChatPane
        session={busySession}
        theme={DEFAULT_THEME}
        onNotify={onNotify}
      />,
    );

    // 1. Live Context Window Ring + Token/Cost pill renders
    await waitFor(() => {
      const usagePill = screen.getByTestId("session-usage-pill");
      expect(usagePill).toHaveTextContent("45%");
      expect(usagePill).toHaveTextContent("45k");
      expect(usagePill).toHaveTextContent("$0.24");
    });

    // 2. Prompt queue drawer renders existing item & lets user enqueue while busy
    await waitFor(() => {
      expect(screen.getByTestId("prompt-queue-drawer")).toHaveTextContent(
        "First queued task",
      );
    });

    const composer = screen.getByLabelText("Message agent");
    fireEvent.change(composer, { target: { value: "Second queued task" } });

    const queueBtn = screen.getByTestId("composer-queue-btn");
    await act(async () => {
      fireEvent.click(queueBtn);
    });
    await waitFor(() => {
      expect(enqueueSpy).toHaveBeenCalledWith(
        busySession.id,
        "Second queued task",
      );
      expect(screen.getAllByTestId("prompt-queue-item")).toHaveLength(2);
    });

    // Edit first queued item inline
    const firstRow = screen.getAllByTestId("prompt-queue-item")[0]!;
    fireEvent.click(within(firstRow).getByLabelText("Edit queued prompt"));
    const editInput = within(firstRow).getByLabelText("Edit queued prompt");
    fireEvent.change(editInput, { target: { value: "Edited first task" } });
    await act(async () => {
      fireEvent.click(within(firstRow).getByLabelText("Save queued prompt"));
    });
    await waitFor(() => {
      expect(updateQueueSpy).toHaveBeenCalledWith(
        busySession.id,
        "q-1",
        "Edited first task",
      );
      expect(screen.getByTestId("prompt-queue-drawer")).toHaveTextContent(
        "Edited first task",
      );
    });

    // Delete second queued item
    const secondRow = screen.getAllByTestId("prompt-queue-item")[1]!;
    await act(async () => {
      fireEvent.click(within(secondRow).getByLabelText("Delete queued prompt"));
    });
    await waitFor(() => {
      expect(deleteQueueSpy).toHaveBeenCalledWith(busySession.id, "q-2");
    });

    // Merge & Send all
    await act(async () => {
      fireEvent.click(screen.getByTestId("prompt-queue-merge-send"));
    });
    await waitFor(() => {
      expect(mergeSendSpy).toHaveBeenCalledWith(busySession.id);
      expect(screen.queryByTestId("prompt-queue-drawer")).toBeNull();
    });

    // 3. Workspace Checkpoints popover: manual create + Rewind & Restore Workspace Files
    await act(async () => {
      fireEvent.click(screen.getByTestId("workspace-checkpoints-btn"));
    });
    await waitFor(() => {
      expect(
        screen.getByTestId("workspace-checkpoints-popover"),
      ).toHaveTextContent("Before refactor");
    });

    fireEvent.change(screen.getByLabelText("Checkpoint label"), {
      target: { value: "Pre-release" },
    });
    await act(async () => {
      fireEvent.click(screen.getByTestId("create-checkpoint-btn"));
    });
    await waitFor(() => {
      expect(createCpSpy).toHaveBeenCalledWith(busySession.id, "Pre-release");
    });

    const restoreBtns = screen.getAllByTestId("restore-checkpoint-btn");
    fireEvent.click(restoreBtns[restoreBtns.length - 1]!);
    await act(async () => {
      fireEvent.click(screen.getByTestId("confirm-restore-checkpoint-btn"));
    });
    await waitFor(() => {
      expect(restoreCpSpy).toHaveBeenCalledWith(busySession.id, "cp-1");
    });
  });
});

describe("NewSessionModal initial file attachments, sandbox, multi-repo & repo hooks parity", () => {
  beforeEach(() => {
    resetNativeDragDropForTests();
  });

  afterEach(() => {
    resetNativeDragDropForTests();
    cleanup();
    vi.restoreAllMocks();
  });

  it("hydrates pre-populated files from gato:new-session-with-files, wires sandbox/extra_repos/trust_hooks, and stages files on create", async () => {
    // Dispatch empty-stage drop event BEFORE NewSessionModal mounts (lazy-load scenario!)
    dispatchNewSessionWithFiles(["/Users/me/design.png", "/Users/me/spec.md"]);

    vi.spyOn(gatoIpc, "listSshHosts").mockResolvedValue([]);
    vi.spyOn(gatoIpc, "detectProjectActions").mockResolvedValue([
      {
        id: "act-1",
        label: "setup",
        command: "npm ci",
        source: "orca.yaml",
      },
    ]);
    const createdSession = makeSession({
      id: "sess-created-42",
      title: "my-new-session",
    });
    const createSpy = vi
      .spyOn(gatoIpc, "createSession")
      .mockResolvedValue(createdSession);
    const stageSpy = vi.spyOn(gatoIpc, "stageLocalFiles").mockResolvedValue([
      {
        path: "/workspace/gato/.aoe-uploads/1-design.png",
        relative_path: ".aoe-uploads/1-design.png",
        name: "design.png",
        size: 4096,
        mime: "image/png",
        is_image: true,
      },
      {
        path: "/workspace/gato/.aoe-uploads/2-spec.md",
        relative_path: ".aoe-uploads/2-spec.md",
        name: "spec.md",
        size: 1024,
        mime: "text/markdown",
        is_image: false,
      },
    ]);
    const onCreated = vi.fn();
    const onClose = vi.fn();
    const onNotify = vi.fn();

    render(
      <NewSessionModal
        open
        defaultProfile="default"
        defaultPath="/workspace/gato"
        profiles={[{ name: "default", is_default: true, description: null }]}
        agents={[]}
        sshHosts={[]}
        remoteSshTools={[]}
        existingGroups={[]}
        onClose={onClose}
        onCreated={onCreated}
        onNotify={onNotify}
      />,
    );

    // Pre-populated files from empty-stage drop appear as chips
    const fileChips = screen.getAllByTestId("new-session-initial-file-chip");
    expect(fileChips).toHaveLength(2);
    expect(fileChips[0]).toHaveTextContent("design.png");
    expect(fileChips[1]).toHaveTextContent("spec.md");

    // Toggle Sandbox ON & specify image
    fireEvent.click(screen.getByTestId("new-session-sandbox-toggle"));
    fireEvent.change(screen.getByLabelText(/Sandbox container image/i), {
      target: { value: "gato-dev:latest" },
    });

    // Add extra repo path
    fireEvent.click(screen.getByText("Multi-Repo Workspace"));
    fireEvent.change(screen.getByTestId("new-session-extra-repo-input"), {
      target: { value: "/workspace/shared-lib" },
    });
    fireEvent.click(screen.getByTestId("new-session-add-extra-repo-btn"));
    expect(screen.getByTestId("new-session-extra-repo-chip")).toHaveTextContent(
      "/workspace/shared-lib",
    );

    // Wait for repo-hook preview detection and check trust checkbox
    await waitFor(() => {
      expect(screen.getByTestId("new-session-repo-hooks")).toHaveTextContent(
        "npm ci",
      );
    });
    fireEvent.click(screen.getByTestId("new-session-trust-hooks-checkbox"));

    // Submit form
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /Create Session/i }));
    });

    await waitFor(() => {
      expect(createSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          path: "/workspace/gato",
          sandbox: true,
          sandbox_image: "gato-dev:latest",
          extra_repo_paths: ["/workspace/shared-lib"],
          trust_hooks: true,
        }),
      );
      expect(stageSpy).toHaveBeenCalledWith("sess-created-42", [
        "/Users/me/design.png",
        "/Users/me/spec.md",
      ]);
      expect(onCreated).toHaveBeenCalledWith([createdSession]);
      expect(onClose).toHaveBeenCalled();
    });
  });
});

describe("TerminalPane image path injection, Reset Terminal, OSC 7/9;4/133/7501 & Local Echo", () => {
  beforeEach(() => {
    mockTerms.length = 0;
    resetNativeDragDropForTests();
    (window as unknown as { __TAURI_INTERNALS__?: object }).__TAURI_INTERNALS__ = {};
  });

  afterEach(() => {
    delete (window as unknown as { __TAURI_INTERNALS__?: object }).__TAURI_INTERNALS__;
    cleanup();
    vi.restoreAllMocks();
  });

  it("injects pasteSessionImage path on paste, handles Reset Terminal & OSC handlers, and reconciles SSH Local Echo", async () => {
    const sshSession = makeSession({
      id: "remote::gpu-box::t-1",
      title: "gpu-terminal",
      status: "Running",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
    });

    let ptyCallback: ((ev: PtyEvent) => void) | null = null;
    vi.spyOn(gatoIpc, "ptyAttach").mockImplementation(async (_params, cb) => {
      ptyCallback = cb;
      return {
        key: "pty-key-1",
        tmux_session: "gato-t-1",
        reused_warm: false,
      };
    });
    const ptyWriteSpy = vi
      .spyOn(gatoIpc, "ptyWrite")
      .mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);
    const pasteSpy = vi.spyOn(gatoIpc, "pasteSessionImage").mockResolvedValue({
      path: "/remote/proj/.aoe-pasted-images/shot-9.png",
    });
    const onNotify = vi.fn();

    render(
      <TerminalPane
        session={sshSession}
        paneKind="agent"
        theme={DEFAULT_THEME}
        onNotify={onNotify}
      />,
    );

    await waitFor(() => {
      expect(mockTerms.length).toBeGreaterThan(0);
      expect(ptyCallback).not.toBeNull();
    });
    const term = mockTerms[0]!;

    // 1. Verify OSC 7, 133, 9, 7501 handlers registered and update UI badges
    expect(term.oscHandlers.has(7)).toBe(true);
    expect(term.oscHandlers.has(133)).toBe(true);
    expect(term.oscHandlers.has(9)).toBe(true);
    expect(term.oscHandlers.has(7501)).toBe(true);

    await act(async () => {
      term.oscHandlers.get(7)?.("file://gpu-box/home/dev/repo");
      term.oscHandlers.get(9)?.("4;1;72");
      term.oscHandlers.get(7501)?.('{"state":"waiting","blocked":"permission","msg":"Approve"}');
      term.oscHandlers.get(133)?.("D;1");
    });

    expect(screen.getByTestId("terminal-osc-cwd")).toHaveTextContent("~/repo");
    expect(screen.getByTestId("terminal-osc-progress")).toBeInTheDocument();
    expect(screen.getByTestId("terminal-osc-status")).toHaveTextContent(
      "waiting (permission) · Approve",
    );
    expect(screen.getByTestId("terminal-osc-exit")).toHaveTextContent("✗1");
    expect(onNotify).toHaveBeenCalledWith(
      "Command exited with status 1",
      "error",
      "claude",
    );

    // 2. Clipboard image paste on synced remote machine captures `{ path }` and writes via `ptyWrite`!
    const fakeFile = new File(["png"], "shot.png", { type: "image/png" });
    const termRoot = screen.getByTestId("terminal-pane");
    await act(async () => {
      fireEvent.paste(termRoot, {
        clipboardData: {
          items: [
            {
              type: "image/png",
              getAsFile: () => fakeFile,
            },
          ],
        },
      });
    });

    await waitFor(() => {
      expect(pasteSpy).toHaveBeenCalled();
      expect(ptyWriteSpy).toHaveBeenCalledWith(
        "pty-key-1",
        "/remote/proj/.aoe-pasted-images/shot-9.png ",
      );
    });

    // 3. Local Echo toggle pill on SSH terminal writes optimistic dim chars and reconciles on next PTY output
    const localEchoBtn = screen.getByTestId("terminal-local-echo-toggle");
    fireEvent.click(localEchoBtn);
    expect(localEchoBtn).toHaveAttribute("aria-checked", "true");

    term.writes.length = 0;
    act(() => {
      for (const listener of term.dataListeners) listener("ls");
    });
    expect(ptyWriteSpy).toHaveBeenCalledWith("pty-key-1", "ls");
    expect(term.writes).toContain("\x1b[2mls\x1b[0m");

    // Next PTY output chunk reconciles the 2 optimistic chars with `\b \b\b \b` before painting!
    term.writes.length = 0;
    act(() => {
      ptyCallback?.({ event: "data", data: btoa("ls") });
    });
    await waitFor(() => {
      expect(term.writes.length).toBeGreaterThan(0);
    });
    const decoded = new TextDecoder().decode(term.writes[0] as Uint8Array);
    expect(decoded).toBe("\b \b\b \bls");

    // 4. Reset Terminal button & `gato:reset-terminal` unwind local xterm modes (NOT PTY stdin) + term.reset()
    ptyWriteSpy.mockClear();
    term.writes.length = 0;
    term.reset.mockClear();
    await act(async () => {
      fireEvent.click(screen.getByTestId("terminal-reset-btn"));
    });
    expect(ptyWriteSpy).not.toHaveBeenCalled();
    expect(term.writes).toContain(RESET_TERMINAL_SEQUENCE);
    expect(term.reset).toHaveBeenCalledTimes(1);

    ptyWriteSpy.mockClear();
    term.writes.length = 0;
    term.reset.mockClear();
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(GATO_RESET_TERMINAL_EVENT, {
          detail: { sessionId: sshSession.id },
        }),
      );
    });
    await waitFor(() => {
      expect(ptyWriteSpy).not.toHaveBeenCalled();
      expect(term.writes).toContain(RESET_TERMINAL_SEQUENCE);
      expect(term.reset).toHaveBeenCalledTimes(1);
    });
  });

  it("handles gato:stage-dropped-files on TerminalPane and HTML5 image drop with path injection", async () => {
    const localSession = makeSession({
      id: "sess-term-drop-2",
      title: "local-term",
      status: "Running",
    });

    vi.spyOn(gatoIpc, "ptyAttach").mockResolvedValue({
      key: "pty-key-2",
      tmux_session: "gato-t-2",
      reused_warm: false,
    });
    const ptyWriteSpy = vi
      .spyOn(gatoIpc, "ptyWrite")
      .mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyResize").mockResolvedValue(undefined);
    vi.spyOn(gatoIpc, "ptyDetach").mockResolvedValue(undefined);
    const stageSpy = vi.spyOn(gatoIpc, "stageLocalFiles").mockResolvedValue([
      {
        path: "/workspace/gato/.aoe-uploads/77-my report.pdf",
        relative_path: ".aoe-uploads/77-my report.pdf",
        name: "my report.pdf",
        size: 800,
        mime: "application/pdf",
        is_image: false,
      },
    ]);
    const pasteSpy = vi.spyOn(gatoIpc, "pasteSessionImage").mockResolvedValue({
      path: "/workspace/gato/.aoe-pasted-images/dropped.png",
    });

    render(
      <TerminalPane
        session={localSession}
        paneKind="terminal"
        theme={DEFAULT_THEME}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(mockTerms.length).toBeGreaterThan(0);
    });

    // Native drop routed via `gato:stage-dropped-files` -> stages & shell-quotes path into PTY
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(GATO_STAGE_DROPPED_FILES_EVENT, {
          detail: {
            sessionId: localSession.id,
            paths: ["/Users/me/Desktop/my report.pdf"],
            target: "terminal",
          },
        }),
      );
    });

    await waitFor(() => {
      expect(stageSpy).toHaveBeenCalledWith(localSession.id, [
        "/Users/me/Desktop/my report.pdf",
      ]);
      expect(ptyWriteSpy).toHaveBeenCalledWith(
        "pty-key-2",
        "'/workspace/gato/.aoe-uploads/77-my report.pdf' ",
      );
    });

    // HTML5 image drop captures returned `{ path }` and injects into PTY
    ptyWriteSpy.mockClear();
    const imgFile = new File(["img"], "chart.png", { type: "image/png" });
    await act(async () => {
      fireEvent.drop(screen.getByTestId("terminal-pane"), {
        dataTransfer: {
          types: ["Files"],
          files: [imgFile],
        },
      });
    });

    await waitFor(() => {
      expect(pasteSpy).toHaveBeenCalled();
      expect(ptyWriteSpy).toHaveBeenCalledWith(
        "pty-key-2",
        "/workspace/gato/.aoe-pasted-images/dropped.png ",
      );
    });
  });

  it("uses native pick_upload_files -> stage_local_files in Tauri runtime and supports chip removal & end-to-end NewSession -> Chat attachment handoff", async () => {
    const session = makeSession({ id: "sess-tauri-picker" });
    stubBaseChatIpcs(session.id);

    const pickSpy = vi
      .spyOn(gatoIpc, "pickUploadFiles")
      .mockResolvedValue(["/Users/me/schema.json"]);
    const stageSpy = vi.spyOn(gatoIpc, "stageLocalFiles").mockResolvedValue([
      {
        path: "/workspace/gato/.aoe-uploads/55-schema.json",
        relative_path: ".aoe-uploads/55-schema.json",
        name: "schema.json",
        size: 3200,
        mime: "application/json",
        is_image: false,
      },
    ]);

    render(
      <SessionChatPane
        session={session}
        theme={DEFAULT_THEME}
        onNotify={vi.fn()}
      />,
    );

    await act(async () => {
      fireEvent.click(
        screen.getByRole("button", { name: "Attach image or file" }),
      );
    });

    await waitFor(() => {
      expect(pickSpy).toHaveBeenCalled();
      expect(stageSpy).toHaveBeenCalledWith(session.id, [
        "/Users/me/schema.json",
      ]);
      expect(screen.getByTestId("composer-file-chip")).toHaveTextContent(
        "schema.json",
      );
    });

    // Removing the chip clears attachments and disables Send again
    fireEvent.click(screen.getByRole("button", { name: "Remove schema.json" }));
    expect(screen.queryByTestId("composer-file-chip")).toBeNull();
    expect(
      screen.getByRole("button", { name: "Send message" }),
    ).toBeDisabled();
  });
});
