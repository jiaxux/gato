//! Gato Desktop Tauri v2 entry library.
//!
//! Registers all cross-platform IPC commands, sets up native macOS Sidebar
//! vibrancy / Linux transparent window chrome, starts the shared-config
//! filesystem watcher, and cleanly detaches attach clients (without touching
//! `gato __muxd` / `tmux` sessions) while reaping owned direct PTYs on exit.

pub mod antigravity_swarm;
pub mod bridge;
pub mod config_reader;
pub mod env_path;
pub mod fonts;
pub mod media_protocol;
pub mod models;
pub mod mux_native;
pub mod notif_icons;
pub mod pty_pool;
pub mod session_snapshots;
pub mod transcript_reader;
pub mod watcher;
pub mod workspace_ops;

use std::sync::Arc;

use tauri::ipc::Channel;
use tauri::{Manager, RunEvent, State};

use crate::bridge::{GatoBridge, SharedBridge};
use crate::models::{
    AcpPromptImage, AgentInfo, AppBootstrapInfo, ChatMessagesResponse, ChatPeersResponse,
    CreateSessionPayload, DeleteSessionOptions, DiffFileContent, DiffFilesResponse, GatoSession,
    InstructChatPayload, InstructChatResponse, LocalMediaInfo, ProfileInfo, PtyAttachResult,
    PtyEvent, PtyPaneKind, SendChatPayload, SendChatResponse, SessionChatTimeline,
    SessionFileContentResponse, SessionFilesResponse, SessionOutputResponse, SessionsEnvelope,
    SshHostEntry, ThemePalette, ThemeSummary,
};
use crate::pty_pool::{AttachMode, AttachRequest, PtyPool, SharedPtyPool};
use crate::workspace_ops::{GitQuickStatus, ProjectAction};

pub struct DesktopState {
    pub bridge: SharedBridge,
    pub pty_pool: SharedPtyPool,
    _watcher: std::sync::Mutex<Option<watcher::WatcherGuard>>,
}

// ============================================================================
// Bootstrap & Shared Config / Themes / SSH
// ============================================================================

#[tauri::command]
async fn bootstrap(state: State<'_, DesktopState>) -> Result<AppBootstrapInfo, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    let pool = Arc::clone(&state.pty_pool);

    // Run all local disk/theme/binary/mux-metadata/session-hydration probes off the
    // Tokio worker thread in ONE single pass (< 3 ms total!) — NEVER blocking first
    // frame on `gato serve` HTTP discovery or daemon spawning!
    let local_dir = app_dir.clone();
    let (cfg, active_theme, available_themes, gato_binary, mux_status, disk_env, initial_profiles) =
        tokio::task::spawn_blocking(move || {
            let cfg = config_reader::load_config_snapshot(&local_dir);
            let active_theme = config_reader::load_active_theme_from_snapshot(&local_dir, &cfg);
            let available_themes = config_reader::list_available_themes(&local_dir);
            let gato_binary =
                GatoBridge::find_gato_binary().map(|p| p.to_string_lossy().into_owned());
            // Single-round-trip `Metadata(all)` (~0.14 ms) simultaneously primes PtyPool's
            // 500ms attach cache, determines muxd liveness, and overlays live status on disk sessions.
            let mux_panes = pool.list_native_panes_cached(true);
            let mux_status =
                pool.mux_status_snapshot_with_known_running(&cfg, Some(mux_panes.is_some()));
            let disk_env =
                bridge::read_sessions_from_disk_with_live_overlay(&local_dir, mux_panes.as_deref());
            let initial_profiles = bridge::read_local_profiles(&local_dir, &cfg);
            (
                cfg,
                active_theme,
                available_themes,
                gato_binary,
                mux_status,
                disk_env,
                initial_profiles,
            )
        })
        .await
        .map_err(|e| e.to_string())?;

    // Check whether background daemon pre-warming already connected (0 ms read).
    // If not yet ready, trigger background `ensure_daemon()` without blocking bootstrap!
    let cached_url = state.bridge.cached_daemon_url().await;
    let daemon_running = cached_url.is_some();
    if !daemon_running {
        let bg_bridge = Arc::clone(&state.bridge);
        tokio::spawn(async move {
            let _ = bg_bridge.ensure_daemon().await;
        });
    }

    Ok(AppBootstrapInfo {
        app_dir: app_dir.to_string_lossy().into_owned(),
        platform: std::env::consts::OS.to_string(),
        daemon_url: cached_url,
        daemon_running,
        daemon_error: None,
        gato_binary,
        default_profile: cfg.default_profile.clone(),
        tmux_socket: mux_status.tmux_socket,
        mux_backend: mux_status.mux_backend,
        mux_socket: mux_status.mux_socket,
        mux_vt_engine: mux_status.mux_vt_engine,
        mux_daemon_running: mux_status.mux_daemon_running,
        tmux_available: mux_status.tmux_available,
        active_theme,
        available_themes,
        config: cfg,
        remote_ssh_tools: config_reader::REMOTE_SSH_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        initial_sessions: disk_env.sessions,
        initial_workspace_ordering: disk_env.workspace_ordering,
        initial_profiles,
    })
}

