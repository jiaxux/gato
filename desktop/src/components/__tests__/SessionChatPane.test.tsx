// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { SessionChatPane, coalesceTimelineItems } from "../SessionChatPane";
import { FilePreviewPane } from "../FilePreviewPane";
import { CommandPalette } from "../modals/CommandPalette";
import {
  gatoIpc,
  type ChatTimelineItem,
  type GatoSession,
  type SessionChatTimeline,
} from "../../lib/ipc";
import {
  clearMediaResolveCache,
  detectMediaKind,
  type LocalMediaInfo,
} from "../../lib/mediaUrl";
import { DEFAULT_THEME } from "../../lib/theme";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-chat-1",
    title: "orca-chat-session",
    project_path: "/workspace/gato",
    artifact_dir: "/workspace/artifacts",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "feat/chat",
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
    acp_capable: true,
    acp_can_fork: true,
    acp_session_id: "acp-1",
    acp_agent: "claude",
    claude_fullscreen: false,
    workspace_repos: [],
    warnings: [],
    plan_summary: null,
    chat_unread: 0,
    chat_active: false,
    ...overrides,
  };
}

function makeResolveMediaMock() {
  return vi.fn(async (path: string): Promise<LocalMediaInfo> => {
    const kind = detectMediaKind(path);
    return {
      exists: kind !== null,
      kind,
      mime:
        kind === "pdf"
          ? "application/pdf"
          : kind === "video"
            ? "video/mp4"
            : kind === "image"
              ? "image/png"
              : null,
      sizeBytes: 65_536,
      resolvedPath: path,
      filename: path.split("/").pop() ?? "media",
    };
  });
}

function makeTimeline(overrides: Partial<SessionChatTimeline> = {}): SessionChatTimeline {
  return {
    sessionId: "sess-chat-1",
    source: "jsonl",
    viewMode: "terminal",
    fingerprint: "jsonl:abc123:1",
    unchanged: false,
    items: [
      {
        id: "turn-1",
        role: "user",
        markdown: "Compare latency benchmarks and share the report.",
        thinking: null,
        toolCalls: [],
        timestamp: "2026-11-29T10:10:00Z",
        turnId: "t1",
        streaming: false,
      },
      {
        id: "turn-2",
        role: "assistant",
        markdown: [
          "Here are the latest benchmark results:",
          "",
          "| Engine | Latency | Throughput |",
          "| :--- | ---: | ---: |",
          "| NativeMux | 1.2ms | 98k/s |",
          "| Tmux | 4.8ms | 42k/s |",
          "",
          "/workspace/gato/docs/report.pdf",
          "",
          "/workspace/gato/clips/demo.mp4",
        ].join("\n"),
        thinking: "Checking benchmark logs and summarizing latency deltas carefully.",
        toolCalls: [
          {
            id: "tc-1",
            name: "read_file",
            status: "done",
            inputSummary: "src/bench.rs",
            outputPreview: "fn run_bench() { /* ok */ }",
            filePath: "src/bench.rs",
          },
          {
            id: "tc-2",
            name: "run_command",
            status: "done",
            inputSummary: "cargo bench --quiet",
            outputPreview: "bench ok",
            filePath: null,
          },
        ],
        timestamp: "2026-11-29T10:10:05Z",
        turnId: "t2",
        streaming: false,
      },
    ],
    canSendAcp: false,
    canCancel: false,
    agentRunning: false,
    artifactDir: "/workspace/artifacts",
    transcriptPath: "/tmp/transcript.jsonl",
    ...overrides,
  };
}

