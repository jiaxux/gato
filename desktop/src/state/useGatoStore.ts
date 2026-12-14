/**
 * Central state & IPC lifecycle store for Gato Desktop.
 * Manages bootstrap, real-time Tauri events + calm 2.5s fingerprinted poll,
 * theme syncing, native OS transition notifications, running turn start times,
 * cached lazy Git quick status, attention queue cycling, deferred modal catalog
 * loading, and referentially stable session actions (0 root re-renders/sec).
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  gatoIpc,
  type AgentInfo,
  type AppBootstrapInfo,
  type CreateSessionPayload,
  type DeleteSessionOptions,
  type ExternalOpenTarget,
  type GatoSession,
  type GitQuickStatus,
  type ProfileInfo,
  type RemoteMachineStatus,
  type SessionStatus,
  type SshHostEntry,
  type ThemePalette,
  type ThemeSummary,
} from "../lib/ipc";
import { configureMediaServer } from "../lib/mediaUrl";
import {
  clearLocalSessionMetaHibernate,
  getLocalSessionMetaOverride,
  resolveSessionMeta,
  restoreLocalSessionMetaOverride,
  setLocalSessionMetaOverride,
  type GatoSessionWithMeta,
} from "../lib/ipcHub";
import { applyThemeToDocument, DEFAULT_THEME } from "../lib/theme";
import type { NotifyFn, ToastMessage, ToastTone } from "../lib/uiTypes";
import {
  flushWorkspaceState,
  isSessionMuted,
  loadWorkspaceState,
  markSessionLeft,
  markSessionTransition,
  persistSelectedProfile,
  pruneStaleSessionViews,
  reconcileWorkspaceStateWithDisk,
  registerWorkspaceDiskSaver,
  removeSessionViewState,
  resolveHydratedSelectedSessionId,
} from "../lib/workspaceState";

const POLL_INTERVAL_MS = 2500;
const GIT_CACHE_TTL_MS = 15_000;
const BACKGROUND_GIT_CACHE_TTL_MS = 25_000;
const MAX_DETECTED_PORTS_PER_SESSION = 6;

/** Detect whether we are executing inside a live Tauri v2 WebView. */
export function isTauriRuntime(): boolean {
  if (typeof window === "undefined") return false;
  return "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
}

/** True when `snoozed_until` is a valid timestamp in the future. */
export function isSessionSnoozed(
  session: GatoSession,
  nowMs: number = Date.now()
): boolean {
  if (!session.snoozed_until) return false;
  const ts = Date.parse(session.snoozed_until);
  return Number.isFinite(ts) && ts > nowMs;
}

/** True when a live session needs user attention (`Waiting`, `Error`, `urgent`, or `unread`). */
export function sessionNeedsAttention(
  session: GatoSession,
  nowMs: number = Date.now()
): boolean {
  if (session.trashed_at || session.archived_at) return false;
  if (isSessionSnoozed(session, nowMs)) return false;
  if (session.status === "Stopped" && !session.urgent && !session.unread) {
    return false;
  }
  return (
    session.status === "Waiting" ||
    session.status === "Error" ||
    session.urgent ||
    session.unread
  );
}

function attentionRank(session: GatoSession): number {
  if (session.status === "Error") return 0;
  if (session.urgent) return 1;
  if (session.status === "Waiting") return 2;
  if (session.unread) return 3;
  return 4;
}

function sessionActivityMs(session: GatoSession): number {
  const candidates = [
    session.last_accessed_at,
    session.idle_entered_at,
    session.created_at,
  ];
  let best = 0;
  for (const ts of candidates) {
    if (!ts) continue;
    const parsed = Date.parse(ts);
    if (Number.isFinite(parsed) && parsed > best) {
      best = parsed;
    }
  }
  return best;
}

