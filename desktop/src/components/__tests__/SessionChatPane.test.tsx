// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import {
  SessionChatPane,
  coalesceTimelineItems,
  resetSessionChatDraftMemoryForTests,
  resetSessionChatThinkingMemoryForTests,
} from "../SessionChatPane";
import { FilePreviewPane } from "../FilePreviewPane";
import { CommandPalette } from "../modals/CommandPalette";
import {
  gatoIpc,
  type ChatTimelineItem,
  type GatoSession,
  type SessionChatTimeline,
  type WorkspaceMediaEntry,
} from "../../lib/ipc";
import {
  clearMediaResolveCache,
  configureMediaServer,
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
    configureMediaServer(null, null);
    resetSessionChatDraftMemoryForTests();
    resetSessionChatThinkingMemoryForTests();
  });

  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
    configureMediaServer(null, null);
    resetSessionChatDraftMemoryForTests();
    resetSessionChatThinkingMemoryForTests();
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

  it("opens SessionMediaDrawer via Media button & Cmd/Ctrl+Shift+M, filters In Chat + In Workspace items, navigates shared gallery lightbox, and opens externally via default app", async () => {
    const workspaceEntries: WorkspaceMediaEntry[] = [
      {
        path: "/workspace/gato/figures/loss-curve.png",
        relativePath: "figures/loss-curve.png",
        filename: "loss-curve.png",
        kind: "image",
        mime: "image/png",
        sizeBytes: 42_500,
        modifiedMs: 1_760_000_123_000,
        source: "workspace",
      },
      {
        path: "/workspace/artifacts/rollout-preview.mp4",
        relativePath: "rollout-preview.mp4",
        filename: "rollout-preview.mp4",
        kind: "video",
        mime: "video/mp4",
        sizeBytes: 3_145_728,
        modifiedMs: 1_760_000_456_000,
        source: "artifact",
      },
      // Duplicate of In Chat PDF — should enrich In Chat rather than duplicate in In Workspace
      {
        path: "/workspace/gato/docs/report.pdf",
        relativePath: "docs/report.pdf",
        filename: "report.pdf",
        kind: "pdf",
        mime: "application/pdf",
        sizeBytes: 128_000,
        modifiedMs: 1_760_000_789_000,
        source: "workspace",
      },
    ];

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(makeTimeline());
    const listMediaSpy = vi
      .spyOn(gatoIpc, "listSessionMedia")
      .mockResolvedValue(workspaceEntries);
    const openExternalSpy = vi
      .spyOn(gatoIpc, "openExternal")
      .mockResolvedValue(undefined);

    render(
      <SessionChatPane
        session={makeSession()}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    // Media pill starts with In Chat media count (report.pdf + demo.mp4 = 2) and does NOT eagerly scan workspace
    await waitFor(() => {
      expect(screen.getByTestId("chat-media-count").textContent).toBe("2");
    });
    expect(listMediaSpy).not.toHaveBeenCalled();

    // Open via floating Media button
    fireEvent.click(screen.getByTestId("chat-media-toggle"));
    const drawer = await waitFor(() =>
      screen.getByTestId("session-media-drawer"),
    );

    await waitFor(() => {
      expect(listMediaSpy).toHaveBeenCalledWith(
        "/workspace/gato",
        "/workspace/artifacts",
        120,
      );
    });

    // Live count updates to deduplicated union (2 in-chat + 2 unique workspace = 4)
    await waitFor(() => {
      expect(screen.getByTestId("chat-media-count").textContent).toBe("4");
      expect(screen.getByTestId("media-drawer-total-count").textContent).toBe("4");
    });

    // Both grouped sections render cleanly with zero duplicate cards
    const chatSection = within(drawer).getByTestId("media-section-chat");
    const wsSection = within(drawer).getByTestId("media-section-workspace");
    expect(within(chatSection).getByText("report.pdf")).toBeTruthy();
    expect(within(chatSection).getByText("demo.mp4")).toBeTruthy();
    expect(within(wsSection).getByText("loss-curve.png")).toBeTruthy();
    expect(within(wsSection).getByText("rollout-preview.mp4")).toBeTruthy();
    expect(within(wsSection).queryByText("report.pdf")).toBeNull();
    expect(within(wsSection).getByText("Artifact")).toBeTruthy();
    expect(within(wsSection).getByText("Workspace")).toBeTruthy();

    // Image thumbnail reactively upgrades to authenticated loopback HTTP URL with cache-bust `v=`
    const thumbImg = within(wsSection).getByAltText("loss-curve.png") as HTMLImageElement;
    expect(thumbImg.src).toContain("gato-media://");
    expect(thumbImg.src).toContain("v=1760000123000");
    act(() => {
      configureMediaServer("http://127.0.0.1:44123", "secret-tok");
    });
    await waitFor(() => {
      expect(thumbImg.src).toContain("http://127.0.0.1:44123/media?token=secret-tok");
      expect(thumbImg.src).toContain("v=1760000123000");
    });

    // Filter tabs: All (4) | Images (1) | PDFs (1) | Videos (2)
    const tablist = within(drawer).getByRole("tablist", { name: "Filter media by kind" });
    expect(within(tablist).getByRole("tab", { name: /All/i }).textContent).toContain("4");
    expect(within(tablist).getByRole("tab", { name: /Images/i }).textContent).toContain("1");
    expect(within(tablist).getByRole("tab", { name: /PDFs/i }).textContent).toContain("1");
    expect(within(tablist).getByRole("tab", { name: /Videos/i }).textContent).toContain("2");

    fireEvent.click(within(tablist).getByRole("tab", { name: /Images/i }));
    expect(within(drawer).getAllByTestId("media-drawer-card")).toHaveLength(1);
    expect(within(drawer).getByText("loss-curve.png")).toBeTruthy();

    fireEvent.click(within(tablist).getByRole("tab", { name: /Videos/i }));
    expect(within(drawer).getAllByTestId("media-drawer-card")).toHaveLength(2);

    fireEvent.click(within(tablist).getByRole("tab", { name: /All/i }));
    expect(within(drawer).getAllByTestId("media-drawer-card")).toHaveLength(4);

    // Quick search input filters by filename / relative path
    const searchInput = within(drawer).getByLabelText("Filter session media");
    fireEvent.change(searchInput, { target: { value: "rollout" } });
    expect(within(drawer).getAllByTestId("media-drawer-card")).toHaveLength(1);
    expect(within(drawer).getByText("rollout-preview.mp4")).toBeTruthy();

    // Open in Default App action calls `gatoIpc.openExternal(path, "default")`
    fireEvent.click(
      within(drawer).getByRole("button", {
        name: "Open rollout-preview.mp4 in default app",
      }),
    );
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/workspace/artifacts/rollout-preview.mp4",
      "default",
    );

    // Clear search and click an item to open the shared session-wide MediaLightboxModal gallery
    fireEvent.change(searchInput, { target: { value: "" } });
    const refreshedChatSection = within(drawer).getByTestId("media-section-chat");
    fireEvent.click(
      within(refreshedChatSection).getByRole("button", { name: "Inspect report.pdf" }),
    );

    const lightbox = await waitFor(() => screen.getByTestId("media-lightbox"));
    expect(
      lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent,
    ).toBe("1 / 4");
    expect(within(lightbox).getByText("report.pdf")).toBeTruthy();

    // Navigate gallery carousel with ArrowRight / ArrowLeft
    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(
      lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent,
    ).toBe("2 / 4");
    expect(within(lightbox).getByText("demo.mp4")).toBeTruthy();

    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(
      lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent,
    ).toBe("3 / 4");
    expect(within(lightbox).getByText("loss-curve.png")).toBeTruthy();

    // Lightbox external open uses `"default"` and Finder uses `"finder"`
    fireEvent.click(within(lightbox).getByRole("button", { name: "Open externally" }));
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/workspace/gato/figures/loss-curve.png",
      "default",
    );
    fireEvent.click(within(lightbox).getByRole("button", { name: "Reveal in Finder" }));
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/workspace/gato/figures/loss-curve.png",
      "finder",
    );

    // While lightbox (aria-modal="true") is open, Cmd+Shift+M is guarded & Esc closes lightbox first
    fireEvent.keyDown(window, { key: "M", metaKey: true, shiftKey: true });
    expect(screen.getByTestId("media-lightbox")).toBeTruthy();
    expect(screen.getByTestId("session-media-drawer")).toBeTruthy();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByTestId("media-lightbox")).toBeNull();
    expect(screen.getByTestId("session-media-drawer")).toBeTruthy();

    // Second Esc closes the drawer
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByTestId("session-media-drawer")).toBeNull();

    // Cmd/Ctrl+Shift+M toggles the drawer back open and closed cleanly
    fireEvent.keyDown(window, { key: "M", ctrlKey: true, shiftKey: true });
    expect(screen.getByTestId("session-media-drawer")).toBeTruthy();

    fireEvent.keyDown(window, { key: "M", metaKey: true, shiftKey: true });
    expect(screen.queryByTestId("session-media-drawer")).toBeNull();
  });

  it("renders Turn Media tray from toolCalls while activity rail stays collapsed, hides missing files, and deduplicates paths already in markdown", async () => {
    const timeline = makeTimeline({
      items: [
        {
          id: "u-tool-1",
          role: "user",
          markdown: "Generate accuracy chart and summary PDF",
          thinking: null,
          toolCalls: [],
          timestamp: "2026-11-29T10:15:00Z",
          turnId: "t-media",
          streaming: false,
        },
        {
          id: "a-tool-1",
          role: "assistant",
          markdown: "Done! Also check `docs/already-inline.png` below.",
          thinking: null,
          toolCalls: [
            {
              id: "tc-img",
              name: "write_file",
              status: "done",
              inputSummary: "figures/accuracy.png",
              outputPreview: "Wrote figures/accuracy.png",
              filePath: "figures/accuracy.png",
            },
            {
              id: "tc-cmd",
              name: "run_command",
              status: "done",
              inputSummary: "python plot.py --tmp /__nonexistent__/ghost.png",
              outputPreview:
                "Saved report to /workspace/gato/out/summary.pdf and /workspace/gato/docs/already-inline.png",
              filePath: null,
            },
          ],
          timestamp: "2026-11-29T10:15:04Z",
          turnId: "t-media",
          streaming: false,
        },
      ],
    });

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(timeline);

    const resolveMedia = vi.fn(async (path: string): Promise<LocalMediaInfo> => {
      if (path.includes("/__nonexistent__/")) {
        return {
          exists: false,
          kind: "image",
          mime: null,
          sizeBytes: 0,
          resolvedPath: null,
          filename: "ghost.png",
        };
      }
      const kind = detectMediaKind(path);
      return {
        exists: kind !== null,
        kind,
        mime: kind === "pdf" ? "application/pdf" : "image/png",
        sizeBytes: 24_576,
        resolvedPath: path.startsWith("/") ? path : `/workspace/gato/${path}`,
        filename: path.split("/").pop() ?? "media",
      };
    });

    const { container } = render(
      <SessionChatPane
        session={makeSession()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    // Activity rail stays collapsed while Turn Media tray appears immediately inline
    await waitFor(() => {
      expect(screen.getByTestId("turn-tool-media-tray")).toBeTruthy();
    });
    expect(screen.queryByTestId("activity-timeline-rail")).toBeNull();

    const tray = screen.getByTestId("turn-tool-media-tray");
    await waitFor(() => {
      expect(tray.querySelector('[data-media-card="image"] img')).toBeTruthy();
      expect(tray.querySelector('[data-media-card="pdf"] iframe')).toBeTruthy();
    });

    // Missing inferred path (`ghost.png`) is hidden cleanly via hideIfMissing
    expect(within(tray).queryByText("ghost.png")).toBeNull();
    expect(tray.querySelector('[data-media-downgraded="true"]')).toBeNull();

    // `already-inline.png` was deduplicated out of the tool tray and rendered only once in prose
    expect(within(tray).queryByText("already-inline.png")).toBeNull();
    expect(container.querySelectorAll('[data-media-card="image"]')).toHaveLength(2);

    // Clicking the tool-tray image opens the shared gallery lightbox across all turn media
    const trayImg = tray.querySelector('[data-media-card="image"] img')!;
    fireEvent.click(trayImg);
    const lightbox = await waitFor(() => screen.getByTestId("media-lightbox"));
    expect(within(lightbox).getByText("accuracy.png")).toBeTruthy();
    expect(
      lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent,
    ).toBe("1 / 4");
  });

  it("passes sshHost through to chat/tool media pills and skips listSessionMedia in SessionMediaDrawer for remote SSH sessions", async () => {
    const timeline = makeTimeline({
      items: [
        {
          id: "a-ssh-1",
          role: "assistant",
          markdown: "Generated `/remote/app/plots/chart.png` on the GPU box.",
          thinking: null,
          toolCalls: [
            {
              id: "tc-ssh-pdf",
              name: "run_command",
              status: "done",
              inputSummary: "pdflatex paper.tex",
              outputPreview: "Output written on /remote/app/paper.pdf",
              filePath: null,
            },
          ],
          timestamp: "2026-11-29T10:20:00Z",
          turnId: "t-ssh",
          streaming: false,
        },
      ],
    });

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(timeline);
    const listMediaSpy = vi
      .spyOn(gatoIpc, "listSessionMedia")
      .mockResolvedValue([]);
    const resolveMedia = makeResolveMediaMock();

    const { container } = render(
      <SessionChatPane
        session={makeSession({ ssh_host: "gpu-dev-1" })}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    // Remote SSH media pills render for both prose and tool-call paths without local probing
    await waitFor(() => {
      const sshPills = container.querySelectorAll('[data-media-ssh="true"]');
      expect(sshPills.length).toBeGreaterThanOrEqual(2);
    });
    expect(resolveMedia).not.toHaveBeenCalled();
    expect(screen.getAllByText("SSH · gpu-dev-1").length).toBeGreaterThanOrEqual(2);

    // Opening SessionMediaDrawer skips listSessionMedia and shows SSH note + In Chat paths
    fireEvent.click(screen.getByTestId("chat-media-toggle"));
    const drawer = await waitFor(() =>
      screen.getByTestId("session-media-drawer"),
    );
    expect(listMediaSpy).not.toHaveBeenCalled();
    expect(within(drawer).getByTestId("media-workspace-ssh-note")).toBeTruthy();
    expect(within(drawer).getByText(/Remote SSH session \(gpu-dev-1\)/)).toBeTruthy();
    const chatSection = within(drawer).getByTestId("media-section-chat");
    expect(within(chatSection).getByText("chart.png")).toBeTruthy();
    expect(within(chatSection).getByText("paper.pdf")).toBeTruthy();
  });

  it("immediately renders inline image preview for an assistant bullet backtick ~/ path and opens lightbox on clicking either path chip or image card", async () => {
    const assistantMarkdown = [
      "Here's Rico's 2D app icon — try clicking the path below to test the preview:",
      "",
      "- `~/Code/gato/desktop/assets/rico-icon.png`",
    ].join("\n");

    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        items: [
          {
            id: "a-rico-icon",
            role: "assistant",
            markdown: assistantMarkdown,
            thinking: null,
            toolCalls: [],
            timestamp: "2026-11-29T10:25:00Z",
            turnId: "t-rico",
            streaming: false,
          },
        ],
      }),
    );

    const onOpenFile = vi.fn();
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: detectMediaKind(path),
        mime: "image/png",
        sizeBytes: 856_530,
        resolvedPath: path.startsWith("~/")
          ? `/Users/jixing/${path.slice(2)}`
          : path,
        filename: path.split("/").pop() ?? "rico-icon.png",
        modifiedMs: 1700000123456,
      }),
    );

    // Deliberately use a different project_path to verify ~/... outside project_path works seamlessly
    const { container } = render(
      <SessionChatPane
        session={makeSession({ project_path: "/Users/jixing/Code/other-repo" })}
        onOpenFile={onOpenFile}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    // 1. Inline image card renders immediately on the assistant turn
    const assistantTurn = await waitFor(() => {
      const el = container.querySelector('[data-timeline-role="assistant"]');
      expect(el).toBeTruthy();
      return el!;
    });

    const previewImg = await waitFor(() => {
      const img = assistantTurn.querySelector(
        '[data-media-card="image"] img',
      ) as HTMLImageElement | null;
      expect(img).toBeTruthy();
      return img!;
    });
    expect(previewImg.getAttribute("src")).toContain("rico-icon.png");

    // 2. Clicking the inline backtick path chip opens the shared lightbox cleanly
    const codePathBtn = assistantTurn.querySelector(
      'button[data-media-path-link="true"]',
    ) as HTMLButtonElement;
    expect(codePathBtn).toBeTruthy();
    expect(codePathBtn.textContent).toContain(
      "~/Code/gato/desktop/assets/rico-icon.png",
    );

    fireEvent.click(codePathBtn);
    const lbFromChip = await waitFor(() => screen.getByTestId("media-lightbox"));
    expect(within(lbFromChip).getByText("rico-icon.png")).toBeTruthy();
    expect(lbFromChip.querySelector("img")?.getAttribute("src")).toContain(
      "rico-icon.png",
    );
    expect(onOpenFile).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByTestId("media-lightbox")).toBeNull();
    });

    // 3. Clicking the inline image card also opens the shared lightbox cleanly
    fireEvent.click(previewImg);
    const lbFromCard = await waitFor(() => screen.getByTestId("media-lightbox"));
    expect(within(lbFromCard).getByText("rico-icon.png")).toBeTruthy();
    expect(lbFromCard.querySelector("img")?.getAttribute("src")).toContain(
      "rico-icon.png",
    );
  });

  it("matches artifact-relative inline media clicks against enriched workspace gallery items without duplicating slides", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        items: [
          {
            id: "a-art-1",
            role: "assistant",
            markdown: "Saved `artifact-plot.png` and `/workspace/gato/docs/report.pdf`.",
            thinking: null,
            toolCalls: [],
            timestamp: "2026-11-29T10:30:00Z",
            turnId: "t-art",
            streaming: false,
          },
        ],
      }),
    );
    vi.spyOn(gatoIpc, "listSessionMedia").mockResolvedValue([
      {
        path: "/workspace/artifacts/artifact-plot.png",
        relativePath: "artifact-plot.png",
        filename: "artifact-plot.png",
        kind: "image",
        mime: "image/png",
        sizeBytes: 18_432,
        modifiedMs: 1_760_000_999_000,
        source: "artifact",
      },
    ]);

    const { container } = render(
      <SessionChatPane
        session={makeSession()}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    // Open drawer so workspace/artifact metadata loads and enriches `artifact-plot.png`
    fireEvent.click(screen.getByTestId("chat-media-toggle"));
    await waitFor(() => {
      expect(screen.getByTestId("media-drawer-total-count").textContent).toBe("2");
    });
    fireEvent.keyDown(window, { key: "Escape" });

    const img = await waitFor(() => {
      const el = container.querySelector('[data-media-card="image"] img');
      expect(el).toBeTruthy();
      return el!;
    });

    fireEvent.click(img);
    const lightbox = await waitFor(() => screen.getByTestId("media-lightbox"));
    // Matched exact slide 1 / 2 (not duplicated to 1 / 3)
    expect(
      lightbox.querySelector('[data-lightbox-counter="true"]')?.textContent,
    ).toBe("1 / 2");
    expect(within(lightbox).getByText("artifact-plot.png")).toBeTruthy();
    expect(lightbox.querySelector("img")?.getAttribute("src")).toContain(
      "v=1760000999000",
    );
  });

  it("shows unmistakable spinning Thinking indicator when session.status is Running and clears promptly when Idle or Waiting", async () => {
    const timelineSpy = vi
      .spyOn(gatoIpc, "getSessionChatTimeline")
      .mockResolvedValue(
        makeTimeline({
          agentRunning: false,
          items: [
            {
              id: "u-think-1",
              role: "user",
              markdown: "Analyze the architecture carefully",
              thinking: null,
              toolCalls: [],
              timestamp: "2026-11-29T10:30:00Z",
              turnId: "t-think-1",
              streaming: false,
            },
          ],
        }),
      );

    const { rerender } = render(
      <SessionChatPane
        session={makeSession({ status: "Running" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    const indicator = await waitFor(() =>
      screen.getByTestId("chat-thinking-indicator"),
    );
    expect(indicator.textContent).toContain("Thinking…");
    expect(screen.getByTestId("chat-thinking-spinner")).toBeTruthy();
    expect(screen.getByTestId("chat-thinking-elapsed").textContent).toMatch(/^\d+s$/);
    expect(screen.getByTestId("composer-thinking-hint").textContent).toContain(
      "Thinking…",
    );

    // Lowercase "running" also keeps indicator visible cleanly
    rerender(
      <SessionChatPane
        session={makeSession({ status: "running" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );
    expect(screen.getByTestId("chat-thinking-indicator")).toBeTruthy();

    // Transitioning to Idle clears the thinking indicator promptly
    rerender(
      <SessionChatPane
        session={makeSession({ status: "Idle" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );
    await waitFor(() => {
      expect(screen.queryByTestId("chat-thinking-indicator")).toBeNull();
      expect(screen.queryByTestId("composer-thinking-hint")).toBeNull();
    });

    // Transitioning to Waiting shows approval bar without contradicting Thinking row
    rerender(
      <SessionChatPane
        session={makeSession({ status: "Waiting" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );
    expect(screen.getByTestId("waiting-approval-bar")).toBeTruthy();
    expect(screen.queryByTestId("chat-thinking-indicator")).toBeNull();
    expect(timelineSpy).toHaveBeenCalled();
  });

  it("shows live Thinking indicator with active tool & expandable reasoning excerpt when timeline.agentRunning is true even if session.status is Idle", async () => {
    const longThought =
      "Step 1: Inspecting live hook status files and transcript reader pipeline.\n\nStep 2: Verifying that leaf-isolated elapsed timers never cause parent chat re-renders while showing clear progress to the user.";
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        agentRunning: true,
        items: [
          {
            id: "u-live-1",
            role: "user",
            markdown: "Make thinking status super clear",
            thinking: null,
            toolCalls: [],
            timestamp: "2026-11-29T10:31:00Z",
            turnId: "t-live-1",
            streaming: false,
          },
          {
            id: "a-live-1",
            role: "assistant",
            markdown: "",
            thinking: longThought,
            toolCalls: [
              {
                id: "tc-live-read",
                name: "read_file",
                status: "running",
                inputSummary: "SessionChatPane.tsx",
                outputPreview: null,
                filePath: "desktop/src/components/SessionChatPane.tsx",
              },
            ],
            timestamp: "2026-11-29T10:31:02Z",
            turnId: "t-live-1",
            streaming: true,
          },
        ],
      }),
    );

    render(
      <SessionChatPane
        session={makeSession({ status: "Idle" })}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    const indicator = await waitFor(() =>
      screen.getByTestId("chat-thinking-indicator"),
    );
    expect(indicator.textContent).toContain("Thinking…");
    expect(screen.getByTestId("chat-thinking-action").textContent).toBe(
      "Reading SessionChatPane.tsx",
    );
    expect(screen.getByTestId("chat-thinking-excerpt").textContent).toContain(
      "Verifying that leaf-isolated elapsed timers",
    );

    // Expanding the excerpt reveals the full live reasoning inline
    expect(screen.queryByTestId("chat-thinking-full")).toBeNull();
    fireEvent.click(screen.getByTestId("chat-thinking-excerpt-toggle"));
    expect(screen.getByTestId("chat-thinking-full").textContent).toContain(
      "Step 1: Inspecting live hook status files",
    );
  });

  it("shows immediate optimistic Thinking indicator right after sending a prompt and clears once the completed assistant reply arrives", async () => {
    const initialTimeline = makeTimeline({
      fingerprint: "fp-before-send",
      agentRunning: false,
      items: [
        {
          id: "u-old",
          role: "user",
          markdown: "Earlier question",
          thinking: null,
          toolCalls: [],
          timestamp: "2026-11-29T10:00:00Z",
          turnId: "t-old",
          streaming: false,
        },
        {
          id: "a-old",
          role: "assistant",
          markdown: "Earlier answer",
          thinking: null,
          toolCalls: [],
          timestamp: "2026-11-29T10:00:05Z",
          turnId: "t-old",
          streaming: false,
        },
      ],
    });

    const timelineSpy = vi
      .spyOn(gatoIpc, "getSessionChatTimeline")
      .mockResolvedValueOnce(initialTimeline)
      .mockResolvedValueOnce({
        ...initialTimeline,
        unchanged: true,
        items: [],
      })
      .mockResolvedValueOnce(
        makeTimeline({
          fingerprint: "fp-after-reply",
          agentRunning: false,
          items: [
            ...initialTimeline.items,
            {
              id: "u-new",
              role: "user",
              markdown: "Explain the render loop",
              thinking: null,
              toolCalls: [],
              timestamp: "2026-11-29T10:01:00Z",
              turnId: "t-new",
              streaming: false,
            },
            {
              id: "a-new",
              role: "assistant",
              markdown: "Here is how the render loop works.",
              thinking: null,
              toolCalls: [],
              timestamp: "2026-11-29T10:01:06Z",
              turnId: "t-new",
              streaming: false,
            },
          ],
        }),
      );

    vi.spyOn(gatoIpc, "sendSessionInput").mockResolvedValue({ ok: true });

    const { rerender } = render(
      <SessionChatPane
        session={makeSession({ status: "Idle" })}
        isActive={true}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("Earlier answer")).toBeTruthy();
    });
    expect(screen.queryByTestId("chat-thinking-indicator")).toBeNull();

    // Send a prompt -> optimistic Thinking indicator appears immediately!
    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "Explain the render loop" } });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(screen.getByTestId("chat-thinking-indicator")).toBeTruthy();
      expect(screen.getByTestId("chat-thinking-indicator").textContent).toContain(
        "Thinking…",
      );
      expect(screen.getByTestId("composer-thinking-hint")).toBeTruthy();
    });

    // Trigger next poll returning the completed assistant reply -> clears promptly
    rerender(
      <SessionChatPane
        session={makeSession({ status: "Idle" })}
        isActive={false}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );
    rerender(
      <SessionChatPane
        session={makeSession({ status: "Idle" })}
        isActive={true}
        onNotify={vi.fn()}
        resolveMedia={makeResolveMediaMock()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("Here is how the render loop works.")).toBeTruthy();
      expect(screen.queryByTestId("chat-thinking-indicator")).toBeNull();
      expect(screen.queryByTestId("composer-thinking-hint")).toBeNull();
    });
    expect(timelineSpy.mock.calls.length).toBeGreaterThanOrEqual(3);
  });

  it("renders live Thinking indicator on terminal_mirror sessions when Running and clears when Idle", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({
        source: "terminal_mirror",
        agentRunning: false,
        items: [
          {
            id: "mirror-run-1",
            role: "assistant",
            markdown: "Running PTY process...",
            thinking: null,
            toolCalls: [],
            timestamp: null,
            turnId: null,
            streaming: false,
          },
        ],
      }),
    );

    const { rerender } = render(
      <SessionChatPane
        session={makeSession({ status: "Running" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("terminal-mirror-card")).toBeTruthy();
      expect(screen.getByTestId("chat-thinking-indicator")).toBeTruthy();
    });

    rerender(
      <SessionChatPane
        session={makeSession({ status: "Idle" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.queryByTestId("chat-thinking-indicator")).toBeNull();
    });
  });

  it("opens `/` slash command picker with keyboard navigation, Tab completion, Escape dismiss, and Terminal badge", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({ items: [] }),
    );
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);

    render(
      <SessionChatPane
        session={makeSession({ tool: "antigravity" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;

    // Typing `/` opens the slash picker with agent commands + Terminal badges
    fireEvent.change(input, { target: { value: "/", selectionStart: 1 } });
    const popover = screen.getByTestId("slash-command-popover");
    expect(popover).toBeTruthy();
    expect(popover.textContent).toContain("Slash Commands · Antigravity");

    const options = within(popover).getAllByTestId("slash-command-option");
    expect(options.length).toBeGreaterThan(3);
    expect(options[0]?.getAttribute("aria-selected")).toBe("true");
    expect(within(popover).getAllByTestId("slash-badge-terminal").length).toBeGreaterThan(0);

    // ArrowDown / ArrowUp navigates options cleanly
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(
      within(popover).getAllByTestId("slash-command-option")[1]?.getAttribute("aria-selected"),
    ).toBe("true");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(
      within(popover).getAllByTestId("slash-command-option")[0]?.getAttribute("aria-selected"),
    ).toBe("true");

    // Tab completes the highlighted command with a trailing space for arguments
    fireEvent.change(input, { target: { value: "/swa", selectionStart: 4 } });
    fireEvent.keyDown(input, { key: "Tab" });
    expect(input.value).toBe("/swarm ");
    expect(screen.queryByTestId("slash-command-popover")).toBeNull();

    // Escape closes the popover cleanly
    fireEvent.change(input, { target: { value: "/st", selectionStart: 3 } });
    expect(screen.getByTestId("slash-command-popover")).toBeTruthy();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByTestId("slash-command-popover")).toBeNull();

    // Absolute filesystem paths do NOT trigger the slash picker
    fireEvent.change(input, {
      target: { value: "/Users/jixing/file.png", selectionStart: 22 },
    });
    expect(screen.queryByTestId("slash-command-popover")).toBeNull();
  });

  it("handles `/gato` 100% locally by summoning RicoWalkOverlay without sending to the agent", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({ items: [] }),
    );
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
    const sendSlashSpy = vi
      .spyOn(gatoIpc, "sendSlashCommand")
      .mockResolvedValue({ sent: true });
    const sendInputSpy = vi
      .spyOn(gatoIpc, "sendSessionInput")
      .mockResolvedValue({ ok: true });
    const sendAcpSpy = vi
      .spyOn(gatoIpc, "sendAcpPrompt")
      .mockResolvedValue({ ok: true });

    render(
      <SessionChatPane
        session={makeSession({ tool: "claude" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });

    expect(screen.queryByTestId("rico-walk-overlay")).toBeNull();

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/gato", selectionStart: 5 } });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(screen.getByTestId("rico-walk-overlay")).toBeTruthy();
    });
    expect(input.value).toBe("");
    expect(sendSlashSpy).not.toHaveBeenCalled();
    expect(sendInputSpy).not.toHaveBeenCalled();
    expect(sendAcpSpy).not.toHaveBeenCalled();
  });

  it("executes `/gato-forever` and `/gato-home` locally without forwarding to the agent", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({ canSendAcp: false, items: [] }),
    );
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
    const sendSlashSpy = vi
      .spyOn(gatoIpc, "sendSlashCommand")
      .mockResolvedValue({ sent: true, mode: "literal" });
    const sendInputSpy = vi
      .spyOn(gatoIpc, "sendSessionInput")
      .mockResolvedValue({ sent: true });
    const sendAcpSpy = vi
      .spyOn(gatoIpc, "sendAcpPrompt")
      .mockResolvedValue({ sent: true, mode: "acp" });

    // 1. Standalone mode (uses local fallback RicoCompanionOverlay)
    const { unmount } = render(
      <SessionChatPane
        session={makeSession({ tool: "claude" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });
    expect(screen.queryByTestId("rico-companion-overlay")).toBeNull();

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input, {
      target: { value: "/gato-forever", selectionStart: 13 },
    });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(screen.getByTestId("rico-companion-overlay")).toBeTruthy();
    });
    expect(input.value).toBe("");

    fireEvent.change(input, {
      target: { value: "/gato-home", selectionStart: 10 },
    });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      const overlay = screen.queryByTestId("rico-companion-overlay");
      expect(overlay === null || overlay.getAttribute("data-state") === "exiting").toBe(
        true,
      );
    });
    expect(input.value).toBe("");
    expect(sendSlashSpy).not.toHaveBeenCalled();
    expect(sendInputSpy).not.toHaveBeenCalled();
    expect(sendAcpSpy).not.toHaveBeenCalled();
    unmount();

    // 2. App-wired mode (delegates to global callbacks without duplicate local overlay)
    const onRicoForever = vi.fn();
    const onRicoHome = vi.fn();
    render(
      <SessionChatPane
        session={makeSession({ tool: "claude" })}
        onRicoForever={onRicoForever}
        onRicoHome={onRicoHome}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });

    const input2 = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input2, {
      target: { value: "/gato-forever", selectionStart: 13 },
    });
    fireEvent.keyDown(input2, { key: "Enter", shiftKey: false });
    await waitFor(() => {
      expect(onRicoForever).toHaveBeenCalledTimes(1);
    });
    expect(screen.queryByTestId("rico-companion-overlay")).toBeNull();

    fireEvent.change(input2, {
      target: { value: "/gato-home", selectionStart: 10 },
    });
    fireEvent.keyDown(input2, { key: "Enter", shiftKey: false });
    await waitFor(() => {
      expect(onRicoHome).toHaveBeenCalledTimes(1);
    });
    expect(sendSlashSpy).not.toHaveBeenCalled();
    expect(sendInputSpy).not.toHaveBeenCalled();
    expect(sendAcpSpy).not.toHaveBeenCalled();
  });

  it("dispatches interactive slash commands (`/resume`) via sendSlashCommand and reveals live terminal", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({ canSendAcp: false, items: [] }),
    );
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
    const sendSlashSpy = vi
      .spyOn(gatoIpc, "sendSlashCommand")
      .mockResolvedValue({ sent: true, mode: "literal" });
    const onSwitchToTerminal = vi.fn();
    const onNotify = vi.fn();

    render(
      <SessionChatPane
        session={makeSession({ tool: "claude" })}
        onSwitchToTerminal={onSwitchToTerminal}
        onNotify={onNotify}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/resume", selectionStart: 7 } });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(sendSlashSpy).toHaveBeenCalledWith("sess-chat-1", "/resume", true);
      expect(onSwitchToTerminal).toHaveBeenCalledTimes(1);
    });
    expect(onNotify).toHaveBeenCalledWith(
      expect.stringContaining("/resume"),
      "info",
      "claude",
    );
    expect(input.value).toBe("");
  });

  it("captures terminal_output slash command (`/status`) into a dismissible inline Command Output card and routes prompt slash commands (`/swarm`) with optimistic thinking", async () => {
    vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(
      makeTimeline({ canSendAcp: false, items: [] }),
    );
    vi.spyOn(gatoIpc, "listAgentSlashCommands").mockResolvedValue([]);
    const sendSlashSpy = vi
      .spyOn(gatoIpc, "sendSlashCommand")
      .mockResolvedValue({ sent: true, mode: "literal" });
    vi.spyOn(gatoIpc, "getSessionOutput")
      .mockResolvedValueOnce({
        content: "❯ ",
        lines: 1,
        format: "text",
      })
      .mockResolvedValue({
        content: "❯ /status\nModel: claude-opus-4-6\nContext: 18% used\n❯ ",
        lines: 4,
        format: "text",
      });

    render(
      <SessionChatPane
        session={makeSession({ tool: "antigravity" })}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("session-chat-empty")).toBeTruthy();
    });

    const input = screen.getByLabelText("Message agent") as HTMLTextAreaElement;

    // 1. `/status` captures terminal delta into an inline dismissible card
    fireEvent.change(input, { target: { value: "/status", selectionStart: 7 } });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(sendSlashSpy).toHaveBeenCalledWith("sess-chat-1", "/status", true);
    });
    await waitFor(
      () => {
        const pre = screen.getByTestId("slash-terminal-output-pre");
        expect(pre.textContent).toContain("Model: claude-opus-4-6");
        expect(pre.textContent).toContain("Context: 18% used");
      },
      { timeout: 2000 },
    );

    fireEvent.click(screen.getByRole("button", { name: "Dismiss /status output" }));
    expect(screen.queryByTestId("slash-terminal-output-card")).toBeNull();

    // 2. `/swarm <task>` delivers literal slash command + shows optimistic spinning Thinking row
    fireEvent.change(input, {
      target: { value: "/swarm fix tests", selectionStart: 16 },
    });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: false });

    await waitFor(() => {
      expect(sendSlashSpy).toHaveBeenCalledWith(
        "sess-chat-1",
        "/swarm fix tests",
        true,
      );
      expect(screen.getByTestId("chat-thinking-indicator")).toBeTruthy();
      expect(screen.getByTestId("chat-thinking-spinner")).toBeTruthy();
    });
  });
});

