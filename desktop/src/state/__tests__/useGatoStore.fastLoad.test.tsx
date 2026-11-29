// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { useGatoStore } from "../useGatoStore";
import { gatoIpc, type AppBootstrapInfo, type GatoSession } from "../../lib/ipc";
import { DEFAULT_THEME } from "../../lib/theme";

function makeSession(overrides: Partial<GatoSession> = {}): GatoSession {
  return {
    id: "sess-fast-1",
    title: "aoe-app",
    project_path: "/Users/dev/gato",
    artifact_dir: "",
    group_path: "",
    tool: "antigravity",
    status: "Running",
    dormant: false,
    yolo_mode: false,
    created_at: "2026-11-29T10:00:00Z",
    last_accessed_at: "2026-11-29T10:05:00Z",
    idle_entered_at: null,
    last_error: null,
    branch: "main",
    main_repo_path: null,
    base_branch: null,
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
    profile: "main",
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

describe("useGatoStore instant disk-first bootstrap & background reconciliation", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    try {
      window.localStorage?.removeItem?.("gato.desktop.selectedSessionId");
      window.localStorage?.removeItem?.("gato.desktop.selectedProfile");
    } catch {
      // ignore Node experimental localStorage
    }
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  });

  afterEach(() => {
    cleanup();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("hydrates sessions, ordering, and profiles immediately from bootstrap() before live listSessions resolves", async () => {
    const diskSession = makeSession({
      id: "sess-disk-1",
      title: "instant-workspace",
      status: "Running",
    });
    const liveSession = makeSession({
      id: "sess-disk-1",
      title: "instant-workspace",
      status: "Idle",
      remote_owner: "acme",
      chat_unread: 2,
    });

    const bootPayload: AppBootstrapInfo = {
      app_dir: "/Users/dev/.gato",
      platform: "macos",
      daemon_url: null,
      daemon_running: false,
      daemon_error: null,
      gato_binary: "/Users/dev/.local/bin/gato",
      default_profile: "main",
      tmux_socket: null,
      mux_backend: "native",
      mux_socket: "/Users/dev/.gato/mux.sock",
      mux_vt_engine: "vt100",
      mux_daemon_running: true,
      tmux_available: true,
      active_theme: DEFAULT_THEME,
      available_themes: [],
      config: {
        default_profile: "main",
        theme_name: "kanagawa-wave",
        theme_overrides: {},
        tmux_socket_name: null,
        unread_indicator: true,
        favorites_first: true,
        delete_to_trash: true,
        yolo_mode_default: false,
        snooze_duration_minutes: 30,
        row_tag: "branch",
        idle_decay_minutes: 0,
        archived_section_collapsed: true,
        inactive_section_collapsed: true,
        recent_ssh_hosts: [],
      },
      remote_ssh_tools: ["claude", "codex"],
      initial_sessions: [diskSession],
      initial_workspace_ordering: ["/Users/dev/gato::main"],
      initial_profiles: [{ name: "main", is_default: true, description: null }],
    };

    let resolveLiveSessions!: (v: {
      sessions: GatoSession[];
      workspace_ordering: string[];
    }) => void;
    const liveSessionsPromise = new Promise<{
      sessions: GatoSession[];
      workspace_ordering: string[];
    }>((resolve) => {
      resolveLiveSessions = resolve;
    });

    vi.spyOn(gatoIpc, "bootstrap").mockResolvedValue(bootPayload);
    vi.spyOn(gatoIpc, "listSessions").mockReturnValue(liveSessionsPromise);
    vi.spyOn(gatoIpc, "listProfiles").mockResolvedValue([
      { name: "main", is_default: true, description: null },
      { name: "work", is_default: false, description: null },
    ]);
    vi.spyOn(gatoIpc, "onSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onChatChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "onConfigChanged").mockResolvedValue(() => {});
    vi.spyOn(gatoIpc, "getGitQuickStatus").mockResolvedValue({
      is_git_repo: true,
      branch: "main",
      base_branch: "main",
      dirty_count: 0,
      insertions: 0,
      deletions: 0,
      ahead: 0,
      behind: 0,
      merged_into_base: false,
      pr: null,
    });
    const notifSpy = vi
      .spyOn(gatoIpc, "sendNativeNotification")
      .mockResolvedValue(undefined);
    vi.spyOn(document, "hasFocus").mockReturnValue(false);

    const { result } = renderHook(() => useGatoStore());

    // Step 1: Sessions, ordering, profiles, and loading=false hydrate IMMEDIATELY
    // while `listSessions` is still pending!
    await waitFor(() => {
      expect(result.current.loading).toBe(false);
      expect(result.current.sessions).toHaveLength(1);
    });
    expect(result.current.sessions[0].id).toBe("sess-disk-1");
    expect(result.current.sessions[0].status).toBe("Running");
    expect(result.current.selectedSessionId).toBe("sess-disk-1");
    expect(result.current.workspaceOrdering).toEqual(["/Users/dev/gato::main"]);
    expect(result.current.profiles).toHaveLength(1);
    expect(result.current.daemonError).toBeNull();

    // Step 2: Live daemon reconciliation resolves & merges server-only fields
    // silently (no spurious boot-time "finished" OS notification!).
    await act(async () => {
      resolveLiveSessions({
        sessions: [liveSession],
        workspace_ordering: ["/Users/dev/gato::main"],
      });
      await Promise.resolve();
    });

    await waitFor(() => {
      expect(result.current.daemonRunning).toBe(true);
      expect(result.current.sessions[0].chat_unread).toBe(2);
    });
    expect(result.current.sessions[0].remote_owner).toBe("acme");
    expect(result.current.profiles).toHaveLength(2);
    expect(notifSpy).not.toHaveBeenCalled();
  });
});
