/**
 * Shared UI component prop & enum contracts for Gato Desktop.
 * Owned by `desktop-ui-shell`; imported by `MainStage`, `WorkspaceSidebar`, and `Modals`.
 */

import type {
  AgentInfo,
  ExternalOpenTarget,
  GatoSession,
  GitQuickStatus,
  ProfileInfo,
  RemoteMachineStatus,
  SshHostEntry,
  ThemePalette,
  ThemeSummary,
} from "./ipc";

// ============================================================================
// Stage, Sidebar & Shared UI Enums
// ============================================================================

export type StageTab =
  | "chat"
  | "agent"
  | "terminal"
  | "lazygit"
  | "diff"
  | "files"
  | "preview";

export type SplitRightTab =
  | "agent"
  | "chat"
  | "terminal"
  | "lazygit"
  | "diff"
  | "files"
  | "preview";

export type SidebarGroupMode = "project" | "manual" | "org";

export type SidebarSortMode = "manual" | "attention" | "newest" | "alphabetical";

export type ToastTone = "info" | "success" | "error";

export type NotifyFn = (message: string, tone?: ToastTone, tool?: string) => void;

export interface ToastMessage {
  id: number;
  message: string;
  tone: ToastTone;
  tool?: string;
}

/**
 * Resolve session title CSS color token to match its live status indicator:
 * - `running` / `starting` / `creating` -> `var(--gato-running)`
 * - `waiting` -> `var(--gato-waiting)`
 * - `error` -> `var(--gato-error)`
 * - archived / trashed -> `var(--gato-dimmed)` (or `var(--gato-text)` when selected for crisp readability)
 * - `idle` / `stopped` / other -> `var(--gato-text)`
 */
export function getSessionTitleColor(
  session: Pick<GatoSession, "status" | "archived_at" | "trashed_at">,
  options?: { selected?: boolean }
): string {
  const normalized = session.status.trim().toLowerCase();
  if (session.trashed_at || session.archived_at || normalized === "archived") {
    return options?.selected ? "var(--gato-text)" : "var(--gato-dimmed)";
  }
  switch (normalized) {
    case "running":
    case "starting":
    case "creating":
      return "var(--gato-running)";
    case "waiting":
      return "var(--gato-waiting)";
    case "error":
      return "var(--gato-error)";
    default:
      return "var(--gato-text)";
  }
}

/** Valid Gato backend session color labels (`src/session/instance.rs::SESSION_COLORS`). */
export type SessionColor = "red" | "amber" | "green";

export const SESSION_COLORS: readonly SessionColor[] = [
  "red",
  "amber",
  "green",
] as const;

/** Known bundled PNG agent icons in `public/icons/<tool>.png`. */
const BUNDLED_TOOL_ICONS = new Set([
  "antigravity",
  "claude",
  "codex",
  "copilot",
  "cursor",
  "gato",
  "gemini",
  "kimi",
  "opencode",
  "qwen",
]);

/** Resolve `/icons/<tool>.png` if bundled, otherwise `null` for crisp letter badge fallback. */
export function getToolIconPath(tool: string | null | undefined): string | null {
  if (!tool) return null;
  const normalized = tool.trim().toLowerCase();
  if (BUNDLED_TOOL_ICONS.has(normalized)) {
    return `/icons/${normalized}.png`;
  }
  // Map common aliases / prefixes (e.g., "claude-code" -> "claude", "agy" -> "antigravity")
  if (normalized.startsWith("claude")) return "/icons/claude.png";
  if (normalized.startsWith("codex")) return "/icons/codex.png";
  if (normalized.startsWith("gemini")) return "/icons/gemini.png";
  if (normalized.startsWith("antigravity") || normalized === "agy") {
    return "/icons/antigravity.png";
  }
  if (normalized.startsWith("opencode") || normalized.startsWith("open-code")) {
    return "/icons/opencode.png";
  }
  if (normalized.startsWith("copilot") || normalized.startsWith("github-copilot")) {
    return "/icons/copilot.png";
  }
  if (normalized.startsWith("cursor") || normalized === "agent") {
    return "/icons/cursor.png";
  }
  if (normalized.startsWith("kimi") || normalized === "kimi-code") {
    return "/icons/kimi.png";
  }
  if (normalized.startsWith("qwen")) return "/icons/qwen.png";
  return null;
}

/** Agents whose CLI supports terminal session forking (`src/agents.rs`). */
export const FORKABLE_TERMINAL_TOOLS: ReadonlySet<string> = new Set([
  "claude",
  "codex",
  "opencode",
  "antigravity",
]);

/**
 * Whether a session can be forked in Gato Desktop (mirrors TUI `can_fork`):
 * - Trashed and unmanaged Remote SSH sessions cannot be forked.
 * - Synced remote-machine sessions (`remote_machine_host`) CAN be forked.
 * - Structured (ACP) sessions require `acp_can_fork && acp_session_id`.
 * - Terminal sessions require a fork-capable agent (`claude`, `codex`, `opencode`, `antigravity`).
 */
export function canForkSession(
  session:
    | Pick<
        GatoSession,
        | "tool"
        | "view"
        | "ssh_host"
        | "remote_machine_host"
        | "trashed_at"
        | "acp_can_fork"
        | "acp_session_id"
      >
    | null
    | undefined
): boolean {
  if (!session || session.trashed_at) return false;
  if (session.ssh_host && !session.remote_machine_host) return false;
  if (session.view === "structured") {
    return Boolean(session.acp_can_fork && session.acp_session_id);
  }
  const normalized = session.tool.trim().toLowerCase();
  return FORKABLE_TERMINAL_TOOLS.has(normalized);
}

// ============================================================================
// MainStage Props Contract
// ============================================================================