describe("coalesceTimelineItems", () => {
  it("preserves array identity when already coalesced and merges adjacent assistant steps cleanly", () => {
    const clean: ChatTimelineItem[] = [
      {
        id: "u1",
        role: "user",
        markdown: "Hello",
        thinking: null,
        toolCalls: [],
        timestamp: "2026-11-29T10:00:00Z",
        turnId: null,
        streaming: false,
      },
      {
        id: "a1",
        role: "assistant",
        markdown: "Hi there!",
        thinking: null,
        toolCalls: [],
        timestamp: "2026-11-29T10:00:02Z",
        turnId: null,
        streaming: false,
      },
    ];
    expect(coalesceTimelineItems(clean)).toBe(clean);

    const fragmented: ChatTimelineItem[] = [
      clean[0]!,
      {
        id: "a-step-1",
        role: "assistant",
        markdown: "",
        thinking: "Inspecting files",
        toolCalls: [
          {
            id: "tc-1",
            name: "read_file",
            status: "done",
            inputSummary: "src/lib.rs",
            outputPreview: null,
            filePath: "src/lib.rs",
          },
        ],
        timestamp: "2026-11-29T10:00:01Z",
        turnId: "t1",
        streaming: false,
      },
      {
        id: "a-step-2",
        role: "assistant",
        markdown: "All checks passed.",
        thinking: "Formatting summary",
        toolCalls: [
          {
            id: "tc-2",
            name: "run_command",
            status: "done",
            inputSummary: "cargo test",
            outputPreview: "ok",
            filePath: null,
          },
        ],
        timestamp: "2026-11-29T10:00:05Z",
        turnId: "t1",
        streaming: false,
      },
    ];

    const merged = coalesceTimelineItems(fragmented);
    expect(merged).toHaveLength(2);
    expect(merged[1]?.id).toBe("a-step-1");
    expect(merged[1]?.markdown).toBe("All checks passed.");
    expect(merged[1]?.thinking).toBe("Inspecting files\n\nFormatting summary");
    expect(merged[1]?.toolCalls.map((t) => t.id)).toEqual(["tc-1", "tc-2"]);
  });
});

