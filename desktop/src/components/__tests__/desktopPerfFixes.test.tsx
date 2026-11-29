// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";

vi.mock("@xterm/xterm", () => ({ Terminal: vi.fn() }));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: vi.fn() }));
vi.mock("@xterm/addon-web-links", () => ({ WebLinksAddon: vi.fn() }));
vi.mock("@xterm/addon-unicode11", () => ({ Unicode11Addon: vi.fn() }));

import {
  classifyTerminalShortcut,
  concatUint8Arrays,
} from "../TerminalPane";
import { DiffReviewPane, INITIAL_DIFF_LINES } from "../DiffReviewPane";
import { FilePreviewPane, INITIAL_PREVIEW_LINES } from "../FilePreviewPane";
import { QuickFileOpenModal } from "../modals/QuickFileOpenModal";
import { CommandPalette } from "../modals/CommandPalette";
import { gatoIpc, type GatoSession, type ThemeSummary } from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-1",
    title: "api-worker",
    project_path: "/tmp/repo-a",
    artifact_dir: "/tmp/artifacts",
    group_path: "",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "feat/test",
    main_repo_path: "/tmp/repo-a",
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
    ...overrides,
  };
}

describe("TerminalPane shortcut classification & chunk coalescing", () => {
  it("allows macOS Ctrl+* terminal control keys through while intercepting Cmd+* app shortcuts", () => {
    const ctrlKeys = ["p", "n", "k", "b", "y", "\\", "g", "-", "=", "0"];
    for (const key of ctrlKeys) {
      expect(
        classifyTerminalShortcut(
          { type: "keydown", key, metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
          true
        )
      ).toBeNull();
    }

    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "k", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "g", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "U", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true },
        true
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "=", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("zoom-in");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "-", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("zoom-out");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "0", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBe("zoom-reset");
  });

  it("uses Ctrl+* on Linux/non-macOS and ignores Meta+*", () => {
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "g", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false },
        false
      )
    ).toBe("passthrough");
    expect(
      classifyTerminalShortcut(
        { type: "keydown", key: "k", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        false
      )
    ).toBeNull();
  });

  it("coalesces multiple Uint8Array chunks without copying single-chunk inputs", () => {
    const single = new Uint8Array([1, 2, 3]);
    expect(concatUint8Arrays([])).toEqual(new Uint8Array(0));
    expect(concatUint8Arrays([single])).toBe(single);

    const merged = concatUint8Arrays(
      [new Uint8Array([65, 66]), new Uint8Array([67, 68, 69])],
      5
    );
    expect(Array.from(merged)).toEqual([65, 66, 67, 68, 69]);
  });
});

describe("Bounded large diff & file rendering", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it("bounds initial DiffReviewPane line rendering and expands progressively", async () => {
    const totalAdded = INITIAL_DIFF_LINES + 400;
    const patchBody = [
      `@@ -1,0 +1,${totalAdded} @@`,
      ...Array.from({ length: totalAdded }, (_, i) => `+const line_${i + 1} = ${i + 1};`),
    ].join("\n");

    vi.spyOn(gatoIpc, "listDiffFiles").mockResolvedValue({
      files: [
        {
          path: "src/huge.ts",
          old_path: null,
          status: "modified",
          additions: totalAdded,
          deletions: 0,
          repo_name: null,
        },
      ],
      per_repo_bases: [
        {
          repo_name: null,
          base_branch: "main",
          repo_path: "/tmp/repo-a",
          base_override: null,
        },
      ],
      warning: null,
    });
    vi.spyOn(gatoIpc, "getDiffFile").mockResolvedValue({
      file: {
        path: "src/huge.ts",
        old_path: null,
        status: "modified",
        additions: totalAdded,
        deletions: 0,
        repo_name: null,
      },
      old_content: "",
      new_content: "",
      patch: patchBody,
      is_binary: false,
      truncated: false,
    });

    const { container, getByText, queryByText } = render(
      <DiffReviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(getByText(/Show next 1,500 lines/i)).toBeTruthy();
    });

    expect(container.querySelectorAll("pre").length).toBe(INITIAL_DIFF_LINES);

    fireEvent.click(getByText(/Show next 1,500 lines/i));
    expect(queryByText(/Show next 1,500 lines/i)).toBeNull();
    expect(container.querySelectorAll("pre").length).toBe(totalAdded + 1);
  });

  it("bounds initial FilePreviewPane line rendering before syntax highlighting", async () => {
    const totalLines = INITIAL_PREVIEW_LINES + 300;
    const content = Array.from(
      { length: totalLines },
      (_, i) => `const item_${i + 1} = "val-${i + 1}";`
    ).join("\n");

    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/large.ts"],
      truncated: false,
    });
    vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content,
      is_binary: false,
      truncated: false,
    });

    const { container, getByText, queryByText } = render(
      <FilePreviewPane
        session={makeSession()}
        theme={DEFAULT_THEME}
        selectedFilePath="src/large.ts"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(getByText(/Show next 1,500 lines/i)).toBeTruthy();
    });

    expect(container.querySelectorAll("pre").length).toBe(INITIAL_PREVIEW_LINES);

    fireEvent.click(getByText(/Show all/i));
    expect(queryByText(/Show all/i)).toBeNull();
    expect(container.querySelectorAll("pre").length).toBe(totalLines);
  });
});

