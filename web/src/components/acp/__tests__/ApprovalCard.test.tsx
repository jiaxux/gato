// @vitest-environment jsdom
//
// #1713: Gemini's confirm-required tools ship no raw_input, so the
// backend sends an empty args_preview (not the literal "null"). The
// approval card must render a dedicated empty-state instead of an empty
// <pre> or the word "null".

import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { ApprovalCard } from "../ApprovalCard";
import type { Approval } from "../../../lib/acpTypes";

function approvalWith(argsPreview: string): Approval {
  return {
    nonce: "n1",
    tool_call: {
      id: "t1",
      name: "Write file",
      kind: "edit",
      args_preview: argsPreview,
      started_at: "2026-01-01T00:00:00Z",
    },
    destructive: false,
    requested_at: "2026-01-01T00:00:00Z",
    resolved: null,
  };
}

describe("ApprovalCard args rendering (#1713)", () => {
  it("renders an empty-state instead of literal null when no args provided", () => {
    const { container } = render(<ApprovalCard approval={approvalWith("")} onResolve={vi.fn()} />);
    expect(container.textContent).toContain("No raw args provided by agent.");
  });

  it("still renders provided args as a definition list", () => {
    const { container } = render(<ApprovalCard approval={approvalWith('{"path":"/tmp/x"}')} onResolve={vi.fn()} />);
    expect(container.textContent).toContain("/tmp/x");
    expect(container.textContent).not.toContain("No raw args provided by agent.");
  });
});

describe("ApprovalCard retry after a failed resolve (P0)", () => {
  it("keeps Allow enabled in the rolled-back phase and resolves on retry", async () => {
    const onResolve = vi.fn().mockRejectedValueOnce(new Error("503")).mockResolvedValueOnce(undefined);
    render(<ApprovalCard approval={approvalWith('{"path":"/tmp/x"}')} onResolve={onResolve} />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Allow" }));
    });
    const allow = screen.getByRole("button", { name: "Allow" }) as HTMLButtonElement;
    expect(allow.disabled).toBe(false);
    await act(async () => {
      fireEvent.click(allow);
    });
    expect(onResolve).toHaveBeenCalledTimes(2);
  });
});
