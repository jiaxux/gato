//! Shared IPC & REST wire models for Gato Desktop.
//!
//! Field names and serde defaults mirror `src/server/api/{sessions,chat,system}.rs`
//! in `/Users/jixing/Code/gato` verbatim so the desktop frontend and `gato serve`
//! stay in strict lockstep without failing on omitted optional fields.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ============================================================================
// Sessions
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CleanupDefaults {
    #[serde(default)]
    pub delete_worktree: bool,
    #[serde(default)]
    pub delete_branch: bool,
    #[serde(default)]
    pub delete_sandbox: bool,
    #[serde(default)]
    pub delete_to_trash: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceRepoSummary {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub source_path: String,
    #[serde(default)]
    pub branch: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanSummary {
    #[serde(default)]
    pub current_step_title: Option<String>,
    #[serde(default)]
    pub completed: u32,
    #[serde(default)]
    pub total: u32,
}

fn default_view() -> String {
    "terminal".to_string()
}

/// Wire representation of a session returned by `GET /api/sessions` and
/// single-session mutation endpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatoSession {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub artifact_dir: String,
    #[serde(default)]
    pub group_path: String,
    #[serde(default)]
    pub tool: String,
    /// PascalCase wire status (`Running`, `Waiting`, `Idle`, `Stopped`, `Error`,
    /// `Starting`, `Creating`, `Deleting`, `Unknown`).
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub dormant: bool,
    #[serde(default)]
    pub yolo_mode: bool,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_accessed_at: Option<String>,
    #[serde(default)]
    pub idle_entered_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub main_repo_path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub base_branch_override: Option<String>,
    #[serde(default)]
    pub is_sandboxed: bool,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_remote_tmux: bool,
    /// When populated, this session is live-synced from a connected remote
    /// machine's `gato` instance (composite ID `remote::<host>::<remote_id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_machine_host: Option<String>,
    /// Raw session ID on the remote machine when synced via `RemoteMachineManager`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_session_id: Option<String>,
    #[serde(default)]
    pub scratch: bool,
    #[serde(default)]
    pub favorited: bool,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub urgent: bool,
    #[serde(default)]
    pub pinned_at: Option<String>,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub snoozed_until: Option<String>,
    #[serde(default)]
    pub trashed_at: Option<String>,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub has_managed_worktree: bool,
    #[serde(default)]
    pub has_cleanable_worktree: bool,
    #[serde(default)]
    pub tie_workdir_to_name: bool,
    #[serde(default)]
    pub default_name: bool,
    #[serde(default)]
    pub has_terminal: bool,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub cleanup_defaults: CleanupDefaults,
    #[serde(default)]
    pub remote_owner: Option<String>,
    #[serde(default)]
    pub remote_owner_key: Option<String>,
    #[serde(default = "default_view")]
    pub view: String,
    #[serde(default)]
    pub acp_capable: bool,
    #[serde(default)]
    pub acp_can_fork: bool,
    #[serde(default)]
    pub acp_session_id: Option<String>,
    #[serde(default)]
    pub acp_agent: Option<String>,
    #[serde(default)]
    pub claude_fullscreen: bool,
    #[serde(default)]
    pub workspace_repos: Vec<WorkspaceRepoSummary>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub plan_summary: Option<PlanSummary>,
    #[serde(default)]
    pub chat_unread: usize,
    #[serde(default)]
    pub chat_active: bool,
    #[serde(default)]
    pub swarm_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_status: Option<String>,
    #[serde(default)]
    pub hibernated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionsEnvelope {
    #[serde(default)]
    pub sessions: Vec<GatoSession>,
    #[serde(default)]
    pub workspace_ordering: Vec<String>,
}

/// Persisted configuration for a remote machine whose `gato` sessions can be
/// auto-connected and auto-synced into Gato Desktop.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMachineConfig {
    pub host: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// Live connection & sync status of a configured remote machine surfaced to the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMachineStatus {
    pub host: String,
    pub label: String,
    pub auto_connect: bool,
    /// `"disconnected" | "connecting" | "connected" | "needs_login" | "error"`
    pub status: String,
    /// `"daemon" | "cli" | "none"`
    pub mode: String,
    pub session_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub needs_login: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_warning: Option<String>,
}

/// Result of installing or upgrading the `gato` CLI binary on a remote machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteGatoInstallResult {
    pub host: String,
    pub remote_bin: String,
    pub platform: String,
    pub version: String,
    /// `"local_upload" | "remote_release" | "local_release_upload"`
    pub source: String,
    pub serve_restarted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RemoteMachineStatus>,
}

