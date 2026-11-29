import { describe, expect, it } from "vitest";
import type { GatoSession } from "../../lib/ipc";
import {
  decideNativeNotification,
  sessionEqual,
  type SessionNotifyState,
} from "../useGatoStore";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-1",
    title: "gato-swarm",
    project_path: "/Users/dev/gato",
    artifact_dir: "",
    group_path: "",
    tool: "antigravity",
    status: "Idle",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: null,
    idle_entered_at: null,
    last_error: null,
    branch: "main",
    main_repo_path: null,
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
    has_terminal: false,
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
    swarm_active: false,
    ...overrides,
  };
}

describe("decideNativeNotification (Antigravity swarm suppression)", () => {
  it("suppresses Running -> Idle notification while swarm_active is true", () => {
    const prev: SessionNotifyState = { status: "Running", swarmActive: true };
    const next = makeSession({ status: "Idle", swarm_active: true });

    expect(decideNativeNotification(prev, next)).toBeNull();
  });

  it("still notifies on Running -> Waiting while swarm_active is true", () => {
    const prev: SessionNotifyState = { status: "Running", swarmActive: true };
    const next = makeSession({ status: "Waiting", swarm_active: true });

    expect(decideNativeNotification(prev, next)).toEqual({
      title: "gato-swarm is waiting for input",
      body: "antigravity · main",
      tool: "antigravity",
    });
  });

  it("still notifies on Running -> Error while swarm_active is true", () => {
    const prev: SessionNotifyState = { status: "Running", swarmActive: true };
    const next = makeSession({
      status: "Error",
      swarm_active: true,
      last_error: "Worker crashed",
    });

    expect(decideNativeNotification(prev, next)).toEqual({
      title: "gato-swarm encountered an error",
      body: "Worker crashed",
      tool: "antigravity",
    });
  });

  it("fires finished notification when swarm_active flips true -> false while already Idle", () => {
    const prev: SessionNotifyState = { status: "Idle", swarmActive: true };
    const next = makeSession({ status: "Idle", swarm_active: false });

    expect(decideNativeNotification(prev, next)).toEqual({
      title: "gato-swarm finished",
      body: "antigravity · main",
      tool: "antigravity",
    });
  });

  it("does not fire finished prematurely when swarm_active flips true -> false while coordinator is still Running", () => {
    const prev: SessionNotifyState = { status: "Running", swarmActive: true };
    const next = makeSession({ status: "Running", swarm_active: false });

    expect(decideNativeNotification(prev, next)).toBeNull();

    // Fires cleanly once coordinator finishes its synthesis turn
    const afterSynthesis = makeSession({ status: "Idle", swarm_active: false });
    expect(
      decideNativeNotification({ status: "Running", swarmActive: false }, afterSynthesis)
    ).toEqual({
      title: "gato-swarm finished",
      body: "antigravity · main",
      tool: "antigravity",
    });
  });

  it("preserves normal Running -> Idle notification for non-swarm sessions", () => {
    const prev: SessionNotifyState = { status: "Running", swarmActive: false };
    const next = makeSession({
      title: "claude-fix",
      tool: "claude",
      status: "Idle",
      swarm_active: undefined,
      branch: null,
      project_path: "/Users/dev/backend",
    });

    expect(decideNativeNotification(prev, next)).toEqual({
      title: "claude-fix finished",
      body: "claude · backend",
      tool: "claude",
    });
  });

  it("returns null on initial hydration or steady Idle state", () => {
    const idle = makeSession({ status: "Idle", swarm_active: false });
    expect(decideNativeNotification(undefined, idle)).toBeNull();
    expect(
      decideNativeNotification({ status: "Idle", swarmActive: false }, idle)
    ).toBeNull();
  });
});

describe("sessionEqual (swarm_active change detection)", () => {
  it("detects swarm_active flips even when status remains Idle", () => {
    const active = makeSession({ status: "Idle", swarm_active: true });
    const done = makeSession({ status: "Idle", swarm_active: false });
    const omitted = makeSession({ status: "Idle", swarm_active: undefined });

    expect(sessionEqual(active, done)).toBe(false);
    expect(sessionEqual(done, active)).toBe(false);
    expect(sessionEqual(done, omitted)).toBe(true);
    expect(sessionEqual(active, makeSession({ status: "Idle", swarm_active: true }))).toBe(
      true
    );
  });
});
