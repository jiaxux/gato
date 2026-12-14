/**
 * Typed Tauri v2 IPC wrapper for Desktop Hub, Settings, Caffeinate,
 * Notification Sounds, Worktree Checkpoint Metadata, and Session Hibernation.
 *
 * Matches the canonical shared IPC contract (`#13` Section B & C) 1-to-1.
 */

import { invoke } from "@tauri-apps/api/core";
import type { GatoSession, SessionStatus } from "./ipc";

// ============================================================================
// Wire Types (Contract #13 Section B)
// ============================================================================

export interface OkResponse {
  ok: boolean;
}

export interface CaffeinateStatus {
  enabled: boolean;
  active: boolean;
}

export interface NotificationSoundsResponse {
  sounds: string[];
  selected: string;
}

export interface SettingsSelectOption {
  value: string;
  label: string;
}

export type SettingsWidgetKind =
  | { kind: "toggle" }
  | { kind: "text"; multiline?: boolean; mono?: boolean }
  | { kind: "optional_text"; mono?: boolean }
  | { kind: "number"; min?: number; max?: number }
  | { kind: "slider"; min: number; max: number; step: number }
  | { kind: "select"; options: SettingsSelectOption[] }
  | { kind: "list" }
  | { kind: "dynamic_select"; source?: string; depends_on?: string[] }
  | { kind: "object_list"; id_field?: string; fields?: unknown[] }
  | { kind: "cron" }
  | { kind: "custom"; id: string }
  | { kind: string; [key: string]: unknown };

export interface SettingsWebWritePolicy {
  policy: "allow" | "requires_elevation" | "local_only" | string;
  reason?: string;
}

export interface SettingsFieldDescriptor {
  section: string;
  field: string;
  category: string;
  label: string;
  description: string;
  widget: SettingsWidgetKind;
  web_write?: SettingsWebWritePolicy;
  profile_overridable?: boolean;
  advanced?: boolean;
  default?: unknown;
  /** Optional resolved current value when returned by an enriched schema endpoint. */
  value?: unknown;
}

export interface McpServerEntry {
  name: string;
  transport?: string;
  command?: string;
  url?: string;
  source?: string;
  provenance?: string;
  layer?: string;
  shadowed?: unknown[];
  enabled?: boolean;
  [key: string]: unknown;
}

export interface McpConflictEntry {
  name: string;
  agent?: string;
  previous?: unknown;
  current?: unknown;
  fingerprint?: string;
}

export interface McpServersResponse {
  agent?: string;
  effective?: McpServerEntry[];
  keptOnRemoval?: McpServerEntry[];
  conflicts?: McpConflictEntry[];
  driftPaused?: boolean;
  servers?: McpServerEntry[];
}

export interface SkillEntry {
  directory: string;
  name: string;
  description?: string;
  provenance?: unknown;
  provenanceLabel?: string;
  writable?: boolean;
}

export interface SkillsResponse {
  skills?: SkillEntry[];
  roots?: unknown[];
}

export interface PluginUiContribution {
  slot: string;
  id: string;
}

export interface PluginEntry {
  id: string;
  name: string;
  version: string;
  description?: string;
  icon?: string | null;
  enabled: boolean;
  builtin?: boolean;
  validation?: string;
  source?: string | null;
  capabilities?: string[];
  ui_contributions?: PluginUiContribution[];
  granted?: boolean;
  needs_reapproval?: boolean;
}

export interface PluginsResponse {
  plugins?: PluginEntry[];
  load_errors?: unknown[];
}

export interface FleetAttentionItem {
  item_id: string;
  session_id: string;
  title: string;
  reason: string;
  summary: string;
  since_ms?: number;
}

export interface FleetConflictItem {
  repository: string;
  path: string;
  session_ids: string[];
  sessions: string[];
}

export interface FleetReadinessItem {
  session_id: string;
  title: string;
  verdict: string;
  blockers?: string[];
}

export interface FleetBudgetReport {
  active_workers: number;
  max_active_workers?: number | null;
  active_weight?: number;
  reported_tokens?: number | null;
  rejected?: string[];
}

export interface FleetCampaignSummary {
  total: number;
  ready: number;
  running: number;
  completed: number;
  failed: number;
  blocked: number;
}

export interface FleetTrialSummary {
  id?: string;
  name?: string;
  title?: string;
  status?: string;
  winner?: string | null;
  candidates?: number;
  [key: string]: unknown;
}