/// Request payload for `POST /api/sessions` (Local, Worktree, Sandbox, Scratch,
/// Fork, Structured, and Remote SSH sessions).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateSessionPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub path: String,
    pub tool: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub yolo_mode: bool,
    #[serde(default)]
    pub worktree_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub create_new_branch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub sandbox: bool,
    #[serde(default)]
    pub extra_args: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_image: Option<String>,
    #[serde(default)]
    pub extra_env: Vec<String>,
    #[serde(default)]
    pub extra_repo_paths: Vec<String>,
    #[serde(default)]
    pub command_override: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_instruction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    #[serde(default)]
    pub scratch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_hooks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub ssh_remote_tmux: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeleteSessionOptions {
    #[serde(default)]
    pub delete_worktree: bool,
    #[serde(default)]
    pub delete_branch: bool,
    #[serde(default)]
    pub delete_sandbox: bool,
    #[serde(default)]
    pub force_delete: bool,
    #[serde(default)]
    pub keep_scratch: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionOutputResponse {
    #[serde(default)]
    pub lines: usize,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub content: String,
}

// ============================================================================
// Agent Chat Bus
// ============================================================================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    #[default]
    Message,
    Ask,
    Reply,
    Broadcast,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub seq: u64,
    pub ts: String,
    pub from_id: String,
    pub from_title: String,
    #[serde(default)]
    pub from_tool: String,
    #[serde(default)]
    pub to_id: Option<String>,
    #[serde(default)]
    pub to_group: Option<String>,
    #[serde(default)]
    pub to_title: String,
    #[serde(default)]
    pub reply_to: Option<u64>,
    #[serde(default)]
    pub kind: ChatKind,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub delivered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPeerSummary {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_self: bool,
    #[serde(default)]
    pub is_structured: bool,
    #[serde(default)]
    pub unread: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatPeersResponse {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub peers: Vec<ChatPeerSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatMessagesResponse {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub latest_seq: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeliveryOutcome {
    #[serde(default)]
    pub delivered: bool,
    #[serde(default)]
    pub woke_waiter: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BroadcastRecipientResult {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub delivered: bool,
    #[serde(default)]
    pub error: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendChatPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ChatKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default = "default_true")]
    pub deliver: bool,
    #[serde(default = "default_true")]
    pub revive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, alias = "sourceTool", skip_serializing_if = "Option::is_none")]
    pub source_tool: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendChatResponse {
    pub profile: String,
    pub message: ChatMessage,
    #[serde(default)]
    pub delivery: Option<DeliveryOutcome>,
    #[serde(default)]
    pub recipients: Option<Vec<BroadcastRecipientResult>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructChatPayload {
    pub from: String,
    pub to: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, alias = "sourceTool", skip_serializing_if = "Option::is_none")]
    pub source_tool: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructChatResponse {
    pub profile: String,
    pub message: ChatMessage,
    pub delivery: DeliveryOutcome,
}

// ============================================================================
// Git Diff
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiffFileSummary {
    pub path: String,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub additions: usize,
    #[serde(default)]
    pub deletions: usize,
    #[serde(default)]
    pub repo_name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoBaseInfo {
    #[serde(default)]
    pub repo_name: Option<String>,
    #[serde(default)]
    pub base_branch: String,
    #[serde(default)]
    pub repo_path: String,
    #[serde(default)]
    pub base_override: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiffFilesResponse {
    #[serde(default)]
    pub files: Vec<DiffFileSummary>,
    #[serde(default)]
    pub per_repo_bases: Vec<RepoBaseInfo>,
    #[serde(default)]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiffFileContent {
    pub file: DiffFileSummary,
    #[serde(default)]
    pub old_content: String,
    #[serde(default)]
    pub new_content: String,
    #[serde(default)]
    pub patch: String,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionFilesResponse {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionFileContentResponse {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_symlink: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDirResponse {
    pub dir: String,
    pub entries: Vec<SessionDirEntry>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub is_remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LazygitThemeSyncResponse {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LazygitThemeInput {
    pub accent: String,
    pub border: String,
    pub waiting: String,
    pub selection: String,
    pub session_selection: String,
    pub diff_delete: String,
    pub is_light: bool,
    pub nerd_font: bool,
}

// ============================================================================
// System, Profiles, Agents, SSH & Themes
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileInfo {
    pub name: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentInfo {
    #[serde(default)]
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub binary: String,
    #[serde(default)]
    pub host_only: bool,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub install_hint: String,
    #[serde(default)]
    pub oneshot_capable: bool,
    #[serde(default)]
    pub acp_capable: bool,
    #[serde(default)]
    pub acp_installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshHostEntry {
    pub alias: String,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub recent: bool,
    #[serde(default)]
    pub label: String,
}

/// Complete resolved theme palette matching Gato's `themes/builtin/*.toml`
/// plus full 16-color ANSI palette for `@xterm/xterm`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThemePalette {
    pub name: String,
    /// `"dark"` or `"light"`
    pub appearance: String,
    pub background: String,
    pub border: String,
    pub terminal_border: String,
    pub selection: String,
    pub session_selection: String,
    pub title: String,
    pub text: String,
    pub dimmed: String,
    pub hint: String,
    pub running: String,
    pub waiting: String,
    pub fresh_idle: String,
    pub idle: String,
    pub unread: String,
    pub error: String,
    pub terminal_active: String,
    pub group: String,
    pub search: String,
    pub accent: String,
    pub diff_add: String,
    pub diff_delete: String,
    pub diff_modified: String,
    pub diff_header: String,
    pub help_key: String,
    pub branch: String,
    pub sandbox: String,
    /// 16 ANSI terminal colors (0..7 normal, 8..15 bright) for `@xterm/xterm`.
    pub ansi: [String; 16],
    pub cursor: String,
    pub cursor_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThemeSummary {
    pub name: String,
    pub appearance: String,
    pub background: String,
    pub accent: String,
    pub text: String,
    pub builtin: bool,
}

/// Subset of `~/.gato/config.toml` surfaced to the desktop UI so both terminal
/// `gato` and `Gato Desktop` behave identically from one shared config.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatoConfigSnapshot {
    #[serde(default)]
    pub default_profile: String,
    #[serde(default)]
    pub theme_name: String,
    #[serde(default)]
    pub theme_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub tmux_socket_name: Option<String>,
    #[serde(default)]
    pub mux_backend: Option<String>,
    #[serde(default)]
    pub mux_vt_engine: Option<String>,
    #[serde(default)]
    pub mux_detach_key: Option<String>,
    #[serde(default)]
    pub mux_scrollback_lines: Option<usize>,
    #[serde(default = "default_true")]
    pub unread_indicator: bool,
    #[serde(default = "default_true")]
    pub favorites_first: bool,
    #[serde(default = "default_true")]
    pub delete_to_trash: bool,
    #[serde(default)]
    pub yolo_mode_default: bool,
    #[serde(default = "default_snooze_minutes")]
    pub snooze_duration_minutes: u32,
    #[serde(default)]
    pub row_tag: String,
    #[serde(default)]
    pub idle_decay_minutes: u64,
    #[serde(default)]
    pub archived_section_collapsed: bool,
    #[serde(default)]
    pub inactive_section_collapsed: bool,
    #[serde(default)]
    pub recent_ssh_hosts: Vec<String>,
}

fn default_snooze_minutes() -> u32 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppBootstrapInfo {
    pub app_dir: String,
    pub platform: String,
    pub daemon_url: Option<String>,
    pub daemon_running: bool,
    pub daemon_error: Option<String>,
    pub gato_binary: Option<String>,
    pub default_profile: String,
    pub tmux_socket: Option<String>,
    pub mux_backend: String,
    pub mux_socket: Option<String>,
    pub mux_vt_engine: Option<String>,
    pub mux_daemon_running: bool,
    pub tmux_available: bool,
    pub active_theme: ThemePalette,
    pub available_themes: Vec<ThemeSummary>,
    pub config: GatoConfigSnapshot,
    pub remote_ssh_tools: Vec<String>,
    /// Instant disk-hydrated sessions (overlaid with live `muxd` + hook statuses)
    /// bundled directly in `bootstrap()` for <10ms first-frame sidebar & terminal paint.
    #[serde(default)]
    pub initial_sessions: Vec<GatoSession>,
    /// Persisted `<app_dir>/workspace-ordering.json` order bundled with `initial_sessions`.
    #[serde(default)]
    pub initial_workspace_ordering: Vec<String>,
    /// Local profile metadata bundled directly in `bootstrap()`.
    #[serde(default)]
    pub initial_profiles: Vec<ProfileInfo>,
    /// Authenticated loopback HTTP/1.1 Range media server origin (`http://127.0.0.1:<port>`).
    #[serde(default)]
    pub media_server_url: Option<String>,
    /// Per-launch 256-bit random auth token required by the loopback media server.
    #[serde(default)]
    pub media_server_token: Option<String>,
    /// Persisted `<app_dir>/desktop-state/resume-state.json` raw JSON (`<= 1 MiB`),
    /// bundled directly in `bootstrap()` for cross-restart workspace resume continuity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_resume_state: Option<String>,
}

// ============================================================================
// PTY Streaming
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MuxBackendKind {
    /// Persistent detached Ghostty/PTY daemon (`gato __muxd`) over Unix socket.
    #[default]
    Native,
    /// Legacy external `tmux` server attach (`tmux attach-session`).
    Tmux,
    /// Direct in-process `portable-pty` (zero `tmux`, zero external daemon).
    Direct,
}

impl MuxBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Tmux => "tmux",
            Self::Direct => "direct",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyPaneKind {
    Agent,
    Terminal,
    ContainerTerminal,
    Lazygit,
}

impl PtyPaneKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Terminal => "terminal",
            Self::ContainerTerminal => "container_terminal",
            Self::Lazygit => "lazygit",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtyAttachResult {
    pub key: String,
    pub tmux_session: String,
    pub reused_warm: bool,
    pub backend: MuxBackendKind,
}

/// Discriminated union streamed over Tauri v2 `Channel<PtyEvent>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum PtyEvent {
    /// Base64-encoded raw VT/ANSI byte chunk from the attached PTY.
    Data { data: String },
    /// The attached terminal stream or child process exited/detached.
    Exited { reason: String },
}

// ============================================================================
// Local Media Resolution & Session Chat Timeline (Orca-style Rich Chat)
// ============================================================================

/// Stat/metadata result for `resolve_local_media`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalMediaInfo {
    pub exists: bool,
    pub kind: Option<String>,
    pub mime: Option<String>,
    pub size_bytes: u64,
    pub resolved_path: Option<String>,
    pub filename: String,
    #[serde(default)]
    pub modified_ms: Option<u64>,
    #[serde(default)]
    pub mtime_ms: Option<u64>,
}

/// Discovered workspace or artifact media entry returned by `list_session_media`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMediaEntry {
    pub path: String,
    pub relative_path: String,
    pub filename: String,
    pub kind: String,
    pub mime: String,
    pub size_bytes: u64,
    pub modified_ms: u64,
    /// `"workspace"` | `"artifact"`
    pub source: String,
}

/// Normalized tool call card attached to a [`ChatTimelineItem`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChatTimelineToolCall {
    pub id: String,
    pub name: String,
    /// `"running"` | `"done"` | `"error"`
    pub status: String,
    pub input_summary: Option<String>,
    pub output_preview: Option<String>,
    pub file_path: Option<String>,
}

/// Single renderable message or status item in a session chat timeline.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChatTimelineItem {
    pub id: String,
    /// `"user"` | `"assistant"` | `"system"` | `"status"`
    pub role: String,
    pub markdown: String,
    pub thinking: Option<String>,
    pub tool_calls: Vec<ChatTimelineToolCall>,
    pub timestamp: Option<String>,
    pub turn_id: Option<String>,
    pub streaming: bool,
}

/// Unified session chat timeline returned by `get_session_chat_timeline`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionChatTimeline {
    pub session_id: String,
    /// `"acp"` | `"jsonl"` | `"terminal_mirror"` | `"cached_history"` | `"saved_snapshot"` | `"empty"`
    pub source: String,
    /// `"structured"` | `"terminal"`
    pub view_mode: String,
    pub fingerprint: String,
    pub unchanged: bool,
    pub items: Vec<ChatTimelineItem>,
    pub can_send_acp: bool,
    pub can_cancel: bool,
    pub agent_running: bool,
    pub artifact_dir: Option<String>,
    pub transcript_path: Option<String>,
    /// Unix epoch timestamp (ms) when a `"cached_history"` or `"saved_snapshot"` timeline was persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at_ms: Option<u64>,
}

/// Base64 image or file resource attachment uploaded via `send_acp_prompt`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptImage {
    #[serde(alias = "data_base64", alias = "data")]
    pub data_base64: String,
    #[serde(alias = "mime_type")]
    pub mime_type: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Optional explicit ACP attachment kind (`"image"`, `"resource"`, or `"audio"`).
    /// When omitted, inferred from `mime_type` (`image/*` -> `"image"`, `audio/*` -> `"audio"`,
    /// everything else -> `"resource"`).
    #[serde(default)]
    pub kind: Option<String>,
}

// ============================================================================
// File Uploads, Prompt Queue, Usage, Checkpoints, Git Write & Hub Models (#13)
// ============================================================================

/// Generic `{ ok: boolean }` IPC response.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OkResponse {
    pub ok: bool,
}

/// Staged file metadata returned by `stage_local_files` and `upload_session_file`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagedFileResult {
    pub path: String,
    pub relative_path: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub is_image: bool,
}

/// Normalized response from `paste_session_image`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasteImageResponse {
    pub path: String,
}

