// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AddProjectModal, WorkspaceSidebar } from "../WorkspaceSidebar";
import type { SidebarGroup, NestedSidebarGroup, OrgNestedGroup } from "../../lib/sidebarGroups";
import type { SessionResponse, Workspace } from "../../lib/types";

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

function makeSession(id: string, title: string): SessionResponse {
  return {
    id,
    title,
    project_path: "/repo-a",
    group_path: "g1",
    tool: "claude",
    status: "Idle",
    yolo_mode: false,
    created_at: "2025-01-01T00:00:00Z",
    last_accessed_at: null,
    idle_entered_at: null,
    last_error: null,
    branch: null,
    main_repo_path: "/repo-a",
    is_sandboxed: false,
    favorited: false,
    has_managed_worktree: false,
    has_terminal: true,
    profile: "default",
    cleanup_defaults: { delete_worktree: false, delete_branch: false, delete_sandbox: false },
    remote_owner: "acme",
    notify_on_waiting: null,
    notify_on_idle: null,
    notify_on_error: null,
    claude_fullscreen: false,
    workspace_repos: [],
    scratch: false,
  };
}

function makeWorkspace(id: string, title: string): Workspace {
  return {
    id,
    branch: null,
    projectPath: "/repo-a",
    displayName: title,
    agents: ["claude"],
    primaryAgent: "claude",
    status: "idle",
    sessions: [makeSession(id, title)],
  };
}

function makeGroup(id: string, wss: Workspace[], extra: Partial<SidebarGroup> = {}): SidebarGroup {
  return {
    id,
    kind: "repo",
    displayName: id,
    defaultDisplayName: id,
    repoPath: "/repo-a",
    alias: null,
    color: null,
    remoteOwner: "acme",
    status: "idle",
    collapsed: false,
    pinned: false,
    pinnedEmpty: false,
    capabilities: { reorder: true, appearance: true, create: "repo" },
    workspaces: wss.map((w) => ({ key: w.id, workspace: w })),
    ...extra,
  };
}

function baseSidebarProps() {
  const noop = vi.fn();
  return {
    groups: [] as SidebarGroup[],
    nestedGroups: [] as NestedSidebarGroup[],
    orgGroups: [] as OrgNestedGroup[],
    savedProjects: [],
    onToggleSubgroup: noop,
    onToggleOrg: noop,
    onToggleOrgRepo: noop,
    onReorderWorkspaces: noop,
    onReorderGroups: noop,
    activeId: null as string | null,
    open: true,
    onToggle: noop,
    onSelect: noop,
    onToggleGroup: noop,
    onUpdateRepoAppearance: noop,
    onNew: noop,
    onCreateSession: noop,
    onSettings: noop,
    sortMode: "manual" as const,
    onSortModeChange: noop,
    axis: "repo" as const,
    onAxisChange: noop,
  };
}

describe("WorkspaceSidebar regressions", () => {
  it("disables drag affordances in sortMode='attention'", () => {
    const g = makeGroup("/repo-a", [makeWorkspace("w1", "Alpha"), makeWorkspace("w2", "Beta")]);
    render(
      <MemoryRouter>
        <WorkspaceSidebar {...baseSidebarProps()} groups={[g]} sortMode="attention" />
      </MemoryRouter>,
    );
    const header = screen.getByTestId("sidebar-group-header");
    expect(header.getAttribute("data-draggable")).toBeNull();
  });

  it("supports Shift+click range selection on the org axis", () => {
    const w1 = makeWorkspace("w1", "First");
    const w2 = makeWorkspace("w2", "Second");
    const w3 = makeWorkspace("w3", "Third");
    const repo = makeGroup("/repo-a", [w1, w2, w3]);
    const org = makeGroup("acme", [w1, w2, w3], { kind: "org" });

    render(
      <MemoryRouter>
        <WorkspaceSidebar
          {...baseSidebarProps()}
          axis="org"
          groups={[repo]}
          orgGroups={[{ org, repos: [repo] }]}
        />
      </MemoryRouter>,
    );

    const firstRow = screen.getByText("First").closest("a")!;
    const secondRow = screen.getByText("Second").closest("a")!;
    const thirdRow = screen.getByText("Third").closest("a")!;

    // Cmd-click First to set anchor, then Shift-click Third to select all three.
    fireEvent.click(firstRow, { metaKey: true });
    fireEvent.click(thirdRow, { shiftKey: true });

    expect(firstRow.getAttribute("data-selected")).toBe("true");
    expect(secondRow.getAttribute("data-selected")).toBe("true");
    expect(thirdRow.getAttribute("data-selected")).toBe("true");
  });

  it("supports Shift+click range selection on the repo+group axis", () => {
    const w1 = makeWorkspace("w1", "One");
    const w2 = makeWorkspace("w2", "Two");
    const w3 = makeWorkspace("w3", "Three");
    const repo = makeGroup("/repo-a", [w1, w2, w3]);
    const sub = makeGroup("g1", [w1, w2, w3], { kind: "group", groupPath: "g1" });

    render(
      <MemoryRouter>
        <WorkspaceSidebar
          {...baseSidebarProps()}
          axis="repo+group"
          groups={[repo]}
          nestedGroups={[{ repo, subgroups: [sub] }]}
        />
      </MemoryRouter>,
    );

    const row1 = screen.getByText("One").closest("a")!;
    const row2 = screen.getByText("Two").closest("a")!;
    const row3 = screen.getByText("Three").closest("a")!;

    fireEvent.click(row1, { ctrlKey: true });
    fireEvent.click(row3, { shiftKey: true });

    expect(row1.getAttribute("data-selected")).toBe("true");
    expect(row2.getAttribute("data-selected")).toBe("true");
    expect(row3.getAttribute("data-selected")).toBe("true");
  });
});

describe("AddProjectModal busy guard", () => {
  it("disables Cancel button while attach POST is in flight", async () => {
    let resolveSubmit!: (v: { ok: boolean }) => void;
    const onCancel = vi.fn();
    const onSubmit = vi.fn(() => new Promise<{ ok: boolean }>((r) => (resolveSubmit = r)));

    render(
      <AddProjectModal
        title="My Session"
        projects={[]}
        onCancel={onCancel}
        onSubmit={onSubmit}
        onDone={vi.fn()}
      />,
    );

    fireEvent.change(screen.getByTestId("add-project-modal-input"), { target: { value: "/tmp/repo-b" } });
    fireEvent.click(screen.getByTestId("add-project-modal-submit"));

    const cancelBtn = screen.getByRole("button", { name: "Cancel" }) as HTMLButtonElement;
    expect(cancelBtn.disabled).toBe(true);
    fireEvent.click(cancelBtn);
    expect(onCancel).not.toHaveBeenCalled();

    await act(async () => {
      resolveSubmit({ ok: true });
    });
  });
});
