/**
 * Versioned workspace continuity persistence for Gato Desktop.
 *
 * Persists full workspace state in `localStorage["gato.desktop.workspace-state.v1"]`:
 * - Active `selectedSessionId` and `selectedProfile`
 * - Bounded LRU (max 60 records) of per-session view state:
 *   `primaryTab`, `secondaryTab`, `splitOpen`, `splitRatio`,
 *   `previewFilePath`, `localhostUrl`
 * - Global layout: `sidebarWidth`, `sidebarCollapsed`, `chatDrawerOpen`
 *
 * Migration & hydration invariants:
 * - Seamlessly migrates existing legacy keys (`SELECTED_SESSION_STORAGE_KEY`,
 *   `SELECTED_PROFILE_STORAGE_KEY`, `SIDEBAR_WIDTH_KEY`, `SIDEBAR_COLLAPSED_KEY`,
 *   `SPLIT_OPEN_KEY`, `SPLIT_RATIO_STORAGE_KEY`) on first load and keeps them
 *   in sync on writes.
 * - Never overwrites a persisted `selectedSessionId` during initial empty-session
 *   hydration before disk/daemon sessions finish loading.
 */

import type { SplitRightTab, StageTab } from "./uiTypes";

export const WORKSPACE_STATE_STORAGE_KEY = "gato.desktop.workspace-state.v1";
export const WORKSPACE_STATE_VERSION = 1 as const;
export const MAX_SAVED_SESSION_VIEWS = 60;

// Legacy localStorage keys migrated & kept in sync for seamless upgrades
export const LEGACY_SELECTED_SESSION_KEY = "gato.desktop.selectedSessionId";
export const LEGACY_SELECTED_PROFILE_KEY = "gato.desktop.selectedProfile";
export const LEGACY_SIDEBAR_WIDTH_KEY = "gato.desktop.sidebarWidth";
export const LEGACY_SIDEBAR_COLLAPSED_KEY = "gato.desktop.sidebarCollapsed";
export const LEGACY_SPLIT_OPEN_KEY = "gato.desktop.splitOpen";
export const LEGACY_SPLIT_RATIO_KEY = "gato-desktop:split-ratio";

// Layout bounds (matching App.tsx & MainStage.tsx)
export const MIN_SIDEBAR_WIDTH = 224;
export const MAX_SIDEBAR_WIDTH = 440;
export const DEFAULT_SIDEBAR_WIDTH = 276;

export const MIN_SPLIT_RATIO = 0.28;
export const MAX_SPLIT_RATIO = 0.76;
export const DEFAULT_SPLIT_RATIO = 0.56;

const MAX_STRING_FIELD_LEN = 2048;

const STAGE_TAB_SET: ReadonlySet<StageTab> = new Set([
  "chat",
  "agent",
  "terminal",
  "lazygit",
  "diff",
  "files",
  "preview",
]);

const SPLIT_RIGHT_TAB_SET: ReadonlySet<SplitRightTab> = new Set([
  "agent",
  "chat",
  "terminal",
  "lazygit",
  "diff",
  "files",
  "preview",
]);

const TAB_ALIASES: Record<string, StageTab> = {
  raw: "agent",
  shell: "terminal",
  file: "files",
  localhost: "preview",
};

export interface SessionViewState {
  primaryTab: StageTab;
  secondaryTab: SplitRightTab;
  splitOpen: boolean;
  splitRatio: number;
  previewFilePath: string | null;
  localhostUrl: string | null;
  updatedAt: number;
}

export interface GlobalLayoutState {
  sidebarWidth: number;
  sidebarCollapsed: boolean;
  chatDrawerOpen: boolean;
}

export interface WorkspaceState {
  version: typeof WORKSPACE_STATE_VERSION;
  /**
   * One-time upgrade marker: older v1 persisted states that defaulted to
   * `primaryTab: "agent"` are migrated once to `"chat"` on first load, while
   * any subsequent explicit switch back to `"agent"` (Raw PTY) is preserved.
   */
  chatDefaultMigrated?: boolean;
  selectedSessionId: string | null;
  selectedProfile: string;
  layout: GlobalLayoutState;
  defaultSplitOpen: boolean;
  defaultSplitRatio: number;
  sessions: Record<string, SessionViewState>;
}

export type SessionViewPatch = Partial<Omit<SessionViewState, "updatedAt">>;
export type GlobalLayoutPatch = Partial<GlobalLayoutState>;