/// Single queued prompt item returned by `list_prompt_queue` / `enqueue_prompt`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptQueueItem {
    pub id: String,
    #[serde(alias = "text")]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptQueueResponse {
    #[serde(default)]
    pub items: Vec<PromptQueueItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnqueuePromptResponse {
    pub item: PromptQueueItem,
}

/// Token & context-window usage summary returned by `get_session_usage`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionUsageResponse {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Workspace file checkpoint snapshot metadata (`git write-tree`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceCheckpoint {
    pub id: String,
    pub tree_sha: String,
    pub label: String,
    pub created_at: String,
    #[serde(default)]
    pub dirty_files: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceCheckpointsResponse {
    #[serde(default)]
    pub checkpoints: Vec<WorkspaceCheckpoint>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateCheckpointResponse {
    pub checkpoint: WorkspaceCheckpoint,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreCheckpointResponse {
    pub ok: bool,
    #[serde(default)]
    pub restored_files: usize,
}

/// Git commit result returned by `git_commit`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitCommitResponse {
    pub sha: String,
    pub summary: String,
}

/// Git push result returned by `git_push`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitPushResponse {
    pub ok: bool,
    #[serde(default)]
    pub output: String,
}

/// Unmerged / conflicted files list returned by `git_get_conflicts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitConflictsResponse {
    #[serde(default)]
    pub files: Vec<String>,
}

