/**
 * Typed Tauri v2 IPC client & shared TypeScript wire types for Gato Desktop.
 * Matches `desktop/src-tauri/src/{models,lib,watcher}.rs` 1-to-1.
 */

import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { ensureNativeDragDropBridge } from "./chatAttachments";

// ============================================================================
// Wire Types
// ============================================================================

export type SessionStatus =
  | "Running"
  | "Waiting"
  | "Idle"
  | "Stopped"
  | "Error"
  | "Starting"
  | "Creating"
  | "Deleting"
  | "Unknown"
  | string;

export interface CleanupDefaults {
  delete_worktree: boolean;
  delete_branch: boolean;
  delete_sandbox: boolean;
  delete_to_trash: boolean;
}

export interface WorkspaceRepoSummary {
  name: string;
  source_path: string;
  branch: string;
}

export interface PlanSummary {
  current_step_title: string | null;
  completed: number;
  total: number;
}

export interface GatoSession {
  id: string;
  title: string;
  project_path: string;
  artifact_dir: string;
  group_path: string;
  tool: string;
  status: SessionStatus;
  dormant: boolean;
  yolo_mode: boolean;
  created_at: string;
  last_accessed_at: string | null;
  idle_entered_at: string | null;
  last_error: string | null;
  branch: string | null;
  main_repo_path: string | null;
  base_branch: string | null;
  base_branch_override: string | null;
  is_sandboxed: boolean;
  ssh_host: string | null;
  ssh_remote_tmux: boolean;
  scratch: boolean;
  favorited: boolean;
  color: string | null;
  urgent: boolean;
  pinned_at: string | null;
  archived_at: string | null;
  snoozed_until: string | null;
  trashed_at: string | null;
  unread: boolean;
  has_managed_worktree: boolean;
  has_cleanable_worktree: boolean;
  tie_workdir_to_name: boolean;
  default_name: boolean;
  has_terminal: boolean;
  profile: string;
  cleanup_defaults: CleanupDefaults;
  remote_owner: string | null;
  remote_owner_key: string | null;
  view: "terminal" | "structured" | string;
  acp_capable: boolean;
  acp_can_fork: boolean;
  acp_session_id: string | null;
  acp_agent: string | null;
  claude_fullscreen: boolean;
  workspace_repos: WorkspaceRepoSummary[];
  warnings: string[];
  plan_summary: PlanSummary | null;
  chat_unread: number;
  chat_active: boolean;
  swarm_active?: boolean;
  remote_machine_host?: string | null;
  remote_session_id?: string | null;
  comment?: string | null;
  workspace_status?: string | null;
  hibernated?: boolean;
}

export interface RemoteMachineStatus {
  host: string;
  label: string;
  auto_connect: boolean;
  status: "disconnected" | "connecting" | "connected" | "needs_login" | "error" | string;
  mode: "daemon" | "cli" | "none" | string;
  session_count: number;
  remote_hostname?: string | null;
  remote_bin?: string | null;
  last_connected_at?: string | null;
  last_synced_at?: string | null;
  error?: string | null;
  needs_login?: boolean;
  linger_status?: "yes" | "enabled" | "no" | "na" | "unknown" | string | null;
  linger_warning?: string | null;
}

export interface RemoteGatoInstallResult {
  host: string;
  remote_bin: string;
  platform: string;
  version: string;
  source: "local_upload" | "remote_release" | "local_release_upload" | string;
  serve_restarted: boolean;
  status?: RemoteMachineStatus | null;
}

export interface SessionsEnvelope {
  sessions: GatoSession[];
  workspace_ordering: string[];
}

export interface CreateSessionPayload {
  title?: string;
  path?: string;
  tool: string;
  group?: string;
  yolo_mode?: boolean;
  worktree_enabled?: boolean;
  worktree_branch?: string;
  create_new_branch?: boolean;
  base_branch?: string;
  sandbox?: boolean;
  extra_args?: string;
  sandbox_image?: string;
  extra_env?: string[];
  extra_repo_paths?: string[];
  command_override?: string;
  custom_instruction?: string;
  profile?: string;
  view?: "terminal" | "structured";
  scratch?: boolean;
  trust_hooks?: boolean;
  fork_from?: string;
  ssh_host?: string;
  ssh_user?: string;
  ssh_port?: number;
  ssh_remote_tmux?: boolean;
}