describe("Modal quality fixes", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it("QuickFileOpenModal does not emit a duplicate toast on @path mention", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/app.ts"],
      truncated: false,
    });
    const onMention = vi.fn();
    const onNotify = vi.fn();
    const onClose = vi.fn();

    const { getByRole } = render(
      <QuickFileOpenModal
        open={true}
        session={makeSession()}
        onClose={onClose}
        onSelectFile={vi.fn()}
        onMentionInAgent={onMention}
        onNotify={onNotify}
      />
    );

    await waitFor(() => {
      expect(getByRole("button", { name: "Insert @src/app.ts into agent" })).toBeTruthy();
    });

    fireEvent.click(getByRole("button", { name: "Insert @src/app.ts into agent" }));
    expect(onMention).toHaveBeenCalledWith("src/app.ts");
    expect(onNotify).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("CommandPalette reverts unconfirmed live theme preview on external unmount", () => {
    const themes: ThemeSummary[] = [
      {
        name: "kanagawa",
        appearance: "dark",
        background: "#1f1f28",
        accent: "#7e9cd8",
        text: "#dcd7ba",
        builtin: true,
      },
      {
        name: "dracula",
        appearance: "dark",
        background: "#282a36",
        accent: "#bd93f9",
        text: "#f8f8f2",
        builtin: true,
      },
    ];
    const onSelectTheme = vi.fn();

    const { getByTitle, getByRole, unmount } = render(
      <CommandPalette
        open={true}
        sessions={[]}
        selectedSessionId={null}
        activeSession={null}
        profiles={[]}
        selectedProfile="all"
        themes={themes}
        activeThemeName="kanagawa"
        attentionCount={0}
        onClose={vi.fn()}
        onSelectSession={vi.fn()}
        onSelectProfile={vi.fn()}
        onSelectTheme={onSelectTheme}
        onOpenNewSession={vi.fn()}
        onJumpToNextAttention={vi.fn()}
        onToggleSplit={vi.fn()}
        onOpenStageTab={vi.fn()}
        onOpenQuickFile={vi.fn()}
        onOpenChat={vi.fn()}
        onOpenExternal={vi.fn()}
      />
    );

    // Enter theme picker & navigate down to preview "dracula"
    fireEvent.click(getByTitle("Switch Theme"));
    fireEvent.keyDown(getByRole("dialog"), { key: "ArrowDown" });
    expect(onSelectTheme).toHaveBeenCalledWith("dracula", false);

    // Simulate closing externally (e.g., Cmd+K toggle) -> unmounts without handleClose
    unmount();
    expect(onSelectTheme).toHaveBeenLastCalledWith("kanagawa", false);
  });
});
