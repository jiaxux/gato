// @vitest-environment jsdom

import { useReducer } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

const fetchSettings = vi.fn();

vi.mock("../../../lib/api", () => ({
  fetchSettings: (...args: unknown[]) => fetchSettings(...args),
  fetchBranches: vi.fn().mockResolvedValue([]),
  fetchSessions: vi.fn().mockResolvedValue({ sessions: [], workspace_ordering: [] }),
  fetchRecentProjects: vi.fn().mockResolvedValue({ projects: [] }),
  fetchProjects: vi.fn().mockResolvedValue([]),
  cloneRepo: vi.fn(),
  getHomePath: vi.fn().mockResolvedValue(null),
  browseFilesystem: vi.fn().mockResolvedValue({ ok: false, entries: [] }),
}));

import { AgentOptions } from "../steps/AgentOptions";
import { SessionStep } from "../steps/SessionStep";
import { ProjectStep } from "../steps/ProjectStep";
import { HooksTrustDialog } from "../HooksTrustDialog";
import { VolumeIgnoresGlobDialog } from "../VolumeIgnoresGlobDialog";
import { initialData, reducer, type WizardData, type WizardState } from "../wizardReducer";
import type { AgentInfo, ProfileInfo } from "../../../lib/types";

const CLAUDE: AgentInfo = {
  kind: "builtin",
  name: "claude",
  binary: "claude",
  host_only: false,
  installed: true,
  install_hint: "",
  acp_capable: true,
};

function makeState(overrides: Partial<WizardData> = {}): WizardState {
  return {
    data: { ...initialData, path: "/repos/app", ...overrides },
    isSubmitting: false,
    error: null,
    agents: [CLAUDE],
    groups: [],
    profiles: [],
    dockerAvailable: true,
  };
}

function LiveWizardToggles({ initial }: { initial?: Partial<WizardData> }) {
  const [state, dispatch] = useReducer(reducer, makeState(initial));
  const onChange = (field: string, value: unknown) => dispatch({ type: "SET_FIELD", field, value });
  return (
    <div>
      <ProjectStep data={state.data} onChange={onChange} agents={[CLAUDE]} />
      <SessionStep data={state.data} onChange={onChange} embedded />
      <AgentOptions
        data={state.data}
        onChange={onChange}
        agents={[CLAUDE]}
        profiles={[]}
        dockerAvailable={true}
        onApplyProfileDefaults={() => {}}
      />
    </div>
  );
}

beforeEach(() => {
  fetchSettings.mockReset();
  fetchSettings.mockResolvedValue({});
});

afterEach(() => {
  cleanup();
});

describe("Session wizard toggle cards (single-toggle with live reducer)", () => {
  it("toggles sandboxEnabled, yoloMode, useStructuredView, useWorktree, attachExisting, and scratch cleanly once on both label and switch clicks", () => {
    render(<LiveWizardToggles initial={{ useWorktree: true }} />);

    const checks: Array<{ labelText: string; switchName: string; initialChecked: string }> = [
      { labelText: "Run in a safe container", switchName: "Run in a safe container", initialChecked: "false" },
      { labelText: "Auto-approve actions", switchName: "Auto-approve actions", initialChecked: "false" },
      { labelText: "Structured view", switchName: "Use structured view", initialChecked: "true" },
      { labelText: "Attach to existing branch", switchName: "Attach to existing branch", initialChecked: "false" },
      { labelText: "Create a worktree", switchName: "Create a worktree", initialChecked: "true" },
      { labelText: "Skip project folder", switchName: "Skip project folder", initialChecked: "false" },
    ];

    for (const { labelText, switchName, initialChecked } of checks) {
      const sw = screen.getByRole("switch", { name: switchName });
      expect(sw.getAttribute("aria-checked")).toBe(initialChecked);
      const flipped = initialChecked === "true" ? "false" : "true";

      // Click the switch button directly -> flips once.
      fireEvent.click(sw);
      expect(sw.getAttribute("aria-checked")).toBe(flipped);

      // Click the label text -> flips cleanly back once.
      fireEvent.click(screen.getByText(labelText));
      expect(sw.getAttribute("aria-checked")).toBe(initialChecked);
    }
  });
});

describe("wizardReducer APPLY_PROFILE_DEFAULTS non-git guard", () => {
  it("keeps useWorktree false when pathIsGitRepo is false even if profile defaults enable worktrees", () => {
    const nonGit = reducer(makeState({ path: "/tmp/plain-folder" }), {
      type: "SET_FIELD",
      field: "pathIsGitRepo",
      value: false,
    });
    expect(nonGit.data.pathIsGitRepo).toBe(false);
    expect(nonGit.data.useWorktree).toBe(false);

    const afterDefaults = reducer(nonGit, {
      type: "APPLY_PROFILE_DEFAULTS",
      yoloMode: false,
      sandboxEnabled: false,
      worktreeEnabled: true,
      tool: "claude",
      extraEnv: [],
      skipIfDirty: true,
    });
    expect(afterDefaults.data.useWorktree).toBe(false);
  });
});