export interface DeleteSessionOptions {
  delete_worktree?: boolean;
  delete_branch?: boolean;
  delete_sandbox?: boolean;
  force_delete?: boolean;
  keep_scratch?: boolean;
}

export interface SessionOutputResponse {
  lines: number;
  format: string;
  content: string;
}

export type ChatKind = "message" | "ask" | "reply" | "broadcast";

export interface ChatMessage {
  seq: number;
  ts: string;
  from_id: string;
  from_title: string;
  from_tool: string;
  to_id: string | null;
  to_group: string | null;
  to_title: string;
  reply_to: number | null;
  kind: ChatKind;
  body: string;
  delivered: boolean;
}

export interface ChatPeerSummary {
  id: string;
  title: string;
  tool: string;
  status: string;
  state: "live" | "archived" | "trashed" | string;
  group: string;
  path: string;
  is_self: boolean;
  is_structured: boolean;
  unread: number;
}

export interface ChatPeersResponse {
  profile: string;
  peers: ChatPeerSummary[];
}

export interface ChatMessagesResponse {
  profile: string;
  messages: ChatMessage[];
  latest_seq: number;
}

export interface DeliveryOutcome {
  delivered: boolean;
  woke_waiter: boolean;
  note: string | null;
}

export interface BroadcastRecipientResult {
  id: string;
  title: string;
  delivered: boolean;
  error: string | null;
}

export interface SendChatPayload {
  to?: string;
  body: string;
  kind?: ChatKind;
  reply_to?: number;
  group?: string;
  tool?: string;
  deliver?: boolean;
  revive?: boolean;
  profile?: string;
  source_tool?: string;
  sourceTool?: string;
}

export interface SendChatResponse {
  profile: string;
  message: ChatMessage;
  delivery: DeliveryOutcome | null;
  recipients: BroadcastRecipientResult[] | null;
}

export interface InstructChatPayload {
  from: string;
  to: string;
  goal: string;
  revive?: boolean;
  profile?: string;
}

export interface InstructChatResponse {
  profile: string;
  message: ChatMessage;
  delivery: DeliveryOutcome;
}

export interface DiffFileSummary {
  path: string;
  old_path: string | null;
  status: string;
  additions: number;
  deletions: number;
  repo_name: string | null;
}

export interface RepoBaseInfo {
  repo_name: string | null;
  base_branch: string;
  repo_path: string;
  base_override: string | null;
}

export interface DiffFilesResponse {
  files: DiffFileSummary[];
  per_repo_bases: RepoBaseInfo[];
  warning: string | null;
}

export interface DiffFileContent {
  file: DiffFileSummary;
  old_content: string;
  new_content: string;
  patch: string;
  is_binary: boolean;
  truncated: boolean;
}

export interface SessionFilesResponse {
  files: string[];
  truncated: boolean;
}

export interface SessionDirEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size?: number;
  modified_ms?: number;
  is_symlink?: boolean;
}

export interface SessionDirResponse {
  dir: string;
  entries: SessionDirEntry[];
}

export interface SyncLazygitThemePayload {
  accent: string;
  border: string;
  waiting: string;
  selection: string;
  sessionSelection: string;
  diffDelete: string;
  isLight: boolean;
  nerdFont?: boolean;
}

export interface SyncLazygitThemeResponse {
  path: string;
}

export interface SessionFileContentResponse {
  content: string;
  is_binary: boolean;
  truncated: boolean;
}

export type ExternalOpenTarget =
  | "default"
  | "finder"
  | "terminal"
  | "cursor"
  | "vscode"
  | "zed"
  | "browser";

export interface GitPrSummary {
  number: number;
  title: string;
  url: string;
  state: string;
  is_draft: boolean;
  review_decision: string | null;
  checks_status: "success" | "failure" | "pending" | null;
}

export interface GitQuickStatus {
  is_git_repo: boolean;
  branch: string | null;
  base_branch: string | null;
  dirty_count: number;
  insertions: number;
  deletions: number;
  ahead: number;
  behind: number;
  merged_into_base: boolean;
  pr: GitPrSummary | null;
}

export interface ProjectAction {
  id: string;
  label: string;
  command: string;
  source: string;
}

export interface ProfileInfo {
  name: string;
  is_default: boolean;
  description: string | null;
}

export interface AgentInfo {
  kind: string;
  name: string;
  binary: string;
  host_only: boolean;
  installed: boolean;
  install_hint: string;
  oneshot_capable: boolean;
  acp_capable: boolean;
  acp_installed: boolean;
}

