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
  type SessionStatus,
  type SshHostEntry,
  type ThemePalette,
  type ThemeSummary,
} from "../lib/ipc";
import { applyThemeToDocument, DEFAULT_THEME } from "../lib/theme";
import type { ToastMessage, ToastTone } from "../lib/uiTypes";

const POLL_INTERVAL_MS = 2500;
const GIT_CACHE_TTL_MS = 15_000;
const BACKGROUND_GIT_CACHE_TTL_MS = 25_000;
const MAX_DETECTED_PORTS_PER_SESSION = 6;
const SELECTED_SESSION_STORAGE_KEY = "gato.desktop.selectedSessionId";
const SELECTED_PROFILE_STORAGE_KEY = "gato.desktop.selectedProfile";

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

/** Allocation-free structural equality check so unchanged 2.5s polls reuse object identity. */
function sessionEqual(a: GatoSession, b: GatoSession): boolean {
  if (a === b) return true;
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
    a.chat_active !== b.chat_active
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
  notify: (message: string, tone?: ToastTone) => void;
  dismissToast: (id: number) => void;

  // Refresh & lifecycle operations
  ensureCreationMetadata: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  refreshSshHosts: () => Promise<void>;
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

  const [theme, setTheme] = useState<ThemePalette>(DEFAULT_THEME);
  const [availableThemes, setAvailableThemes] = useState<ThemeSummary[]>([]);
  const [profiles, setProfiles] = useState<ProfileInfo[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [sshHosts, setSshHosts] = useState<SshHostEntry[]>([]);
  const [remoteSshTools, setRemoteSshTools] = useState<string[]>([
    "claude",
    "codex",
    "gemini",
    "opencode",
    "shell",
  ]);

  const [sessions, setSessions] = useState<GatoSession[]>([]);
  const [workspaceOrdering, setWorkspaceOrdering] = useState<string[]>([]);
  const [selectedProfile, setSelectedProfileState] = useState<string>(() => {
    try {
      return localStorage.getItem(SELECTED_PROFILE_STORAGE_KEY) ?? "all";
    } catch {
      return "all";
    }
  });
  const [selectedSessionId, setSelectedSessionIdState] = useState<
    string | null
  >(() => {
    try {
      return localStorage.getItem(SELECTED_SESSION_STORAGE_KEY);
    } catch {
      return null;
    }
  });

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
  const prevStatusByIdRef = useRef<Map<string, SessionStatus>>(new Map());
  const prevSessionsRef = useRef<GatoSession[]>([]);
  const prevOrderingRef = useRef<string[]>([]);
  const hasHydratedSessionsRef = useRef(false);
  const gitCacheRef = useRef<Map<string, GitCacheEntry>>(new Map());
  const gitInFlightRef = useRef<Set<string>>(new Set());
  const fetchInFlightRef = useRef(false);
  const creationMetadataLoadedRef = useRef(false);
  const creationMetadataInFlightRef = useRef<Promise<void> | null>(null);

  // Apply theme to document whenever it changes
  useEffect(() => {
    applyThemeToDocument(theme);
  }, [theme]);

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const notify = useCallback(
    (message: string, tone: ToastTone = "info") => {
      const id = toastSeqRef.current++;
      setToasts((prev) => [...prev.slice(-3), { id, message, tone }]);
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, tone === "error" ? 4800 : 2800);
    },
    []
  );

  const setSelectedProfile = useCallback((profile: string) => {
    setSelectedProfileState(profile);
    try {
      localStorage.setItem(SELECTED_PROFILE_STORAGE_KEY, profile);
    } catch {
      // ignore storage errors
    }
  }, []);

  const selectSession = useCallback((id: string | null) => {
    setSelectedSessionIdState(id);
    try {
      if (id) {
        localStorage.setItem(SELECTED_SESSION_STORAGE_KEY, id);
      } else {
        localStorage.removeItem(SELECTED_SESSION_STORAGE_KEY);
      }
    } catch {
      // ignore storage errors
    }
  }, []);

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
    (nextSessions: GatoSession[], ordering: string[]) => {
      const now = Date.now();
      const prevMap = prevStatusByIdRef.current;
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

      // Detect Running -> Waiting | Idle | Error transitions while window is unfocused
      if (
        hydrated &&
        tauri &&
        typeof document !== "undefined" &&
        !document.hasFocus()
      ) {
        for (const s of reconciled) {
          const prevStatus = prevMap.get(s.id);
          if (
            prevStatus === "Running" &&
            (s.status === "Waiting" ||
              s.status === "Idle" ||
              s.status === "Error")
          ) {
            const loc = s.ssh_host
              ? `ssh:${s.ssh_host}`
              : s.branch || basename(s.project_path);
            const title =
              s.status === "Waiting"
                ? `${s.title} is waiting for input`
                : s.status === "Error"
                  ? `${s.title} encountered an error`
                  : `${s.title} finished`;
            const body =
              s.status === "Error" && s.last_error
                ? s.last_error
                : `${s.tool} · ${loc}`;
            void gatoIpc.sendNativeNotification(title, body).catch(() => {});
          }
        }
      }

      if (sessionsChanged || !hydrated) {
        const nextStatusMap = new Map<string, SessionStatus>();
        for (const s of reconciled) {
          nextStatusMap.set(s.id, s.status);
        }
        prevStatusByIdRef.current = nextStatusMap;
        prevSessionsRef.current = reconciled;
        hasHydratedSessionsRef.current = true;
        setSessions(reconciled);
      }

      if (orderingChanged) {
        prevOrderingRef.current = ordering;
        setWorkspaceOrdering(ordering);
      }

      // Keep selection valid; auto-pick first live session if saved selection vanished
      setSelectedSessionIdState((current) => {
        if (current && reconciled.some((s) => s.id === current)) {
          return current;
        }
        const firstLive = reconciled.find(
          (s) => !s.trashed_at && !s.archived_at
        );
        return firstLive?.id ?? reconciled[0]?.id ?? null;
      });
    },
    [tauri]
  );

  const refreshSessions = useCallback(async () => {
    if (!tauri || fetchInFlightRef.current) return;
    fetchInFlightRef.current = true;
    try {
      const env = await gatoIpc.listSessions("all");
      ingestSessions(env.sessions ?? [], env.workspace_ordering ?? []);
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

  // Initial bootstrap & lean catalog hydration (agents & SSH hosts deferred)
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

        const [sessionsRes, profilesRes] = await Promise.allSettled([
          gatoIpc.listSessions("all"),
          gatoIpc.listProfiles(),
        ]);
        if (cancelled) return;

        if (sessionsRes.status === "fulfilled") {
          ingestSessions(
            sessionsRes.value.sessions ?? [],
            sessionsRes.value.workspace_ordering ?? []
          );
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
  }, [ingestSessions, tauri]);

  // Live Tauri push events + calm 2.5s visible fallback poll
  useEffect(() => {
    if (!tauri) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    const setupListeners = async () => {
      try {
        const [uSessions, uChat, uConfig] = await Promise.all([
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
        ]);
        if (disposed) {
          uSessions();
          uChat();
          uConfig();
          return;
        }
        unlisteners.push(uSessions, uChat, uConfig);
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
  }, [refreshSessions, tauri]);

  // Filter sessions by selected profile ("all" shows every profile)
  const profileSessions = useMemo(() => {
    if (!selectedProfile || selectedProfile === "all") return sessions;
    return sessions.filter((s) => s.profile === selectedProfile);
  }, [selectedProfile, sessions]);

  const selectedSession = useMemo(
    () => sessions.find((s) => s.id === selectedSessionId) ?? null,
    [selectedSessionId, sessions]
  );

  // Refs for keeping action callbacks referentially stable
  const selectedSessionRef = useRef<GatoSession | null>(selectedSession);
  selectedSessionRef.current = selectedSession;
  const selectedSessionIdRef = useRef<string | null>(selectedSessionId);
  selectedSessionIdRef.current = selectedSessionId;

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
    void fetchGitStatusByParams(selId, selPath, selBase, true, GIT_CACHE_TTL_MS);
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
    return () => window.clearInterval(interval);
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
    }, 350);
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
      prevStatusByIdRef.current.set(updated.id, updated.status);
      return next;
    });
  }, []);

  // ==========================================================================
  // Session & Workspace Actions (all referentially stable)
  // ==========================================================================

  const createSession = useCallback(
    async (payload: CreateSessionPayload): Promise<GatoSession | null> => {
      try {
        const created = await gatoIpc.createSession(payload);
        upsertSession(created);
        selectSession(created.id);
        notify(`Created "${created.title}"`, "success");
        void refreshSessions();
        if (payload.ssh_host) {
          void refreshSshHosts();
        }
        return created;
      } catch (err) {
        notify(`Failed to create session: ${formatError(err)}`, "error");
        return null;
      }
    },
    [notify, refreshSessions, refreshSshHosts, selectSession, upsertSession]
  );

  const startSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.startSession(id);
        upsertSession(updated);
        notify(`Started "${updated.title}"`, "success");
      } catch (err) {
        notify(`Failed to start session: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const stopSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.stopSession(id);
        upsertSession(updated);
        notify(`Stopped "${updated.title}"`, "info");
      } catch (err) {
        notify(`Failed to stop session: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const renameSession = useCallback(
    async (id: string, title: string, renameBranch = false) => {
      try {
        const updated = await gatoIpc.renameSession(id, title, renameBranch);
        upsertSession(updated);
        notify(`Renamed to "${updated.title}"`, "success");
      } catch (err) {
        notify(`Rename failed: ${formatError(err)}`, "error");
        throw err;
      }
    },
    [notify, upsertSession]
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
          "info"
        );
      } catch (err) {
        notify(`Archive update failed: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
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
          "info"
        );
      } catch (err) {
        notify(`Snooze failed: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const toggleUnread = useCallback(
    async (id: string, unread: boolean) => {
      try {
        const updated = await gatoIpc.toggleUnread(id, unread);
        upsertSession(updated);
      } catch (err) {
        notify(`Failed to update unread status: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const pinSession = useCallback(
    async (id: string, pinned: boolean) => {
      try {
        const updated = await gatoIpc.pinSession(id, pinned);
        upsertSession(updated);
        notify(
          pinned ? `Pinned "${updated.title}"` : `Unpinned "${updated.title}"`,
          "info"
        );
      } catch (err) {
        notify(`Failed to update pin: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const setSessionColor = useCallback(
    async (id: string, color: string | null) => {
      try {
        const updated = await gatoIpc.setSessionColor(id, color);
        upsertSession(updated);
      } catch (err) {
        notify(`Failed to set color label: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const forkSession = useCallback(
    async (sourceId: string, title?: string): Promise<GatoSession | null> => {
      try {
        const forked = await gatoIpc.forkSession(sourceId, title);
        upsertSession(forked);
        selectSession(forked.id);
        notify(`Forked into "${forked.title}"`, "success");
        void refreshSessions();
        return forked;
      } catch (err) {
        notify(`Fork failed: ${formatError(err)}`, "error");
        return null;
      }
    },
    [notify, refreshSessions, selectSession, upsertSession]
  );

  const trashSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.trashSession(id, true);
        upsertSession(updated);
        notify(`Moved "${updated.title}" to Trash`, "info");
      } catch (err) {
        notify(`Failed to trash session: ${formatError(err)}`, "error");
      }
    },
    [notify, upsertSession]
  );

  const restoreSession = useCallback(
    async (id: string) => {
      try {
        const updated = await gatoIpc.restoreSession(id);
        upsertSession(updated);
        selectSession(updated.id);
        notify(`Restored "${updated.title}"`, "success");
      } catch (err) {
        notify(`Restore failed: ${formatError(err)}`, "error");
      }
    },
    [notify, selectSession, upsertSession]
  );

  const deleteSession = useCallback(
    async (id: string, options?: DeleteSessionOptions) => {
      try {
        await gatoIpc.deleteSession(id, options);
        setSessions((prev) => {
          const next = prev.filter((s) => s.id !== id);
          prevSessionsRef.current = next;
          return next;
        });
        setSelectedSessionIdState((cur) => (cur === id ? null : cur));
        notify("Deleted session", "info");
        void refreshSessions();
      } catch (err) {
        notify(`Delete failed: ${formatError(err)}`, "error");
      }
    },
    [notify, refreshSessions]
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
      } catch (err) {
        notify(`Failed to send input: ${formatError(err)}`, "error");
      }
    },
    [notify]
  );

  const openTerminal = useCallback(
    async (id: string) => {
      try {
        await gatoIpc.openTerminal(id, 0);
      } catch (err) {
        notify(`Failed to open terminal: ${formatError(err)}`, "error");
      }
    },
    [notify]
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
    createSession,
    startSession,
    stopSession,
    renameSession,
    archiveSession,
    snoozeSession,
    toggleUnread,
    pinSession,
    setSessionColor,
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