describe("FilePreviewPane rich media rendering", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    clearMediaResolveCache();
    configureMediaServer(null, null);
    resetSessionChatDraftMemoryForTests();
  });

  afterEach(() => {
    cleanup();
    clearMediaResolveCache();
    configureMediaServer(null, null);
    resetSessionChatDraftMemoryForTests();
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

  it("provides Open in Default App and Reveal in Finder actions for media files and upgrades media URLs to loopback HTTP", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["docs/spec.pdf"],
      truncated: false,
    });
    const openExternalSpy = vi
      .spyOn(gatoIpc, "openExternal")
      .mockResolvedValue(undefined);
    const resolveMedia = makeResolveMediaMock();

    const { container } = render(
      <FilePreviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        selectedFilePath="docs/spec.pdf"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    let iframe: HTMLIFrameElement | null = null;
    await waitFor(() => {
      iframe = container.querySelector(
        '[data-media-card="pdf"] iframe',
      ) as HTMLIFrameElement | null;
      expect(iframe).toBeTruthy();
    });
    expect(iframe!.src).toContain("gato-media://");

    act(() => {
      configureMediaServer("http://127.0.0.1:45555", "tok-file");
    });
    await waitFor(() => {
      expect(iframe!.src).toContain("http://127.0.0.1:45555/media?token=tok-file");
    });

    fireEvent.click(screen.getByRole("button", { name: "Open in Default App" }));
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/workspace/gato/docs/spec.pdf",
      "default",
    );

    const finderButtons = screen.getAllByRole("button", {
      name: "Reveal in Finder",
    });
    fireEvent.click(finderButtons[0]!);
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/workspace/gato/docs/spec.pdf",
      "finder",
    );
  });

  it("renders ~/ home media paths natively without reading binary text or prepending project_path on external open", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: [],
      truncated: false,
    });
    const readFileSpy = vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content: "",
      is_binary: true,
      truncated: false,
    });
    const openExternalSpy = vi
      .spyOn(gatoIpc, "openExternal")
      .mockResolvedValue(undefined);
    const resolveMedia = vi.fn(
      async (path: string): Promise<LocalMediaInfo> => ({
        exists: true,
        kind: "image",
        mime: "image/png",
        sizeBytes: 856_530,
        resolvedPath: path.startsWith("~/")
          ? `/Users/jixing/${path.slice(2)}`
          : path,
        filename: "rico-icon.png",
      }),
    );

    const { container } = render(
      <FilePreviewPane
        session={makeSession({ project_path: "/Users/jixing/Code/other-repo" })}
        theme={DEFAULT_THEME}
        selectedFilePath="~/Code/gato/desktop/assets/rico-icon.png"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
        resolveMedia={resolveMedia}
      />,
    );

    await waitFor(() => {
      expect(container.querySelector('[data-media-card="image"] img')).toBeTruthy();
    });
    expect(readFileSpy).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Open in Preview" }));
    expect(openExternalSpy).toHaveBeenCalledWith(
      "/Users/jixing/Code/gato/desktop/assets/rico-icon.png",
      "default",
    );

    const finderButtons = screen.getAllByRole("button", {
      name: "Reveal in Finder",
    });
    fireEvent.click(finderButtons[0]!);
    expect(openExternalSpy).toHaveBeenCalledWith(
      "~/Code/gato/desktop/assets/rico-icon.png",
      "finder",
    );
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

  it("preserves unfinished composer draft when clicking a file link (unmount/remount), switching sessions, and across cold reloads", async () => {
    const storeMap = new Map<string, string>();
    const memoryStorage: Storage = {
      get length() {
        return storeMap.size;
      },
      clear() {
        storeMap.clear();
      },
      getItem(k: string) {
        return storeMap.has(k) ? storeMap.get(k)! : null;
      },
      key(i: number) {
        return Array.from(storeMap.keys())[i] ?? null;
      },
      removeItem(k: string) {
        storeMap.delete(k);
      },
      setItem(k: string, v: string) {
        storeMap.set(k, String(v));
      },
    };
    const origLocalStorage = Object.getOwnPropertyDescriptor(
      window,
      "localStorage",
    );
    Object.defineProperty(window, "localStorage", {
      value: memoryStorage,
      configurable: true,
      writable: true,
    });

    try {
      vi.spyOn(gatoIpc, "getSessionChatTimeline").mockResolvedValue(makeTimeline());
      vi.spyOn(gatoIpc, "sendSessionInput").mockResolvedValue(undefined);
      const onOpenFile = vi.fn();

      const sessA = makeSession({ id: "sess-draft-a", title: "Session A" });
      const sessB = makeSession({ id: "sess-draft-b", title: "Session B" });

      // 1. Type a draft in Session A, unmount (simulating clicking a file link -> Files tab), and remount
      const first = render(
        <SessionChatPane
          session={sessA}
          onOpenFile={onOpenFile}
          onNotify={vi.fn()}
          resolveMedia={makeResolveMediaMock()}
        />,
      );

      const textarea1 = first.container.querySelector<HTMLTextAreaElement>(
        'textarea[data-gato-chat-composer="true"]',
      )!;
      fireEvent.change(textarea1, {
        target: { value: "Check line 42 after viewing the file" },
      });
      expect(textarea1.value).toBe("Check line 42 after viewing the file");

      // Unmount (clicking a file link switches activeTab from "chat" -> "files")
      first.unmount();

      // Remount back on Chat tab -> exact draft is preserved
      const second = render(
        <SessionChatPane
          session={sessA}
          onOpenFile={onOpenFile}
          onNotify={vi.fn()}
          resolveMedia={makeResolveMediaMock()}
        />,
      );
      const textarea2 = second.container.querySelector<HTMLTextAreaElement>(
        'textarea[data-gato-chat-composer="true"]',
      )!;
      expect(textarea2.value).toBe("Check line 42 after viewing the file");

      // 2. Switch to Session B -> clean independent draft, then switch back to Session A
      second.rerender(
        <SessionChatPane
          session={sessB}
          onOpenFile={onOpenFile}
          onNotify={vi.fn()}
          resolveMedia={makeResolveMediaMock()}
        />,
      );
      expect(textarea2.value).toBe("");
      fireEvent.change(textarea2, { target: { value: "Draft in session B" } });

      second.rerender(
        <SessionChatPane
          session={sessA}
          onOpenFile={onOpenFile}
          onNotify={vi.fn()}
          resolveMedia={makeResolveMediaMock()}
        />,
      );
      expect(textarea2.value).toBe("Check line 42 after viewing the file");

      // 3. Simulate full app reload (clear in-memory cache, keep localStorage) -> draft still restores
      second.unmount();
      resetSessionChatDraftMemoryForTests({ keepPersisted: true });

      const third = render(
        <SessionChatPane
          session={sessA}
          onOpenFile={onOpenFile}
          onNotify={vi.fn()}
          resolveMedia={makeResolveMediaMock()}
        />,
      );
      const textarea3 = third.container.querySelector<HTMLTextAreaElement>(
        'textarea[data-gato-chat-composer="true"]',
      )!;
      expect(textarea3.value).toBe("Check line 42 after viewing the file");

      // 4. Sending clears the persisted draft cleanly
      fireEvent.keyDown(textarea3, { key: "Enter" });
      await waitFor(() => {
        expect(gatoIpc.sendSessionInput).toHaveBeenCalledWith(
          "sess-draft-a",
          "Check line 42 after viewing the file",
          true,
        );
      });
      expect(textarea3.value).toBe("");
      third.unmount();

      const fourth = render(
        <SessionChatPane
          session={sessA}
          onOpenFile={onOpenFile}
          onNotify={vi.fn()}
          resolveMedia={makeResolveMediaMock()}
        />,
      );
      const textarea4 = fourth.container.querySelector<HTMLTextAreaElement>(
        'textarea[data-gato-chat-composer="true"]',
      )!;
      expect(textarea4.value).toBe("");
    } finally {
      resetSessionChatDraftMemoryForTests();
      if (origLocalStorage) {
        Object.defineProperty(window, "localStorage", origLocalStorage);
      }
    }
  });
});
