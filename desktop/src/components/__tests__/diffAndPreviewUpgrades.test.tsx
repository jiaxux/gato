// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { gatoIpc, type GatoSession } from "../../lib/ipc";
import {
  diffPreviewIpc,
  INJECT_CHAT_PROMPT_EVENT,
  type InjectChatPromptDetail,
} from "../../lib/ipcDiffPreview";
import { DEFAULT_THEME } from "../../lib/theme";
import { resetWorkspaceStateCacheForTests } from "../../lib/workspaceState";
import { DiffReviewPane } from "../DiffReviewPane";
import { FilePreviewPane } from "../FilePreviewPane";
import { LocalhostPreviewPane } from "../LocalhostPreviewPane";
import {
  buildSplitRows,
  parseUnifiedPatchWithHunks,
} from "../diff/diffModel";
import {
  detectDiffLanguage,
  tokenizeCodeLine,
} from "../diff/syntaxHighlight";
import {
  PREVIEW_ELEMENT_PICKED_MSG,
  PREVIEW_ERROR_MSG,
} from "../preview/previewScripts";

function installMemoryLocalStorage(): Storage {
  const map = new Map<string, string>();
  const storage: Storage = {
    get length() {
      return map.size;
    },
    clear() {
      map.clear();
    },
    getItem(key: string) {
      return map.has(key) ? map.get(key)! : null;
    },
    key(index: number) {
      return Array.from(map.keys())[index] ?? null;
    },
    removeItem(key: string) {
      map.delete(key);
    },
    setItem(key: string, value: string) {
      map.set(key, String(value));
    },
  };
  Object.defineProperty(window, "localStorage", {
    value: storage,
    configurable: true,
    writable: true,
  });
  Object.defineProperty(globalThis, "localStorage", {
    value: storage,
    configurable: true,
    writable: true,
  });
  return storage;
}

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-upgrade-1",
    title: "Feature Session",
    project_path: "/Users/dev/gato",
    artifact_dir: "/tmp/gato-artifacts",
    group_path: "default",
    tool: "claude",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-12-14T10:00:00Z",
    last_accessed_at: null,
    idle_entered_at: null,
    last_error: null,
    branch: "feat/upgrades",
    main_repo_path: "/Users/dev/gato",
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
    has_managed_worktree: true,
    has_cleanable_worktree: true,
    tie_workdir_to_name: false,
    default_name: false,
    has_terminal: false,
    profile: "default",
    cleanup_defaults: {
      delete_worktree: true,
      delete_branch: false,
      delete_sandbox: false,
      delete_to_trash: false,
    },
    remote_owner: null,
    remote_owner_key: null,
    view: "structured",
    acp_capable: true,
    acp_can_fork: true,
    acp_session_id: null,
    acp_agent: "claude",
    claude_fullscreen: false,
    workspace_repos: [],
    warnings: [],
    plan_summary: null,
    chat_unread: 0,
    chat_active: true,
    remote_machine_host: null,
    remote_session_id: null,
    ...overrides,
  };
}

const SAMPLE_FILE_A = {
  path: "src/app.ts",
  old_path: null,
  status: "M",
  additions: 3,
  deletions: 1,
  repo_name: null,
};

const SAMPLE_FILE_B = {
  path: "src/styles.css",
  old_path: null,
  status: "M",
  additions: 1,
  deletions: 0,
  repo_name: null,
};

const SAMPLE_PATCH = [
  "--- a/src/app.ts",
  "+++ b/src/app.ts",
  "@@ -1,2 +1,4 @@",
  " const greeting = 'hello';",
  "-const retries = 1;",
  "+const retries = 3;",
  "+export function runTask(count: number) {",
  "+  return count * retries;",
  "+}",
].join("\n");

function mockDefaultDiffIpc() {
  vi.spyOn(gatoIpc, "listDiffFiles").mockResolvedValue({
    files: [SAMPLE_FILE_A, SAMPLE_FILE_B],
    per_repo_bases: [
      {
        repo_name: null,
        base_branch: "main",
        repo_path: "/Users/dev/gato",
        base_override: null,
      },
    ],
    warning: null,
  });
  vi.spyOn(gatoIpc, "getDiffFile").mockImplementation(async (_sid, path) => ({
    file: path === SAMPLE_FILE_B.path ? SAMPLE_FILE_B : SAMPLE_FILE_A,
    old_content: "const greeting = 'hello';\nconst retries = 1;\n",
    new_content:
      "const greeting = 'hello';\nconst retries = 3;\nexport function runTask(count: number) {\n  return count * retries;\n}\n",
    patch:
      path === SAMPLE_FILE_B.path
        ? "@@ -1,1 +1,2 @@\n .card { color: #dcd7ba; }\n+.card { padding: 12px; }"
        : SAMPLE_PATCH,
    is_binary: false,
    truncated: false,
  }));
  vi.spyOn(diffPreviewIpc, "gitGetConflicts").mockResolvedValue({ files: [] });
  vi.spyOn(diffPreviewIpc, "gitGetPrChecks").mockResolvedValue({ checks: [] });
}

