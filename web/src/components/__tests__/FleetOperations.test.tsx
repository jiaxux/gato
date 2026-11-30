// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

import type { FleetReport } from "../../lib/fleet";

const fetchFleet = vi.fn<(signal?: AbortSignal) => Promise<FleetReport>>();

vi.mock("../../lib/fleet", () => ({
  fetchFleet: (signal?: AbortSignal) => fetchFleet(signal),
}));

import { FleetOperations } from "../FleetOperations";

const SAMPLE_REPORT: FleetReport = {
  schema_version: 1,
  generated_at_ms: 1_700_000_000_000,
  sessions: 3,
  attention: [
    {
      item_id: "att-1",
      session_id: "sess-att-1",
      title: "backend-api",
      reason: "approval",
      summary: "Waiting on bash approval",
      since_ms: 1_700_000_000_000,
    },
    {
      item_id: "att-2",
      session_id: "sess-att-2",
      title: "frontend-ui",
      reason: "error",
      summary: "Test suite failed",
      since_ms: 1_700_000_000_000,
    },
  ],
  conflicts: [
    {
      repository: "gato",
      path: "web/src/App.tsx",
      session_ids: ["sess-conf-1", "sess-conf-2"],
      sessions: ["alpha", "beta"],
    },
  ],
  readiness: [
    {
      session_id: "sess-ready-1",
      title: "release-prep",
      verdict: "ready",
      blockers: [],
      evidence: [{ kind: "tests", state: "pass", observed_at_ms: 1_700_000_000_000, summary: "ok" }],
    },
  ],
  budget: {
    active_workers: 2,
    max_active_workers: 4,
    active_weight: 2,
    reported_tokens: 12000,
    rejected: ["sess-rej-1"],
  },
  campaign: null,
  campaign_tasks: [
    {
      campaign_id: "camp-1",
      campaign_label: "Wave 2",
      id: "task-1",
      title: "Audit settings",
      state: "blocked",
      ready: false,
      blocked_by_failure: true,
      links: { session_id: "sess-camp-1" },
    },
  ],
  trials: [
    {
      id: "trial-1",
      prompt: "Optimize render loop",
      state: "completed",
      completed: 1,
      failed: 0,
      total: 1,
      contenders: [
        {
          id: "c1",
          tool: "claude",
          state: "done",
          session_id: "sess-trial-1",
          elapsed_ms: 4200,
          reported_tokens: 800,
          changed_files: 3,
          retained: true,
          verification: { state: "passed", summary: "ok" },
        },
      ],
      ranking: [{ rank: 1, contender_id: "c1", session_id: "sess-trial-1" }],
    },
  ],
  checkpoints: [
    {
      checkpoint_id: "cp-1",
      session_id: "sess-cp-1",
      session_available: true,
      title: "refactor-branch",
      label: "pre-merge",
      snapshot_ref: "refs/snap/1",
      state: "saved",
      detail: "Clean snapshot",
    },
  ],
  scan: { state: "ok", scanned: 3, skipped: 0, errors: [] },
};

beforeEach(() => {
  fetchFleet.mockReset();
  fetchFleet.mockResolvedValue(SAMPLE_REPORT);
});

afterEach(() => {
  cleanup();
});

