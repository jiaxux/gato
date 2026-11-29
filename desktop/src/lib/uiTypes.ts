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
  SshHostEntry,
  ThemePalette,
  ThemeSummary,
} from "./ipc";

// ============================================================================
// Stage, Sidebar & Shared UI Enums
// ============================================================================

export type StageTab =
  | "agent"
  | "terminal"
  | "lazygit"
  | "diff"
  | "files"
  | "preview";

export type SplitRightTab =
  | "terminal"
  | "lazygit"
  | "diff"
  | "files"
  | "preview";

export type SidebarGroupMode = "project" | "manual" | "org";

export type SidebarSortMode = "attention" | "newest" | "alphabetical";

export type ToastTone = "info" | "success" | "error";

export interface ToastMessage {
  id: number;
  message: string;
  tone: ToastTone;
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
  if (normalized.startsWith("opencode")) return "/icons/opencode.png";
  if (normalized.startsWith("copilot")) return "/icons/copilot.png";
  if (normalized.startsWith("cursor")) return "/icons/cursor.png";
  if (normalized.startsWith("kimi")) return "/icons/kimi.png";
  if (normalized.startsWith("qwen")) return "/icons/qwen.png";
  return null;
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
  selectedFilePath: string | null;
  detectedPorts: number[];
  sidebarCollapsed: boolean;
  isMac: boolean;
  onToggleSidebar: () => void;
  onPortDetected: (sessionId: string, port: number) => void;
  onChangeTab: (tab: StageTab) => void;
  onToggleSplit: () => void;
  onChangeRightTab: (tab: SplitRightTab) => void;
  onSelectFile: (path: string | null) => void;
  onOpenChat: () => void;
  onOpenAskAgent: (session: GatoSession) => void;
  onOpenQuickFile: () => void;
  onOpenCommandPalette: () => void;
  onOpenNewSession: (remote?: boolean) => void;
  onRefreshSessions: () => void;
  onNotify: (message: string, tone?: ToastTone) => void;
}

// ============================================================================
// Modal & Drawer Props Contracts
// ============================================================================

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
  onNotify: (message: string, tone?: ToastTone) => void;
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
  onClose: () => void;
  onSelectSession: (id: string) => void;
  onSelectProfile: (profile: string) => void;
  onSelectTheme: (name: string, persist?: boolean) => void;
  onOpenNewSession: (remote?: boolean) => void;
  onJumpToNextAttention: () => void;
  onToggleSplit: () => void;
  onOpenStageTab: (tab: StageTab) => void;
  onOpenQuickFile: () => void;
  onOpenChat: () => void;
  onOpenExternal: (pathOrUrl: string, target: ExternalOpenTarget) => void;
}

export interface QuickFileOpenModalProps {
  open: boolean;
  session: GatoSession | null;
  onClose: () => void;
  onSelectFile: (path: string) => void;
  onMentionInAgent: (path: string) => void;
  onNotify: (message: string, tone?: ToastTone) => void;
}

export interface AskAgentModalProps {
  open: boolean;
  sourceSession: GatoSession | null;
  sessions: GatoSession[];
  profile: string;
  onClose: () => void;
  onOpenChatDrawer: () => void;
  onNotify: (message: string, tone?: ToastTone) => void;
}

export interface AgentChatDrawerProps {
  open: boolean;
  profile: string;
  sessions: GatoSession[];
  activeSessionId: string | null;
  chatVersion: number;
  onClose: () => void;
  onSelectSession: (id: string) => void;
  onNotify: (message: string, tone?: ToastTone) => void;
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
  onNotify: (message: string, tone?: ToastTone) => void;
}

export interface ModalProps {
  newSession: NewSessionModalProps;
  commandPalette: CommandPaletteProps;
  quickFileOpen: QuickFileOpenModalProps;
  askAgent: AskAgentModalProps;
  agentChatDrawer: AgentChatDrawerProps;
  renameSession: RenameSessionModalProps;
  sessionContext: SessionContextModalProps;
}