export const DEFAULT_GLOBAL_LAYOUT: GlobalLayoutState = {
  sidebarWidth: DEFAULT_SIDEBAR_WIDTH,
  sidebarCollapsed: false,
  chatDrawerOpen: false,
};

export const DEFAULT_SESSION_VIEW_STATE: SessionViewState = {
  primaryTab: "chat",
  secondaryTab: "terminal",
  splitOpen: false,
  splitRatio: DEFAULT_SPLIT_RATIO,
  previewFilePath: null,
  localhostUrl: null,
  updatedAt: 0,
};

export function createDefaultSessionViewState(
  overrides?: Partial<SessionViewState>
): SessionViewState {
  return {
    ...DEFAULT_SESSION_VIEW_STATE,
    ...overrides,
  };
}

export function createDefaultWorkspaceState(): WorkspaceState {
  return {
    version: WORKSPACE_STATE_VERSION,
    chatDefaultMigrated: true,
    selectedSessionId: null,
    selectedProfile: "all",
    layout: { ...DEFAULT_GLOBAL_LAYOUT },
    defaultSplitOpen: false,
    defaultSplitRatio: DEFAULT_SPLIT_RATIO,
    sessions: {},
  };
}

function getDefaultStorage(): Storage | null {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      return window.localStorage;
    }
  } catch {
    // Restricted WebView or SSR environment
  }
  return null;
}

function resolveStorage(storage?: Storage | null): Storage | null {
  if (storage !== undefined) return storage;
  return getDefaultStorage();
}

export function clampSidebarWidth(raw: unknown): number {
  const num = typeof raw === "number" ? raw : Number(raw);
  if (!Number.isFinite(num) || num <= 0) {
    return DEFAULT_SIDEBAR_WIDTH;
  }
  return Math.round(Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, num)));
}

export function clampSplitRatio(raw: unknown): number {
  const num = typeof raw === "number" ? raw : Number.parseFloat(String(raw ?? ""));
  if (!Number.isFinite(num)) {
    return DEFAULT_SPLIT_RATIO;
  }
  const clamped = Math.max(MIN_SPLIT_RATIO, Math.min(MAX_SPLIT_RATIO, num));
  return Math.round(clamped * 10000) / 10000;
}

export function normalizeStageTab(raw: unknown, fallback: StageTab = "chat"): StageTab {
  if (typeof raw !== "string") return fallback;
  const cleaned = raw.trim().toLowerCase();
  if (cleaned in TAB_ALIASES) {
    return TAB_ALIASES[cleaned]!;
  }
  if (STAGE_TAB_SET.has(cleaned as StageTab)) {
    return cleaned as StageTab;
  }
  return fallback;
}

export function normalizeSplitRightTab(
  raw: unknown,
  fallback: SplitRightTab = "terminal"
): SplitRightTab {
  if (typeof raw !== "string") return fallback;
  const cleaned = raw.trim().toLowerCase();
  const mapped = cleaned in TAB_ALIASES ? TAB_ALIASES[cleaned]! : cleaned;
  if (SPLIT_RIGHT_TAB_SET.has(mapped as SplitRightTab)) {
    return mapped as SplitRightTab;
  }
  return fallback;
}

export function sanitizeSessionId(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 256 || trimmed.includes("\0")) {
    return null;
  }
  return trimmed;
}

export function sanitizeProfile(raw: unknown): string {
  if (typeof raw !== "string") return "all";
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 128 || trimmed.includes("\0")) {
    return "all";
  }
  return trimmed;
}

export function sanitizePreviewFilePath(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_STRING_FIELD_LEN || trimmed.includes("\0")) {
    return null;
  }
  return trimmed;
}

export function sanitizeLocalhostUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_STRING_FIELD_LEN || trimmed.includes("\0")) {
    return null;
  }
  if (!/^https?:\/\//i.test(trimmed)) {
    return null;
  }
  return trimmed;
}

function normalizeTimestamp(raw: unknown): number {
  if (typeof raw === "number" && Number.isFinite(raw) && raw >= 0) {
    return Math.floor(raw);
  }
  return 0;
}