#[tauri::command]
async fn get_active_theme(state: State<'_, DesktopState>) -> Result<ThemePalette, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || config_reader::load_active_theme(&app_dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_available_themes(
    state: State<'_, DesktopState>,
) -> Result<Vec<ThemeSummary>, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || config_reader::list_available_themes(&app_dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_theme_preview(
    state: State<'_, DesktopState>,
    name: String,
    persist: Option<bool>,
) -> Result<ThemePalette, String> {
    if persist.unwrap_or(false) {
        let _ = state.bridge.persist_theme(&name).await;
    }
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || config_reader::load_theme(&app_dir, &name, None))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_ssh_hosts(state: State<'_, DesktopState>) -> Result<Vec<SshHostEntry>, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || config_reader::discover_ssh_hosts(&app_dir))
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Sessions CRUD & Lifecycle
// ============================================================================

#[tauri::command]
async fn list_sessions(
    state: State<'_, DesktopState>,
    scope: Option<String>,
) -> Result<SessionsEnvelope, String> {
    match state.bridge.list_sessions(scope.as_deref()).await {
        Ok(env) => Ok(env),
        Err(err) => {
            tracing::warn!(error = %err, "Daemon list_sessions failed; falling back to disk read");
            let pool = Arc::clone(&state.pty_pool);
            let mux_panes =
                tokio::task::spawn_blocking(move || pool.list_native_panes_cached(false))
                    .await
                    .ok()
                    .flatten();
            let fallback = state
                .bridge
                .fallback_read_sessions_from_disk_async(mux_panes)
                .await;
            if !fallback.sessions.is_empty() {
                Ok(fallback)
            } else {
                Err(err.to_string())
            }
        }
    }
}

#[tauri::command]
async fn create_session(
    state: State<'_, DesktopState>,
    payload: CreateSessionPayload,
) -> Result<GatoSession, String> {
    state
        .bridge
        .create_session(&payload)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn start_session(state: State<'_, DesktopState>, id: String) -> Result<GatoSession, String> {
    state
        .bridge
        .start_session(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_session(state: State<'_, DesktopState>, id: String) -> Result<GatoSession, String> {
    // Capture the live terminal screen/scrollback BEFORE stopping so clicking the
    // stopped session immediately recalls where the dialogue left off.
    let pool_for_snap = Arc::clone(&state.pty_pool);
    let sid_for_snap = id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Agent);
    })
    .await;

    state
        .pty_pool
        .terminate_direct_for_session(&id, &[PtyPaneKind::Agent]);
    state
        .bridge
        .stop_session(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn ensure_session(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .ensure_session(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_session(
    state: State<'_, DesktopState>,
    id: String,
    title: String,
    rename_branch: Option<bool>,
) -> Result<GatoSession, String> {
    state
        .bridge
        .rename_session(&id, &title, rename_branch.unwrap_or(false))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_session(
    state: State<'_, DesktopState>,
    id: String,
    options: Option<DeleteSessionOptions>,
) -> Result<serde_json::Value, String> {
    state
        .pty_pool
        .terminate_direct_for_session_discard_snapshots(
            &id,
            &[
                PtyPaneKind::Agent,
                PtyPaneKind::Terminal,
                PtyPaneKind::ContainerTerminal,
                PtyPaneKind::Lazygit,
            ],
        );
    state
        .bridge
        .delete_session(&id, &options.unwrap_or_default())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn trash_session(
    state: State<'_, DesktopState>,
    id: String,
    kill_pane: Option<bool>,
) -> Result<GatoSession, String> {
    let kill = kill_pane.unwrap_or(true);
    if kill {
        state
            .pty_pool
            .terminate_direct_for_session_discard_snapshots(
                &id,
                &[
                    PtyPaneKind::Agent,
                    PtyPaneKind::Terminal,
                    PtyPaneKind::ContainerTerminal,
                    PtyPaneKind::Lazygit,
                ],
            );
    } else {
        state
            .pty_pool
            .detach(&pty_pool::make_pty_key(&id, PtyPaneKind::Agent));
        session_snapshots::delete_snapshots_for_session_async(
            state.bridge.app_dir().to_path_buf(),
            id.clone(),
        );
    }
    state
        .bridge
        .trash_session(&id, kill)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn restore_session(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<GatoSession, String> {
    state
        .bridge
        .restore_session(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn archive_session(
    state: State<'_, DesktopState>,
    id: String,
    archived: bool,
    kill_pane: Option<bool>,
) -> Result<GatoSession, String> {
    let kill = kill_pane.unwrap_or(true);
    if archived {
        if kill {
            state
                .pty_pool
                .terminate_direct_for_session(&id, &[PtyPaneKind::Agent]);
        } else {
            state
                .pty_pool
                .detach(&pty_pool::make_pty_key(&id, PtyPaneKind::Agent));
        }
    }
    state
        .bridge
        .archive_session(&id, archived, kill)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn snooze_session(
    state: State<'_, DesktopState>,
    id: String,
    minutes: Option<u32>,
) -> Result<GatoSession, String> {
    state
        .bridge
        .snooze_session(&id, minutes)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn toggle_unread(
    state: State<'_, DesktopState>,
    id: String,
    unread: bool,
) -> Result<GatoSession, String> {
    state
        .bridge
        .toggle_unread(&id, unread)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pin_session(
    state: State<'_, DesktopState>,
    id: String,
    pinned: bool,
) -> Result<GatoSession, String> {
    state
        .bridge
        .pin_session(&id, pinned)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_session_color(
    state: State<'_, DesktopState>,
    id: String,
    color: Option<String>,
) -> Result<GatoSession, String> {
    state
        .bridge
        .set_session_color(&id, color.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_session_input(
    state: State<'_, DesktopState>,
    id: String,
    message: String,
    revive: Option<bool>,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .send_session_input(&id, &message, revive.unwrap_or(true))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn paste_session_image(
    state: State<'_, DesktopState>,
    id: String,
    data_base64: String,
    mime: Option<String>,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .paste_session_image(&id, &data_base64, mime.as_deref().unwrap_or("image/png"))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_session_files(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<SessionFilesResponse, String> {
    state
        .bridge
        .list_session_files(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn read_session_file(
    state: State<'_, DesktopState>,
    id: String,
    path: String,
) -> Result<SessionFileContentResponse, String> {
    state
        .bridge
        .read_session_file(&id, &path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_diff_base(
    state: State<'_, DesktopState>,
    id: String,
    base: Option<String>,
    repo: Option<String>,
) -> Result<GatoSession, String> {
    state
        .bridge
        .set_diff_base(&id, base.as_deref(), repo.as_deref())
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Cross-Platform Workspace & OS Operations (Orca-style polish)
// ============================================================================

#[tauri::command]
async fn open_external(path_or_url: String, target: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || workspace_ops::open_external(&path_or_url, &target))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_git_quick_status(
    project_path: String,
    base_branch: Option<String>,
    include_pr: Option<bool>,
) -> Result<GitQuickStatus, String> {
    tokio::task::spawn_blocking(move || {
        workspace_ops::get_git_quick_status(
            &project_path,
            base_branch.as_deref(),
            include_pr.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn detect_project_actions(project_path: String) -> Result<Vec<ProjectAction>, String> {
    tokio::task::spawn_blocking(move || workspace_ops::detect_project_actions(&project_path))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_native_notification(
    title: String,
    body: String,
    tool: Option<String>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        workspace_ops::send_native_notification(&title, &body, tool.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn fork_session(
    state: State<'_, DesktopState>,
    source_id: String,
    title: Option<String>,
) -> Result<GatoSession, String> {
    state
        .bridge
        .fork_session(&source_id, title)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_terminal(
    state: State<'_, DesktopState>,
    id: String,
    index: Option<u32>,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .open_terminal(&id, index.unwrap_or(0))
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Profiles, Agents, Groups, Diff, Output, Filesystem
// ============================================================================

#[tauri::command]
async fn list_profiles(state: State<'_, DesktopState>) -> Result<Vec<ProfileInfo>, String> {
    match state.bridge.list_profiles().await {
        Ok(list) => Ok(list),
        Err(_) => {
            let app_dir = state.bridge.app_dir().to_path_buf();
            tokio::task::spawn_blocking(move || {
                let snap = config_reader::load_config_snapshot(&app_dir);
                let names = config_reader::list_local_profiles(&app_dir);
                names
                    .into_iter()
                    .map(|name| ProfileInfo {
                        is_default: name == snap.default_profile,
                        name,
                        description: None,
                    })
                    .collect()
            })
            .await
            .map_err(|e| e.to_string())
        }
    }
}

#[tauri::command]
async fn list_agents(state: State<'_, DesktopState>) -> Result<Vec<AgentInfo>, String> {
    state.bridge.list_agents().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_groups(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    state.bridge.list_groups().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_diff_files(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<DiffFilesResponse, String> {
    state
        .bridge
        .list_diff_files(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_diff_file(
    state: State<'_, DesktopState>,
    id: String,
    path: String,
    repo: Option<String>,
) -> Result<DiffFileContent, String> {
    state
        .bridge
        .get_diff_file(&id, &path, repo.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_session_output(
    state: State<'_, DesktopState>,
    id: String,
    lines: Option<usize>,
    format: Option<String>,
) -> Result<SessionOutputResponse, String> {
    state
        .bridge
        .get_session_output(&id, lines, format.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn browse_filesystem(
    state: State<'_, DesktopState>,
    path: String,
    filter: Option<String>,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .browse_filesystem(&path, filter.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_git_branches(
    state: State<'_, DesktopState>,
    path: String,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .list_git_branches(&path)
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Agent Chat Bus
// ============================================================================

#[tauri::command]
async fn list_chat_peers(
    state: State<'_, DesktopState>,
    include_inactive: Option<bool>,
    profile: Option<String>,
) -> Result<ChatPeersResponse, String> {
    state
        .bridge
        .list_chat_peers(include_inactive.unwrap_or(false), profile.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_chat_messages(
    state: State<'_, DesktopState>,
    peer_id: Option<String>,
    since_seq: Option<u64>,
    limit: Option<usize>,
    include_broadcasts: Option<bool>,
    profile: Option<String>,
) -> Result<ChatMessagesResponse, String> {
    state
        .bridge
        .list_chat_messages(
            peer_id.as_deref(),
            since_seq,
            limit,
            include_broadcasts,
            profile.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_chat_message(
    state: State<'_, DesktopState>,
    payload: SendChatPayload,
) -> Result<SendChatResponse, String> {
    state
        .bridge
        .send_chat_message(&payload)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn instruct_chat_agent(
    state: State<'_, DesktopState>,
    payload: InstructChatPayload,
) -> Result<InstructChatResponse, String> {
    state
        .bridge
        .instruct_chat_agent(&payload)
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Local Media Resolution & Session Chat Timeline / ACP Commands
// ============================================================================

#[tauri::command]
async fn resolve_local_media(
    path: String,
    root: Option<String>,
    artifact_dir: Option<String>,
) -> Result<LocalMediaInfo, String> {
    tokio::task::spawn_blocking(move || {
        media_protocol::resolve_local_media(&path, root.as_deref(), artifact_dir.as_deref())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_session_chat_timeline(
    state: State<'_, DesktopState>,
    id: String,
    since_fingerprint: Option<String>,
    limit: Option<usize>,
) -> Result<SessionChatTimeline, String> {
    Ok(transcript_reader::load_session_chat_timeline(
        &state.bridge,
        &id,
        since_fingerprint.as_deref(),
        limit,
    )
    .await)
}

#[tauri::command]
async fn send_acp_prompt(
    state: State<'_, DesktopState>,
    id: String,
    prompt: String,
    images: Option<Vec<AcpPromptImage>>,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .send_acp_prompt(&id, &prompt, images.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn cancel_acp_turn(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .cancel_acp_turn(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn switch_session_view(
    state: State<'_, DesktopState>,
    id: String,
    view: String,
) -> Result<serde_json::Value, String> {
    state
        .bridge
        .switch_session_view(&id, &view)
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Zero-Lag 3-Backend Native PTY Commands (`NativeMux` / `Tmux` / `DirectPty`)
// ============================================================================

async fn ensure_pane_via_daemon(
    bridge: &GatoBridge,
    session_id: &str,
    kind: PtyPaneKind,
) -> Option<anyhow::Result<serde_json::Value>> {
    match kind {
        PtyPaneKind::Terminal => Some(bridge.open_terminal(session_id, 0).await),
        PtyPaneKind::ContainerTerminal => Some(bridge.open_container_terminal(session_id, 0).await),
        PtyPaneKind::Agent => Some(bridge.ensure_session(session_id).await),
        PtyPaneKind::Lazygit => None,
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn pty_attach(
    state: State<'_, DesktopState>,
    session_id: String,
    title: Option<String>,
    working_dir: Option<String>,
    pane_kind: Option<PtyPaneKind>,
    cols: u16,
    rows: u16,
    tool: Option<String>,
    yolo_mode: Option<bool>,
    ssh_host: Option<String>,
    ssh_remote_tmux: Option<bool>,
    profile: Option<String>,
    on_event: Channel<PtyEvent>,
) -> Result<PtyAttachResult, String> {
    let kind = pane_kind.unwrap_or(PtyPaneKind::Agent);
    let key = pty_pool::make_pty_key(&session_id, kind);
    let rt_handle = tokio::runtime::Handle::current();

    let already_warm = state.pty_pool.is_warm_alive(&key);

    // Avoid spawning a blocking task just to construct `AttachRequest` when the
    // frontend already supplied `tool` (the 99% common case) or the slot is warm.
    let req = if !already_warm && kind == PtyPaneKind::Agent && tool.is_none() {
        let bridge_for_req = Arc::clone(&state.bridge);
        let sid_for_req = session_id.clone();
        tokio::task::spawn_blocking(move || {
            let mut resolved_tool = tool;
            let mut resolved_yolo = yolo_mode.unwrap_or(false);
            let mut resolved_ssh_host = ssh_host;
            let mut resolved_ssh_remote_tmux = ssh_remote_tmux.unwrap_or(false);
            let mut resolved_profile = profile;
            let mut resolved_title = title.unwrap_or_default();
            let mut resolved_workdir = working_dir.unwrap_or_default();

            if let Some(disk) = bridge_for_req.lookup_session_from_disk(&sid_for_req) {
                if !disk.tool.is_empty() {
                    resolved_tool = Some(disk.tool);
                }
                if yolo_mode.is_none() {
                    resolved_yolo = disk.yolo_mode;
                }
                if resolved_ssh_host.is_none() {
                    resolved_ssh_host = disk.ssh_host;
                }
                if ssh_remote_tmux.is_none() {
                    resolved_ssh_remote_tmux = disk.ssh_remote_tmux;
                }
                if resolved_profile.is_none() && !disk.profile.is_empty() {
                    resolved_profile = Some(disk.profile);
                }
                if resolved_title.is_empty() {
                    resolved_title = disk.title;
                }
                if resolved_workdir.is_empty() {
                    resolved_workdir = disk.project_path;
                }
            }

            AttachRequest {
                session_id: sid_for_req,
                title: resolved_title,
                working_dir: resolved_workdir,
                pane_kind: kind,
                cols,
                rows,
                tool: resolved_tool,
                yolo_mode: resolved_yolo,
                ssh_host: resolved_ssh_host,
                ssh_remote_tmux: resolved_ssh_remote_tmux,
                profile: resolved_profile,
            }
        })
        .await
        .map_err(|e| e.to_string())?
    } else {
        AttachRequest {
            session_id: session_id.clone(),
            title: title.unwrap_or_default(),
            working_dir: working_dir.unwrap_or_default(),
            pane_kind: kind,
            cols,
            rows,
            tool,
            yolo_mode: yolo_mode.unwrap_or(false),
            ssh_host,
            ssh_remote_tmux: ssh_remote_tmux.unwrap_or(false),
            profile,
        }
    };

    // Single-pass live fast path: attach directly to warm pool OR any already-live
    // `gato __muxd` / `tmux` pane using cached single-round-trip `Metadata(all)`
    // (~0.2 ms total, ZERO `has_live_pane` pre-probe and ZERO HTTP `ensure_session`!).
    let pool = Arc::clone(&state.pty_pool);
    let req_fast = req.clone();
    let on_event_fast = on_event.clone();
    let rt_fast = rt_handle.clone();
    let fast_res = tokio::task::spawn_blocking(move || {
        pool.attach_with_mode(req_fast, on_event_fast, Some(rt_fast), AttachMode::LiveOnly)
    })
    .await
    .map_err(|e| e.to_string())?;

    let mut ensure_err: Option<String> = None;
    let final_res = match fast_res {
        Ok(res) => Ok(res),
        Err(first_err) if first_err.to_string().contains("No live ") => {
            // No live pane exists yet (e.g. Stopped/dead session or unstarted aux shell):
            // ask `gato serve` to start/revive it, then perform a fresh Full attach.
            let mut ensured_ok = false;
            if let Some(res) = ensure_pane_via_daemon(&state.bridge, &session_id, kind).await {
                match res {
                    Ok(_) => ensured_ok = true,
                    Err(e) => {
                        tracing::warn!(
                            session_id = %session_id,
                            pane_kind = kind.as_str(),
                            error = %e,
                            "Daemon ensure/open before PTY attach failed; attempting full fallback attach"
                        );
                        ensure_err = Some(e.to_string());
                    }
                }
            }

            let pool_full = Arc::clone(&state.pty_pool);
            tokio::task::spawn_blocking(move || {
                match pool_full.attach_with_mode(
                    req.clone(),
                    on_event.clone(),
                    Some(rt_handle.clone()),
                    AttachMode::Full,
                ) {
                    Ok(res) => Ok(res),
                    Err(err) if ensured_ok && err.to_string().contains("No live ") => {
                        // Newly ensured muxd/tmux panes can take a brief moment to register.
                        std::thread::sleep(std::time::Duration::from_millis(120));
                        pool_full.attach_with_mode(req, on_event, Some(rt_handle), AttachMode::Full)
                    }
                    Err(err) => Err(err),
                }
            })
            .await
            .map_err(|e| e.to_string())?
        }
        Err(err) => Err(err),
    };

    match final_res {
        Ok(res) => Ok(res),
        Err(attach_err) => {
            if let Some(daemon_err) = ensure_err {
                Err(format!("{attach_err} (daemon ensure failed: {daemon_err})"))
            } else {
                Err(attach_err.to_string())
            }
        }
    }
}

#[tauri::command]
async fn pty_write(
    state: State<'_, DesktopState>,
    key: String,
    data: String,
) -> Result<(), String> {
    let pool = Arc::clone(&state.pty_pool);
    tokio::task::spawn_blocking(move || pool.write(&key, data.as_bytes()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pty_resize(
    state: State<'_, DesktopState>,
    key: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let pool = Arc::clone(&state.pty_pool);
    tokio::task::spawn_blocking(move || pool.resize(&key, cols, rows))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pty_detach(state: State<'_, DesktopState>, key: String) -> Result<(), String> {
    let pool = Arc::clone(&state.pty_pool);
    tokio::task::spawn_blocking(move || pool.detach(&key))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pty_get_snapshot(
    state: State<'_, DesktopState>,
    session_id: String,
    pane_kind: Option<PtyPaneKind>,
) -> Result<Option<session_snapshots::TerminalSnapshot>, String> {
    let pool = Arc::clone(&state.pty_pool);
    let kind = pane_kind.unwrap_or(PtyPaneKind::Agent);
    tokio::task::spawn_blocking(move || pool.load_snapshot(&session_id, kind))
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Native OS Font Discovery & WKWebView FontFace Bridge
// ============================================================================

#[tauri::command]
async fn list_installed_fonts(
    force_refresh: Option<bool>,
) -> Result<Vec<fonts::InstalledFontFamily>, String> {
    let refresh = force_refresh.unwrap_or(false);
    tokio::task::spawn_blocking(move || fonts::list_installed_fonts(refresh))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn load_font_family_faces(family: String) -> Result<Vec<fonts::FontFaceDescriptor>, String> {
    tokio::task::spawn_blocking(move || fonts::get_font_family_faces(&family))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn load_font_face_bytes(id: String) -> Result<tauri::ipc::Response, String> {
    let bytes = tokio::task::spawn_blocking(move || fonts::read_font_face_bytes(&id))
        .await
        .map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

// ============================================================================
// Window Chrome & App Entrypoint
// ============================================================================

#[cfg(target_os = "macos")]
fn apply_platform_window_effects(window: &tauri::WebviewWindow) {
    use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
    if let Err(e) = apply_vibrancy(
        window,
        NSVisualEffectMaterial::Sidebar,
        Some(NSVisualEffectState::FollowsWindowActiveState),
        None,
    ) {
        tracing::warn!(error = %e, "Sidebar vibrancy failed; trying UnderWindowBackground");
        let _ = apply_vibrancy(
            window,
            NSVisualEffectMaterial::UnderWindowBackground,
            Some(NSVisualEffectState::FollowsWindowActiveState),
            None,
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn apply_platform_window_effects(_window: &tauri::WebviewWindow) {
    // On Linux (Wayland/X11), `transparent: true` in `tauri.conf.json` lets the
    // compositor blend our translucent Kanagawa Liquid Glass surfaces cleanly.
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Enrich GUI bundle `PATH` (macOS LaunchServices / Linux desktop launchers
    // strip Homebrew & `~/.local/bin`) BEFORE initializing logging, OnceLocks,
    // daemon bridge, or worker threads.
    env_path::enrich_process_path_once();

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let app_dir = config_reader::resolve_app_dir().unwrap_or_else(|_| {
        dirs::home_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join(".gato")
    });

    let bridge = Arc::new(GatoBridge::new(app_dir.clone()));
    let bridge_for_warmup = Arc::clone(&bridge);
    let pty_pool = Arc::new(PtyPool::new(app_dir.clone()));
    let pty_pool_for_watcher = Arc::clone(&pty_pool);
    let pty_pool_for_exit = Arc::clone(&pty_pool);

    let state = DesktopState {
        bridge,
        pty_pool,
        _watcher: std::sync::Mutex::new(None),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .register_uri_scheme_protocol("gato-media", media_protocol::handle_request)
        .setup(move |app| {
            if let Some(window) = app.get_webview_window("main") {
                apply_platform_window_effects(&window);
            }
            // Pre-warm `gato serve` discovery/adoption in parallel while WKWebView is
            // still loading HTML/JS so the daemon is already warm by first live sync!
            tauri::async_runtime::spawn(async move {
                let _ = bridge_for_warmup.ensure_daemon().await;
            });
            let guard =
                watcher::start_watcher(app.handle().clone(), app_dir.clone(), pty_pool_for_watcher);
            if let Ok(mut slot) = app.state::<DesktopState>()._watcher.lock() {
                *slot = Some(guard);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            get_active_theme,
            list_available_themes,
            set_theme_preview,
            list_ssh_hosts,
            list_sessions,
            create_session,
            start_session,
            stop_session,
            ensure_session,
            rename_session,
            delete_session,
            trash_session,
            restore_session,
            archive_session,
            snooze_session,
            toggle_unread,
            pin_session,
            set_session_color,
            send_session_input,
            paste_session_image,
            list_session_files,
            read_session_file,
            set_diff_base,
            open_external,
            get_git_quick_status,
            detect_project_actions,
            send_native_notification,
            fork_session,
            open_terminal,
            list_profiles,
            list_agents,
            list_groups,
            list_diff_files,
            get_diff_file,
            get_session_output,
            browse_filesystem,
            list_git_branches,
            list_chat_peers,
            list_chat_messages,
            send_chat_message,
            instruct_chat_agent,
            resolve_local_media,
            get_session_chat_timeline,
            send_acp_prompt,
            cancel_acp_turn,
            switch_session_view,
            pty_attach,
            pty_write,
            pty_resize,
            pty_detach,
            pty_get_snapshot,
            list_installed_fonts,
            load_font_family_faces,
            load_font_face_bytes,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Gato Desktop");

    app.run(move |_app_handle, event| match event {
        RunEvent::ExitRequested { .. } => {
            tracing::debug!("Flushing terminal snapshots before exit request");
            pty_pool_for_exit.flush_all_snapshots_on_exit();
        }
        RunEvent::Exit => {
            tracing::info!("Flushing snapshots and detaching all warm PTY clients before exit");
            pty_pool_for_exit.flush_all_snapshots_on_exit();
            pty_pool_for_exit.detach_all();
        }
        _ => {}
    });
}