export interface SshHostEntry {
  alias: string;
  hostname: string | null;
  user: string | null;
  port: number | null;
  recent: boolean;
  label: string;
}

export interface ThemePalette {
  name: string;
  appearance: "dark" | "light" | string;
  background: string;
  border: string;
  terminal_border: string;
  selection: string;
  session_selection: string;
  title: string;
  text: string;
  dimmed: string;
  hint: string;
  running: string;
  waiting: string;
  fresh_idle: string;
  idle: string;
  unread: string;
  error: string;
  terminal_active: string;
  group: string;
  search: string;
  accent: string;
  diff_add: string;
  diff_delete: string;
  diff_modified: string;
  diff_header: string;
  help_key: string;
  branch: string;
  sandbox: string;
  ansi: string[];
  cursor: string;
  cursor_text: string;
}

export interface ThemeSummary {
  name: string;
  appearance: string;
  background: string;
  accent: string;
  text: string;
  builtin: boolean;
}

export interface GatoConfigSnapshot {
  default_profile: string;
  theme_name: string;
  theme_overrides: Record<string, string>;
  tmux_socket_name: string | null;
  mux_backend?: string | null;
  mux_vt_engine?: string | null;
  mux_detach_key?: string | null;
  mux_scrollback_lines?: number | null;
  unread_indicator: boolean;
  favorites_first: boolean;
  delete_to_trash: boolean;
  yolo_mode_default: boolean;
  snooze_duration_minutes: number;
  row_tag: string;
  idle_decay_minutes: number;
  archived_section_collapsed: boolean;
  inactive_section_collapsed: boolean;
  recent_ssh_hosts: string[];
}

export interface AppBootstrapInfo {
  app_dir: string;
  platform: string;
  daemon_url: string | null;
  daemon_running: boolean;
  daemon_error: string | null;
  gato_binary: string | null;
  default_profile: string;
  tmux_socket: string | null;
  mux_backend?: string;
  mux_socket?: string | null;
  mux_vt_engine?: string | null;
  mux_daemon_running?: boolean;
  tmux_available?: boolean;
  active_theme: ThemePalette;
  available_themes: ThemeSummary[];
  config: GatoConfigSnapshot;
  remote_ssh_tools: string[];
  initial_sessions?: GatoSession[];
  initial_workspace_ordering?: string[];
  initial_profiles?: ProfileInfo[];
  media_server_url?: string | null;
  media_server_token?: string | null;
  initial_resume_state?: string | null;
}

export type MuxBackendKind = "native" | "tmux" | "direct";

export type PtyPaneKind = "agent" | "terminal" | "container_terminal" | "lazygit";

export interface PtyAttachResult {
  key: string;
  tmux_session: string;
  reused_warm: boolean;
  backend?: MuxBackendKind;
}

export interface TerminalSnapshot {
  /** Base64-encoded raw VT/ANSI terminal output bytes. */
  data: string;
  /** Unix epoch timestamp in milliseconds when the snapshot was last saved. */
  saved_at_ms: number;
  /** Raw byte length of the saved terminal snapshot. */
  byte_len: number;
}

export type PtyEvent =
  | { event: "data"; data: string }
  | { event: "exited"; reason: string };

export interface SessionsChangedEvent {
  reason: string;
}

export interface ChatChangedEvent {
  profile: string | null;
}

export interface ConfigChangedEvent {
  theme: ThemePalette;
  default_profile: string;
}

export interface LocalMediaInfo {
  exists: boolean;
  kind: "image" | "pdf" | "video" | string | null;
  mime: string | null;
  sizeBytes: number;
  resolvedPath: string | null;
  filename: string;
  modifiedMs?: number | null;
  mtimeMs?: number | null;
}

export interface WorkspaceMediaEntry {
  path: string;
  relativePath: string;
  filename: string;
  kind: "image" | "pdf" | "video" | string;
  mime: string;
  sizeBytes: number;
  modifiedMs: number;
  source: "workspace" | "artifact" | string;
}

export interface ChatTimelineToolCall {
  id: string;
  name: string;
  status: "running" | "done" | "error" | string;
  inputSummary: string | null;
  outputPreview: string | null;
  filePath: string | null;
}

export interface ChatTimelineItem {
  id: string;
  role: "user" | "assistant" | "system" | "status" | string;
  markdown: string;
  thinking: string | null;
  toolCalls: ChatTimelineToolCall[];
  timestamp: string | null;
  turnId: string | null;
  streaming: boolean;
}