describe("FleetOperations", () => {
  it("renders all 7 tab mappers and activates session rows", async () => {
    const onClose = vi.fn();
    const onSelectSession = vi.fn();
    render(<FleetOperations onClose={onClose} onSelectSession={onSelectSession} />);

    // 1. Attention (default tab)
    expect(await screen.findByText("backend-api")).toBeTruthy();
    expect(screen.getByText("Waiting on bash approval")).toBeTruthy();

    // 2. Conflicts
    fireEvent.click(screen.getByRole("tab", { name: /conflicts/i }));
    expect(screen.getByText("gato/web/src/App.tsx")).toBeTruthy();
    expect(screen.getByText("alpha, beta")).toBeTruthy();

    // 3. Readiness
    fireEvent.click(screen.getByRole("tab", { name: /readiness/i }));
    expect(screen.getByText("release-prep")).toBeTruthy();
    expect(screen.getByText("tests=pass")).toBeTruthy();

    // 4. Campaign
    fireEvent.click(screen.getByRole("tab", { name: /campaign/i }));
    expect(screen.getByText("Audit settings")).toBeTruthy();
    expect(screen.getByText(/blocked by failed dependency/)).toBeTruthy();

    // 5. Budget
    fireEvent.click(screen.getByRole("tab", { name: /budget/i }));
    expect(screen.getByText("2/4 active")).toBeTruthy();
    expect(screen.getByText(/tokens 12000 · 1 rejected/)).toBeTruthy();

    // 6. Trials
    fireEvent.click(screen.getByRole("tab", { name: /trials/i }));
    expect(screen.getByText("claude · #1")).toBeTruthy();
    expect(screen.getByText(/Optimize render loop · verify passed · 3 files · 4200 ms/)).toBeTruthy();

    // 7. Checkpoints
    fireEvent.click(screen.getByRole("tab", { name: /checkpoints/i }));
    expect(screen.getByText("refactor-branch · pre-merge")).toBeTruthy();
    expect(screen.getByText("Clean snapshot")).toBeTruthy();

    fireEvent.click(screen.getByText("refactor-branch · pre-merge"));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onSelectSession).toHaveBeenCalledWith("sess-cp-1");
  });

  it("supports h/l/j/k/Enter///Esc keyboard navigation and filtering", async () => {
    const onClose = vi.fn();
    const onSelectSession = vi.fn();
    render(<FleetOperations onClose={onClose} onSelectSession={onSelectSession} />);

    await screen.findByText("backend-api");
    const dialog = screen.getByTestId("fleet-operations");

    // l switches to conflicts, h switches back to attention
    fireEvent.keyDown(dialog, { key: "l" });
    expect(screen.getByText("gato/web/src/App.tsx")).toBeTruthy();
    fireEvent.keyDown(dialog, { key: "h" });
    expect(screen.getByText("backend-api")).toBeTruthy();

    // j moves to second attention row, Enter opens it
    fireEvent.keyDown(dialog, { key: "j" });
    fireEvent.keyDown(dialog, { key: "Enter" });
    expect(onSelectSession).toHaveBeenCalledWith("sess-att-2");
    expect(onClose).toHaveBeenCalledTimes(1);

    // / focuses filter, typing narrows rows, first Esc clears filter without closing, second Esc closes
    fireEvent.keyDown(dialog, { key: "/" });
    const filterInput = screen.getByLabelText("Filter Fleet Operations") as HTMLInputElement;
    expect(document.activeElement).toBe(filterInput);
    fireEvent.change(filterInput, { target: { value: "backend" } });
    expect(screen.getByText("backend-api")).toBeTruthy();
    expect(screen.queryByText("frontend-ui")).toBeNull();

    fireEvent.keyDown(filterInput, { key: "Escape" });
    expect(filterInput.value).toBe("");
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("surfaces non-abort errors and aborts the fetch on unmount", async () => {
    fetchFleet.mockRejectedValueOnce(new Error("Fleet service offline"));
    const { unmount } = render(<FleetOperations onClose={vi.fn()} onSelectSession={vi.fn()} />);
    expect(await screen.findByText("Fleet service offline")).toBeTruthy();
    unmount();

    let capturedSignal: AbortSignal | undefined;
    fetchFleet.mockImplementationOnce((signal) => {
      capturedSignal = signal;
      return new Promise(() => {});
    });
    const second = render(<FleetOperations onClose={vi.fn()} onSelectSession={vi.fn()} />);
    await waitFor(() => expect(capturedSignal).toBeDefined());
    expect(capturedSignal?.aborted).toBe(false);
    second.unmount();
    expect(capturedSignal?.aborted).toBe(true);
  });
});