export interface FleetStatusReport {
  schema_version?: number;
  generated_at_ms?: number;
  sessions?: number;
  attention?: FleetAttentionItem[];
  conflicts?: FleetConflictItem[];
  readiness?: FleetReadinessItem[];
  budget?: FleetBudgetReport;
  campaign?: FleetCampaignSummary | null;
  campaign_tasks?: Array<Record<string, unknown>>;
  trials?: FleetTrialSummary[];
  checkpoints?: Array<Record<string, unknown>>;
  scan?: {
    state?: string;
    scanned?: number;
    skipped?: number;
    errors?: string[];
  };
}

/**
 * Extended session type reflecting optional backend worktree checkpoint &
 * hibernation fields without mutating `desktop/src/lib/ipc.ts`.
 */
export type GatoSessionWithMeta = GatoSession & {
  comment?: string | null;
  workspace_status?: string | null;
  hibernated?: boolean;
};

export interface SessionCheckpointMeta {
  comment?: string | null;
  workspaceStatus?: string | null;
}

export interface SessionMetaOverride {
  comment?: string | null;
  workspace_status?: string | null;
  hibernated?: boolean;
}

// ============================================================================
// Cross-Pane Window Events (Contract #13 Section C)
// ============================================================================

export const GATO_RESET_TERMINAL_EVENT = "gato:reset-terminal";
export const GATO_NEW_SESSION_WITH_FILES_EVENT = "gato:new-session-with-files";

export interface ResetTerminalEventDetail {
  sessionId: string;
}

export interface NewSessionWithFilesEventDetail {
  paths: string[];
  replayed?: boolean;
}

export function dispatchResetTerminal(sessionId: string): void {
  if (typeof window === "undefined" || !sessionId) return;
  window.dispatchEvent(
    new CustomEvent<ResetTerminalEventDetail>(GATO_RESET_TERMINAL_EVENT, {
      detail: { sessionId },
    })
  );
}

export function dispatchNewSessionWithFiles(
  paths: string[],
  replayed = false
): void {
  if (typeof window === "undefined" || paths.length === 0) return;
  window.dispatchEvent(
    new CustomEvent<NewSessionWithFilesEventDetail>(
      GATO_NEW_SESSION_WITH_FILES_EVENT,
      {
        detail: replayed ? { paths, replayed: true } : { paths },
      }
    )
  );
}

// ============================================================================
// Typed IPC Command Wrapper
// ============================================================================

export const hubIpc = {
  getSettingsSchema: () => invoke<unknown>("get_settings_schema"),
  updateSetting: (key: string, value: unknown) =>
    invoke<OkResponse>("update_setting", { key, value }),
  listMcpServers: () => invoke<unknown>("list_mcp_servers"),
  listSkills: () => invoke<unknown>("list_skills"),
  listPlugins: () => invoke<unknown>("list_plugins"),
  getFleetStatus: () => invoke<unknown>("get_fleet_status"),
  getCaffeinateStatus: () => invoke<CaffeinateStatus>("get_caffeinate_status"),
  setCaffeinateEnabled: (enabled: boolean) =>
    invoke<CaffeinateStatus>("set_caffeinate_enabled", { enabled }),
  listNotificationSounds: () =>
    invoke<NotificationSoundsResponse>("list_notification_sounds"),
  playNotificationSound: (sound?: string) =>
    invoke<OkResponse>("play_notification_sound", {
      sound: sound ?? undefined,
    }),
  setSessionCheckpointMeta: (sessionId: string, meta: SessionCheckpointMeta) =>
    invoke<OkResponse>("set_session_checkpoint_meta", {
      sessionId,
      comment: meta.comment ?? null,
      workspaceStatus: meta.workspaceStatus ?? null,
    }),
  hibernateSession: (sessionId: string) =>
    invoke<OkResponse>("hibernate_session", { sessionId }),
};

// ============================================================================
// Notification Sound Preference & Transition Rule
// ============================================================================

export const NOTIFICATION_SOUND_STORAGE_KEY = "gato.desktop.notificationSound.v1";

export function loadSelectedNotificationSound(): string {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      const saved = window.localStorage.getItem(NOTIFICATION_SOUND_STORAGE_KEY);
      if (saved !== null) return saved;
    }
  } catch {
    // ignore storage errors
  }
  return "";
}

export function saveSelectedNotificationSound(sound: string): void {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      window.localStorage.setItem(NOTIFICATION_SOUND_STORAGE_KEY, sound);
    }
  } catch {
    // ignore storage errors
  }
}

export interface SessionTransitionSnapshot {
  status: SessionStatus;
  swarmActive: boolean;
}

/**
 * Pure transition rule determining whether an AoE notification sound should play:
 * - Never plays when the session is muted or sound is explicitly disabled (`"none"` / `"off"`).
 * - Never plays on initial hydration (`prev === undefined`).
 * - Plays on `Running -> Waiting`, `Running -> Error`, `Running -> Idle` (when not mid-swarm),
 *   and `swarmActive: true -> false` when already `Idle`.
 */