export interface SessionChatTimeline {
  sessionId: string;
  source:
    | "acp"
    | "jsonl"
    | "terminal_mirror"
    | "cached_history"
    | "saved_snapshot"
    | "empty"
    | string;
  viewMode: "structured" | "terminal" | string;
  fingerprint: string;
  unchanged: boolean;
  items: ChatTimelineItem[];
  canSendAcp: boolean;
  canCancel: boolean;
  agentRunning: boolean;
  artifactDir: string | null;
  transcriptPath: string | null;
  savedAtMs?: number | null;
}

export interface AcpPromptImage {
  dataBase64: string;
  mimeType: string;
  name?: string;
  kind?: "image" | "resource";
  path?: string;
}

export interface PasteImageResult {
  path: string;
}

export interface StagedFileResult {
  path: string;
  relative_path: string;
  name: string;
  size: number;
  mime: string;
  is_image: boolean;
}

export interface PromptQueueItem {
  id: string;
  prompt: string;
  created_at?: string;
}

export interface PromptQueueResponse {
  items: PromptQueueItem[];
}

export interface EnqueuePromptResponse {
  item: PromptQueueItem;
}

export interface SessionUsageSummary {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens?: number;
  context_used?: number;
  context_limit?: number;
  context_pct?: number;
  cost_usd?: number;
  model?: string;
}

export interface WorkspaceCheckpoint {
  id: string;
  tree_sha: string;
  label: string;
  created_at: string;
  dirty_files: number;
}

export interface WorkspaceCheckpointsResponse {
  checkpoints: WorkspaceCheckpoint[];
}

export interface CreateWorkspaceCheckpointResponse {
  checkpoint: WorkspaceCheckpoint;
}

export interface RestoreWorkspaceCheckpointResponse {
  ok: boolean;
  restored_files: number;
}

export interface SideQuestionHistoryTurn {
  role: "user" | "assistant";
  content: string;
}

export interface SideQuestionRequest {
  requestId: string;
  sessionId: string;
  tool: string;
  projectPath: string;
  question: string;
  quotedText?: string | null;
  contextSummary?: string | null;
  sideHistory?: SideQuestionHistoryTurn[];
}

export type SideQuestionEvent =
  | { event: "started"; requestId: string; agent: string }
  | { event: "delta"; requestId: string; text: string }
  | { event: "done"; requestId: string; agent: string; fullText: string }
  | { event: "error"; requestId: string; message: string }
  | { event: "cancelled"; requestId: string };

// ============================================================================
// IPC Command Wrappers
// ============================================================================