describe("Deliverable 1: Remote-Synced Diff & File Explorer Unblock", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    installMemoryLocalStorage();
    resetWorkspaceStateCacheForTests();
  });

  afterEach(() => {
    cleanup();
  });

  it("unblocks DiffReviewPane for synced remote machine sessions while keeping raw SSH blocked", async () => {
    mockDefaultDiffIpc();
    const syncedRemote = makeSession({
      id: "remote::gpu-box::sess-1",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
    });

    const { getByText } = render(
      <DiffReviewPane
        session={syncedRemote}
        theme={DEFAULT_THEME}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(getByText("app.ts")).toBeTruthy();
      expect(gatoIpc.listDiffFiles).toHaveBeenCalledWith(syncedRemote.id);
    });

    cleanup();

    const rawSsh = makeSession({
      id: "raw-ssh-1",
      ssh_host: "legacy-box",
      remote_machine_host: null,
    });
    const rawRender = render(
      <DiffReviewPane
        session={rawSsh}
        theme={DEFAULT_THEME}
        onNotify={vi.fn()}
      />,
    );
    expect(
      rawRender.getByText(/Diff Review is unavailable for Remote SSH sessions/i),
    ).toBeTruthy();
  });

  it("unblocks FilePreviewPane for synced remote machine and unmanaged SSH sessions while gating local-only launchers", async () => {
    vi.spyOn(gatoIpc, "listSessionFiles").mockResolvedValue({
      files: ["src/main.rs"],
      truncated: false,
    });
    vi.spyOn(gatoIpc, "readSessionFile").mockResolvedValue({
      content: 'fn main() { println!("hello"); }',
      is_binary: false,
      truncated: false,
    });

    const syncedRemote = makeSession({
      id: "remote::gpu-box::sess-2",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
    });

    const { getByText, queryByLabelText } = render(
      <FilePreviewPane
        session={syncedRemote}
        theme={DEFAULT_THEME}
        selectedFilePath="src/main.rs"
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(gatoIpc.listSessionFiles).toHaveBeenCalledWith(syncedRemote.id);
      expect(gatoIpc.readSessionFile).toHaveBeenCalledWith(
        syncedRemote.id,
        "src/main.rs",
      );
      expect(getByText("main.rs")).toBeTruthy();
    });
    expect(queryByLabelText("Open in Editor")).toBeNull();

    cleanup();

    const listDirSpy = vi.spyOn(gatoIpc, "listSessionDir").mockResolvedValue({
      dir: "/srv/legacy-repo",
      entries: [{ name: "README.md", path: "README.md", is_dir: false }],
    });
    const rawSsh = makeSession({
      id: "raw-ssh-2",
      ssh_host: "legacy-box",
      remote_machine_host: null,
    });
    const rawRender = render(
      <FilePreviewPane
        session={rawSsh}
        theme={DEFAULT_THEME}
        selectedFilePath={null}
        onSelectFile={vi.fn()}
        onInsertPathToAgent={vi.fn()}
        onNotify={vi.fn()}
      />,
    );
    await waitFor(() => {
      expect(listDirSpy).toHaveBeenCalledWith("raw-ssh-2", undefined, false);
      expect(rawRender.getByText("README.md")).toBeTruthy();
    });
  });
});