export function shouldPlayNotificationSound(
  prev: SessionTransitionSnapshot | undefined,
  next: Pick<GatoSession, "status" | "swarm_active" | "archived_at" | "trashed_at">,
  options: { muted: boolean; sound?: string | null }
): boolean {
  if (!prev || options.muted) return false;
  if (next.archived_at || next.trashed_at) return false;
  const normalizedSound = (options.sound ?? "").trim().toLowerCase();
  if (normalizedSound === "none" || normalizedSound === "off") return false;

  const nextSwarmActive = Boolean(next.swarm_active);
  if (next.status === "Idle" && nextSwarmActive) {
    return false;
  }

  if (prev.status === "Running" && next.status === "Waiting") return true;
  if (prev.status === "Running" && next.status === "Error") return true;
  if (prev.status === "Running" && next.status === "Idle" && !nextSwarmActive) {
    return true;
  }
  if (prev.swarmActive && !nextSwarmActive && next.status === "Idle") {
    return true;
  }
  return false;
}

// ============================================================================
// Optimistic Local Checkpoint Meta & Hibernation Cache (for Instant Sidebar UI)
// ============================================================================

const sessionMetaOverrides = new Map<string, SessionMetaOverride>();
const sessionMetaListeners = new Set<() => void>();
let sessionMetaVersion = 0;

function emitSessionMetaChange(): void {
  sessionMetaVersion += 1;
  for (const cb of sessionMetaListeners) {
    try {
      cb();
    } catch {
      // isolate subscriber errors
    }
  }
}

export function getLocalSessionMetaOverride(
  sessionId: string
): SessionMetaOverride | undefined {
  if (!sessionId) return undefined;
  const existing = sessionMetaOverrides.get(sessionId);
  return existing ? { ...existing } : undefined;
}

export function setLocalSessionMetaOverride(
  sessionId: string,
  patch: SessionMetaOverride
): void {
  if (!sessionId) return;
  const prev = sessionMetaOverrides.get(sessionId) ?? {};
  const next: SessionMetaOverride = { ...prev, ...patch };
  if (next.hibernated === undefined) {
    delete next.hibernated;
  }
  if (Object.keys(next).length === 0) {
    sessionMetaOverrides.delete(sessionId);
  } else {
    sessionMetaOverrides.set(sessionId, next);
  }
  emitSessionMetaChange();
}

export function clearLocalSessionMetaHibernate(sessionId: string): void {
  if (!sessionId) return;
  const prev = sessionMetaOverrides.get(sessionId);
  if (!prev || !("hibernated" in prev)) return;
  const next: SessionMetaOverride = { ...prev };
  delete next.hibernated;
  if (Object.keys(next).length === 0) {
    sessionMetaOverrides.delete(sessionId);
  } else {
    sessionMetaOverrides.set(sessionId, next);
  }
  emitSessionMetaChange();
}

export function restoreLocalSessionMetaOverride(
  sessionId: string,
  prev: SessionMetaOverride | undefined
): void {
  if (!sessionId) return;
  if (!prev || Object.keys(prev).length === 0) {
    if (!sessionMetaOverrides.delete(sessionId)) return;
  } else {
    sessionMetaOverrides.set(sessionId, { ...prev });
  }
  emitSessionMetaChange();
}

export function clearLocalSessionMetaOverridesForTests(): void {
  sessionMetaOverrides.clear();
  emitSessionMetaChange();
}

export function subscribeSessionMetaOverrides(listener: () => void): () => void {
  sessionMetaListeners.add(listener);
  return () => {
    sessionMetaListeners.delete(listener);
  };
}

export function getSessionMetaOverrideVersion(): number {
  return sessionMetaVersion;
}

export function resolveSessionMeta(session: GatoSession): {
  comment: string | null;
  workspaceStatus: string | null;
  hibernated: boolean;
} {
  const s = session as GatoSessionWithMeta;
  const override = sessionMetaOverrides.get(session.id);
  const comment =
    override && "comment" in override
      ? (override.comment ?? null)
      : (s.comment ?? null);
  const workspaceStatus =
    override && "workspace_status" in override
      ? (override.workspace_status ?? null)
      : (s.workspace_status ?? null);
  const hibernated =
    override && "hibernated" in override
      ? Boolean(override.hibernated)
      : Boolean(s.hibernated);
  return { comment, workspaceStatus, hibernated };
}

export const WORKSPACE_STATUS_PRESETS: ReadonlyArray<{
  value: string;
  label: string;
}> = [
  { value: "", label: "None" },
  { value: "ready", label: "Ready" },
  { value: "in-review", label: "In Review" },
  { value: "wip", label: "WIP" },
  { value: "blocked", label: "Blocked" },
];