export const gatoIpc = {
  bootstrap: () => invoke<AppBootstrapInfo>("bootstrap"),
  loadDesktopResumeState: () => invoke<string | null>("load_desktop_resume_state"),
  saveDesktopResumeState: (stateJson: string) =>
    invoke<void>("save_desktop_resume_state", { stateJson }),
  getActiveTheme: () => invoke<ThemePalette>("get_active_theme"),
  listAvailableThemes: () => invoke<ThemeSummary[]>("list_available_themes"),
  setThemePreview: (name: string, persist = false) =>
    invoke<ThemePalette>("set_theme_preview", { name, persist }),
  listSshHosts: () => invoke<SshHostEntry[]>("list_ssh_hosts"),
  listRemoteMachines: () => invoke<RemoteMachineStatus[]>("list_remote_machines"),
  connectRemoteMachine: (host: string, label?: string, autoConnect?: boolean) =>
    invoke<RemoteMachineStatus>("connect_remote_machine", {
      host,
      label: label ?? null,
      autoConnect: autoConnect ?? null,
    }),
  disconnectRemoteMachine: (host: string) =>
    invoke<RemoteMachineStatus>("disconnect_remote_machine", { host }),
  removeRemoteMachine: (host: string) =>
    invoke<RemoteMachineStatus[]>("remove_remote_machine", { host }),
  setRemoteMachineAutoConnect: (host: string, autoConnect: boolean) =>
    invoke<RemoteMachineStatus>("set_remote_machine_auto_connect", {
      host,
      autoConnect,
    }),
  syncRemoteMachines: () => invoke<RemoteMachineStatus[]>("sync_remote_machines"),
  installRemoteMachineGato: (host: string, fromRelease = false) =>
    invoke<RemoteGatoInstallResult>("install_remote_machine_gato", {
      host,
      fromRelease,
    }),

  listSessions: (scope?: "live" | "trashed" | "all") =>
    invoke<SessionsEnvelope>("list_sessions", { scope }),
  createSession: (payload: CreateSessionPayload) =>
    invoke<GatoSession>("create_session", { payload }),
  startSession: (id: string) => invoke<GatoSession>("start_session", { id }),
  stopSession: (id: string) => invoke<GatoSession>("stop_session", { id }),
  ensureSession: (id: string) => invoke<unknown>("ensure_session", { id }),
  renameSession: (id: string, title: string, renameBranch = false) =>
    invoke<GatoSession>("rename_session", { id, title, renameBranch }),
  deleteSession: (id: string, options?: DeleteSessionOptions) =>
    invoke<unknown>("delete_session", { id, options }),
  trashSession: (id: string, killPane = true) =>
    invoke<GatoSession>("trash_session", { id, killPane }),
  restoreSession: (id: string) => invoke<GatoSession>("restore_session", { id }),
  archiveSession: (id: string, archived: boolean, killPane = true) =>
    invoke<GatoSession>("archive_session", { id, archived, killPane }),
  snoozeSession: (id: string, minutes: number | null) =>
    invoke<GatoSession>("snooze_session", { id, minutes }),
  toggleUnread: (id: string, unread: boolean) =>
    invoke<GatoSession>("toggle_unread", { id, unread }),
  pinSession: (id: string, pinned: boolean) =>
    invoke<GatoSession>("pin_session", { id, pinned }),
  setSessionColor: (id: string, color: string | null) =>
    invoke<GatoSession>("set_session_color", { id, color }),
  sendSessionInput: (id: string, message: string, revive = true) =>
    invoke<unknown>("send_session_input", { id, message, revive }),
  pasteSessionImage: (id: string, dataBase64: string, mime = "image/png") =>
    invoke<PasteImageResult>("paste_session_image", { id, dataBase64, mime }),
  stageLocalFiles: (sessionId: string, paths: string[]) =>
    invoke<StagedFileResult[]>("stage_local_files", { sessionId, paths }),
  uploadSessionFile: (
    sessionId: string,
    filename: string,
    dataBase64: string,
    mime?: string,
  ) =>
    invoke<StagedFileResult>("upload_session_file", {
      sessionId,
      filename,
      mime,
      dataBase64,
    }),
  pickUploadFiles: () => invoke<string[]>("pick_upload_files"),

  listPromptQueue: (sessionId: string) =>
    invoke<PromptQueueResponse>("list_prompt_queue", { sessionId }),
  enqueuePrompt: (sessionId: string, prompt: string) =>
    invoke<EnqueuePromptResponse>("enqueue_prompt", { sessionId, prompt }),
  updateQueuedPrompt: (sessionId: string, itemId: string, prompt: string) =>
    invoke<{ ok: boolean }>("update_queued_prompt", {
      sessionId,
      itemId,
      prompt,
    }),
  deleteQueuedPrompt: (sessionId: string, itemId: string) =>
    invoke<{ ok: boolean }>("delete_queued_prompt", { sessionId, itemId }),
  mergeSendPromptQueue: (sessionId: string) =>
    invoke<{ ok: boolean }>("merge_send_prompt_queue", { sessionId }),

  getSessionUsage: (sessionId: string) =>
    invoke<SessionUsageSummary>("get_session_usage", { sessionId }),

  listWorkspaceCheckpoints: (sessionId: string) =>
    invoke<WorkspaceCheckpointsResponse>("list_workspace_checkpoints", {
      sessionId,
    }),
  createWorkspaceCheckpoint: (sessionId: string, label?: string) =>
    invoke<CreateWorkspaceCheckpointResponse>("create_workspace_checkpoint", {
      sessionId,
      label,
    }),
  restoreWorkspaceCheckpoint: (sessionId: string, checkpointId: string) =>
    invoke<RestoreWorkspaceCheckpointResponse>("restore_workspace_checkpoint", {
      sessionId,
      checkpointId,
    }),
  listSessionFiles: (id: string) =>
    invoke<SessionFilesResponse>("list_session_files", { id }),
  listSessionDir: (sessionId: string, relPath?: string, showHidden?: boolean) =>
    invoke<SessionDirResponse>("list_session_dir", {
      sessionId,
      relPath: relPath ?? undefined,
      showHidden: showHidden ?? false,
    }),
  readSessionFile: (id: string, path: string) =>
    invoke<SessionFileContentResponse>("read_session_file", { id, path }),
  setDiffBase: (id: string, base: string | null, repo?: string) =>
    invoke<GatoSession>("set_diff_base", { id, base, repo }),
  openExternal: (pathOrUrl: string, target: ExternalOpenTarget) =>
    invoke<void>("open_external", { pathOrUrl, target }),
  getGitQuickStatus: (projectPath: string, baseBranch?: string, includePr = false) =>
    invoke<GitQuickStatus>("get_git_quick_status", { projectPath, baseBranch, includePr }),
  detectProjectActions: (projectPath: string) =>
    invoke<ProjectAction[]>("detect_project_actions", { projectPath }),
  sendNativeNotification: (title: string, body: string, tool?: string) =>
    invoke<void>("send_native_notification", { title, body, tool }),
  forkSession: (sourceId: string, title?: string) =>
    invoke<GatoSession>("fork_session", { sourceId, title }),
  openTerminal: (id: string, index = 0) =>
    invoke<unknown>("open_terminal", { id, index }),
  closeTerminal: (sessionId: string, index: number) =>
    invoke<{ ok: boolean }>("close_terminal", { sessionId, index }),
  syncLazygitTheme: (payload: SyncLazygitThemePayload) =>
    invoke<SyncLazygitThemeResponse>("sync_lazygit_theme", {
      accent: payload.accent,
      border: payload.border,
      waiting: payload.waiting,
      selection: payload.selection,
      sessionSelection: payload.sessionSelection,
      diffDelete: payload.diffDelete,
      isLight: payload.isLight,
      nerdFont: payload.nerdFont,
    }),

  listProfiles: () => invoke<ProfileInfo[]>("list_profiles"),
  listAgents: () => invoke<AgentInfo[]>("list_agents"),
  listGroups: () => invoke<unknown>("list_groups"),
  listDiffFiles: (id: string) => invoke<DiffFilesResponse>("list_diff_files", { id }),
  getDiffFile: (id: string, path: string, repo?: string) =>
    invoke<DiffFileContent>("get_diff_file", { id, path, repo }),
  getSessionOutput: (id: string, lines = 200, format: "text" | "ansi" = "text") =>
    invoke<SessionOutputResponse>("get_session_output", { id, lines, format }),
  browseFilesystem: (path: string, filter?: string) =>
    invoke<unknown>("browse_filesystem", { path, filter }),
  listGitBranches: (path: string) => invoke<unknown>("list_git_branches", { path }),

  listChatPeers: (includeInactive = false, profile?: string) =>
    invoke<ChatPeersResponse>("list_chat_peers", { includeInactive, profile }),
  listChatMessages: (params?: {
    peerId?: string;
    sinceSeq?: number;
    limit?: number;
    includeBroadcasts?: boolean;
    profile?: string;
  }) =>
    invoke<ChatMessagesResponse>("list_chat_messages", {
      peerId: params?.peerId,
      sinceSeq: params?.sinceSeq,
      limit: params?.limit,
      includeBroadcasts: params?.includeBroadcasts,
      profile: params?.profile,
    }),
  sendChatMessage: (payload: SendChatPayload, sourceTool?: string) => {
    const resolvedSourceTool =
      sourceTool ?? payload.sourceTool ?? payload.source_tool ?? "desktop";
    const { sourceTool: _camelSourceTool, ...rest } = payload;
    return invoke<SendChatResponse>("send_chat_message", {
      payload: {
        ...rest,
        source_tool: resolvedSourceTool,
      },
      sourceTool: resolvedSourceTool,
    });
  },
  instructChatAgent: (payload: InstructChatPayload) =>
    invoke<InstructChatResponse>("instruct_chat_agent", { payload }),

  resolveLocalMedia: (path: string, root?: string, artifactDir?: string) =>
    invoke<LocalMediaInfo>("resolve_local_media", { path, root, artifactDir }),
  listSessionMedia: (root: string, artifactDir?: string, limit?: number) =>
    invoke<WorkspaceMediaEntry[]>("list_session_media", {
      root,
      artifactDir: artifactDir ?? null,
      limit: limit ?? null,
    }),
  getSessionChatTimeline: (
    id: string,
    sinceFingerprint?: string,
    limit?: number
  ) =>
    invoke<SessionChatTimeline>("get_session_chat_timeline", {
      id,
      sinceFingerprint,
      limit,
    }),
  sendAcpPrompt: (id: string, prompt: string, images?: AcpPromptImage[]) =>
    invoke<unknown>("send_acp_prompt", { id, prompt, images }),
  cancelAcpTurn: (id: string) => invoke<unknown>("cancel_acp_turn", { id }),
  switchSessionView: (id: string, view: "structured" | "terminal") =>
    invoke<unknown>("switch_session_view", { id, view }),

  ptyAttach: (
    params: {
      sessionId: string;
      title?: string;
      workingDir?: string;
      paneKind?: PtyPaneKind;
      terminalIndex?: number;
      cols: number;
      rows: number;
      tool?: string;
      yoloMode?: boolean;
      sshHost?: string | null;
      sshRemoteTmux?: boolean;
      profile?: string;
    },
    onEvent: (ev: PtyEvent) => void
  ) => {
    const channel = new Channel<PtyEvent>();
    channel.onmessage = onEvent;
    return invoke<PtyAttachResult>("pty_attach", {
      sessionId: params.sessionId,
      title: params.title,
      workingDir: params.workingDir,
      paneKind: params.paneKind ?? "agent",
      terminalIndex: params.terminalIndex,
      cols: params.cols,
      rows: params.rows,
      tool: params.tool,
      yoloMode: params.yoloMode,
      sshHost: params.sshHost ?? undefined,
      sshRemoteTmux: params.sshRemoteTmux,
      profile: params.profile,
      onEvent: channel,
    });
  },
  ptyWrite: (key: string, data: string) => invoke<void>("pty_write", { key, data }),
  ptyResize: (key: string, cols: number, rows: number) =>
    invoke<void>("pty_resize", { key, cols, rows }),
  ptyDetach: (key: string) => invoke<void>("pty_detach", { key }),
  ptyKill: (key: string) => invoke<void>("pty_kill", { key }),
  ptyGetSnapshot: (sessionId: string, paneKind: PtyPaneKind = "agent") =>
    invoke<TerminalSnapshot | null>("pty_get_snapshot", { sessionId, paneKind }),

  listInstalledFonts: (forceRefresh = false) =>
    invoke<import("./fonts").InstalledFontInfo[]>("list_installed_fonts", {
      forceRefresh,
    }),
  loadFontFamilyFaces: (family: string) =>
    invoke<import("./fonts").FontFaceDescriptor[]>("load_font_family_faces", {
      family,
    }),
  loadFontFaceBytes: (id: string) =>
    invoke<ArrayBuffer>("load_font_face_bytes", { id }),

  listAgentSlashCommands: (tool: string, projectPath?: string) =>
    invoke<import("./slashCommands").AgentSlashCommand[]>(
      "list_agent_slash_commands",
      {
        tool,
        projectPath: projectPath ?? null,
      },
    ),
  sendSlashCommand: (id: string, command: string, revive = true) =>
    invoke<unknown>("send_slash_command", { id, command, revive }),
  askSideQuestion: (
    request: SideQuestionRequest,
    onEvent: (ev: SideQuestionEvent) => void,
  ) => {
    const channel = new Channel<SideQuestionEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("ask_side_question", {
      request,
      onEvent: channel,
    });
  },
  cancelSideQuestion: (requestId: string) =>
    invoke<boolean>("cancel_side_question", { requestId }),

  onSessionsChanged: (cb: (ev: SessionsChangedEvent) => void): Promise<UnlistenFn> =>
    listen<SessionsChangedEvent>("gato:sessions-changed", (e) => cb(e.payload)),
  onChatChanged: (cb: (ev: ChatChangedEvent) => void): Promise<UnlistenFn> =>
    listen<ChatChangedEvent>("gato:chat-changed", (e) => cb(e.payload)),
  onConfigChanged: (cb: (ev: ConfigChangedEvent) => void): Promise<UnlistenFn> =>
    listen<ConfigChangedEvent>("gato:config-changed", (e) => cb(e.payload)),
  onRemoteMachinesChanged: (
    cb: (machines: RemoteMachineStatus[]) => void
  ): Promise<UnlistenFn> =>
    listen<RemoteMachineStatus[]>("gato:remote-machines-changed", (e) =>
      cb(e.payload)
    ),
};

// Auto-initialize singleton Tauri v2 native drag-and-drop router (no-op in jsdom/browser)
ensureNativeDragDropBridge();