describe("Deliverable 2: Rich Diff Viewer Parity", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    installMemoryLocalStorage();
    resetWorkspaceStateCacheForTests();
  });

  afterEach(() => {
    cleanup();
  });

  it("highlights tokens across TS, Rust, Python, JSON, CSS, Markdown, and Shell", () => {
    expect(detectDiffLanguage("src/index.tsx")).toBe("ts");
    expect(detectDiffLanguage("src/lib.rs")).toBe("rust");
    expect(detectDiffLanguage("app/worker.py")).toBe("python");
    expect(detectDiffLanguage("package.json")).toBe("json");
    expect(detectDiffLanguage("styles/app.css")).toBe("css");
    expect(detectDiffLanguage("README.md")).toBe("markdown");
    expect(detectDiffLanguage("scripts/deploy.sh")).toBe("shell");

    const tsTokens = tokenizeCodeLine('export const count: number = 42; // ok', "ts");
    expect(tsTokens.some((t) => t.kind === "keyword" && t.text === "export")).toBe(true);
    expect(tsTokens.some((t) => t.kind === "type" && t.text === "number")).toBe(true);
    expect(tsTokens.some((t) => t.kind === "number" && t.text === "42")).toBe(true);
    expect(tsTokens.some((t) => t.kind === "comment")).toBe(true);

    const rsTokens = tokenizeCodeLine('pub fn run() -> Result<String, u32> { Ok(format!("x")) }', "rust");
    expect(rsTokens.some((t) => t.kind === "keyword" && t.text === "pub")).toBe(true);
    expect(rsTokens.some((t) => t.kind === "type" && t.text === "Result")).toBe(true);
    expect(rsTokens.some((t) => t.kind === "decorator" && t.text === "format!")).toBe(true);

    const pyTokens = tokenizeCodeLine('def solve(x): return "ok" # comment', "python");
    expect(pyTokens.some((t) => t.kind === "keyword" && t.text === "def")).toBe(true);
    expect(pyTokens.some((t) => t.kind === "string")).toBe(true);
    expect(pyTokens.some((t) => t.kind === "comment")).toBe(true);

    const jsonTokens = tokenizeCodeLine('  "enabled": true,', "json");
    expect(jsonTokens.some((t) => t.kind === "property" && t.text === '"enabled"')).toBe(true);
    expect(jsonTokens.some((t) => t.kind === "keyword" && t.text === "true")).toBe(true);

    const cssTokens = tokenizeCodeLine("  padding: 12px; color: var(--gato-text);", "css");
    expect(cssTokens.some((t) => t.kind === "property" && t.text === "padding")).toBe(true);
    expect(cssTokens.some((t) => t.kind === "number" && t.text === "12px")).toBe(true);
    expect(cssTokens.some((t) => t.kind === "decorator" && t.text === "--gato-text")).toBe(true);

    const mdTokens = tokenizeCodeLine("# Architecture Overview", "markdown");
    expect(mdTokens[0]?.kind).toBe("heading");

    const shTokens = tokenizeCodeLine('export APP_ENV="prod" --verbose # run', "shell");
    expect(shTokens.some((t) => t.kind === "keyword" && t.text === "export")).toBe(true);
    expect(shTokens.some((t) => t.kind === "property" && t.text === "--verbose")).toBe(true);
  });

  it("toggles between Unified and Side-by-Side Split diff views and pairs hunks", async () => {
    const parsed = parseUnifiedPatchWithHunks(SAMPLE_PATCH, undefined, {
      path: "src/app.ts",
    });
    const split = buildSplitRows(parsed.lines);
    expect(split[0]?.kind).toBe("hunk");
    const pairs = split.filter((r) => r.kind === "pair");
    expect(pairs.length).toBe(5);
    expect(parsed.hunks.get(0)?.patch).toContain("--- a/src/app.ts");
    expect(parsed.hunks.get(0)?.patch).toContain("+++ b/src/app.ts");

    mockDefaultDiffIpc();
    const session = makeSession({ id: "sess-split-1" });
    const view = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(view.getByTestId("diff-unified-view")).toBeTruthy();
      expect(view.getByText(/runTask/)).toBeTruthy();
    });

    fireEvent.click(view.getByTitle("Side-by-side split diff view"));
    await waitFor(() => {
      expect(view.getByTestId("diff-split-view")).toBeTruthy();
    });

    // Persists split mode across unmount/remount
    view.unmount();
    const remount = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );
    await waitFor(() => {
      expect(remount.getByTestId("diff-split-view")).toBeTruthy();
      expect(remount.getByText(/runTask/)).toBeTruthy();
    });
  });

  it("supports multi-line Shift-click and drag range comments and formats start-end range when sent", async () => {
    mockDefaultDiffIpc();
    const sendSpy = vi
      .spyOn(gatoIpc, "sendSessionInput")
      .mockResolvedValue({ ok: true });
    const session = makeSession({ id: "sess-range-1" });

    const { getAllByTitle, getByTitle, getByText, getByPlaceholderText, getByRole } =
      render(
        <DiffReviewPane
          session={session}
          theme={DEFAULT_THEME}
          onNotify={vi.fn()}
        />,
      );

    await waitFor(() => {
      expect(getAllByTitle("Comment on src/app.ts:2").length).toBeGreaterThanOrEqual(2);
    });

    // Click new-side line 2 (`+const retries = 3;`), then Shift+click line 4 to select 2..4
    const line2Buttons = getAllByTitle("Comment on src/app.ts:2");
    fireEvent.click(line2Buttons[1]!);
    fireEvent.click(getByTitle("Comment on src/app.ts:4"), { shiftKey: true });

    expect(getByText("Comment on src/app.ts:2-4")).toBeTruthy();
    fireEvent.change(getByPlaceholderText(/Write feedback for the agent/i), {
      target: { value: "Guard negative count values" },
    });
    fireEvent.click(getByRole("button", { name: "Add comment" }));

    await waitFor(() => {
      expect(getByText("src/app.ts:2-4")).toBeTruthy();
    });

    fireEvent.click(getByRole("button", { name: /Send to Agent/i }));
    await waitFor(() => {
      expect(sendSpy).toHaveBeenCalledTimes(1);
    });
    const sentPayload = sendSpy.mock.calls[0]?.[1] as string;
    expect(sentPayload).toContain("`src/app.ts:2-4`");
    expect(sentPayload).toContain("Guard negative count values");

    // Drag selection across new-side line numbers 2 -> 4 also opens range composer
    const row2 = document.querySelector('[data-diff-line-key="add-5-2"]') as HTMLElement;
    const row4 = document.querySelector('[data-diff-line-key="add-7-4"]') as HTMLElement;
    expect(row2).toBeTruthy();
    expect(row4).toBeTruthy();
    const lineNumCell = row2.querySelector('[title*="Drag or Shift+click"]') as HTMLElement;
    fireEvent.mouseDown(lineNumCell, { button: 0 });
    fireEvent.mouseEnter(row4);
    fireEvent.mouseUp(window);
    expect(getByText("Comment on src/app.ts:2-4")).toBeTruthy();
  });

  it("marks files as viewed with collapse-when-viewed, progress counter, and localStorage persistence", async () => {
    mockDefaultDiffIpc();
    const session = makeSession({ id: "sess-viewed-1" });

    const first = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(first.getByTestId("diff-viewed-progress").textContent).toContain(
        "0/2 viewed",
      );
    });

    const checkbox = first.getByLabelText("Mark src/app.ts as viewed");
    fireEvent.click(checkbox);

    expect(first.getByTestId("diff-viewed-progress").textContent).toContain(
      "1/2 viewed",
    );
    expect(first.getByTestId("diff-viewed-collapsed")).toBeTruthy();

    // Clicking "Show diff" expands without unmarking viewed
    fireEvent.click(first.getByRole("button", { name: /Show diff/i }));
    expect(first.getByTestId("diff-unified-view")).toBeTruthy();

    // Unmount & remount preserves viewed state
    first.unmount();
    const second = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );
    await waitFor(() => {
      expect(second.getByTestId("diff-viewed-progress").textContent).toContain(
        "1/2 viewed",
      );
      expect(second.getByTestId("diff-viewed-collapsed")).toBeTruthy();
    });
  });

  it("supports Cmd/Ctrl+F in-diff search, match counting, and line filtering", async () => {
    mockDefaultDiffIpc();
    const session = makeSession({ id: "sess-search-1" });

    const { container, getByTestId, getByPlaceholderText, getByRole } = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(getByTestId("diff-unified-view")).toBeTruthy();
    });

    const root = container.firstElementChild as HTMLElement;
    fireEvent.keyDown(root, { key: "f", metaKey: true });

    const searchInput = getByPlaceholderText(/Find in diff/i);
    fireEvent.change(searchInput, { target: { value: "retries" } });

    expect(getByTestId("diff-search-count").textContent).toBe("1 / 3");
    expect(container.querySelectorAll("mark[data-diff-search-match]").length).toBe(3);

    fireEvent.click(getByRole("button", { name: /Filter/i }));
    // Only hunk header + 3 matching lines remain visible
    expect(container.querySelectorAll("pre").length).toBe(4);

    fireEvent.keyDown(searchInput, { key: "Escape" });
    expect(container.querySelector('[data-testid="diff-search-bar"]')).toBeNull();
  });
});