export function normalizeSessionViewState(
  raw: unknown,
  fallbackSplitRatio: number = DEFAULT_SPLIT_RATIO
): SessionViewState {
  const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const splitOpen = typeof obj.splitOpen === "boolean" ? obj.splitOpen : false;
  return {
    primaryTab: normalizeStageTab(obj.primaryTab, "chat"),
    secondaryTab: normalizeSplitRightTab(obj.secondaryTab, "terminal"),
    splitOpen,
    splitRatio:
      obj.splitRatio !== undefined
        ? clampSplitRatio(obj.splitRatio)
        : clampSplitRatio(fallbackSplitRatio),
    previewFilePath: sanitizePreviewFilePath(obj.previewFilePath),
    localhostUrl: sanitizeLocalhostUrl(obj.localhostUrl),
    updatedAt: normalizeTimestamp(obj.updatedAt),
  };
}

/**
 * Enforce bounded LRU retention (default 60 sessions), ordering newest `updatedAt`
 * first and always preserving any pinned session IDs if present.
 */
export function pruneSessionViews(
  sessions: Record<string, SessionViewState>,
  maxEntries: number = MAX_SAVED_SESSION_VIEWS,
  pinnedSessionIds: string | null | ReadonlyArray<string | null | undefined> = null
): Record<string, SessionViewState> {
  const keys = Object.keys(sessions);
  if (keys.length <= maxEntries) {
    return sessions;
  }
  const cap = Math.max(0, maxEntries);
  if (cap === 0) return {};

  const pinnedSet = new Set<string>();
  if (typeof pinnedSessionIds === "string") {
    if (pinnedSessionIds) pinnedSet.add(pinnedSessionIds);
  } else if (Array.isArray(pinnedSessionIds)) {
    for (const id of pinnedSessionIds) {
      if (id) pinnedSet.add(id);
    }
  }

  const sorted = keys.sort((a, b) => {
    const aPinned = pinnedSet.has(a);
    const bPinned = pinnedSet.has(b);
    if (aPinned && !bPinned) return -1;
    if (bPinned && !aPinned) return 1;
    const diff = (sessions[b]?.updatedAt ?? 0) - (sessions[a]?.updatedAt ?? 0);
    if (diff !== 0) return diff;
    return a.localeCompare(b);
  });

  const kept: Record<string, SessionViewState> = {};
  for (let i = 0; i < Math.min(cap, sorted.length); i += 1) {
    const id = sorted[i]!;
    kept[id] = sessions[id]!;
  }
  return kept;
}

export function normalizeWorkspaceState(raw: unknown): WorkspaceState {
  if (!raw || typeof raw !== "object") {
    return createDefaultWorkspaceState();
  }
  const obj = raw as Record<string, unknown>;
  const rawLayout =
    obj.layout && typeof obj.layout === "object"
      ? (obj.layout as Record<string, unknown>)
      : {};

  const selectedSessionId = sanitizeSessionId(obj.selectedSessionId);
  const selectedProfile = sanitizeProfile(obj.selectedProfile);
  const defaultSplitOpen =
    typeof obj.defaultSplitOpen === "boolean" ? obj.defaultSplitOpen : false;
  const defaultSplitRatio = clampSplitRatio(obj.defaultSplitRatio);
  const needsChatDefaultMigration = obj.chatDefaultMigrated !== true;

  const layout: GlobalLayoutState = {
    sidebarWidth: clampSidebarWidth(rawLayout.sidebarWidth),
    sidebarCollapsed:
      typeof rawLayout.sidebarCollapsed === "boolean"
        ? rawLayout.sidebarCollapsed
        : false,
    chatDrawerOpen:
      typeof rawLayout.chatDrawerOpen === "boolean" ? rawLayout.chatDrawerOpen : false,
  };

  const sessions: Record<string, SessionViewState> = {};
  if (obj.sessions && typeof obj.sessions === "object" && !Array.isArray(obj.sessions)) {
    for (const [rawId, view] of Object.entries(obj.sessions as Record<string, unknown>)) {
      const id = sanitizeSessionId(rawId);
      if (!id) continue;
      const normalizedView = normalizeSessionViewState(view, defaultSplitRatio);
      if (needsChatDefaultMigration && normalizedView.primaryTab === "agent") {
        // One-time upgrade: migrate legacy `"agent"` default to modern `"chat"`.
        // If the user previously had `Agent | Chat` split, flip secondary to `"agent"` (`Chat | Raw PTY`).
        sessions[id] = {
          ...normalizedView,
          primaryTab: "chat",
          secondaryTab:
            normalizedView.secondaryTab === "chat"
              ? "agent"
              : normalizedView.secondaryTab,
        };
      } else {
        sessions[id] = normalizedView;
      }
    }
  }

  return {
    version: WORKSPACE_STATE_VERSION,
    chatDefaultMigrated: true,
    selectedSessionId,
    selectedProfile,
    layout,
    defaultSplitOpen,
    defaultSplitRatio,
    sessions: pruneSessionViews(sessions, MAX_SAVED_SESSION_VIEWS, selectedSessionId),
  };
}

