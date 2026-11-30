// @vitest-environment jsdom
//
// End-to-end plumbing test for AcpRuntime -> StructuredView -> ToolCard:
// verifies that ActivityRow tool.diffs (#1721 Codex apply_patch) and
// tool_complete.output (#1818 completion media) survive the assistant-ui
// runtime bridge and render live in EditToolCard and ToolOutputMedia both
// at top level and inside a folded ToolGroupCard, and that BackgroundAgentsStore
// isolates per-agent updates without re-rendering unrelated AsyncSubagentCards.

import { memo, useState } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { emptyAcpState, type AcpState, type ActivityRow, type BackgroundAgent } from "../../../lib/acpTypes";
import { BackgroundAgentsContext, BackgroundAgentsStore, useBackgroundAgentFor } from "../backgroundAgentsContext";

let mockState: AcpState = emptyAcpState();

vi.mock("../../../hooks/useAcpSession", () => ({
  useAcpSession: () => ({
    state: mockState,
    status: "open",
    hasEverOpened: true,
    reconnecting: false,
    retryCount: 0,
    retryCountdown: 0,
    maxRetries: 5,
    manualReconnect: () => {},
    resolveApproval: async () => {},
    resolveElicitation: async () => {},
    sendPrompt: async () => {},
    cancelPrompt: async () => {},
    forceEndTurn: async () => {},
    lastActivityRef: { current: 0 },
    dismissError: () => {},
    dismissPrimer: () => {},
    dismissCompactionReminder: () => {},
    removeQueuedPrompt: () => {},
    editQueuedPrompt: () => {},
    clearQueue: () => {},
    sendQueuedNow: async () => {},
    canSendQueuedNow: false,
    sendNowInterruptsTurn: false,
    dismissRejectedPrompt: () => {},
    dismissModeSwitchFailed: () => {},
    setConfigOption: async () => {},
    dismissConfigOptionSwitchFailed: () => {},
    loadOlder: async () => {},
    hasMoreOlder: false,
    loadingOlder: false,
  }),
}));

vi.mock("../Composer", () => ({
  Composer: () => null,
}));

vi.mock("../AttentionChime", () => ({
  AttentionChime: () => null,
}));

import { StructuredView } from "../StructuredView";

class StubResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeEach(() => {
  mockState = emptyAcpState();
  vi.stubGlobal("ResizeObserver", StubResizeObserver);
  if (!window.matchMedia) {
    vi.stubGlobal("matchMedia", () => ({
      matches: false,
      media: "",
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    }));
  }
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.localStorage.clear();
});

const SAMPLE_PNG_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

