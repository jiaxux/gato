// @vitest-environment jsdom
// #1821: an approval card must clear when the resolve POST succeeds (204)
// or the daemon reports the nonce already gone (404), without waiting on
// the ApprovalResolved broadcast (which the seq dedupe can swallow). A
// session-gone 404 stays a real error. These exercise the two pure pieces
// the resolveApproval flow is built from: the response classifier and the
// reducer action that drops the card.

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  classifyApprovalResolveResponse,
  classifyElicitationResolveResponse,
  clearAcpCache,
  reducer,
  useAcpSession,
  type Action,
} from "../useAcpSession";
import { emptyAcpState, type Approval, type Elicitation } from "../../lib/acpTypes";

function approval(nonce: string): Approval {
  return {
    nonce,
    tool_call: {
      id: `tc-${nonce}`,
      name: "Bash",
      kind: "execute",
      args_preview: "ls",
      started_at: new Date().toISOString(),
    },
    destructive: false,
    requested_at: new Date().toISOString(),
  };
}

describe("classifyApprovalResolveResponse", () => {
  it("treats a 204 success as resolved", () => {
    expect(classifyApprovalResolveResponse(true, 204, "", "n-1")).toEqual({
      kind: "resolved",
    });
  });

  it("treats a 404 naming this nonce as resolved", () => {
    expect(classifyApprovalResolveResponse(false, 404, "no pending approval with nonce n-1", "n-1")).toEqual({
      kind: "resolved",
    });
  });

  it("treats a 404 naming a different nonce as an error", () => {
    // Guards the #1821 contract: a generic / wrong-nonce 404 must not
    // silently clear the clicked card.
    const out = classifyApprovalResolveResponse(false, 404, "no pending approval with nonce other-99", "n-1");
    expect(out.kind).toBe("error");
  });

  it("treats a session-gone 404 as an error", () => {
    const out = classifyApprovalResolveResponse(false, 404, "session has no running agent", "n-1");
    expect(out.kind).toBe("error");
    expect(out.kind === "error" && out.message).toContain("404");
  });

  it("treats a 500 as an error", () => {
    const out = classifyApprovalResolveResponse(false, 500, "boom", "n-1");
    expect(out.kind).toBe("error");
  });
});

describe("classifyElicitationResolveResponse", () => {
  it("treats a 204 success as resolved", () => {
    expect(classifyElicitationResolveResponse(true, 204, "", "e-1")).toEqual({ kind: "resolved" });
  });

  it("treats a 404 naming this elicitation nonce as resolved", () => {
    expect(classifyElicitationResolveResponse(false, 404, "no pending elicitation with nonce e-1", "e-1")).toEqual({
      kind: "resolved",
    });
  });

  it("treats a wrong-nonce or session-gone 404 as an error", () => {
    expect(classifyElicitationResolveResponse(false, 404, "no pending elicitation with nonce other", "e-1").kind).toBe(
      "error",
    );
    expect(classifyElicitationResolveResponse(false, 404, "session has no running acp", "e-1").kind).toBe("error");
  });
});

describe("reducer elicitation_resolved_locally", () => {
  function elicitation(nonce: string, withQuestion = false): Elicitation {
    return {
      nonce,
      message: "Pick",
      tool_call_id: null,
      questions: withQuestion
        ? [
            {
              field_key: "question_0",
              title: "Proceed?",
              required: true,
              kind: "single_select",
              // value != label so the test catches raw internal values
              // leaking into the transcript instead of the display label.
              options: [
                { value: "yes_internal", label: "Yes" },
                { value: "no_internal", label: "No" },
              ],
            },
          ]
        : [],
      requested_at: new Date().toISOString(),
      resolved: null,
    };
  }

  it("drops the matching pending elicitation", () => {
    const state = {
      ...emptyAcpState(),
      pendingElicitations: [elicitation("e-1"), elicitation("e-2")],
    };
    const action: Action = {
      kind: "elicitation_resolved_locally",
      nonce: "e-1",
      resolution: { action: "decline" },
    };
    const next = reducer(state, action);
    expect(next.pendingElicitations.map((e) => e.nonce)).toEqual(["e-2"]);
  });

  it("records the answer row from the pending card and the submitted resolution (#2209)", () => {
    const state = {
      ...emptyAcpState(),
      pendingElicitations: [elicitation("e-1", true)],
    };
    const action: Action = {
      kind: "elicitation_resolved_locally",
      nonce: "e-1",
      resolution: { action: "accept", answers: { question_0: "yes_internal" } },
    };
    const next = reducer(state, action);
    // The answered row is an optimistic overlay now (Tier 4); the
    // authoritative same-id row is server-owned and drops this once it lands.
    const row = next.optimisticRows.find((r) => r.kind === "elicitation_answered");
    expect(row?.id).toBe("elicitation-e-1");
    expect(row?.elicitationAnswers).toEqual([{ question: "Proceed?", answer: "Yes" }]);
    expect(next.activity).toHaveLength(0);
  });

  it("adds no answer row when the pending card is already gone", () => {
    // The broadcast may have cleared the card first; with no pending card to
    // read questions from, the optimistic path records nothing and leaves the
    // server-event row (if any) to stand.
    const next = reducer(emptyAcpState(), {
      kind: "elicitation_resolved_locally",
      nonce: "missing",
      resolution: { action: "accept", answers: { question_0: "Yes" } },
    });
    expect(next.activity.some((r) => r.kind === "elicitation_answered")).toBe(false);
  });

  it("adds no answer row when the question was declined", () => {
    const state = {
      ...emptyAcpState(),
      pendingElicitations: [elicitation("e-1", true)],
    };
    const next = reducer(state, {
      kind: "elicitation_resolved_locally",
      nonce: "e-1",
      resolution: { action: "decline" },
    });
    expect(next.activity.some((r) => r.kind === "elicitation_answered")).toBe(false);
  });
});