function readLegacyWorkspaceState(storage: Storage): {
  state: WorkspaceState;
  hadLegacyData: boolean;
} {
  let hadLegacyData = false;
  const safeGet = (key: string): string | null => {
    try {
      const val = storage.getItem(key);
      if (val !== null) hadLegacyData = true;
      return val;
    } catch {
      return null;
    }
  };

  const selectedSessionId = sanitizeSessionId(safeGet(LEGACY_SELECTED_SESSION_KEY));
  const rawProfile = safeGet(LEGACY_SELECTED_PROFILE_KEY);
  const selectedProfile = rawProfile !== null ? sanitizeProfile(rawProfile) : "all";

  const rawWidth = safeGet(LEGACY_SIDEBAR_WIDTH_KEY);
  const sidebarWidth =
    rawWidth !== null ? clampSidebarWidth(Number(rawWidth)) : DEFAULT_SIDEBAR_WIDTH;
  const sidebarCollapsed = safeGet(LEGACY_SIDEBAR_COLLAPSED_KEY) === "true";

  const splitOpen = safeGet(LEGACY_SPLIT_OPEN_KEY) === "true";
  const rawRatio = safeGet(LEGACY_SPLIT_RATIO_KEY);
  const splitRatio = rawRatio !== null ? clampSplitRatio(rawRatio) : DEFAULT_SPLIT_RATIO;

  const sessions: Record<string, SessionViewState> = {};
  if (selectedSessionId && (splitOpen || splitRatio !== DEFAULT_SPLIT_RATIO)) {
    sessions[selectedSessionId] = createDefaultSessionViewState({
      splitOpen,
      splitRatio,
      updatedAt: Date.now(),
    });
  }

  return {
    hadLegacyData,
    state: {
      version: WORKSPACE_STATE_VERSION,
      chatDefaultMigrated: true,
      selectedSessionId,
      selectedProfile,
      layout: {
        sidebarWidth,
        sidebarCollapsed,
        chatDrawerOpen: false,
      },
      defaultSplitOpen: splitOpen,
      defaultSplitRatio: splitRatio,
      sessions,
    },
  };
}

function syncLegacyKeys(state: WorkspaceState, storage: Storage): void {
  try {
    if (state.selectedSessionId) {
      storage.setItem(LEGACY_SELECTED_SESSION_KEY, state.selectedSessionId);
    } else {
      storage.removeItem(LEGACY_SELECTED_SESSION_KEY);
    }
    storage.setItem(LEGACY_SELECTED_PROFILE_KEY, state.selectedProfile);
    storage.setItem(LEGACY_SIDEBAR_WIDTH_KEY, String(state.layout.sidebarWidth));
    storage.setItem(LEGACY_SIDEBAR_COLLAPSED_KEY, String(state.layout.sidebarCollapsed));

    const activeView = state.selectedSessionId
      ? state.sessions[state.selectedSessionId]
      : undefined;
    const effectiveSplitOpen = activeView?.splitOpen ?? state.defaultSplitOpen;
    const effectiveSplitRatio = activeView?.splitRatio ?? state.defaultSplitRatio;

    storage.setItem(LEGACY_SPLIT_OPEN_KEY, String(effectiveSplitOpen));
    storage.setItem(LEGACY_SPLIT_RATIO_KEY, effectiveSplitRatio.toFixed(4));
  } catch {
    // Ignore storage quota or sandbox errors
  }
}

/**
 * Load persisted workspace state from `localStorage["gato.desktop.workspace-state.v1"]`,
 * migrating legacy keys and one-time Chat-default upgrades transparently on first load
 * and falling back safely on corrupt JSON.
 */