describe("AcpRuntime -> StructuredView -> ToolCard bridge (#1721 & #1818)", () => {
  it("renders tool.diffs in EditToolCard and tool_complete.output media at top level", () => {
    const activity: ActivityRow[] = [
      { id: "u1", kind: "user_prompt", text: "patch it", at: "2026-05-12T00:00:00Z" },
      {
        id: "start-e1",
        kind: "tool_start",
        text: "apply_patch",
        toolCallId: "e1",
        tool: {
          id: "e1",
          name: "apply_patch",
          kind: "edit",
          args_preview: JSON.stringify({ file_path: "src/live.ts" }),
          started_at: "2026-05-12T00:00:01Z",
          diffs: [{ path: "src/live.ts", old_text: "const oldVal = 1;", new_text: "const newVal = 2;" }],
        },
        at: "2026-05-12T00:00:01Z",
      },
      {
        id: "done-e1",
        kind: "tool_complete",
        text: "patched",
        toolCallId: "e1",
        output: [{ kind: "image", data: SAMPLE_PNG_B64, mime_type: "image/png" }],
        at: "2026-05-12T00:00:02Z",
      },
    ];
    mockState = { ...emptyAcpState(), activity };

    const { container } = render(
      <StructuredView
        sessionId="sess-bridge-top"
        acpWorkerState="running"
        tool="codex"
        acpAgent="codex"
        archivedAt={null}
        snoozedUntil={null}
        trashedAt={null}
      />,
    );

    // EditToolCard renders structured diff lines when expanded (or directly on toggle).
    const toggle = container.querySelector('button[aria-expanded]') as HTMLButtonElement | null;
    expect(toggle).toBeTruthy();
    if (toggle?.getAttribute("aria-expanded") === "false") {
      fireEvent.click(toggle);
    }
    expect(container.textContent).toContain("const oldVal = 1;");
    expect(container.textContent).toContain("const newVal = 2;");
    // ToolOutputMedia renders the completion image block.
    const img = container.querySelector("img");
    expect(img).toBeTruthy();
    expect(img?.getAttribute("src")).toContain("data:image/png;base64,");
  });

  it("renders tool.diffs and tool_complete.output media inside a folded ToolGroupCard", () => {
    const activity: ActivityRow[] = [
      { id: "u1", kind: "user_prompt", text: "inspect and patch", at: "2026-05-12T00:00:00Z" },
      {
        id: "start-r1",
        kind: "tool_start",
        text: "Read",
        toolCallId: "r1",
        tool: {
          id: "r1",
          name: "Read",
          kind: "read",
          args_preview: JSON.stringify({ file_path: "src/a.ts" }),
          started_at: "2026-05-12T00:00:01Z",
        },
        at: "2026-05-12T00:00:01Z",
      },
      { id: "done-r1", kind: "tool_complete", text: "a", toolCallId: "r1", at: "2026-05-12T00:00:02Z" },
      {
        id: "start-r2",
        kind: "tool_start",
        text: "Read",
        toolCallId: "r2",
        tool: {
          id: "r2",
          name: "Read",
          kind: "read",
          args_preview: JSON.stringify({ file_path: "src/b.ts" }),
          started_at: "2026-05-12T00:00:02Z",
        },
        at: "2026-05-12T00:00:02Z",
      },
      { id: "done-r2", kind: "tool_complete", text: "b", toolCallId: "r2", at: "2026-05-12T00:00:03Z" },
      {
        id: "start-e3",
        kind: "tool_start",
        text: "apply_patch",
        toolCallId: "e3",
        tool: {
          id: "e3",
          name: "apply_patch",
          kind: "edit",
          args_preview: JSON.stringify({ file_path: "src/grouped.ts" }),
          started_at: "2026-05-12T00:00:03Z",
          diffs: [{ path: "src/grouped.ts", old_text: "groupedOld()", new_text: "groupedNew()" }],
        },
        at: "2026-05-12T00:00:03Z",
      },
      {
        id: "done-e3",
        kind: "tool_complete",
        text: "ok",
        toolCallId: "e3",
        output: [{ kind: "image", data: SAMPLE_PNG_B64, mime_type: "image/png" }],
        at: "2026-05-12T00:00:04Z",
      },
    ];
    mockState = { ...emptyAcpState(), activity };

    const { container } = render(
      <StructuredView
        sessionId="sess-bridge-group"
        acpWorkerState="running"
        tool="codex"
        acpAgent="codex"
        archivedAt={null}
        snoozedUntil={null}
        trashedAt={null}
      />,
    );

    // Expand the folded 3-tool group card.
    const groupBtn = screen.getByRole("button", { name: /3 actions|read|edit/i });
    fireEvent.click(groupBtn);
    // Expand the grouped EditToolCard if collapsed.
    for (const btn of Array.from(container.querySelectorAll('button[aria-expanded="false"]'))) {
      fireEvent.click(btn);
    }

    expect(container.textContent).toContain("groupedOld()");
    expect(container.textContent).toContain("groupedNew()");
    const img = container.querySelector("img");
    expect(img).toBeTruthy();
    expect(img?.getAttribute("src")).toContain("data:image/png;base64,");
  });
});

describe("BackgroundAgentsStore per-agent isolation", () => {
  it("only re-renders the consumer whose toolCallId changed", () => {
    const renders = { a: 0, b: 0 };
    const AgentCard = memo(function AgentCard({ id, label }: { id: string; label: "a" | "b" }) {
      renders[label] += 1;
      const agent = useBackgroundAgentFor(id);
      return <div data-testid={`agent-${label}`}>{agent ? `${agent.status}:${agent.toolCount}` : "none"}</div>;
    });

    const a1: BackgroundAgent = {
      agentId: "ag-1",
      toolCallId: "tc-a",
      description: "Agent A",
      status: "running",
      toolCount: 1,
      tools: [],
      startedAt: "2026-05-12T00:00:00Z",
    };
    const b1: BackgroundAgent = {
      agentId: "ag-2",
      toolCallId: "tc-b",
      description: "Agent B",
      status: "running",
      toolCount: 1,
      tools: [],
      startedAt: "2026-05-12T00:00:00Z",
    };

    const store = new BackgroundAgentsStore([a1, b1]);
    function Harness() {
      const [ctxValue] = useState(() => ({ agents: [], store }));
      return (
        <BackgroundAgentsContext.Provider value={ctxValue}>
          <AgentCard id="tc-a" label="a" />
          <AgentCard id="tc-b" label="b" />
        </BackgroundAgentsContext.Provider>
      );
    }

    const { getByTestId } = render(<Harness />);
    expect(renders).toEqual({ a: 1, b: 1 });
    expect(getByTestId("agent-a").textContent).toBe("running:1");
    expect(getByTestId("agent-b").textContent).toBe("running:1");

    // Tick agent B only; agent A keeps the exact same reference and must NOT re-render.
    act(() => {
      store.update([a1, { ...b1, toolCount: 2 }]);
    });
    expect(renders).toEqual({ a: 1, b: 2 });
    expect(getByTestId("agent-b").textContent).toBe("running:2");
  });
});