describe("SessionChatPane", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    clearMediaResolveCache();
  });

  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
  });

  it("renders editorial conversation with unified TurnActivityTimeline, GFM table, inline PDF/Video, and floating utilities", async () => {
    const timeline = makeTimeline();
    const resolveMedia = makeResolveMediaMock();
    const onOpenFile = vi.fn();

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(timeline);

    const { container } = render(
      <SessionChatPane
        session={makeSession()}
        onOpenFile={onOpenFile}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    // User turn & no cluttered second header bar
    await waitFor(() => {
      expect(
        screen.getByText("Compare latency benchmarks and share the report."),
      ).toBeTruthy();
    });
    expect(screen.getByTestId("session-chat-pane").getAttribute("data-chat-source")).toBe(
      "jsonl",
    );
    expect(screen.getByTestId("chat-floating-utilities")).toBeTruthy();
    expect(screen.queryByTestId("chat-source-pill")).toBeNull();

    // GFM table rendered via RichMessageContent
    expect(container.querySelector('[data-rich-table="true"]')).toBeTruthy();
    expect(screen.getByText("NativeMux")).toBeTruthy();
    expect(screen.getByText("1.2ms")).toBeTruthy();

    // Inline PDF iframe & HTML5 video rendered inside assistant turn
    await waitFor(() => {
      expect(container.querySelector('[data-media-card="pdf"] iframe')).toBeTruthy();
      expect(container.querySelector('[data-media-card="video"] video')).toBeTruthy();
    });

    // Unified TurnActivityTimeline starts collapsed with calm borderless summary
    expect(screen.queryByTestId("activity-timeline-rail")).toBeNull();
    const summaryBtn = screen.getByTestId("activity-timeline-toggle");
    expect(summaryBtn.textContent).toContain("Worked through 3 steps");
    expect(summaryBtn.textContent).toContain("Read 1 file, Ran 1 command");

    // Expanding unfolds vertical hairline rail with Thought + semantic tool rows
    fireEvent.click(summaryBtn);
    expect(screen.getByTestId("activity-timeline-rail")).toBeTruthy();
    expect(screen.queryByTestId("thinking-content")).toBeNull();

    // Clicking Thought reveals thinking prose inline
    fireEvent.click(screen.getByTestId("thinking-toggle"));
    expect(screen.getByTestId("thinking-content").textContent).toContain(
      "Checking benchmark logs",
    );

    // Clicking file chip opens full path via onOpenFile
    const fileChip = screen.getByTestId("activity-file-chip");
    expect(fileChip.textContent).toBe("bench.rs");
    fireEvent.click(fileChip);
    expect(onOpenFile).toHaveBeenCalledWith("src/bench.rs");

    // Clicking a tool row reveals compact input/output details
    expect(screen.queryByTestId("activity-step-details")).toBeNull();
    const toolRows = screen.getAllByTestId("activity-tool-row");
    fireEvent.click(toolRows[0]!.querySelector("button")!);
    expect(screen.getByTestId("activity-step-details").textContent).toContain(
      "fn run_bench() { /* ok */ }",
    );
  });

  it("shows live running action in TurnActivityTimeline and coalesces fragmented assistant turns", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        items: [
          {
            id: "u-1",
            role: "user",
            markdown: "Run the unit tests",
            thinking: null,
            toolCalls: [],
            timestamp: "2026-11-29T10:10:00Z",
            turnId: "t1",
            streaming: false,
          },
          {
            id: "a-1",
            role: "assistant",
            markdown: "",
            thinking: "Reading test config",
            toolCalls: [
              {
                id: "tc-1",
                name: "default_api:read_file",
                status: "done",
                inputSummary: "vitest.config.ts",
                outputPreview: null,
                filePath: "vitest.config.ts",
              },
            ],
            timestamp: "2026-11-29T10:10:01Z",
            turnId: "t2",
            streaming: false,
          },
          {
            id: "a-2",
            role: "assistant",
            markdown: "",
            thinking: null,
            toolCalls: [
              {
                id: "tc-2",
                name: "default_api:run_command",
                status: "running",
                inputSummary: "Unit test execution",
                outputPreview: null,
                filePath: null,
              },
            ],
            timestamp: "2026-11-29T10:10:03Z",
            turnId: "t2",
            streaming: true,
          },
        ],
      }),
    );

    const { container } = render(
      <SessionChatPane session={makeSession({ status: "Running" })} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("activity-timeline-toggle")).toBeTruthy();
    });

    // Two adjacent assistant items collapsed into ONE assistant article
    expect(container.querySelectorAll('[data-timeline-role="assistant"]')).toHaveLength(1);
    expect(screen.getByTestId("activity-timeline-toggle").textContent).toContain(
      "Running Unit test execution… · 3 steps",
    );
  });

  it("preserves rendered timeline items when poll returns unchanged: true", async () => {
    const first = makeTimeline({ fingerprint: "fp-v1", unchanged: false });
    const second = makeTimeline({
      fingerprint: "fp-v1",
      unchanged: true,
      items: [],
    });

    const timelineSpy = vi
      .spyOn(gatoIpc, "getSessionChatTimeline")
      .mockResolvedValueOnce(first)
      .mockResolvedValueOnce(second);

    const { rerender } = render(
      <SessionChatPane
        session={makeSession()}
        isActive={true}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(
        screen.getByText("Compare latency benchmarks and share the report."),
      ).toBeTruthy();
    });

    // Deactivate & reactivate triggers an immediate fingerprint-carrying re-poll
    rerender(
      <SessionChatPane
        session={makeSession()}
        isActive={false}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );
    rerender(
      <SessionChatPane
        session={makeSession()}
        isActive={true}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(timelineSpy).toHaveBeenCalledTimes(2);
    });
    expect(timelineSpy).toHaveBeenNthCalledWith(2, "sess-chat-1", "fp-v1", 200);

    // Previous timeline items remain rendered untouched (not wiped by empty `items: []`)
    expect(
      screen.getByText("Compare latency benchmarks and share the report."),
    ).toBeTruthy();
    expect(screen.getByText("NativeMux")).toBeTruthy();
  });

  it("sends prompts via sendAcpPrompt when canSendAcp is true", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        source: "acp",
        viewMode: "structured",
        canSendAcp: true,
        items: [],
      }),
    );
    const acpSpy = vi.spyOn(gatoIpc, "sendAcpPrompt").mockResolvedValue({ ok: true });
    const ptySpy = vi.spyOn(gatoIpc, "sendSessionInput").mockResolvedValue({ ok: true });

    render(
      <SessionChatPane
        session={makeSession({ view: "structured" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-pane").getAttribute("data-chat-source")).toBe(
        "acp",
      );
    });

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "Run the integration suite" } });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(acpSpy).toHaveBeenCalledWith(
        "sess-chat-1",
        "Run the integration suite",
        undefined,
      );
    });
    expect(ptySpy).not.toHaveBeenCalled();
  });

  it("sends prompts via sendSessionInput when canSendAcp is false and supports @ workspace mentions", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({ canSendAcp: false, items: [] }),
    );
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/App.tsx", "src/components/SessionChatPane.tsx", "README.md"],
      truncated: false,
    });
    const acpSpy = vi.spyOn(gatoIpc, "sendAcpPrompt").mockResolvedValue({ ok: true });
    const ptySpy = vi.spyOn(gatoIpc, "sendSessionInput").mockResolvedValue({ ok: true });

    render(<SessionChatPane session={makeSession()} onNotify={vi.fn()} />);

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "Inspect @App", selectionStart: 12 } });

    const option = await waitFor(() =>
      screen.getByRole("option", { name: "src/App.tsx" }),
    );
    fireEvent.mouseDown(option);
    expect(input.value).toBe("Inspect @src/App.tsx ");

    fireEvent.click(screen.getByRole("button", { name: "Send message" }));

    await waitFor(() => {
      expect(ptySpy).toHaveBeenCalledWith(
        "sess-chat-1",
        "Inspect @src/App.tsx",
        true,
      );
    });
    expect(acpSpy).not.toHaveBeenCalled();
  });

  it("calls cancelAcpTurn when Stop is clicked and canCancel is true", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        source: "acp",
        viewMode: "structured",
        canSendAcp: true,
        canCancel: true,
        agentRunning: true,
      }),
    );
    const cancelSpy = vi.spyOn(gatoIpc, "cancelAcpTurn").mockResolvedValue({ ok: true });

    render(
      <SessionChatPane
        session={makeSession({ status: "Running", view: "structured" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    const stopBtn = await waitFor(() =>
      screen.getByRole("button", { name: "Stop agent" }),
    );
    fireEvent.click(stopBtn);

    await waitFor(() => {
      expect(cancelSpy).toHaveBeenCalledWith("sess-chat-1");
    });
  });

  it("filters rendered messages cleanly via floating top-right search", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(makeTimeline());

    render(
      <SessionChatPane
        session={makeSession()}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(
        screen.getByText("Compare latency benchmarks and share the report."),
      ).toBeTruthy();
      expect(screen.getByText("NativeMux")).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("button", { name: "Search chat" }));
    const searchInput = screen.getByLabelText("Search chat messages") as HTMLInputElement;
    fireEvent.change(searchInput, { target: { value: "NativeMux" } });

    expect(
      screen.queryByText("Compare latency benchmarks and share the report."),
    ).toBeNull();
    expect(screen.getByText("NativeMux")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Clear chat search" }));
    expect(
      screen.getByText("Compare latency benchmarks and share the report."),
    ).toBeTruthy();
  });

  it("renders sleek Terminal Mirror card with 1-click Live Terminal switch and collapsible monospace snapshot", async () => {
    const onSwitchToTerminal = vi.fn();
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        source: "terminal_mirror",
        items: [
          {
            id: "mirror-1",
            role: "assistant",
            markdown: "┌──────────┐\n│ PTY line │\n└──────────┘",
            thinking: null,
            toolCalls: [],
            timestamp: null,
            turnId: null,
            streaming: false,
          },
        ],
      }),
    );

    const { container } = render(
      <SessionChatPane
        session={makeSession()}
        onSwitchToTerminal={onSwitchToTerminal}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("terminal-mirror-card")).toBeTruthy();
    });
    expect(screen.getByText("Live Terminal Session")).toBeTruthy();

    // Raw ASCII borders are NOT dumped into RichMessageContent
    expect(container.querySelector('[data-rich-message="true"]')).toBeNull();

    // Snapshot starts collapsed and unfolds cleanly as monospace <pre>
    expect(screen.queryByTestId("terminal-snapshot-preview")).toBeNull();
    fireEvent.click(screen.getByTestId("terminal-snapshot-toggle"));
    expect(screen.getByTestId("terminal-snapshot-preview").textContent).toContain(
      "PTY line",
    );

    // 1-click Switch to Live Terminal button
    fireEvent.click(screen.getByRole("button", { name: /Switch to Live Terminal/i }));
    expect(onSwitchToTerminal).toHaveBeenCalledTimes(1);

    // Composer remains pinned & ready below
    expect(screen.getByLabelText("Message agent")).toBeTruthy();
  });

  it("shows Waiting approval bar with quick Approve, Deny, and Raw Terminal actions", async () => {
    const onSwitchToTerminal = vi.fn();
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(makeTimeline());
    const ptySpy = vi.spyOn(gatoIpc, "sendSessionInput").mockResolvedValue({ ok: true });

    render(
      <SessionChatPane
        session={makeSession({ status: "Waiting" })}
        onSwitchToTerminal={onSwitchToTerminal}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("waiting-approval-bar")).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await waitFor(() => {
      expect(ptySpy).toHaveBeenCalledWith("sess-chat-1", "y", true);
    });

    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    await waitFor(() => {
      expect(ptySpy).toHaveBeenCalledWith("sess-chat-1", "n", true);
    });

    const bar = screen.getByTestId("waiting-approval-bar");
    const rawBtn = bar.querySelector("button:last-of-type") as HTMLButtonElement;
    fireEvent.click(rawBtn);
    expect(onSwitchToTerminal).toHaveBeenCalledTimes(1);
  });

  it("aligns short conversations toward the bottom composer and centers empty state", async () => {
    const timelineSpy = vi
      .spyOn(gatoIpc, "getSessionChatTimeline")
      .mockResolvedValueOnce(makeTimeline({ items: [] }))
      .mockResolvedValueOnce(makeTimeline());

    const { container, rerender } = render(
      <SessionChatPane
        session={makeSession({ id: "sess-empty" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });
    const scrollViewport = container.querySelector(".gato-chat-scroll")!;
    expect(scrollViewport.firstElementChild?.className).toContain("justify-center");

    rerender(
      <SessionChatPane
        session={makeSession({ id: "sess-short" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(timelineSpy).toHaveBeenCalledTimes(2);
      expect(
        screen.getByText("Compare latency benchmarks and share the report."),
      ).toBeTruthy();
    });
    expect(scrollViewport.firstElementChild?.className).toContain("justify-end");
  });
});

describe("FilePreviewPane rich media rendering", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    clearMediaResolveCache();
  });

  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
  });

  it("renders InlineMediaCard natively for .png, .pdf, and .mp4 without reading binary text", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["assets/arch.png", "docs/spec.pdf", "clips/walkthrough.mp4"],
      truncated: false,
    });
    const readFileSpy = vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content: "",
      is_binary: true,
      truncated: false,
    });
    const resolveMedia = makeResolveMediaMock();

    const session = makeSession();

    // 1. PNG image
    const { container, rerender } = render(
      <FilePreviewPane
        session={session}
        theme={DEFAULT_THEME}
        selectedFilePath="assets/arch.png"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    await waitFor(() => {
      expect(container.querySelector('[data-media-card="image"] img')).toBeTruthy();
    });
    expect(screen.queryByText(/Binary file cannot be rendered as text/i)).toBeNull();
    expect(readFileSpy).not.toHaveBeenCalled();

    // 2. PDF document
    rerender(
      <FilePreviewPane
        session={session}
        theme={DEFAULT_THEME}
        selectedFilePath="docs/spec.pdf"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    await waitFor(() => {
      expect(container.querySelector('[data-media-card="pdf"] iframe')).toBeTruthy();
    });
    expect(screen.queryByText(/Binary file cannot be rendered as text/i)).toBeNull();
    expect(readFileSpy).not.toHaveBeenCalled();

    // 3. MP4 video
    rerender(
      <FilePreviewPane
        session={session}
        theme={DEFAULT_THEME}
        selectedFilePath="clips/walkthrough.mp4"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    await waitFor(() => {
      const video = container.querySelector('[data-media-card="video"] video');
      expect(video).toBeTruthy();
      expect(video?.hasAttribute("controls")).toBe(true);
    });
    expect(screen.queryByText(/Binary file cannot be rendered as text/i)).toBeNull();
    expect(readFileSpy).not.toHaveBeenCalled();
  });
});

describe("CommandPalette Modern Chat actions", () => {
  afterEach(() => {
    cleanup();
  });

  it("exposes Switch to Session/Modern Chat and Split Chat Side-by-Side actions", () => {
    const onOpenStageTab = vi.fn();
    const onOpenSplitTab = vi.fn();
    const onClose = vi.fn();

    render(
      <CommandPalette
        open={true}
        sessions={[]}
        selectedSessionId={null}
        activeSession={null}
        profiles={[]}
        selectedProfile="all"
        themes={[]}
        activeThemeName="kanagawa"
        attentionCount={0}
        isMac={true}
        onClose={onClose}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={vi.fn()}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={onOpenStageTab}
        onOpenSplitTab={onOpenSplitTab}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenFontSettings={vi.fn()}
        onOpenExternal={vi.fn()}
      />,
    );

    fireEvent.click(
      screen.getByText(/Switch to (Session|Modern) Chat/i).closest("button")!,
    );
    expect(onOpenStageTab).toHaveBeenCalledWith("chat");

    fireEvent.click(screen.getByText("Split Chat Side-by-Side").closest("button")!);
    expect(onOpenSplitTab).toHaveBeenCalledWith("chat");
    expect(onClose).toHaveBeenCalledTimes(2);
  });
});