export function loadWorkspaceState(storage?: Storage | null): WorkspaceState {
  const store = resolveStorage(storage);
  if (!store) return createDefaultWorkspaceState();

  try {
    const raw = store.getItem(WORKSPACE_STATE_STORAGE_KEY);
    if (raw !== null) {
      const parsed: unknown = JSON.parse(raw);
      if (parsed && typeof parsed === "object") {
        const needsMigrationPersist =
          (parsed as Record<string, unknown>).chatDefaultMigrated !== true;
        const normalized = normalizeWorkspaceState(parsed);
        if (needsMigrationPersist) {
          saveWorkspaceState(normalized, store);
        }
        return normalized;
      }
    }
  } catch {
    // Corrupt JSON in v1 key — recover from legacy keys if present, else defaults.
  }

  const { state, hadLegacyData } = readLegacyWorkspaceState(store);
  if (hadLegacyData) {
    saveWorkspaceState(state, store);
  }
  return state;
}

/**
 * Normalize, prune (LRU max 60), and persist `state` to v1 storage while
 * syncing legacy keys. Always stamps `chatDefaultMigrated: true` so explicit
 * user choices (including switching to Raw PTY `"agent"`) are preserved.
 */
export function saveWorkspaceState(
  state: WorkspaceState,
  storage?: Storage | null
): WorkspaceState {
  const normalized = normalizeWorkspaceState({
    ...state,
    chatDefaultMigrated: true,
  });
  const store = resolveStorage(storage);
  if (!store) return normalized;

  try {
    store.setItem(WORKSPACE_STATE_STORAGE_KEY, JSON.stringify(normalized));
  } catch {
    // Ignore quota / private-browsing errors
  }
  syncLegacyKeys(normalized, store);
  return normalized;
}

/**
 * Return the persisted view state for `sessionId`, or clean defaults when the
 * session has not yet been visited.
 */
export function getSessionViewState(
  state: WorkspaceState,
  sessionId: string | null | undefined
): SessionViewState {
  const id = sanitizeSessionId(sessionId);
  if (id && state.sessions[id]) {
    return state.sessions[id]!;
  }
  return createDefaultSessionViewState({
    splitOpen: state.defaultSplitOpen,
    splitRatio: state.defaultSplitRatio,
  });
}

/**
 * Immutably patch one session's view state, bump its LRU `updatedAt`, and
 * enforce the 60-session LRU bound.
 */
export function updateSessionViewState(
  state: WorkspaceState,
  sessionId: string,
  patch: SessionViewPatch,
  nowMs: number = Date.now()
): WorkspaceState {
  const id = sanitizeSessionId(sessionId);
  if (!id) return state;

  const existing = getSessionViewState(state, id);
  const nextView: SessionViewState = normalizeSessionViewState(
    {
      ...existing,
      ...patch,
      updatedAt: Math.max(nowMs, existing.updatedAt + 1),
    },
    state.defaultSplitRatio
  );

  const nextSessions = pruneSessionViews(
    {
      ...state.sessions,
      [id]: nextView,
    },
    MAX_SAVED_SESSION_VIEWS,
    [state.selectedSessionId, id]
  );

  return {
    ...state,
    defaultSplitOpen:
      patch.splitOpen !== undefined ? nextView.splitOpen : state.defaultSplitOpen,
    defaultSplitRatio:
      patch.splitRatio !== undefined ? nextView.splitRatio : state.defaultSplitRatio,
    sessions: nextSessions,
  };
}

/** Load -> patch one session's view state -> save. */
export function patchSessionViewState(
  sessionId: string,
  patch: SessionViewPatch,
  storage?: Storage | null,
  nowMs: number = Date.now()
): WorkspaceState {
  const current = loadWorkspaceState(storage);
  const next = updateSessionViewState(current, sessionId, patch, nowMs);
  return saveWorkspaceState(next, storage);
}

/** Immutably patch global layout fields (`sidebarWidth`, `sidebarCollapsed`, `chatDrawerOpen`). */
export function updateGlobalLayout(
  state: WorkspaceState,
  patch: GlobalLayoutPatch
): WorkspaceState {
  return {
    ...state,
    layout: {
      sidebarWidth:
        patch.sidebarWidth !== undefined
          ? clampSidebarWidth(patch.sidebarWidth)
          : state.layout.sidebarWidth,
      sidebarCollapsed:
        patch.sidebarCollapsed !== undefined
          ? Boolean(patch.sidebarCollapsed)
          : state.layout.sidebarCollapsed,
      chatDrawerOpen:
        patch.chatDrawerOpen !== undefined
          ? Boolean(patch.chatDrawerOpen)
          : state.layout.chatDrawerOpen,
    },
  };
}