/// Individual PR check item returned inside `GitPrChecksResponse`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCheckItem {
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// PR metadata + CI checks list returned by `git_get_pr_checks`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitPrChecksResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default)]
    pub checks: Vec<PrCheckItem>,
}

/// Failed CI check logs returned by `git_get_failed_check_logs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitFailedCheckLogsResponse {
    #[serde(default)]
    pub logs: String,
    #[serde(default)]
    pub summary: String,
}

/// PR creation result returned by `git_create_pr`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitCreatePrResponse {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
}

/// PR merge result returned by `git_merge_pr`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitMergePrResponse {
    pub ok: bool,
    #[serde(default)]
    pub output: String,
}

/// Dynamic SSH port forward info returned by `forward_remote_port`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForwardedPortInfo {
    pub local_port: u16,
    pub url: String,
}

/// Caffeinate / keep-awake status returned by `get_caffeinate_status` / `set_caffeinate_enabled`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaffeinateStatus {
    pub enabled: bool,
    pub active: bool,
}

/// Notification sounds list + currently selected sound returned by `list_notification_sounds`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationSoundsResponse {
    #[serde(default)]
    pub sounds: Vec<String>,
    #[serde(default)]
    pub selected: String,
}

// ============================================================================
// Out-of-band Side Question (`⌘E` / `/btw`)
// ============================================================================