describe("Deliverable 3: Native Git Write, PR & CI Actions + Fix with AI", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    installMemoryLocalStorage();
    resetWorkspaceStateCacheForTests();
  });

  afterEach(() => {
    cleanup();
  });

  it("stages/unstages/discards file & hunk, commits, drafts commit with AI, pushes, and manages PRs", async () => {
    mockDefaultDiffIpc();
    const stageSpy = vi.spyOn(diffPreviewIpc, "gitStage").mockResolvedValue({ ok: true });
    const unstageSpy = vi.spyOn(diffPreviewIpc, "gitUnstage").mockResolvedValue({ ok: true });
    const discardSpy = vi.spyOn(diffPreviewIpc, "gitDiscard").mockResolvedValue({ ok: true });
    const commitSpy = vi
      .spyOn(diffPreviewIpc, "gitCommit")
      .mockResolvedValue({ sha: "abc1234567", summary: "feat: retries" });
    const pushSpy = vi
      .spyOn(diffPreviewIpc, "gitPush")
      .mockResolvedValue({ ok: true, output: "pushed" });
    const createPrSpy = vi
      .spyOn(diffPreviewIpc, "gitCreatePr")
      .mockResolvedValue({ url: "https://github.com/org/repo/pull/99", number: 99 });

    const injectedPrompts: InjectChatPromptDetail[] = [];
    const listener = (e: Event) => {
      injectedPrompts.push((e as CustomEvent<InjectChatPromptDetail>).detail);
    };
    window.addEventListener(INJECT_CHAT_PROMPT_EVENT, listener);

    const session = makeSession({ id: "sess-git-ops" });
    const view = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(view.getByTitle("Stage hunk")).toBeTruthy();
    });

    // Hunk stage, unstage, and discard (with confirmation)
    fireEvent.click(view.getByTitle("Stage hunk"));
    await waitFor(() => {
      expect(stageSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: "sess-git-ops",
          path: "src/app.ts",
          hunkPatch: expect.stringContaining("@@ -1,2 +1,4 @@"),
        }),
      );
    });

    fireEvent.click(view.getByTitle("Unstage hunk"));
    await waitFor(() => {
      expect(unstageSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: "sess-git-ops",
          path: "src/app.ts",
          hunkPatch: expect.stringContaining("@@ -1,2 +1,4 @@"),
        }),
      );
    });

    fireEvent.click(view.getByTitle("Discard hunk"));
    fireEvent.click(view.getByRole("button", { name: "Confirm discard" }));
    await waitFor(() => {
      expect(discardSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: "sess-git-ops",
          path: "src/app.ts",
          hunkPatch: expect.stringContaining("@@ -1,2 +1,4 @@"),
        }),
      );
    });

    // File stage
    fireEvent.click(view.getByRole("button", { name: "Stage file" }));
    await waitFor(() => {
      expect(stageSpy).toHaveBeenCalledWith({
        sessionId: "sess-git-ops",
        path: "src/app.ts",
      });
    });

    // Commit drawer: Draft with AI + Commit
    fireEvent.click(view.getByTitle("Commit changes"));
    fireEvent.click(
      view.getByRole("button", { name: /Draft commit message with AI/i }),
    );
    expect(injectedPrompts).toHaveLength(1);
    expect(injectedPrompts[0]?.sessionId).toBe("sess-git-ops");
    expect(injectedPrompts[0]?.prompt).toContain("src/app.ts");

    fireEvent.change(view.getByPlaceholderText(/Commit message/i), {
      target: { value: "feat: increase retry count" },
    });
    const commitDrawer = view.getByTestId("git-commit-drawer");
    const submitCommitBtn = Array.from(commitDrawer.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Commit",
    )!;
    fireEvent.click(submitCommitBtn);
    await waitFor(() => {
      expect(commitSpy).toHaveBeenCalledWith({
        sessionId: "sess-git-ops",
        message: "feat: increase retry count",
        amend: false,
      });
    });

    // Push & Force-push-with-lease
    fireEvent.click(view.getByTitle("Push branch to remote"));
    await waitFor(() => {
      expect(pushSpy).toHaveBeenCalledWith({
        sessionId: "sess-git-ops",
        setUpstream: true,
      });
    });

    fireEvent.click(view.getByLabelText("More push options"));
    fireEvent.click(view.getByText(/Force push \(--force-with-lease\)/i));
    fireEvent.click(view.getByRole("button", { name: "Force Push" }));
    await waitFor(() => {
      expect(pushSpy).toHaveBeenCalledWith({
        sessionId: "sess-git-ops",
        forceWithLease: true,
      });
    });

    // PR Create Popover
    fireEvent.click(view.getByTitle("Create or merge pull request"));
    const prTitleInput = view.getByPlaceholderText("Pull request title");
    fireEvent.change(prTitleInput, { target: { value: "Add diff upgrades" } });
    fireEvent.submit(prTitleInput.closest("form")!);
    await waitFor(() => {
      expect(createPrSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: "sess-git-ops",
          title: "Add diff upgrades",
          base: "main",
        }),
      );
    });

    // PR Merge Popover with inline confirmation
    const mergePrSpy = vi
      .spyOn(diffPreviewIpc, "gitMergePr")
      .mockResolvedValue({ ok: true, output: "Merged" });
    fireEvent.click(view.getByTitle("Create or merge pull request"));
    fireEvent.click(view.getByRole("button", { name: "Merge PR" }));
    fireEvent.click(view.getByRole("button", { name: "rebase" }));
    fireEvent.click(view.getByRole("button", { name: /Merge Pull Request/i }));
    fireEvent.click(view.getByRole("button", { name: /Confirm rebase/i }));
    await waitFor(() => {
      expect(mergePrSpy).toHaveBeenCalledWith({
        sessionId: "sess-git-ops",
        method: "rebase",
        deleteBranch: true,
      });
    });

    window.removeEventListener(INJECT_CHAT_PROMPT_EVENT, listener);
  });

  it("shows PR checks bar with Fix broken checks and conflict banner with Resolve with AI", async () => {
    mockDefaultDiffIpc();
    vi.spyOn(diffPreviewIpc, "gitGetConflicts").mockResolvedValue({
      files: ["src/app.ts", "src/router.ts"],
    });
    vi.spyOn(diffPreviewIpc, "gitGetPrChecks").mockResolvedValue({
      pr_number: 42,
      pr_title: "Upgrade diff pane",
      pr_url: "https://github.com/org/repo/pull/42",
      state: "OPEN",
      checks: [
        { name: "unit-tests", status: "completed", conclusion: "success" },
        {
          name: "typecheck",
          status: "completed",
          conclusion: "failure",
          run_id: 777,
        },
      ],
    });
    const failedLogsSpy = vi
      .spyOn(diffPreviewIpc, "gitGetFailedCheckLogs")
      .mockResolvedValue({
        logs: "TS2322: Type 'string' is not assignable to type 'number'",
        summary: "typecheck failed on src/app.ts",
      });

    const injectedPrompts: InjectChatPromptDetail[] = [];
    const listener = (e: Event) => {
      injectedPrompts.push((e as CustomEvent<InjectChatPromptDetail>).detail);
    };
    window.addEventListener(INJECT_CHAT_PROMPT_EVENT, listener);

    const session = makeSession({ id: "sess-ci-conflict" });
    const view = render(
      <DiffReviewPane session={session} theme={DEFAULT_THEME} onNotify={vi.fn()} />,
    );

    await waitFor(() => {
      expect(view.getByTestId("git-conflict-banner")).toBeTruthy();
      expect(view.getByTestId("pr-checks-bar")).toBeTruthy();
    });

    // Click Resolve with AI
    fireEvent.click(view.getByRole("button", { name: /Resolve with AI/i }));
    expect(injectedPrompts).toHaveLength(1);
    expect(injectedPrompts[0]?.prompt).toContain("src/app.ts");
    expect(injectedPrompts[0]?.prompt).toContain("src/router.ts");
    expect(injectedPrompts[0]?.autoSend).toBe(true);

    // Click Fix broken checks
    fireEvent.click(view.getByRole("button", { name: /Fix broken checks/i }));
    await waitFor(() => {
      expect(failedLogsSpy).toHaveBeenCalledWith("sess-ci-conflict", 777);
      expect(injectedPrompts).toHaveLength(2);
    });
    expect(injectedPrompts[1]?.prompt).toContain("PR #42");
    expect(injectedPrompts[1]?.prompt).toContain("TS2322");

    window.removeEventListener(INJECT_CHAT_PROMPT_EVENT, listener);
  });
});