describe("reducer approval_resolved_locally", () => {
  it("removes the matching card and clears any error", () => {
    const state = {
      ...emptyAcpState(),
      lastError: "stale error",
      pendingApprovals: [approval("n-1"), approval("n-2")],
    };
    const action: Action = { kind: "approval_resolved_locally", nonce: "n-1" };
    const next = reducer(state, action);
    expect(next.pendingApprovals.map((a) => a.nonce)).toEqual(["n-2"]);
    expect(next.lastError).toBeNull();
  });

  it("is a no-op for an unknown nonce and keeps the existing error", () => {
    // A duplicate/stale action must not quietly clear an unrelated banner.
    const state = {
      ...emptyAcpState(),
      lastError: "unrelated error",
      pendingApprovals: [approval("n-1")],
    };
    const next = reducer(state, {
      kind: "approval_resolved_locally",
      nonce: "missing",
    });
    expect(next.pendingApprovals.map((a) => a.nonce)).toEqual(["n-1"]);
    expect(next.lastError).toBe("unrelated error");
  });
});

describe("useAcpSession resolveApproval error propagation (#97 P0 #2)", () => {
  let originalWebSocket: typeof WebSocket;

  class StubWebSocket {
    readyState = 1;
    onopen: ((ev: Event) => void) | null = null;
    onclose: ((ev: CloseEvent) => void) | null = null;
    onerror: ((ev: Event) => void) | null = null;
    onmessage: ((ev: MessageEvent) => void) | null = null;
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;
    close(): void {
      this.readyState = 3;
    }
    send(): void {}
  }

  beforeEach(() => {
    clearAcpCache();
    originalWebSocket = global.WebSocket;
    global.WebSocket = StubWebSocket as unknown as typeof WebSocket;
  });

  afterEach(() => {
    global.WebSocket = originalWebSocket;
    vi.restoreAllMocks();
    clearAcpCache();
  });

  it("rejects on HTTP 500 and surfaces the error banner so ApprovalCard can roll back and retry", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/acp/approvals/")) {
        return new Response("upstream failure", { status: 500 });
      }
      return new Response(JSON.stringify({ frames: [], lost: false, highest_seq: 0 }), { status: 200 });
    }) as typeof fetch);

    const { result } = renderHook(() => useAcpSession("sess-approve-500"));
    await act(async () => {
      await expect(result.current.resolveApproval("n-500", "allow_once")).rejects.toThrow(/500/);
    });
    expect(result.current.state.lastError).toContain("500");
  });

  it("rejects on network error and surfaces the error banner", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/acp/approvals/")) {
        throw new TypeError("Failed to fetch");
      }
      return new Response(JSON.stringify({ frames: [], lost: false, highest_seq: 0 }), { status: 200 });
    }) as typeof fetch);

    const { result } = renderHook(() => useAcpSession("sess-approve-net"));
    await act(async () => {
      await expect(result.current.resolveApproval("n-net", "allow_once")).rejects.toThrow("Failed to fetch");
    });
    expect(result.current.state.lastError).toContain("Network error resolving approval");
  });

  it("resolves cleanly on 204 and clears the error banner", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/acp/approvals/")) {
        return new Response(null, { status: 204 });
      }
      return new Response(JSON.stringify({ frames: [], lost: false, highest_seq: 0 }), { status: 200 });
    }) as typeof fetch);

    const { result } = renderHook(() => useAcpSession("sess-approve-ok"));
    await act(async () => {
      await expect(result.current.resolveApproval("n-ok", "allow_once")).resolves.toBeUndefined();
    });
    expect(result.current.state.locallyResolved).toContain("n-ok");
  });
});