/// Single prior turn inside a session's side-question thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SideQuestionHistoryTurn {
    /// `"user"` | `"assistant"`
    pub role: String,
    pub content: String,
}

/// Request payload for `ask_side_question`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SideQuestionRequest {
    pub request_id: String,
    pub session_id: String,
    pub tool: String,
    pub project_path: String,
    pub question: String,
    #[serde(default)]
    pub quoted_text: Option<String>,
    #[serde(default)]
    pub context_summary: Option<String>,
    #[serde(default)]
    pub side_history: Vec<SideQuestionHistoryTurn>,
}

/// Streaming events emitted over Tauri v2 `Channel<SideQuestionEvent>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum SideQuestionEvent {
    Started {
        #[serde(rename = "requestId")]
        request_id: String,
        agent: String,
    },
    Delta {
        #[serde(rename = "requestId")]
        request_id: String,
        text: String,
    },
    Done {
        #[serde(rename = "requestId")]
        request_id: String,
        agent: String,
        #[serde(rename = "fullText")]
        full_text: String,
    },
    Error {
        #[serde(rename = "requestId")]
        request_id: String,
        message: String,
    },
    Cancelled {
        #[serde(rename = "requestId")]
        request_id: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_minimal_and_full_session_response_with_pascal_case_status() {
        let minimal = r#"{
            "id": "abc123456789",
            "title": "backend-api",
            "project_path": "/Users/dev/api",
            "tool": "claude",
            "status": "Running"
        }"#;
        let s: GatoSession = serde_json::from_str(minimal).expect("decode minimal session");
        assert_eq!(s.id, "abc123456789");
        assert_eq!(s.status, "Running");
        assert_eq!(s.view, "terminal");
        assert!(!s.unread);
        assert_eq!(s.chat_unread, 0);
        assert!(s.ssh_host.is_none());

        let rich = r#"{
            "id": "deadbeef1234",
            "title": "gpu-train",
            "project_path": "~/models",
            "group_path": "research",
            "tool": "codex",
            "status": "Waiting",
            "ssh_host": "ubuntu@gpu-box:2222",
            "ssh_remote_tmux": true,
            "favorited": true,
            "unread": true,
            "urgent": false,
            "chat_unread": 3,
            "chat_active": true,
            "branch": "feat/glass",
            "has_terminal": true,
            "profile": "main"
        }"#;
        let s2: GatoSession = serde_json::from_str(rich).expect("decode rich session");
        assert_eq!(s2.ssh_host.as_deref(), Some("ubuntu@gpu-box:2222"));
        assert!(s2.ssh_remote_tmux);
        assert_eq!(s2.chat_unread, 3);
        assert!(s2.chat_active);
        assert!(s2.unread);
        assert!(s2.favorited);
    }

    #[test]
    fn decodes_chat_message_and_peers_envelope() {
        let json = r#"{
            "profile": "main",
            "latest_seq": 42,
            "messages": [
                {
                    "seq": 42,
                    "ts": "2026-11-29T12:00:00Z",
                    "from_id": "abc123",
                    "from_title": "backend",
                    "from_tool": "claude",
                    "to_id": "def456",
                    "to_title": "frontend",
                    "reply_to": 41,
                    "kind": "reply",
                    "body": "Updated `src/api.rs:12` for @frontend #41",
                    "delivered": true
                }
            ]
        }"#;
        let resp: ChatMessagesResponse =
            serde_json::from_str(json).expect("decode chat messages response");
        assert_eq!(resp.profile, "main");
        assert_eq!(resp.latest_seq, 42);
        assert_eq!(resp.messages.len(), 1);
        assert_eq!(resp.messages[0].kind, ChatKind::Reply);
        assert_eq!(resp.messages[0].reply_to, Some(41));
        assert!(resp.messages[0].delivered);
    }

    #[test]
    fn serializes_local_media_and_chat_timeline_in_camel_case() {
        let info = LocalMediaInfo {
            exists: true,
            kind: Some("pdf".into()),
            mime: Some("application/pdf".into()),
            size_bytes: 1234,
            resolved_path: Some("/tmp/report.pdf".into()),
            filename: "report.pdf".into(),
            modified_ms: Some(1_700_000_000_000),
            mtime_ms: Some(1_700_000_000_000),
        };
        let v = serde_json::to_value(&info).expect("serialize LocalMediaInfo");
        assert_eq!(v["exists"], true);
        assert_eq!(v["sizeBytes"], 1234);
        assert_eq!(v["resolvedPath"], "/tmp/report.pdf");
        assert_eq!(v["modifiedMs"], 1_700_000_000_000u64);
        assert_eq!(v["mtimeMs"], 1_700_000_000_000u64);
        assert!(v.get("size_bytes").is_none());
        assert!(v.get("modified_ms").is_none());
        assert!(v.get("mtime_ms").is_none());

        let entry = WorkspaceMediaEntry {
            path: "/repo/figures/loss.png".into(),
            relative_path: "figures/loss.png".into(),
            filename: "loss.png".into(),
            kind: "image".into(),
            mime: "image/png".into(),
            size_bytes: 4096,
            modified_ms: 1_700_000_123_000,
            source: "workspace".into(),
        };
        let ev = serde_json::to_value(&entry).expect("serialize WorkspaceMediaEntry");
        assert_eq!(ev["relativePath"], "figures/loss.png");
        assert_eq!(ev["sizeBytes"], 4096);
        assert_eq!(ev["modifiedMs"], 1_700_000_123_000u64);
        assert_eq!(ev["source"], "workspace");

        let tl = SessionChatTimeline {
            session_id: "s1".into(),
            source: "jsonl".into(),
            view_mode: "terminal".into(),
            fingerprint: "fp1".into(),
            unchanged: false,
            items: vec![ChatTimelineItem {
                id: "i1".into(),
                role: "assistant".into(),
                markdown: "hello".into(),
                thinking: None,
                tool_calls: vec![ChatTimelineToolCall {
                    id: "t1".into(),
                    name: "Read".into(),
                    status: "done".into(),
                    input_summary: Some("a.rs".into()),
                    output_preview: Some("fn main() {}".into()),
                    file_path: Some("a.rs".into()),
                }],
                timestamp: None,
                turn_id: Some("turn-1".into()),
                streaming: false,
            }],
            can_send_acp: false,
            can_cancel: false,
            agent_running: true,
            artifact_dir: Some("/brain/1".into()),
            transcript_path: Some("/brain/1/transcript.jsonl".into()),
            saved_at_ms: Some(1_700_000_555_000),
        };
        let tv = serde_json::to_value(&tl).expect("serialize SessionChatTimeline");
        assert_eq!(tv["sessionId"], "s1");
        assert_eq!(tv["viewMode"], "terminal");
        assert_eq!(tv["canSendAcp"], false);
        assert_eq!(tv["agentRunning"], true);
        assert_eq!(tv["artifactDir"], "/brain/1");
        assert_eq!(tv["transcriptPath"], "/brain/1/transcript.jsonl");
        assert_eq!(tv["savedAtMs"], 1_700_000_555_000u64);
        assert!(tv.get("saved_at_ms").is_none());
        assert_eq!(tv["items"][0]["toolCalls"][0]["inputSummary"], "a.rs");
        assert_eq!(tv["items"][0]["toolCalls"][0]["filePath"], "a.rs");

        // `saved_at_ms: None` must be omitted from wire JSON.
        let mut tl_live = tl;
        tl_live.saved_at_ms = None;
        let tv_live = serde_json::to_value(&tl_live).expect("serialize live SessionChatTimeline");
        assert!(tv_live.get("savedAtMs").is_none());
    }

    #[test]
    fn remote_machine_config_and_status_are_backward_and_forward_compatible() {
        let legacy_cfg_json = r#"{
            "host": "gpu-box",
            "label": "GPU Box",
            "auto_connect": true
        }"#;
        let legacy_cfg: RemoteMachineConfig =
            serde_json::from_str(legacy_cfg_json).expect("decode legacy RemoteMachineConfig");
        assert_eq!(legacy_cfg.host, "gpu-box");
        assert_eq!(legacy_cfg.via, None);
        let serialized_legacy =
            serde_json::to_value(&legacy_cfg).expect("serialize legacy RemoteMachineConfig");
        assert!(serialized_legacy.get("via").is_none());

        let with_via = RemoteMachineConfig {
            via: Some("gcloud compute ssh gpu-box --".to_string()),
            ..legacy_cfg
        };
        let serialized_via =
            serde_json::to_value(&with_via).expect("serialize RemoteMachineConfig with via");
        assert_eq!(serialized_via["via"], "gcloud compute ssh gpu-box --");
        let roundtrip: RemoteMachineConfig =
            serde_json::from_value(serialized_via).expect("roundtrip RemoteMachineConfig");
        assert_eq!(roundtrip, with_via);

        let legacy_status_json = r#"{
            "host": "gpu-box",
            "label": "GPU Box",
            "auto_connect": true,
            "status": "connected",
            "mode": "daemon",
            "session_count": 2
        }"#;
        let legacy_status: RemoteMachineStatus =
            serde_json::from_str(legacy_status_json).expect("decode legacy RemoteMachineStatus");
        assert!(!legacy_status.needs_login);
        assert_eq!(legacy_status.linger_status, None);
        assert_eq!(legacy_status.linger_warning, None);

        let status_v = serde_json::to_value(&RemoteMachineStatus {
            needs_login: true,
            linger_status: Some("no".to_string()),
            linger_warning: Some("enable linger".to_string()),
            ..legacy_status
        })
        .expect("serialize RemoteMachineStatus");
        assert_eq!(status_v["needs_login"], true);
        assert_eq!(status_v["linger_status"], "no");
        assert_eq!(status_v["linger_warning"], "enable linger");
    }
}