/** Load -> patch global layout -> save. */
export function patchGlobalLayout(
  patch: GlobalLayoutPatch,
  storage?: Storage | null
): WorkspaceState {
  const current = loadWorkspaceState(storage);
  const next = updateGlobalLayout(current, patch);
  return saveWorkspaceState(next, storage);
}

/**
 * Persist `selectedSessionId` safely.
 *
 * By default (`allowClear: false`), passing `null` is a no-op so initial empty
 * hydration or transient daemon restarts NEVER wipe a previously saved
 * `selectedSessionId`. Pass `{ allowClear: true }` only on explicit deletion of
 * the final remaining session.
 */
export function persistSelectedSessionId(
  sessionId: string | null,
  options?: { allowClear?: boolean },
  storage?: Storage | null
): WorkspaceState {
  const current = loadWorkspaceState(storage);
  const cleanId = sanitizeSessionId(sessionId);
  if (cleanId === null && !options?.allowClear) {
    return current;
  }
  if (current.selectedSessionId === cleanId) {
    return current;
  }
  return saveWorkspaceState(
    {
      ...current,
      selectedSessionId: cleanId,
    },
    storage
  );
}

/** Persist `selectedProfile` into v1 storage and legacy key. */
export function persistSelectedProfile(
  profile: string,
  storage?: Storage | null
): WorkspaceState {
  const current = loadWorkspaceState(storage);
  const cleanProfile = sanitizeProfile(profile);
  if (current.selectedProfile === cleanProfile) {
    return current;
  }
  return saveWorkspaceState(
    {
      ...current,
      selectedProfile: cleanProfile,
    },
    storage
  );
}

/**
 * Remove a permanently deleted session's saved view record (and clear
 * `selectedSessionId` only if it pointed to the deleted session).
 */
export function removeSessionViewState(
  sessionId: string,
  storage?: Storage | null
): WorkspaceState {
  const id = sanitizeSessionId(sessionId);
  const current = loadWorkspaceState(storage);
  if (!id) return current;

  const hadEntry = id in current.sessions;
  const wasSelected = current.selectedSessionId === id;
  if (!hadEntry && !wasSelected) {
    return current;
  }

  const nextSessions = { ...current.sessions };
  delete nextSessions[id];

  return saveWorkspaceState(
    {
      ...current,
      selectedSessionId: wasSelected ? null : current.selectedSessionId,
      sessions: nextSessions,
    },
    storage
  );
}

export interface HydratedSelectionResult {
  nextId: string | null;
  /** True only when `nextId` changed to a real fallback session that should be persisted. */
  shouldPersist: boolean;
}

/**
 * Hydration-safe session selection reconciliation.
 *
 * Guarantees:
 * 1. During initial empty-session hydration (`sessions.length === 0`), NEVER
 *    overwrites `persistedId` (`shouldPersist: false`).
 * 2. When sessions arrive, prefers `currentId` if still present, then
 *    `persistedId` if present (even if Stopped/Idle/Archived), so restarts always
 *    land on the exact previous session.
 * 3. Only falls back to the first live session (or `sessions[0]`) when the
 *    previously selected session genuinely no longer exists in a non-empty list.
 */
export function resolveHydratedSelectedSessionId(params: {
  currentId: string | null;
  persistedId: string | null;
  sessions: ReadonlyArray<{
    id: string;
    trashed_at?: string | null;
    archived_at?: string | null;
  }>;
}): HydratedSelectionResult {
  const { currentId, persistedId, sessions } = params;

  if (sessions.length === 0) {
    return {
      nextId: currentId ?? persistedId,
      shouldPersist: false,
    };
  }

  if (currentId && sessions.some((s) => s.id === currentId)) {
    return { nextId: currentId, shouldPersist: false };
  }

  if (persistedId && sessions.some((s) => s.id === persistedId)) {
    return { nextId: persistedId, shouldPersist: false };
  }

  const firstLive = sessions.find((s) => !s.trashed_at && !s.archived_at);
  const fallbackId = firstLive?.id ?? sessions[0]?.id ?? null;
  return {
    nextId: fallbackId,
    shouldPersist: fallbackId !== null,
  };
}