function basename(path: string): string {
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

function formatError(err: unknown): string {
  if (typeof err === "string") return err;
  if (err && typeof err === "object" && "message" in err) {
    return String((err as { message: unknown }).message);
  }
  return String(err);
}

function stringArrayEqual(a: readonly string[], b: readonly string[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

export interface SessionNotifyState {
  status: SessionStatus;
  swarmActive: boolean;
}

export interface NativeNotificationPayload {
  title: string;
  body: string;
  tool: string;
}

/**
 * Pure transition rule for native OS notifications:
 * - Suppresses `Idle` completion notifications while an Antigravity `/swarm` is
 *   still active (`next.swarm_active === true`).
 * - Still notifies on `Running -> Waiting` (approval/input prompts) and
 *   `Running -> Error` (failures) even mid-swarm.
 * - Fires `"<title> finished"` on `Running -> Idle` when `!next.swarm_active`,
 *   OR on `swarm_active: true -> false` when the session is already `Idle` so
 *   post-swarm completion is never missed.
 */
export function decideNativeNotification(
  prev: SessionNotifyState | undefined,
  next: Pick<
    GatoSession,
    | "title"
    | "tool"
    | "status"
    | "swarm_active"
    | "ssh_host"
    | "branch"
    | "project_path"
    | "last_error"
  >
): NativeNotificationPayload | null {
  if (!prev) return null;
  const nextSwarmActive = Boolean(next.swarm_active);

  if (next.status === "Idle" && nextSwarmActive) {
    return null;
  }

  let kind: "waiting" | "error" | "finished" | null = null;
  if (prev.status === "Running" && next.status === "Waiting") {
    kind = "waiting";
  } else if (prev.status === "Running" && next.status === "Error") {
    kind = "error";
  } else if (
    prev.status === "Running" &&
    next.status === "Idle" &&
    !nextSwarmActive
  ) {
    kind = "finished";
  } else if (prev.swarmActive && !nextSwarmActive && next.status === "Idle") {
    kind = "finished";
  }

  if (!kind) return null;

  const loc = next.ssh_host
    ? `ssh:${next.ssh_host}`
    : next.branch || basename(next.project_path);
  const title =
    kind === "waiting"
      ? `${next.title} is waiting for input`
      : kind === "error"
        ? `${next.title} encountered an error`
        : `${next.title} finished`;
  const body =
    kind === "error" && next.last_error
      ? next.last_error
      : `${next.tool} · ${loc}`;

  return { title, body, tool: next.tool };
}

/** Allocation-free structural equality check so unchanged 2.5s polls reuse object identity. */
export function sessionEqual(a: GatoSession, b: GatoSession): boolean {
  if (a === b) return true;
  const ma = a as GatoSessionWithMeta;
  const mb = b as GatoSessionWithMeta;
  if (
    a.id !== b.id ||
    a.title !== b.title ||
    a.project_path !== b.project_path ||
    a.artifact_dir !== b.artifact_dir ||
    a.group_path !== b.group_path ||
    a.tool !== b.tool ||
    a.status !== b.status ||
    a.dormant !== b.dormant ||
    a.yolo_mode !== b.yolo_mode ||
    a.created_at !== b.created_at ||
    a.last_accessed_at !== b.last_accessed_at ||
    a.idle_entered_at !== b.idle_entered_at ||
    a.last_error !== b.last_error ||
    a.branch !== b.branch ||
    a.main_repo_path !== b.main_repo_path ||
    a.base_branch !== b.base_branch ||
    a.base_branch_override !== b.base_branch_override ||
    a.is_sandboxed !== b.is_sandboxed ||
    a.ssh_host !== b.ssh_host ||
    a.ssh_remote_tmux !== b.ssh_remote_tmux ||
    a.scratch !== b.scratch ||
    a.favorited !== b.favorited ||
    a.color !== b.color ||
    a.urgent !== b.urgent ||
    a.pinned_at !== b.pinned_at ||
    a.archived_at !== b.archived_at ||
    a.snoozed_until !== b.snoozed_until ||
    a.trashed_at !== b.trashed_at ||
    a.unread !== b.unread ||
    a.has_managed_worktree !== b.has_managed_worktree ||
    a.has_cleanable_worktree !== b.has_cleanable_worktree ||
    a.tie_workdir_to_name !== b.tie_workdir_to_name ||
    a.default_name !== b.default_name ||
    a.has_terminal !== b.has_terminal ||
    a.profile !== b.profile ||
    a.remote_owner !== b.remote_owner ||
    a.remote_owner_key !== b.remote_owner_key ||
    a.view !== b.view ||
    a.acp_capable !== b.acp_capable ||
    a.acp_can_fork !== b.acp_can_fork ||
    a.acp_session_id !== b.acp_session_id ||
    a.acp_agent !== b.acp_agent ||
    a.claude_fullscreen !== b.claude_fullscreen ||
    a.chat_unread !== b.chat_unread ||
    a.chat_active !== b.chat_active ||
    Boolean(a.swarm_active) !== Boolean(b.swarm_active) ||
    (a.remote_machine_host ?? null) !== (b.remote_machine_host ?? null) ||
    (a.remote_session_id ?? null) !== (b.remote_session_id ?? null) ||
    (ma.comment ?? null) !== (mb.comment ?? null) ||
    (ma.workspace_status ?? null) !== (mb.workspace_status ?? null) ||
    Boolean(ma.hibernated) !== Boolean(mb.hibernated)
  ) {
    return false;
  }

  // Cleanup defaults
  const ca = a.cleanup_defaults;
  const cb = b.cleanup_defaults;
  if (
    ca !== cb &&
    (!ca ||
      !cb ||
      ca.delete_worktree !== cb.delete_worktree ||
      ca.delete_branch !== cb.delete_branch ||
      ca.delete_sandbox !== cb.delete_sandbox ||
      ca.delete_to_trash !== cb.delete_to_trash)
  ) {
    return false;
  }

  // Plan summary
  const pa = a.plan_summary;
  const pb = b.plan_summary;
  if (
    pa !== pb &&
    (!pa ||
      !pb ||
      pa.current_step_title !== pb.current_step_title ||
      pa.completed !== pb.completed ||
      pa.total !== pb.total)
  ) {
    return false;
  }

  // Warnings
  if (!stringArrayEqual(a.warnings, b.warnings)) return false;

  // Workspace repos
  if (a.workspace_repos !== b.workspace_repos) {
    if (a.workspace_repos.length !== b.workspace_repos.length) return false;
    for (let i = 0; i < a.workspace_repos.length; i += 1) {
      const ra = a.workspace_repos[i];
      const rb = b.workspace_repos[i];
      if (
        ra.name !== rb.name ||
        ra.source_path !== rb.source_path ||
        ra.branch !== rb.branch
      ) {
        return false;
      }
    }
  }

  return true;
}

function gitQuickStatusEqual(a: GitQuickStatus, b: GitQuickStatus): boolean {
  if (a === b) return true;
  if (
    a.is_git_repo !== b.is_git_repo ||
    a.branch !== b.branch ||
    a.base_branch !== b.base_branch ||
    a.dirty_count !== b.dirty_count ||
    a.insertions !== b.insertions ||
    a.deletions !== b.deletions ||
    a.ahead !== b.ahead ||
    a.behind !== b.behind ||
    a.merged_into_base !== b.merged_into_base
  ) {
    return false;
  }
  const pa = a.pr;
  const pb = b.pr;
  if (pa === pb) return true;
  if (!pa || !pb) return false;
  return (
    pa.number === pb.number &&
    pa.title === pb.title &&
    pa.url === pb.url &&
    pa.state === pb.state &&
    pa.is_draft === pb.is_draft &&
    pa.review_decision === pb.review_decision &&
    pa.checks_status === pb.checks_status
  );
}

export function remoteMachinesEqual(
  a: readonly RemoteMachineStatus[],
  b: readonly RemoteMachineStatus[]
): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const ma = a[i];
    const mb = b[i];
    if (
      ma !== mb &&
      (ma.host !== mb.host ||
        ma.label !== mb.label ||
        ma.auto_connect !== mb.auto_connect ||
        ma.status !== mb.status ||
        ma.mode !== mb.mode ||
        ma.session_count !== mb.session_count ||
        (ma.remote_hostname ?? null) !== (mb.remote_hostname ?? null) ||
        (ma.remote_bin ?? null) !== (mb.remote_bin ?? null) ||
        (ma.last_connected_at ?? null) !== (mb.last_connected_at ?? null) ||
        (ma.last_synced_at ?? null) !== (mb.last_synced_at ?? null) ||
        (ma.error ?? null) !== (mb.error ?? null))
    ) {
      return false;
    }
  }
  return true;
}

interface GitCacheEntry {
  status: GitQuickStatus;
  fetchedAt: number;
  withPr: boolean;
}

export interface GatoStore {
  // Runtime & bootstrap state
  isTauri: boolean;
  loading: boolean;
  platform: string;
  daemonRunning: boolean;
  daemonError: string | null;
  bootstrapInfo: AppBootstrapInfo | null;

  // Theme & catalog data
  theme: ThemePalette;
  availableThemes: ThemeSummary[];
  profiles: ProfileInfo[];
  agents: AgentInfo[];
  sshHosts: SshHostEntry[];
  remoteSshTools: string[];
  remoteMachines: RemoteMachineStatus[];

  // Sessions & selection
  sessions: GatoSession[];
  profileSessions: GatoSession[];
  workspaceOrdering: string[];
  selectedProfile: string;
  setSelectedProfile: (profile: string) => void;
  selectedSessionId: string | null;
  selectedSession: GatoSession | null;
  selectSession: (id: string | null) => void;

  // Attention queue & running timestamps (leaf components subscribe to their own clock)
  attentionSessions: GatoSession[];
  jumpToNextAttention: () => GatoSession | null;
  runningSinceById: Record<string, number>;

  // Git quick status cache
  selectedGitStatus: GitQuickStatus | null;
  gitStatusBySessionId: Record<string, GitQuickStatus>;
  refreshGitStatusForSelected: (force?: boolean) => Promise<void>;

  // Auto-detected dev-server ports per session
  detectedPortsBySession: Record<string, number[]>;
  recordDetectedPort: (sessionId: string, port: number) => void;

  // Chat change signal
  chatVersion: number;

  // Toasts
  toasts: ToastMessage[];
  notify: NotifyFn;
  dismissToast: (id: number) => void;

  // Refresh & lifecycle operations
  ensureCreationMetadata: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  refreshSshHosts: () => Promise<void>;
  refreshRemoteMachines: () => Promise<void>;
  connectRemoteMachine: (
    host: string,
    label?: string,
    autoConnect?: boolean
  ) => Promise<RemoteMachineStatus | null>;
  disconnectRemoteMachine: (host: string) => Promise<void>;
  removeRemoteMachine: (host: string) => Promise<void>;
  setRemoteMachineAutoConnect: (host: string, autoConnect: boolean) => Promise<void>;
  syncRemoteMachines: () => Promise<void>;
  createSession: (payload: CreateSessionPayload) => Promise<GatoSession | null>;
  startSession: (id: string) => Promise<void>;
  stopSession: (id: string) => Promise<void>;
  renameSession: (
    id: string,
    title: string,
    renameBranch?: boolean
  ) => Promise<void>;
  archiveSession: (id: string, archived: boolean) => Promise<void>;
  snoozeSession: (id: string, minutes: number | null) => Promise<void>;
  toggleUnread: (id: string, unread: boolean) => Promise<void>;
  pinSession: (id: string, pinned: boolean) => Promise<void>;
  setSessionColor: (id: string, color: string | null) => Promise<void>;
  forkingSessionId: string | null;
  forkSession: (sourceId: string, title?: string) => Promise<GatoSession | null>;
  trashSession: (id: string) => Promise<void>;
  restoreSession: (id: string) => Promise<void>;
  deleteSession: (id: string, options?: DeleteSessionOptions) => Promise<void>;
  openExternal: (pathOrUrl: string, target: ExternalOpenTarget) => Promise<void>;
  setThemePreview: (name: string, persist?: boolean) => Promise<void>;
  sendSessionInput: (
    id: string,
    message: string,
    revive?: boolean
  ) => Promise<void>;
  openTerminal: (id: string) => Promise<void>;
}

export function useGatoStore(): GatoStore {
  const tauri = useMemo(() => isTauriRuntime(), []);

  const [loading, setLoading] = useState(true);
  const [bootstrapInfo, setBootstrapInfo] = useState<AppBootstrapInfo | null>(
    null
  );
  const [platform, setPlatform] = useState<string>(() => {
    if (typeof navigator !== "undefined" && /Mac/i.test(navigator.platform)) {
      return "macos";
    }
    return "linux";
  });
  const [daemonRunning, setDaemonRunning] = useState(false);
  const [daemonError, setDaemonError] = useState<string | null>(null);
  const [forkingSessionId, setForkingSessionId] = useState<string | null>(null);
  const forkingSessionIdRef = useRef<string | null>(null);

  const [theme, setTheme] = useState<ThemePalette>(DEFAULT_THEME);
  const [availableThemes, setAvailableThemes] = useState<ThemeSummary[]>([]);
  const [profiles, setProfiles] = useState<ProfileInfo[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [sshHosts, setSshHosts] = useState<SshHostEntry[]>([]);
  const [remoteMachines, setRemoteMachines] = useState<RemoteMachineStatus[]>([]);
  const remoteMachinesRef = useRef<RemoteMachineStatus[]>(remoteMachines);
  remoteMachinesRef.current = remoteMachines;
  const [remoteSshTools, setRemoteSshTools] = useState<string[]>([
    "claude",
    "codex",
    "gemini",
    "opencode",
    "shell",
  ]);

  const [sessions, setSessions] = useState<GatoSession[]>([]);
  const [workspaceOrdering, setWorkspaceOrdering] = useState<string[]>([]);
  const initialWorkspaceRef = useRef<ReturnType<typeof loadWorkspaceState> | null>(null);
  if (initialWorkspaceRef.current === null) {
    initialWorkspaceRef.current = loadWorkspaceState();
  }
  const [selectedProfile, setSelectedProfileState] = useState<string>(
    () => initialWorkspaceRef.current!.selectedProfile
  );
  const selectedProfileRef = useRef<string>(selectedProfile);
  selectedProfileRef.current = selectedProfile;
  const [selectedSessionId, setSelectedSessionIdState] = useState<string | null>(
    () => initialWorkspaceRef.current!.selectedSessionId
  );
  const selectedSessionIdRef = useRef<string | null>(selectedSessionId);
  selectedSessionIdRef.current = selectedSessionId;
  const persistedSessionIdRef = useRef<string | null>(
    initialWorkspaceRef.current.selectedSessionId
  );
  const hasStampedInitialVisitRef = useRef(false);

  const [runningSinceById, setRunningSinceById] = useState<
    Record<string, number>
  >({});
  const [chatVersion, setChatVersion] = useState(0);
  const [detectedPortsBySession, setDetectedPortsBySession] = useState<
    Record<string, number[]>
  >({});
  const [gitStatusBySessionId, setGitStatusBySessionId] = useState<
    Record<string, GitQuickStatus>
  >({});
  const [toasts, setToasts] = useState<ToastMessage[]>([]);

  const toastSeqRef = useRef(1);
  const prevSessionNotifyStateRef = useRef<Map<string, SessionNotifyState>>(
    new Map()
  );
  const prevSessionsRef = useRef<GatoSession[]>([]);
  const prevOrderingRef = useRef<string[]>([]);
  const hasHydratedSessionsRef = useRef(false);
  const gitCacheRef = useRef<Map<string, GitCacheEntry>>(new Map());
  const gitInFlightRef = useRef<Set<string>>(new Set());
  const fetchInFlightRef = useRef(false);
  const creationMetadataLoadedRef = useRef(false);
  const creationMetadataInFlightRef = useRef<Promise<void> | null>(null);
  const wakingSessionIdsRef = useRef<Set<string>>(new Set());

  // Apply theme to document whenever it changes
  useEffect(() => {
    applyThemeToDocument(theme);
  }, [theme]);

  // Register Tauri disk mirror saver for debounced resume-state persistence
  useEffect(() => {
    if (!tauri) return;
    registerWorkspaceDiskSaver((json) => {
      try {
        return Promise.resolve(gatoIpc.saveDesktopResumeState(json)).catch(() => {});
      } catch {
        return Promise.resolve();
      }
    });
    return () => {
      flushWorkspaceState({ includeDisk: true });
      registerWorkspaceDiskSaver(null);
    };
  }, [tauri]);

  // Stamp `lastLeftAt` & flush workspace state when hiding or leaving the window
  useEffect(() => {
    const onVisibilityChange = () => {
      if (document.visibilityState === "hidden") {
        markSessionLeft(selectedSessionIdRef.current);
      }
    };
    const onPageExit = () => {
      markSessionLeft(selectedSessionIdRef.current);
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    window.addEventListener("beforeunload", onPageExit);
    window.addEventListener("pagehide", onPageExit);
    return () => {
      document.removeEventListener("visibilitychange", onVisibilityChange);
      window.removeEventListener("beforeunload", onPageExit);
      window.removeEventListener("pagehide", onPageExit);
    };
  }, []);

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const notify = useCallback(
    (message: string, tone: ToastTone = "info", tool?: string) => {
      const id = toastSeqRef.current++;
      setToasts((prev) => [...prev.slice(-3), { id, message, tone, tool }]);
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, tone === "error" ? 4800 : 2800);
    },
    []
  );

  const setSelectedProfile = useCallback((profile: string) => {
    selectedProfileRef.current = profile;
    setSelectedProfileState(profile);
    persistSelectedProfile(profile);
  }, []);

  // Helper to update a single returned session optimistically in local list
  const upsertSession = useCallback((updated: GatoSession) => {
    setSessions((prev) => {
      const idx = prev.findIndex((s) => s.id === updated.id);
      let next: GatoSession[];
      if (idx === -1) {
        next = [updated, ...prev];
      } else if (sessionEqual(prev[idx], updated)) {
        return prev;
      } else {
        next = [...prev];
        next[idx] = updated;
      }
      prevSessionsRef.current = next;
      prevSessionNotifyStateRef.current.set(updated.id, {
        status: updated.status,
        swarmActive: Boolean(updated.swarm_active),
      });
      return next;
    });
  }, []);

  const selectSession = useCallback(
    (id: string | null) => {
      const prevId = selectedSessionIdRef.current;
      selectedSessionIdRef.current = id;
      setSelectedSessionIdState(id);
      if (id) {
        persistedSessionIdRef.current = id;
        if (prevId !== id || !hasStampedInitialVisitRef.current) {
          hasStampedInitialVisitRef.current = true;
          markSessionTransition(prevId, id);
        }

        // Automatically wake a hibernated session when the user selects it.
        if (tauri && !wakingSessionIdsRef.current.has(id)) {
          const target = prevSessionsRef.current.find((s) => s.id === id);
          if (
            target &&
            !target.trashed_at &&
            !target.archived_at &&
            resolveSessionMeta(target).hibernated
          ) {
            wakingSessionIdsRef.current.add(id);
            const prevOverride = getLocalSessionMetaOverride(id);
            setLocalSessionMetaOverride(id, { hibernated: false });
            void gatoIpc
              .startSession(id)
              .then((updated) => {
                clearLocalSessionMetaHibernate(id);
                upsertSession(updated);
                notify(`Woke "${updated.title}"`, "success", updated.tool);
              })
              .catch((err) => {
                restoreLocalSessionMetaOverride(id, prevOverride);
                notify(
                  `Failed to wake session: ${formatError(err)}`,
                  "error",
                  target.tool
                );
              })
              .finally(() => {
                wakingSessionIdsRef.current.delete(id);
              });
          }
        }
      }
    },
    [notify, tauri, upsertSession]
  );

  const recordDetectedPort = useCallback((sessionId: string, port: number) => {
    if (!Number.isInteger(port) || port < 1 || port > 65535) return;
    setDetectedPortsBySession((prev) => {
      const existing = prev[sessionId] ?? [];
      if (existing.includes(port)) return prev;
      const next = [port, ...existing].slice(0, MAX_DETECTED_PORTS_PER_SESSION);
      return { ...prev, [sessionId]: next };
    });
  }, []);

  /**
   * Reconcile incoming session snapshots:
   * - Fingerprints each session & reuses unchanged `GatoSession` references
   * - Bails out before `setSessions` / `setWorkspaceOrdering` when unchanged
   * - Tracks running turn start times & fires native OS transition alerts
   */
  const ingestSessions = useCallback(
    (
      nextSessions: GatoSession[],
      ordering: string[],
      opts?: { silent?: boolean }
    ) => {
      const now = Date.now();
      const prevMap = prevSessionNotifyStateRef.current;
      const hydrated = hasHydratedSessionsRef.current;

      // Reconcile against previous sessions so unchanged items keep exact object identity
      const prevList = prevSessionsRef.current;
      const prevById = new Map<string, GatoSession>();
      for (const s of prevList) {
        prevById.set(s.id, s);
      }

      let sessionsChanged = nextSessions.length !== prevList.length;
      const reconciled: GatoSession[] = new Array(nextSessions.length);
      for (let i = 0; i < nextSessions.length; i += 1) {
        const incoming = nextSessions[i];
        const existing = prevById.get(incoming.id);
        if (existing && sessionEqual(existing, incoming)) {
          reconciled[i] = existing;
          if (!sessionsChanged && prevList[i] !== existing) {
            sessionsChanged = true;
          }
        } else {
          reconciled[i] = incoming;
          sessionsChanged = true;
        }
      }

      const orderingChanged = !stringArrayEqual(prevOrderingRef.current, ordering);

      // Update runningSinceById cleanly without unnecessary object churn
      setRunningSinceById((prev) => {
        let changed = false;
        const next: Record<string, number> = { ...prev };
        const liveIds = new Set<string>();

        for (const s of reconciled) {
          liveIds.add(s.id);
          const isLiveRunning =
            s.status === "Running" && !s.archived_at && !s.trashed_at;
          if (isLiveRunning) {
            if (next[s.id] === undefined) {
              next[s.id] = now;
              changed = true;
            }
          } else if (next[s.id] !== undefined) {
            delete next[s.id];
            changed = true;
          }
        }

        for (const id of Object.keys(next)) {
          if (!liveIds.has(id)) {
            delete next[id];
            changed = true;
          }
        }
        return changed ? next : prev;
      });

      // Clear stale local hibernated override when daemon reports an active woken session.
      for (const s of reconciled) {
        const meta = s as GatoSessionWithMeta;
        if (
          !meta.hibernated &&
          (s.status === "Running" ||
            s.status === "Starting" ||
            s.status === "Creating" ||
            s.status === "Waiting")
        ) {
          clearLocalSessionMetaHibernate(s.id);
        }
      }

      // Detect Running -> Waiting | Idle | Error and swarm completion transitions
      // while window is unfocused (suppressing Idle while an Antigravity swarm is active,
      // and honoring per-session notification mute).
      if (
        !opts?.silent &&
        hydrated &&
        tauri &&
        typeof document !== "undefined" &&
        !document.hasFocus()
      ) {
        for (const s of reconciled) {
          if (isSessionMuted(s.id)) continue;
          const notif = decideNativeNotification(prevMap.get(s.id), s);
          if (notif) {
            void gatoIpc
              .sendNativeNotification(notif.title, notif.body, notif.tool)
              .catch(() => {});
          }
        }
      }

      if (sessionsChanged || !hydrated) {
        const nextNotifyMap = new Map<string, SessionNotifyState>();
        for (const s of reconciled) {
          nextNotifyMap.set(s.id, {
            status: s.status,
            swarmActive: Boolean(s.swarm_active),
          });
        }
        prevSessionNotifyStateRef.current = nextNotifyMap;
        prevSessionsRef.current = reconciled;
        hasHydratedSessionsRef.current = true;
        setSessions(reconciled);
      }

      if (orderingChanged) {
        prevOrderingRef.current = ordering;
        setWorkspaceOrdering(ordering);
      }

      // Hydration-safe selection reconciliation:
      // Never overwrites a persisted `selectedSessionId` while sessions are empty;
      // restores exact saved session once disk/daemon sessions arrive; only falls
      // back to the first live session when the saved session genuinely vanished.
      const { nextId, shouldPersist } = resolveHydratedSelectedSessionId({
        currentId: selectedSessionIdRef.current,
        persistedId: persistedSessionIdRef.current,
        sessions: reconciled,
      });
      if (shouldPersist && nextId) {
        persistedSessionIdRef.current = nextId;
        hasStampedInitialVisitRef.current = true;
        markSessionTransition(null, nextId);
      } else if (
        nextId &&
        reconciled.length > 0 &&
        !hasStampedInitialVisitRef.current
      ) {
        hasStampedInitialVisitRef.current = true;
        markSessionTransition(null, nextId);
      }
      if (nextId !== selectedSessionIdRef.current) {
        selectedSessionIdRef.current = nextId;
        setSelectedSessionIdState(nextId);
      }
    },
    [tauri]
  );

  const refreshSessions = useCallback(async () => {
    if (!tauri || fetchInFlightRef.current) return;
    fetchInFlightRef.current = true;
    try {
      const env = await gatoIpc.listSessions("all");
      const liveSessions = env.sessions ?? [];
      ingestSessions(liveSessions, env.workspace_ordering ?? []);
      if (liveSessions.length > 0) {
        pruneStaleSessionViews(
          new Set(liveSessions.map((s) => s.id)),
          selectedSessionIdRef.current
        );
      }
      setDaemonRunning(true);
      setDaemonError(null);
    } catch (err) {
      // Keep last known sessions if daemon is momentarily restarting
      setDaemonError((prev) => prev ?? formatError(err));
    } finally {
      fetchInFlightRef.current = false;
    }
  }, [ingestSessions, tauri]);

  const refreshSshHosts = useCallback(async () => {
    if (!tauri) return;
    try {
      const hosts = await gatoIpc.listSshHosts();
      setSshHosts(hosts);
    } catch {
      // non-fatal
    }
  }, [tauri]);

  const applyRemoteMachines = useCallback((next: RemoteMachineStatus[]) => {
    setRemoteMachines((prev) => (remoteMachinesEqual(prev, next) ? prev : next));
  }, []);

  const refreshRemoteMachinesInternal = useCallback(async (): Promise<boolean> => {
    if (!tauri) return false;
    try {
      const list = await gatoIpc.listRemoteMachines();
      applyRemoteMachines(list);
      return true;
    } catch {
      return false;
    }
  }, [applyRemoteMachines, tauri]);

  const refreshRemoteMachines = useCallback(async () => {
    await refreshRemoteMachinesInternal();
  }, [refreshRemoteMachinesInternal]);

  /** Lazily load agents + SSH hosts on first NewSessionModal open (out of cold boot). */
  const ensureCreationMetadata = useCallback(async () => {
    if (!tauri || creationMetadataLoadedRef.current) return;
    if (creationMetadataInFlightRef.current) {
      return creationMetadataInFlightRef.current;
    }
    const task = (async () => {
      const [agentsRes, sshRes] = await Promise.allSettled([
        gatoIpc.listAgents(),
        gatoIpc.listSshHosts(),
      ]);
      let anySuccess = false;
      if (agentsRes.status === "fulfilled") {
        setAgents(agentsRes.value);
        anySuccess = true;
      }
      if (sshRes.status === "fulfilled") {
        setSshHosts(sshRes.value);
        anySuccess = true;
      }
      if (anySuccess) {
        creationMetadataLoadedRef.current = true;
      }
    })().finally(() => {
      creationMetadataInFlightRef.current = null;
    });
    creationMetadataInFlightRef.current = task;
    return task;
  }, [tauri]);

  // Initial single-IPC disk-first bootstrap (< 5ms first paint) + background live reconciliation
  useEffect(() => {
    let cancelled = false;
    async function init() {
      if (!tauri) {
        setLoading(false);
        setDaemonRunning(false);
        return;
      }
      try {
        const boot = await gatoIpc.bootstrap();
        if (cancelled) return;
        // Reconcile persisted disk mirror (`<app_dir>/desktop-state/resume-state.json`)
        // before publishing bootstrapInfo or ingesting sessions so App & sidebar
        // immediately observe merged resume state.
        if (boot.initial_resume_state) {
          const reconciledWorkspace = reconcileWorkspaceStateWithDisk(
            boot.initial_resume_state
          );
          if (
            persistedSessionIdRef.current === null &&
            reconciledWorkspace.selectedSessionId
          ) {
            persistedSessionIdRef.current = reconciledWorkspace.selectedSessionId;
            if (selectedSessionIdRef.current === null) {
              selectedSessionIdRef.current = reconciledWorkspace.selectedSessionId;
              setSelectedSessionIdState(reconciledWorkspace.selectedSessionId);
            }
          }
          if (
            selectedProfileRef.current === "all" &&
            reconciledWorkspace.selectedProfile !== "all"
          ) {
            selectedProfileRef.current = reconciledWorkspace.selectedProfile;
            setSelectedProfileState(reconciledWorkspace.selectedProfile);
          }
        }
        configureMediaServer(boot.media_server_url, boot.media_server_token);
        setBootstrapInfo(boot);
        setPlatform(boot.platform || "macos");
        setDaemonRunning(boot.daemon_running);
        setDaemonError(boot.daemon_error);
        if (boot.active_theme) {
          setTheme(boot.active_theme);
        }
        if (boot.available_themes) {
          setAvailableThemes(boot.available_themes);
        }
        if (boot.remote_ssh_tools?.length) {
          setRemoteSshTools(boot.remote_ssh_tools);
        }
        if (boot.initial_profiles?.length) {
          setProfiles(boot.initial_profiles);
        }
        // Hydrate sidebar + active terminal immediately from disk+muxd snapshot on frame 1!
        if (boot.initial_sessions && boot.initial_sessions.length > 0) {
          ingestSessions(
            boot.initial_sessions,
            boot.initial_workspace_ordering ?? [],
            { silent: true }
          );
          setLoading(false);
        }

        // Reconcile against live `gato serve` + configured remote machines in
        // parallel without blocking first paint.
        const [sessionsRes, profilesRes, machinesRes] = await Promise.allSettled([
          gatoIpc.listSessions("all"),
          gatoIpc.listProfiles(),
          gatoIpc.listRemoteMachines(),
        ]);
        if (cancelled) return;

        if (machinesRes.status === "fulfilled") {
          applyRemoteMachines(machinesRes.value);
        }

        if (sessionsRes.status === "fulfilled") {
          const liveSessions = sessionsRes.value.sessions ?? [];
          ingestSessions(
            liveSessions,
            sessionsRes.value.workspace_ordering ?? [],
            { silent: true }
          );
          if (liveSessions.length > 0) {
            pruneStaleSessionViews(
              new Set(liveSessions.map((s) => s.id)),
              selectedSessionIdRef.current
            );
          }
          setDaemonRunning(true);
          setDaemonError(null);
        } else if (sessionsRes.status === "rejected") {
          setDaemonRunning(false);
          setDaemonError(formatError(sessionsRes.reason));
        }
        if (profilesRes.status === "fulfilled") {
          setProfiles(profilesRes.value);
        }
      } catch (err) {
        if (!cancelled) {
          setDaemonError(formatError(err));
        }
      } finally {
        if (!cancelled) {
          setLoading(false);
        }
      }
    }
    void init();
    return () => {
      cancelled = true;
    };
  }, [applyRemoteMachines, ingestSessions, tauri]);

  // Live Tauri push events + calm 2.5s visible fallback poll
  useEffect(() => {
    if (!tauri) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    const setupListeners = async () => {
      try {
        const [uSessions, uChat, uConfig, uRemoteMachines] = await Promise.all([
          gatoIpc.onSessionsChanged(() => {
            void refreshSessions();
          }),
          gatoIpc.onChatChanged(() => {
            setChatVersion((v) => v + 1);
            void refreshSessions();
          }),
          gatoIpc.onConfigChanged((ev) => {
            if (ev.theme) {
              setTheme(ev.theme);
            }
          }),
          gatoIpc.onRemoteMachinesChanged((machines) => {
            if (Array.isArray(machines)) {
              applyRemoteMachines(machines);
            } else {
              void refreshRemoteMachines();
            }
          }),
        ]);
        if (disposed) {
          uSessions();
          uChat();
          uConfig();
          uRemoteMachines();
          return;
        }
        unlisteners.push(uSessions, uChat, uConfig, uRemoteMachines);
      } catch {
        // Gracefully fall back to timer polling if Tauri event bridge is unavailable
      }
    };

    void setupListeners();

    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void refreshSessions();
      }
    }, POLL_INTERVAL_MS);

    const onVisibility = () => {
      if (document.visibilityState === "visible") {
        void refreshSessions();
      }
    };
    document.addEventListener("visibilitychange", onVisibility);

    return () => {
      disposed = true;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibility);
      for (const fn of unlisteners) {
        try {
          fn();
        } catch {
          // ignore
        }
      }
    };
  }, [applyRemoteMachines, refreshRemoteMachines, refreshSessions, tauri]);

  // Filter sessions by selected profile ("all" shows every profile)
  const profileSessions = useMemo(() => {
    if (!selectedProfile || selectedProfile === "all") return sessions;
    return sessions.filter((s) => s.profile === selectedProfile);
  }, [selectedProfile, sessions]);

  const selectedSession = useMemo(
    () => sessions.find((s) => s.id === selectedSessionId) ?? null,
    [selectedSessionId, sessions]
  );

  // Ref for keeping action callbacks referentially stable
  const selectedSessionRef = useRef<GatoSession | null>(selectedSession);
  selectedSessionRef.current = selectedSession;

  // Lazy cached Git quick status by scalar params (with shallow equality dedupe)
  const fetchGitStatusByParams = useCallback(
    async (
      sessionId: string,
      projectPath: string,
      baseBranch: string | undefined,
      includePr: boolean,
      ttlMs: number,
      force = false
    ) => {
      if (!tauri || !projectPath) return;
      const cacheKey = `${projectPath}::${baseBranch ?? ""}`;
      const cached = gitCacheRef.current.get(cacheKey);
      const now = Date.now();
      if (
        !force &&
        cached &&
        now - cached.fetchedAt < ttlMs &&
        (!includePr || cached.withPr)
      ) {
        setGitStatusBySessionId((prev) => {
          const cur = prev[sessionId];
          if (cur && gitQuickStatusEqual(cur, cached.status)) return prev;
          return { ...prev, [sessionId]: cached.status };
        });
        return;
      }

      if (gitInFlightRef.current.has(cacheKey)) return;
      gitInFlightRef.current.add(cacheKey);
      try {
        const status = await gatoIpc.getGitQuickStatus(
          projectPath,
          baseBranch,
          includePr
        );
        const existingCached = gitCacheRef.current.get(cacheKey);
        const stableStatus =
          existingCached && gitQuickStatusEqual(existingCached.status, status)
            ? existingCached.status
            : status;
        gitCacheRef.current.set(cacheKey, {
          status: stableStatus,
          fetchedAt: Date.now(),
          withPr: includePr,
        });
        setGitStatusBySessionId((prev) => {
          const cur = prev[sessionId];
          if (cur && gitQuickStatusEqual(cur, stableStatus)) return prev;
          return { ...prev, [sessionId]: stableStatus };
        });
      } catch {
        // Non-git folder or offline daemon — keep silent
      } finally {
        gitInFlightRef.current.delete(cacheKey);
      }
    },
    [tauri]
  );

  const refreshGitStatusForSelected = useCallback(
    async (force = false) => {
      const sel = selectedSessionRef.current;
      if (!sel || sel.ssh_host || !sel.project_path) return;
      await fetchGitStatusByParams(
        sel.id,
        sel.project_path,
        sel.base_branch_override ?? sel.base_branch ?? undefined,
        true,
        GIT_CACHE_TTL_MS,
        force
      );
    },
    [fetchGitStatusByParams]
  );

  // Key selected-session Git polling strictly on scalar ID/path/base/ssh so
  // unrelated session updates never tear down & restart the 15s interval.
  const selId = selectedSession?.id ?? null;
  const selPath = selectedSession?.project_path ?? "";
  const selBase =
    selectedSession?.base_branch_override ??
    selectedSession?.base_branch ??
    undefined;
  const selSsh = selectedSession?.ssh_host ?? null;

  useEffect(() => {
    if (!selId || selSsh || !selPath) return;
    // Defer initial git/PR lookup slightly so cold start & rapid session switches
    // keep 100% uncontested IPC/CPU bandwidth for `pty_attach` and first paint.
    const kickoffTimer = window.setTimeout(() => {
      void fetchGitStatusByParams(selId, selPath, selBase, true, GIT_CACHE_TTL_MS);
    }, 140);
    const interval = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void fetchGitStatusByParams(
          selId,
          selPath,
          selBase,
          true,
          GIT_CACHE_TTL_MS
        );
      }
    }, GIT_CACHE_TTL_MS);
    return () => {
      window.clearTimeout(kickoffTimer);
      window.clearInterval(interval);
    };
  }, [fetchGitStatusByParams, selBase, selId, selPath, selSsh]);

  // Lightly warm git stats (no PR lookup) for up to 6 active non-SSH sessions,
  // keyed strictly on scalar ID/path/base tuple so unchanged polls don't re-arm.
  const bgGitKey = useMemo(() => {
    const parts: string[] = [];
    for (const s of profileSessions) {
      if (
        !s.ssh_host &&
        !s.trashed_at &&
        !s.archived_at &&
        s.status !== "Stopped" &&
        s.id !== selectedSessionId &&
        s.project_path
      ) {
        parts.push(
          `${s.id}\0${s.project_path}\0${s.base_branch_override ?? s.base_branch ?? ""}`
        );
        if (parts.length >= 6) break;
      }
    }
    return parts.join("\n");
  }, [profileSessions, selectedSessionId]);

  useEffect(() => {
    if (!tauri || !bgGitKey) return;
    const targets = bgGitKey.split("\n").map((row) => {
      const [id, projectPath, base] = row.split("\0");
      return { id, projectPath, base: base || undefined };
    });

    let cancelled = false;
    const timer = window.setTimeout(() => {
      void (async () => {
        for (const t of targets) {
          if (cancelled) break;
          await fetchGitStatusByParams(
            t.id,
            t.projectPath,
            t.base,
            false,
            BACKGROUND_GIT_CACHE_TTL_MS
          );
        }
      })();
    }, 1200);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [bgGitKey, fetchGitStatusByParams, tauri]);

  const selectedGitStatus = useMemo(() => {
    if (!selId || selSsh) return null;
    return gitStatusBySessionId[selId] ?? null;
  }, [gitStatusBySessionId, selId, selSsh]);

  // Attention Queue (Waiting / Error / urgent / unread)
  const attentionSessions = useMemo(() => {
    const now = Date.now();
    return profileSessions
      .filter((s) => sessionNeedsAttention(s, now))
      .sort((a, b) => {
        const r = attentionRank(a) - attentionRank(b);
        if (r !== 0) return r;
        return sessionActivityMs(b) - sessionActivityMs(a);
      });
  }, [profileSessions]);

  const attentionSessionsRef = useRef<GatoSession[]>(attentionSessions);
  attentionSessionsRef.current = attentionSessions;

  const jumpToNextAttention = useCallback((): GatoSession | null => {
    const list = attentionSessionsRef.current;
    if (list.length === 0) {
      notify("All caught up — no sessions waiting for attention", "info");
      return null;
    }
    const currentId = selectedSessionIdRef.current;
    const currentIdx = list.findIndex((s) => s.id === currentId);
    const nextIdx = currentIdx >= 0 ? (currentIdx + 1) % list.length : 0;
    const target = list[nextIdx];
    selectSession(target.id);
    return target;
  }, [notify, selectSession]);

  // ==========================================================================
  // Session & Workspace Actions (all referentially stable)
  // ==========================================================================

  const toolForSessionId = useCallback((id: string): string | undefined => {
    return prevSessionsRef.current.find((s) => s.id === id)?.tool;
  }, []);

  const createSession = useCallback(
    async (payload: CreateSessionPayload): Promise<GatoSession | null> => {
      try {
        const created = await gatoIpc.createSession(payload);
        upsertSession(created);
        selectSession(created.id);
        notify(`Created "${created.title}"`, "success", created.tool);
        void refreshSessions();
        if (payload.ssh_host) {
          void refreshSshHosts();
        }
        return created;
      } catch (err) {
        notify(`Failed to create session: ${formatError(err)}`, "error", payload.tool);
        return null;
      }
    },
    [notify, refreshSessions, refreshSshHosts, selectSession, upsertSession]
  );

  const startSession = useCallback(
    async (id: string) => {
      const prevOverride = getLocalSessionMetaOverride(id);
      setLocalSessionMetaOverride(id, { hibernated: false });
      try {
        const updated = await gatoIpc.startSession(id);
        clearLocalSessionMetaHibernate(id);
        upsertSession(updated);
        notify(`Started "${updated.title}"`, "success", updated.tool);
      } catch (err) {
        restoreLocalSessionMetaOverride(id, prevOverride);
        notify(
          `Failed to start session: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const stopSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.stopSession(id);
        upsertSession(updated);
        notify(`Stopped "${updated.title}"`, "info", updated.tool);
      } catch (err) {
        notify(
          `Failed to stop session: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const renameSession = useCallback(
    async (id: string, title: string, renameBranch = false) => {
      try {
        const updated = await gatoIpc.renameSession(id, title, renameBranch);
        upsertSession(updated);
        notify(`Renamed to "${updated.title}"`, "success", updated.tool);
      } catch (err) {
        notify(`Rename failed: ${formatError(err)}`, "error", toolForSessionId(id));
        throw err;
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const archiveSession = useCallback(
    async (id: string, archived: boolean) => {
      try {
        const updated = await gatoIpc.archiveSession(id, archived, true);
        upsertSession(updated);
        notify(
          archived
            ? `Archived "${updated.title}"`
            : `Restored "${updated.title}" from archive`,
          "info",
          updated.tool
        );
      } catch (err) {
        notify(
          `Archive update failed: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const snoozeSession = useCallback(
    async (id: string, minutes: number | null) => {
      try {
        const updated = await gatoIpc.snoozeSession(id, minutes);
        upsertSession(updated);
        notify(
          minutes == null
            ? `Unsnoozed "${updated.title}"`
            : `Snoozed "${updated.title}" for ${minutes}m`,
          "info",
          updated.tool
        );
      } catch (err) {
        notify(`Snooze failed: ${formatError(err)}`, "error", toolForSessionId(id));
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const toggleUnread = useCallback(
    async (id: string, unread: boolean) => {
      try {
        const updated = await gatoIpc.toggleUnread(id, unread);
        upsertSession(updated);
      } catch (err) {
        notify(
          `Failed to update unread status: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const pinSession = useCallback(
    async (id: string, pinned: boolean) => {
      try {
        const updated = await gatoIpc.pinSession(id, pinned);
        upsertSession(updated);
        notify(
          pinned ? `Pinned "${updated.title}"` : `Unpinned "${updated.title}"`,
          "info",
          updated.tool
        );
      } catch (err) {
        notify(
          `Failed to update pin: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const setSessionColor = useCallback(
    async (id: string, color: string | null) => {
      try {
        const updated = await gatoIpc.setSessionColor(id, color);
        upsertSession(updated);
      } catch (err) {
        notify(
          `Failed to set color label: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const forkSession = useCallback(
    async (sourceId: string, title?: string): Promise<GatoSession | null> => {
      if (forkingSessionIdRef.current !== null) {
        return null;
      }
      forkingSessionIdRef.current = sourceId;
      setForkingSessionId(sourceId);
      try {
        const forked = await gatoIpc.forkSession(sourceId, title);
        upsertSession(forked);
        selectSession(forked.id);
        notify(`Forked into "${forked.title}"`, "success", forked.tool);
        void refreshSessions();
        return forked;
      } catch (err) {
        const detail = formatError(err).replace(/^Fork failed:\s*/i, "");
        notify(
          `Fork failed: ${detail}`,
          "error",
          toolForSessionId(sourceId)
        );
        return null;
      } finally {
        forkingSessionIdRef.current = null;
        setForkingSessionId(null);
      }
    },
    [notify, refreshSessions, selectSession, toolForSessionId, upsertSession]
  );

  const trashSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.trashSession(id, true);
        upsertSession(updated);
        notify(`Moved "${updated.title}" to Trash`, "info", updated.tool);
      } catch (err) {
        notify(
          `Failed to trash session: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId, upsertSession]
  );

  const restoreSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.restoreSession(id);
        upsertSession(updated);
        selectSession(updated.id);
        notify(`Restored "${updated.title}"`, "success", updated.tool);
      } catch (err) {
        notify(`Restore failed: ${formatError(err)}`, "error", toolForSessionId(id));
      }
    },
    [notify, selectSession, toolForSessionId, upsertSession]
  );

  const deleteSession = useCallback(
    async (id: string, options?: DeleteSessionOptions) => {
      const tool = toolForSessionId(id);
      try {
        await gatoIpc.deleteSession(id, options);
        setSessions((prev) => {
          const next = prev.filter((s) => s.id !== id);
          prevSessionsRef.current = next;
          return next;
        });
        removeSessionViewState(id);
        if (persistedSessionIdRef.current === id) {
          persistedSessionIdRef.current = null;
        }
        if (selectedSessionIdRef.current === id) {
          selectedSessionIdRef.current = null;
        }
        setSelectedSessionIdState((cur) => (cur === id ? null : cur));
        notify("Deleted session", "info", tool);
        void refreshSessions();
      } catch (err) {
        notify(`Delete failed: ${formatError(err)}`, "error", tool);
      }
    },
    [notify, refreshSessions, toolForSessionId]
  );

  const openExternal = useCallback(
    async (pathOrUrl: string, target: ExternalOpenTarget) => {
      try {
        await gatoIpc.openExternal(pathOrUrl, target);
      } catch (err) {
        notify(`Could not open in ${target}: ${formatError(err)}`, "error");
      }
    },
    [notify]
  );

  const setThemePreview = useCallback(
    async (name: string, persist = true) => {
      try {
        const nextTheme = await gatoIpc.setThemePreview(name, persist);
        setTheme(nextTheme);
        if (persist) {
          notify(`Switched theme to ${nextTheme.name}`, "success");
        }
      } catch (err) {
        if (persist) {
          notify(`Failed to switch theme: ${formatError(err)}`, "error");
        }
      }
    },
    [notify]
  );

  const sendSessionInput = useCallback(
    async (id: string, message: string, revive = true) => {
      try {
        await gatoIpc.sendSessionInput(id, message, revive);
        if (revive) {
          clearLocalSessionMetaHibernate(id);
        }
      } catch (err) {
        notify(
          `Failed to send input: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId]
  );

  const connectRemoteMachine = useCallback(
    async (
      host: string,
      label?: string,
      autoConnect?: boolean
    ): Promise<RemoteMachineStatus | null> => {
      const trimmed = host.trim();
      if (!trimmed) return null;
      if (!tauri) {
        notify("Remote machines require the Gato Desktop app runtime", "error");
        return null;
      }

      const previousEntry =
        remoteMachinesRef.current.find((m) => m.host === trimmed) ?? null;

      // Optimistically show connecting indicator while SSH tunnel bootstraps
      setRemoteMachines((prev) => {
        const idx = prev.findIndex((m) => m.host === trimmed);
        if (idx >= 0) {
          const next = prev.slice();
          next[idx] = { ...next[idx], status: "connecting", error: null };
          return remoteMachinesEqual(prev, next) ? prev : next;
        }
        return [
          ...prev,
          {
            host: trimmed,
            label: label?.trim() || trimmed,
            auto_connect: autoConnect ?? true,
            status: "connecting",
            mode: "none",
            session_count: 0,
            error: null,
          },
        ];
      });
      try {
        const status = await gatoIpc.connectRemoteMachine(
          trimmed,
          label,
          autoConnect
        );
        const [refreshed] = await Promise.all([
          refreshRemoteMachinesInternal(),
          refreshSessions(),
        ]);
        if (!refreshed) {
          setRemoteMachines((prev) => {
            const idx = prev.findIndex((m) => m.host === status.host);
            const next =
              idx >= 0
                ? prev.map((m, i) => (i === idx ? status : m))
                : [...prev, status];
            return remoteMachinesEqual(prev, next) ? prev : next;
          });
        }
        if (status.status === "connected") {
          const countLabel =
            status.session_count === 1
              ? "1 session"
              : `${status.session_count} sessions`;
          notify(
            `Connected to ${status.label || status.host} (${countLabel} synced)`,
            "success"
          );
        } else {
          notify(
            `Failed to connect to ${status.label || status.host}: ${status.error || "Connection failed"}`,
            "error"
          );
        }
        return status;
      } catch (err) {
        const errMsg = formatError(err);
        const refreshed = await refreshRemoteMachinesInternal();
        if (!refreshed) {
          setRemoteMachines((prev) => {
            if (!previousEntry) {
              const next = prev.filter((m) => m.host !== trimmed);
              return remoteMachinesEqual(prev, next) ? prev : next;
            }
            const next = prev.map((m) =>
              m.host === trimmed
                ? {
                    ...previousEntry,
                    status: "error",
                    error: errMsg,
                  }
                : m
            );
            return remoteMachinesEqual(prev, next) ? prev : next;
          });
        }
        notify(`Failed to connect to ${trimmed}: ${errMsg}`, "error");
        return null;
      }
    },
    [notify, refreshRemoteMachinesInternal, refreshSessions, tauri]
  );

  const disconnectRemoteMachine = useCallback(
    async (host: string) => {
      try {
        const status = await gatoIpc.disconnectRemoteMachine(host);
        await Promise.all([refreshRemoteMachinesInternal(), refreshSessions()]);
        notify(`Disconnected from ${status.label || host}`, "info");
      } catch (err) {
        notify(`Failed to disconnect ${host}: ${formatError(err)}`, "error");
      }
    },
    [notify, refreshRemoteMachinesInternal, refreshSessions]
  );

  const removeRemoteMachine = useCallback(
    async (host: string) => {
      try {
        const next = await gatoIpc.removeRemoteMachine(host);
        applyRemoteMachines(next);
        await refreshSessions();
        notify(`Removed remote machine ${host}`, "info");
      } catch (err) {
        notify(`Failed to remove ${host}: ${formatError(err)}`, "error");
      }
    },
    [applyRemoteMachines, notify, refreshSessions]
  );

  const setRemoteMachineAutoConnect = useCallback(
    async (host: string, autoConnect: boolean) => {
      try {
        const status = await gatoIpc.setRemoteMachineAutoConnect(
          host,
          autoConnect
        );
        setRemoteMachines((prev) => {
          const next = prev.map((m) => (m.host === status.host ? status : m));
          return remoteMachinesEqual(prev, next) ? prev : next;
        });
      } catch (err) {
        notify(
          `Failed to update auto-connect for ${host}: ${formatError(err)}`,
          "error"
        );
      }
    },
    [notify]
  );

  const syncRemoteMachines = useCallback(async () => {
    try {
      const next = await gatoIpc.syncRemoteMachines();
      applyRemoteMachines(next);
      await refreshSessions();
      const connected = next.filter((m) => m.status === "connected");
      const total = connected.reduce((acc, m) => acc + m.session_count, 0);
      notify(
        connected.length > 0
          ? `Synced ${total} session${total === 1 ? "" : "s"} from ${connected.length} machine${connected.length === 1 ? "" : "s"}`
          : "Remote machines synced",
        "info"
      );
    } catch (err) {
      notify(`Failed to sync remote machines: ${formatError(err)}`, "error");
    }
  }, [applyRemoteMachines, notify, refreshSessions]);

  const openTerminal = useCallback(
    async (id: string) => {
      try {
        await gatoIpc.openTerminal(id, 0);
      } catch (err) {
        notify(
          `Failed to open terminal: ${formatError(err)}`,
          "error",
          toolForSessionId(id)
        );
      }
    },
    [notify, toolForSessionId]
  );

  return {
    isTauri: tauri,
    loading,
    platform,
    daemonRunning,
    daemonError,
    bootstrapInfo,
    theme,
    availableThemes,
    profiles,
    agents,
    sshHosts,
    remoteSshTools,
    remoteMachines,
    sessions,
    profileSessions,
    workspaceOrdering,
    selectedProfile,
    setSelectedProfile,
    selectedSessionId,
    selectedSession,
    selectSession,
    attentionSessions,
    jumpToNextAttention,
    runningSinceById,
    selectedGitStatus,
    gitStatusBySessionId,
    refreshGitStatusForSelected,
    detectedPortsBySession,
    recordDetectedPort,
    chatVersion,
    toasts,
    notify,
    dismissToast,
    ensureCreationMetadata,
    refreshSessions,
    refreshSshHosts,
    refreshRemoteMachines,
    connectRemoteMachine,
    disconnectRemoteMachine,
    removeRemoteMachine,
    setRemoteMachineAutoConnect,
    syncRemoteMachines,
    createSession,
    startSession,
    stopSession,
    renameSession,
    archiveSession,
    snoozeSession,
    toggleUnread,
    pinSession,
    setSessionColor,
    forkingSessionId,
    forkSession,
    trashSession,
    restoreSession,
    deleteSession,
    openExternal,
    setThemePreview,
    sendSessionInput,
    openTerminal,
  };
}