export interface MainStageProps {
  session: GatoSession | null;
  hasPeerSessions: boolean;
  theme: ThemePalette;
  gitStatus: GitQuickStatus | null;
  activeTab: StageTab;
  splitOpen: boolean;
  rightTab: SplitRightTab;
  splitRatio?: number;
  selectedFilePath: string | null;
  localhostUrl?: string | null;
  detectedPorts: number[];
  sidebarCollapsed: boolean;
  isMac: boolean;
  forkingSessionId?: string | null;
  onToggleSidebar: () => void;
  onPortDetected: (sessionId: string, port: number) => void;
  onChangeTab: (tab: StageTab) => void;
  onToggleSplit: () => void;
  onChangeRightTab: (tab: SplitRightTab) => void;
  onChangeSplitRatio?: (ratio: number) => void;
  onSelectFile: (path: string | null) => void;
  onChangeLocalhostUrl?: (url: string | null) => void;
  onOpenChat: () => void;
  onOpenAskAgent: (session: GatoSession) => void;
  onForkSession?: (sourceId: string) => void;
  onOpenQuickFile: () => void;
  onOpenCommandPalette: () => void;
  onOpenFontSettings?: () => void;
  onOpenRemoteMachines?: () => void;
  onOpenNewSession: (remote?: boolean) => void;
  onRefreshSessions: () => void;
  onRicoForever?: () => void;
  onRicoHome?: () => void;
  onNotify: NotifyFn;
}

// ============================================================================
// Modal & Drawer Props Contracts
// ============================================================================

export interface FontSettingsModalProps {
  open: boolean;
  isMac?: boolean;
  onClose: () => void;
}

export interface RemoteMachinesModalProps {
  open: boolean;
  machines: RemoteMachineStatus[];
  sshHosts: SshHostEntry[];
  onClose: () => void;
  onConnect: (
    host: string,
    label?: string,
    autoConnect?: boolean
  ) => Promise<RemoteMachineStatus | null>;
  onDisconnect: (host: string) => Promise<void>;
  onRemove: (host: string) => Promise<void>;
  onSetAutoConnect: (host: string, autoConnect: boolean) => Promise<void>;
  onSyncAll: () => Promise<void>;
  onRefreshSshHosts?: () => Promise<void>;
}

export interface NewSessionModalProps {
  open: boolean;
  initialRemote?: boolean;
  defaultProfile: string;
  defaultPath?: string;
  defaultYolo?: boolean;
  profiles: ProfileInfo[];
  agents: AgentInfo[];
  sshHosts: SshHostEntry[];
  remoteSshTools: string[];
  existingGroups: string[];
  onClose: () => void;
  onCreated: (sessions: GatoSession[]) => void;
  onNotify: NotifyFn;
}

export interface CommandPaletteProps {
  open: boolean;
  sessions: GatoSession[];
  selectedSessionId: string | null;
  activeSession: GatoSession | null;
  profiles: ProfileInfo[];
  selectedProfile: string;
  themes: ThemeSummary[];
  activeThemeName: string;
  attentionCount: number;
  isMac?: boolean;
  forkingSessionId?: string | null;
  onClose: () => void;
  onSelectSession: (id: string) => void;
  onSelectProfile: (profile: string) => void;
  onSelectTheme: (name: string, persist?: boolean) => void;
  onOpenNewSession: (remote?: boolean) => void;
  onForkSession?: (sourceId: string) => void;
  onJumpToNextAttention: () => void;
  onToggleSplit: () => void;
  onOpenStageTab: (tab: StageTab) => void;
  onOpenSplitTab?: (tab: SplitRightTab) => void;
  onToggleRawTerminal?: () => void;
  onToggleLazygit?: () => void;
  onOpenQuickFile: () => void;
  onOpenChat: () => void;
  onOpenFontSettings?: () => void;
  onOpenRemoteMachines?: () => void;
  onOpenExternal: (pathOrUrl: string, target: ExternalOpenTarget) => void;
}

export interface QuickFileOpenModalProps {
  open: boolean;
  session: GatoSession | null;
  onClose: () => void;
  onSelectFile: (path: string) => void;
  onMentionInAgent: (path: string) => void;
  onNotify: NotifyFn;
}

export interface AskAgentModalProps {
  open: boolean;
  sourceSession: GatoSession | null;
  sessions: GatoSession[];
  profile: string;
  onClose: () => void;
  onOpenChatDrawer: () => void;
  onNotify: NotifyFn;
}

export interface AgentChatDrawerProps {
  open: boolean;
  profile: string;
  sessions: GatoSession[];
  activeSessionId: string | null;
  chatVersion: number;
  wideDrawer?: boolean;
  onWideDrawerChange?: (wide: boolean) => void;
  onClose: () => void;
  onSelectSession: (id: string) => void;
  onNotify: NotifyFn;
}

export interface RenameSessionModalProps {
  open: boolean;
  session: GatoSession | null;
  onClose: () => void;
  onRename: (id: string, title: string, renameBranch: boolean) => Promise<void>;
}

export interface SessionContextModalProps {
  open: boolean;
  session: GatoSession | null;
  onClose: () => void;
  onOpenExternal: (pathOrUrl: string, target: ExternalOpenTarget) => void;
  onNotify: NotifyFn;
}

export interface ModalProps {
  newSession: NewSessionModalProps;
  commandPalette: CommandPaletteProps;
  quickFileOpen: QuickFileOpenModalProps;
  askAgent: AskAgentModalProps;
  agentChatDrawer: AgentChatDrawerProps;
  renameSession: RenameSessionModalProps;
  sessionContext: SessionContextModalProps;
  fontSettings?: FontSettingsModalProps;
  remoteMachines?: RemoteMachinesModalProps;
}
