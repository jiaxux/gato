// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

import { AskAgentModal, type AskAgentSessionSeed } from "../AskAgentModal";
import type { ChatPeerSummary } from "../../lib/api";
import { toastBus } from "../../lib/toastBus";

const SEED_SESSION: AskAgentSessionSeed = {
  id: "peer-frontend",
  title: "frontend",
  tool: "codex",
};

const PEERS: ChatPeerSummary[] = [
  {
    id: "peer-frontend",
    title: "frontend",
    tool: "codex",
    status: "idle",
    state: "live",
    group: "web",
    path: "/repo/frontend",
    is_self: false,
    is_structured: true,
    unread: 0,
  },
  {
    id: "peer-backend",
    title: "backend",
    tool: "claude",
    status: "running",
    state: "live",
    group: "api",
    path: "/repo/backend",
    is_self: false,
    is_structured: false,
    unread: 1,
  },
  {
    id: "peer-docs",
    title: "docs",
    tool: "gemini",
    status: "waiting",
    state: "live",
    group: "docs",
    path: "/repo/docs",
    is_self: false,
    is_structured: false,
    unread: 0,
  },
];

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("AskAgentModal", () => {
  const toastInfo = vi.fn();

  beforeEach(() => {
    vi.restoreAllMocks();
    toastInfo.mockReset();
    toastBus.handler = {
      push: vi.fn(),
      error: vi.fn(),
      info: toastInfo,
      openLink: vi.fn(),
    };
  });

  afterEach(() => {
    cleanup();
    toastBus.handler = null;
  });

  it("excludes the source session, supports click + arrow-key peer selection while input stays focused, and submits via Enter", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === "/api/chat/peers") {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      if (url === "/api/chat/instruct" && init?.method === "POST") {
        const sent = JSON.parse(String(init.body)) as {
          from: string;
          to: string;
          goal: string;
          revive?: boolean;
        };
        return jsonResponse({
          profile: "main",
          message: {
            seq: 12,
            ts: "2026-11-29T10:00:00Z",
            from_id: "human",
            from_title: "user",
            from_tool: "web",
            to_id: sent.from,
            to_group: null,
            to_title: "frontend",
            reply_to: null,
            kind: "message",
            body: `[chat with docs] ${sent.goal}`,
            delivered: true,
          },
          delivery: { delivered: true, woke_waiter: false },
        });
      }
      return jsonResponse({ error: "not_found" }, 404);
    });

    const onClose = vi.fn();
    const { getByTestId, queryByTestId } = render(<AskAgentModal initialSession={SEED_SESSION} onClose={onClose} />);

    // Input is focused immediately on mount.
    const input = getByTestId("ask-agent-input") as HTMLTextAreaElement;
    expect(document.activeElement).toBe(input);

    // Peers load with source excluded; first other peer (backend) is auto-selected.
    await waitFor(() => {
      expect(getByTestId("ask-agent-peer-peer-backend")).toBeTruthy();
      expect(getByTestId("ask-agent-peer-peer-docs")).toBeTruthy();
    });
    expect(queryByTestId("ask-agent-peer-peer-frontend")).toBeNull();
    expect(getByTestId("ask-agent-source").textContent).toBe("frontend");
    expect(getByTestId("ask-agent-target").textContent).toBe("backend");

    // ArrowDown while input is focused switches selected peer to docs.
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(getByTestId("ask-agent-target").textContent).toBe("docs");
    expect(getByTestId("ask-agent-peer-peer-docs").getAttribute("aria-selected")).toBe("true");

    // ArrowUp returns to backend; clicking docs selects docs and keeps focus in input.
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(getByTestId("ask-agent-target").textContent).toBe("backend");
    fireEvent.click(getByTestId("ask-agent-peer-peer-docs"));
    expect(getByTestId("ask-agent-target").textContent).toBe("docs");
    expect(document.activeElement).toBe(input);

    // Enter submits immediately via POST /api/chat/instruct.
    fireEvent.change(input, { target: { value: "ask this chat to learn how routing works" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
    });

    const instructCall = fetchMock.mock.calls.find(([u]) => String(u) === "/api/chat/instruct");
    expect(instructCall).toBeDefined();
    expect(JSON.parse(String(instructCall?.[1]?.body))).toEqual({
      from: "peer-frontend",
      to: "peer-docs",
      goal: "ask this chat to learn how routing works",
      revive: true,
    });
    expect(toastInfo).toHaveBeenCalledWith("Told frontend to ask docs (#12)", { tool: "codex" });
  });

  it("flips direction with the 1-click Flip button and swaps from/to in POST /api/chat/instruct", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === "/api/chat/peers") {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      if (url === "/api/chat/instruct" && init?.method === "POST") {
        return jsonResponse({
          profile: "main",
          message: {
            seq: 15,
            ts: "2026-11-29T10:05:00Z",
            from_id: "human",
            from_title: "user",
            from_tool: "web",
            to_id: "peer-backend",
            to_group: null,
            to_title: "backend",
            reply_to: null,
            kind: "message",
            body: "[chat with frontend] learn the API schema",
            delivered: true,
          },
          delivery: { delivered: true, woke_waiter: false },
        });
      }
      return jsonResponse({ error: "not_found" }, 404);
    });

    const onClose = vi.fn();
    const { getByTestId } = render(<AskAgentModal initialSession={SEED_SESSION} onClose={onClose} />);

    await waitFor(() => {
      expect(getByTestId("ask-agent-target").textContent).toBe("backend");
    });

    // Click Flip: now backend asks frontend.
    fireEvent.click(getByTestId("ask-agent-flip"));
    expect(getByTestId("ask-agent-source").textContent).toBe("backend");
    expect(getByTestId("ask-agent-target").textContent).toBe("frontend");

    const input = getByTestId("ask-agent-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "learn the API schema" } });
    fireEvent.click(getByTestId("ask-agent-submit"));

    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
    });

    const instructCall = fetchMock.mock.calls.find(([u]) => String(u) === "/api/chat/instruct");
    expect(JSON.parse(String(instructCall?.[1]?.body))).toEqual({
      from: "peer-backend",
      to: "peer-frontend",
      goal: "learn the API schema",
      revive: true,
    });
    expect(toastInfo).toHaveBeenCalledWith("Told backend to ask frontend (#15)", { tool: "claude" });
  });

  it("keeps draft open and shows an inline error when instructAgentChat fails", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === "/api/chat/peers") {
        return jsonResponse({ profile: "main", peers: PEERS });
      }
      return jsonResponse({ error: "delivery_failed", message: "Session 'frontend' is not running" }, 409);
    });

    const onClose = vi.fn();
    const { getByTestId } = render(<AskAgentModal initialSession={SEED_SESSION} onClose={onClose} />);

    await waitFor(() => {
      expect(getByTestId("ask-agent-peer-peer-backend")).toBeTruthy();
    });

    const input = getByTestId("ask-agent-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "check auth flow" } });
    fireEvent.click(getByTestId("ask-agent-submit"));

    await waitFor(() => {
      expect(getByTestId("ask-agent-error").textContent).toContain("not running");
    });
    expect(onClose).not.toHaveBeenCalled();
    expect(input.value).toBe("check auth flow");
  });

  it("closes on Escape and supports handing off to the full AgentChatDrawer log", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async () => jsonResponse({ profile: "main", peers: PEERS }));

    const onClose = vi.fn();
    const onOpenChatLog = vi.fn();
    const { getByTestId } = render(
      <AskAgentModal initialSession={SEED_SESSION} onClose={onClose} onOpenChatLog={onOpenChatLog} />,
    );

    await waitFor(() => {
      expect(getByTestId("ask-agent-peer-peer-backend")).toBeTruthy();
    });

    fireEvent.click(getByTestId("ask-agent-open-log"));
    expect(onOpenChatLog).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(getByTestId("ask-agent-modal"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("supports Alt+1..9 quick peer selection with keycap hints without intercepting plain digits", async () => {
    const manyPeers: ChatPeerSummary[] = [
      PEERS[0]!,
      ...Array.from({ length: 10 }, (_, idx) => ({
        id: `peer-${idx + 1}`,
        title: `agent-${idx + 1}`,
        tool: idx % 2 === 0 ? "claude" : "gemini",
        status: "running",
        state: "live" as const,
        group: "swarm",
        path: `/repo/agent-${idx + 1}`,
        is_self: false,
        is_structured: false,
        unread: 0,
      })),
    ];

    vi.spyOn(globalThis, "fetch").mockImplementation(async () => jsonResponse({ profile: "main", peers: manyPeers }));

    const { getByTestId, queryByTestId } = render(<AskAgentModal initialSession={SEED_SESSION} onClose={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("ask-agent-peer-peer-1")).toBeTruthy();
      expect(getByTestId("ask-agent-peer-peer-10")).toBeTruthy();
    });

    // Keycap hints 1..9 appear on the first 9 rows only.
    expect(getByTestId("ask-agent-peer-hint-1").textContent).toBe("1");
    expect(getByTestId("ask-agent-peer-hint-9").textContent).toBe("9");
    expect(queryByTestId("ask-agent-peer-hint-10")).toBeNull();

    // Direction flow pill renders colored tool dots for both endpoints.
    expect(getByTestId("ask-agent-source-dot").getAttribute("data-tool")).toBe("codex");
    expect(getByTestId("ask-agent-target-dot").getAttribute("data-tool")).toBe("claude");

    const input = getByTestId("ask-agent-input") as HTMLTextAreaElement;
    expect(getByTestId("ask-agent-target").textContent).toBe("agent-1");

    // Plain digit without Alt leaves selected peer untouched.
    fireEvent.keyDown(input, { key: "3" });
    expect(getByTestId("ask-agent-target").textContent).toBe("agent-1");

    // Alt+3 immediately selects the 3rd peer and keeps focus in input.
    fireEvent.keyDown(input, { key: "3", altKey: true });
    expect(getByTestId("ask-agent-target").textContent).toBe("agent-3");
    expect(getByTestId("ask-agent-peer-peer-3").getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(input);

    // Alt+9 selects the 9th peer; macOS Option+2 (code: Digit2) selects the 2nd peer.
    fireEvent.keyDown(input, { key: "9", altKey: true });
    expect(getByTestId("ask-agent-target").textContent).toBe("agent-9");

    fireEvent.keyDown(input, { key: "™", code: "Digit2", altKey: true });
    expect(getByTestId("ask-agent-target").textContent).toBe("agent-2");
    expect(getByTestId("ask-agent-target-dot").getAttribute("data-tool")).toBe("gemini");
  });

  it("pre-fills prompt text and focuses cursor at the end via Learn, Review, and Sync starter chips", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async () => jsonResponse({ profile: "main", peers: PEERS }));

    const { getByTestId } = render(<AskAgentModal initialSession={SEED_SESSION} onClose={vi.fn()} />);

    await waitFor(() => {
      expect(getByTestId("ask-agent-peer-peer-backend")).toBeTruthy();
    });

    const input = getByTestId("ask-agent-input") as HTMLTextAreaElement;

    const cases: Array<[string, string]> = [
      ["ask-agent-starter-learn", "ask this chat to learn "],
      ["ask-agent-starter-review", "ask this chat to review "],
      ["ask-agent-starter-sync", "sync with this chat on "],
    ];

    for (const [testId, expectedPrefix] of cases) {
      input.blur();
      fireEvent.click(getByTestId(testId));
      expect(input.value).toBe(expectedPrefix);
      expect(document.activeElement).toBe(input);
      expect(input.selectionStart).toBe(expectedPrefix.length);
      expect(input.selectionEnd).toBe(expectedPrefix.length);
    }
  });
});