describe("AgentOptions handleProfileChange stale-request guard", () => {
  it("ignores a slow earlier profile fetch when the user switches to a newer profile", async () => {
    let resolveA!: (val: Record<string, unknown>) => void;
    let resolveB!: (val: Record<string, unknown>) => void;
    fetchSettings.mockImplementation((profile: string) => {
      if (profile === "alpha") {
        return new Promise((r) => {
          resolveA = r;
        });
      }
      return new Promise((r) => {
        resolveB = r;
      });
    });

    const onApply = vi.fn();
    const profiles: ProfileInfo[] = [
      { name: "alpha", is_default: false },
      { name: "beta", is_default: false },
    ];

    render(
      <AgentOptions
        data={{ ...initialData, tool: "claude" }}
        onChange={vi.fn()}
        agents={[CLAUDE]}
        profiles={profiles}
        dockerAvailable={true}
        onApplyProfileDefaults={onApply}
      />,
    );

    fireEvent.click(screen.getByRole("radio", { name: /alpha/ }));
    fireEvent.click(screen.getByRole("radio", { name: /beta/ }));

    await act(async () => {
      resolveB({ session: { yolo_mode_default: true }, sandbox: {}, worktree: {} });
    });
    await waitFor(() => expect(onApply).toHaveBeenCalledTimes(1));
    expect(onApply).toHaveBeenCalledWith(expect.objectContaining({ yoloMode: true }));

    // Stale alpha resolves later -> must be ignored.
    await act(async () => {
      resolveA({ session: { yolo_mode_default: false }, sandbox: {}, worktree: {} });
    });
    expect(onApply).toHaveBeenCalledTimes(1);
  });
});

describe("Nested wizard dialogs Escape scoping and busy guard", () => {
  it("HooksTrustDialog opts out of capture-phase global Escape and blocks Escape/backdrop while confirming", async () => {
    const parentEscape = vi.fn();
    const captureHandler = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest("[data-local-keyboard-scope]")) return;
      if (e.key === "Escape") parentEscape();
    };
    document.addEventListener("keydown", captureHandler, true);
    try {
      const onCancel = vi.fn();
      let resolveConfirm!: () => void;
      const onConfirm = vi.fn(
        () =>
          new Promise<void>((r) => {
            resolveConfirm = r;
          }),
      );

      render(
        <HooksTrustDialog
          onCreate={["echo hi"]}
          onLaunch={[]}
          onDestroy={[]}
          needsMcpTrust={false}
          onConfirm={onConfirm}
          onCancel={onCancel}
        />,
      );

      const dialog = screen.getByTestId("hooks-trust-dialog");
      expect(dialog.hasAttribute("data-local-keyboard-scope")).toBe(true);

      // Escape fires inside the focused dialog: cancels ONLY the dialog, not parent capture listener.
      fireEvent.keyDown(document.activeElement ?? dialog, { key: "Escape" });
      expect(onCancel).toHaveBeenCalledTimes(1);
      expect(parentEscape).not.toHaveBeenCalled();

      // Start confirming: Escape and backdrop click are blocked while in flight.
      fireEvent.click(screen.getByTestId("hooks-trust-proceed"));
      fireEvent.keyDown(document.activeElement ?? dialog, { key: "Escape" });
      fireEvent.click(dialog);
      expect(onCancel).toHaveBeenCalledTimes(1);
      resolveConfirm();
    } finally {
      document.removeEventListener("keydown", captureHandler, true);
    }
  });

  it("VolumeIgnoresGlobDialog opts out of capture-phase global Escape and blocks Escape/backdrop while confirming", async () => {
    const parentEscape = vi.fn();
    const captureHandler = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest("[data-local-keyboard-scope]")) return;
      if (e.key === "Escape") parentEscape();
    };
    document.addEventListener("keydown", captureHandler, true);
    try {
      const onCancel = vi.fn();
      let resolveConfirm!: () => void;
      const onConfirm = vi.fn(
        () =>
          new Promise<void>((r) => {
            resolveConfirm = r;
          }),
      );

      render(
        <VolumeIgnoresGlobDialog
          globs={[{ pattern: "**/node_modules", matched_paths: ["web/node_modules"] }]}
          onConfirm={onConfirm}
          onCancel={onCancel}
        />,
      );

      const dialog = screen.getByTestId("volume-ignores-glob-dialog");
      expect(dialog.hasAttribute("data-local-keyboard-scope")).toBe(true);

      fireEvent.keyDown(document.activeElement ?? dialog, { key: "Escape" });
      expect(onCancel).toHaveBeenCalledTimes(1);
      expect(parentEscape).not.toHaveBeenCalled();

      fireEvent.click(screen.getByTestId("volume-ignores-glob-proceed"));
      fireEvent.keyDown(document.activeElement ?? dialog, { key: "Escape" });
      fireEvent.click(dialog);
      expect(onCancel).toHaveBeenCalledTimes(1);
      resolveConfirm();
    } finally {
      document.removeEventListener("keydown", captureHandler, true);
    }
  });
});