describe("Deliverable 4: LocalhostPreviewPane Upgrades (Native Webview, Design Mode, Error Drawer, Remote Tunnel)", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    installMemoryLocalStorage();
    resetWorkspaceStateCacheForTests();
  });

  afterEach(() => {
    cleanup();
  });

  it("maintains Back / Forward / Reload history stack across navigations", () => {
    const session = makeSession({ id: "sess-preview-hist" });
    const view = render(
      <LocalhostPreviewPane
        session={session}
        detectedPorts={[5173]}
        onNotify={vi.fn()}
      />,
    );

    const backBtn = view.getByLabelText("Back") as HTMLButtonElement;
    const fwdBtn = view.getByLabelText("Forward") as HTMLButtonElement;
    const urlInput = view.getByPlaceholderText(
      /http:\/\/localhost:5173/i,
    ) as HTMLInputElement;

    expect(backBtn.disabled).toBe(true);
    expect(fwdBtn.disabled).toBe(true);

    fireEvent.change(urlInput, {
      target: { value: "http://localhost:5173/dashboard" },
    });
    fireEvent.submit(urlInput.closest("form")!);

    expect(backBtn.disabled).toBe(false);
    expect(fwdBtn.disabled).toBe(true);
    expect(urlInput.value).toBe("http://localhost:5173/dashboard");

    fireEvent.click(backBtn);
    expect(urlInput.value).toBe("http://localhost:5173");
    expect(backBtn.disabled).toBe(true);
    expect(fwdBtn.disabled).toBe(false);

    fireEvent.click(fwdBtn);
    expect(urlInput.value).toBe("http://localhost:5173/dashboard");
    expect(fwdBtn.disabled).toBe(true);
  });

  it("opens, navigates, evaluates, resizes, and closes Native Child Webview with iframe fallback", async () => {
    const openSpy = vi
      .spyOn(diffPreviewIpc, "previewWebviewOpen")
      .mockResolvedValue({ ok: true });
    const boundsSpy = vi
      .spyOn(diffPreviewIpc, "previewWebviewBounds")
      .mockResolvedValue({ ok: true });
    const navSpy = vi
      .spyOn(diffPreviewIpc, "previewWebviewNavigate")
      .mockResolvedValue({ ok: true });
    const evalSpy = vi
      .spyOn(diffPreviewIpc, "previewWebviewEval")
      .mockResolvedValue({ ok: true });
    const closeSpy = vi
      .spyOn(diffPreviewIpc, "previewWebviewClose")
      .mockResolvedValue({ ok: true });

    const roHolder: { fire: (() => void) | null } = { fire: null };
    const origRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        roHolder.fire = () => cb([], this as unknown as ResizeObserver);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    try {
      const session = makeSession({ id: "sess-native-wv" });
      const view = render(
        <LocalhostPreviewPane
          session={session}
          detectedPorts={[3000]}
          defaultRenderMode="native"
          onNotify={vi.fn()}
        />,
      );

      await waitFor(() => {
        expect(openSpy).toHaveBeenCalledWith(
          expect.objectContaining({
            label: "gato-preview-sess-native-wv",
            url: "http://localhost:3000",
          }),
        );
        expect(view.getByTestId("preview-native-webview-host")).toBeTruthy();
      });

      // ResizeObserver triggers preview_webview_bounds
      roHolder.fire?.();
      await waitFor(() => {
        expect(boundsSpy).toHaveBeenCalledWith(
          expect.objectContaining({ label: "gato-preview-sess-native-wv" }),
        );
      });

      // Navigate triggers preview_webview_navigate
      const urlInput = view.getByPlaceholderText(/http:\/\/localhost:5173/i);
      fireEvent.change(urlInput, { target: { value: "http://localhost:3000/about" } });
      fireEvent.submit(urlInput.closest("form")!);

      await waitFor(() => {
        expect(navSpy).toHaveBeenCalledWith({
          label: "gato-preview-sess-native-wv",
          url: "http://localhost:3000/about",
        });
      });

      // Toggling Design Mode injects script via preview_webview_eval
      fireEvent.click(
        view.getByTitle("Toggle Design Mode (Pointer-to-Code element inspector)"),
      );
      await waitFor(() => {
        expect(evalSpy).toHaveBeenCalledWith(
          expect.objectContaining({
            label: "gato-preview-sess-native-wv",
            script: expect.stringContaining(PREVIEW_ELEMENT_PICKED_MSG),
          }),
        );
      });

      // Unmount closes native webview cleanly
      view.unmount();
      expect(closeSpy).toHaveBeenCalledWith("gato-preview-sess-native-wv");

      // Fallback test: when preview_webview_open rejects, falls back cleanly to iframe
      openSpy.mockRejectedValueOnce(new Error("Webview unsupported"));
      const fallbackView = render(
        <LocalhostPreviewPane
          session={makeSession({ id: "sess-native-fallback" })}
          detectedPorts={[3000]}
          defaultRenderMode="native"
          onNotify={vi.fn()}
        />,
      );
      await waitFor(() => {
        expect(fallbackView.container.querySelector("iframe")).toBeTruthy();
      });
    } finally {
      globalThis.ResizeObserver = origRO;
    }
  });

  it("captures Design Mode element annotations and Console/Network errors and dispatches gato:inject-chat-prompt", async () => {
    const injectedPrompts: InjectChatPromptDetail[] = [];
    const listener = (e: Event) => {
      injectedPrompts.push((e as CustomEvent<InjectChatPromptDetail>).detail);
    };
    window.addEventListener(INJECT_CHAT_PROMPT_EVENT, listener);

    const session = makeSession({ id: "sess-design-err" });
    const view = render(
      <LocalhostPreviewPane
        session={session}
        detectedPorts={[5173]}
        onNotify={vi.fn()}
      />,
    );

    // Enable Design Mode and deliver a captured element event
    fireEvent.click(
      view.getByTitle("Toggle Design Mode (Pointer-to-Code element inspector)"),
    );
    expect(view.getByTestId("design-annotation-tray")).toBeTruthy();

    fireEvent(
      window,
      new MessageEvent("message", {
        data: {
          type: PREVIEW_ELEMENT_PICKED_MSG,
          payload: {
            selector: "#cta-button",
            tagName: "button",
            outerHTML: '<button id="cta-button">Deploy</button>',
            computedStyles: { backgroundColor: "rgb(126, 156, 216)", padding: "8px 16px" },
            rect: { x: 40, y: 120, width: 140, height: 38 },
          },
        },
      }),
    );

    await waitFor(() => {
      expect(view.getByText("#cta-button")).toBeTruthy();
    });

    fireEvent.change(view.getByPlaceholderText(/Add design note for the agent/i), {
      target: { value: "Increase border-radius to 12px" },
    });
    fireEvent.click(view.getByRole("button", { name: "Send to Agent" }));

    expect(injectedPrompts).toHaveLength(1);
    expect(injectedPrompts[0]?.sessionId).toBe("sess-design-err");
    expect(injectedPrompts[0]?.prompt).toContain("#cta-button");
    expect(injectedPrompts[0]?.prompt).toContain("Increase border-radius to 12px");
    expect(injectedPrompts[0]?.prompt).toContain("backgroundColor");

    // Deliver console and network errors into Error Drawer
    fireEvent(
      window,
      new MessageEvent("message", {
        data: {
          type: PREVIEW_ERROR_MSG,
          payload: {
            kind: "console",
            message: "TypeError: Cannot read properties of undefined",
            timestamp: Date.now(),
          },
        },
      }),
    );
    fireEvent(
      window,
      new MessageEvent("message", {
        data: {
          type: PREVIEW_ERROR_MSG,
          payload: {
            kind: "network",
            status: 500,
            message: "HTTP 500 Internal Server Error",
            url: "http://localhost:5173/api/items",
            timestamp: Date.now(),
          },
        },
      }),
    );

    fireEvent.click(view.getByTitle("Toggle Console & Network Error Drawer"));
    await waitFor(() => {
      expect(view.getByTestId("preview-error-drawer")).toBeTruthy();
      expect(view.getAllByTestId("preview-error-item")).toHaveLength(2);
    });

    fireEvent.click(view.getByRole("button", { name: /Send errors to Agent/i }));
    expect(injectedPrompts).toHaveLength(2);
    expect(injectedPrompts[1]?.prompt).toContain("TypeError");
    expect(injectedPrompts[1]?.prompt).toContain("HTTP 500");

    window.removeEventListener(INJECT_CHAT_PROMPT_EVENT, listener);
  });

  it("auto-forwards remote session localhost ports via forward_remote_port and loads the forwarded URL", async () => {
    const forwardSpy = vi
      .spyOn(diffPreviewIpc, "forwardRemotePort")
      .mockResolvedValue({
        local_port: 54321,
        url: "http://127.0.0.1:54321",
      });

    const remoteSession = makeSession({
      id: "remote::gpu-box::sess-preview",
      ssh_host: "gpu-box",
      remote_machine_host: "gpu-box",
    });

    const view = render(
      <LocalhostPreviewPane
        session={remoteSession}
        detectedPorts={[5173]}
        onNotify={vi.fn()}
      />,
    );

    expect(view.getByTestId("remote-port-forward-bar")).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: /Auto-forward :5173/i }));

    await waitFor(() => {
      expect(forwardSpy).toHaveBeenCalledWith("gpu-box", 5173);
      const urlInput = view.getByPlaceholderText(
        /http:\/\/localhost:5173/i,
      ) as HTMLInputElement;
      expect(urlInput.value).toBe("http://127.0.0.1:54321");
      const iframe = view.container.querySelector("iframe") as HTMLIFrameElement;
      expect(iframe?.src).toContain("http://127.0.0.1:54321");
    });
  });

  it("invokes exact canonical Tauri IPC command names and payloads from #13 Section B", async () => {
    const invokeSpy = vi.fn().mockResolvedValue({ ok: true });
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
      invoke: invokeSpy,
    };

    try {
      await diffPreviewIpc.gitStage({ sessionId: "s1", path: "a.ts", hunkPatch: "@@", all: false });
      await diffPreviewIpc.gitUnstage({ sessionId: "s1", path: "a.ts", all: true });
      await diffPreviewIpc.gitDiscard({ sessionId: "s1", path: "a.ts", hunkPatch: "@@" });
      await diffPreviewIpc.gitCommit({ sessionId: "s1", message: "msg", amend: true });
      await diffPreviewIpc.gitPush({ sessionId: "s1", forceWithLease: true, setUpstream: false });
      await diffPreviewIpc.gitGetConflicts("s1");
      await diffPreviewIpc.gitGetPrChecks("s1");
      await diffPreviewIpc.gitGetFailedCheckLogs("s1", 123);
      await diffPreviewIpc.gitCreatePr({ sessionId: "s1", title: "T", body: "B", base: "main", draft: true });
      await diffPreviewIpc.gitMergePr({ sessionId: "s1", method: "squash", deleteBranch: true });
      await diffPreviewIpc.forwardRemotePort("gpu-box", 5173);
      await diffPreviewIpc.previewWebviewOpen({ label: "l", url: "http://localhost:5173", x: 1, y: 2, width: 300, height: 400 });
      await diffPreviewIpc.previewWebviewBounds({ label: "l", x: 1, y: 2, width: 300, height: 400 });
      await diffPreviewIpc.previewWebviewNavigate({ label: "l", url: "http://localhost:5173/x" });
      await diffPreviewIpc.previewWebviewEval({ label: "l", script: "1+1" });
      await diffPreviewIpc.previewWebviewClose("l");

      expect(invokeSpy.mock.calls.map((c) => c[0])).toEqual([
        "git_stage",
        "git_unstage",
        "git_discard",
        "git_commit",
        "git_push",
        "git_get_conflicts",
        "git_get_pr_checks",
        "git_get_failed_check_logs",
        "git_create_pr",
        "git_merge_pr",
        "forward_remote_port",
        "preview_webview_open",
        "preview_webview_bounds",
        "preview_webview_navigate",
        "preview_webview_eval",
        "preview_webview_close",
      ]);
      expect(invokeSpy.mock.calls[0]?.[1]).toEqual({
        sessionId: "s1",
        path: "a.ts",
        hunkPatch: "@@",
        all: false,
      });
      expect(invokeSpy.mock.calls[10]?.[1]).toEqual({
        host: "gpu-box",
        remotePort: 5173,
      });
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });
});
