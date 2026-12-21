//! Gato Desktop Tauri v2 entry library.
//!
//! Registers all cross-platform IPC commands, configures solid opaque native
//! window chrome matched to the active theme, starts the shared-config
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
pub mod preview_webview;
pub mod pty_pool;
pub mod remote_machines;
pub mod resume_state;
pub mod session_snapshots;
pub mod side_question;
pub mod slash_commands;
pub mod transcript_reader;
pub mod uploads;
pub mod watcher;
pub mod workspace_ops;

use std::sync::Arc;

use tauri::ipc::Channel;
use tauri::{Emitter, Manager, RunEvent, State};

use crate::bridge::{GatoBridge, SharedBridge};
use crate::models::{
    AcpPromptImage, AgentInfo, AppBootstrapInfo, CaffeinateStatus, ChatMessagesResponse,
    ChatPeersResponse, CreateCheckpointResponse, CreateSessionPayload, DeleteSessionOptions,
    DiffFileContent, DiffFilesResponse, EnqueuePromptResponse, ForwardedPortInfo, GatoSession,
    GitCommitResponse, GitConflictsResponse, GitCreatePrResponse, GitFailedCheckLogsResponse,
    GitMergePrResponse, GitPrChecksResponse, GitPushResponse, InstructChatPayload,
    InstructChatResponse, LazygitThemeInput, LazygitThemeSyncResponse, LocalMediaInfo,
    NotificationSoundsResponse, OkResponse, PasteImageResponse, ProfileInfo, PromptQueueResponse,
    PtyAttachResult, PtyEvent, PtyPaneKind, RemoteGatoInstallResult, RemoteMachineStatus,
    RestoreCheckpointResponse, SendChatPayload, SendChatResponse, SessionChatTimeline,
    SessionDirResponse, SessionFileContentResponse, SessionFilesResponse, SessionOutputResponse,
    SessionUsageResponse, SessionsEnvelope, SideQuestionEvent, SideQuestionRequest, SshHostEntry,
    StagedFileResult, ThemePalette, ThemeSummary, WorkspaceCheckpointsResponse,
    WorkspaceMediaEntry,
};
use crate::pty_pool::{AttachMode, AttachRequest, PtyPool, SharedPtyPool};
use crate::remote_machines::{
    build_remote_pty_command_with_theme, parse_remote_session_id, RemoteMachineManager,
};
use crate::side_question::SideQuestionManager;
use crate::workspace_ops::{DesktopCaffeinate, GitQuickStatus, ProjectAction};

pub struct DesktopState {
    pub bridge: SharedBridge,
    pub pty_pool: SharedPtyPool,
    pub remote_machines: Arc<RemoteMachineManager>,
    pub side_questions: Arc<SideQuestionManager>,
    pub caffeinate: Arc<DesktopCaffeinate>,
    pub media_server: Option<media_protocol::MediaServerInfo>,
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
    let (
        cfg,
        active_theme,
        available_themes,
        gato_binary,
        mux_status,
        disk_env,
        initial_profiles,
        initial_resume_state,
    ) = tokio::task::spawn_blocking(move || {
        let cfg = config_reader::load_config_snapshot(&local_dir);
        let active_theme = config_reader::load_active_theme_from_snapshot(&local_dir, &cfg);
        let available_themes = config_reader::list_available_themes(&local_dir);
        let gato_binary = GatoBridge::find_gato_binary().map(|p| p.to_string_lossy().into_owned());
        // Single-round-trip `Metadata(all)` (~0.14 ms) simultaneously primes PtyPool's
        // 500ms attach cache, determines muxd liveness, and overlays live status on disk sessions.
        let mux_panes = pool.list_native_panes_cached(true);
        let mux_status =
            pool.mux_status_snapshot_with_known_running(&cfg, Some(mux_panes.is_some()));
        let disk_env =
            bridge::read_sessions_from_disk_with_live_overlay(&local_dir, mux_panes.as_deref());
        let initial_profiles = bridge::read_local_profiles(&local_dir, &cfg);
        let initial_resume_state = resume_state::load_resume_state(&local_dir);
        (
            cfg,
            active_theme,
            available_themes,
            gato_binary,
            mux_status,
            disk_env,
            initial_profiles,
            initial_resume_state,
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
        media_server_url: state.media_server.as_ref().map(|m| m.base_url.clone()),
        media_server_token: state.media_server.as_ref().map(|m| m.token.clone()),
        initial_resume_state,
    })
}

#[tauri::command]
async fn load_desktop_resume_state(
    state: State<'_, DesktopState>,
) -> Result<Option<String>, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || resume_state::load_resume_state(&app_dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_desktop_resume_state(
    state: State<'_, DesktopState>,
    state_json: String,
) -> Result<(), String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || resume_state::save_resume_state(&app_dir, &state_json))
        .await
        .map_err(|e| e.to_string())?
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
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    name: String,
    persist: Option<bool>,
) -> Result<ThemePalette, String> {
    if persist.unwrap_or(false) {
        let _ = state.bridge.persist_theme(&name).await;
    }
    let app_dir = state.bridge.app_dir().to_path_buf();
    let palette =
        tokio::task::spawn_blocking(move || config_reader::load_theme(&app_dir, &name, None))
            .await
            .map_err(|e| e.to_string())?;
    if let Some(window) = app.get_webview_window("main") {
        apply_opaque_window_background(&window, &palette.background);
    }
    Ok(palette)
}

#[tauri::command]
async fn list_ssh_hosts(state: State<'_, DesktopState>) -> Result<Vec<SshHostEntry>, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || config_reader::discover_ssh_hosts(&app_dir))
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Remote Machines (Auto-Connect & Auto-Sync Remote Gato Sessions over SSH)
// ============================================================================

#[tauri::command]
async fn list_remote_machines(
    state: State<'_, DesktopState>,
) -> Result<Vec<RemoteMachineStatus>, String> {
    Ok(state.remote_machines.list_statuses().await)
}

#[tauri::command]
async fn connect_remote_machine(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    host: String,
    label: Option<String>,
    auto_connect: Option<bool>,
) -> Result<RemoteMachineStatus, String> {
    let res = state
        .remote_machines
        .connect_machine(&host, label, auto_connect)
        .await;
    let statuses = state.remote_machines.list_statuses().await;
    let _ = app.emit("gato:remote-machines-changed", &statuses);
    let _ = app.emit(
        "gato:sessions-changed",
        serde_json::json!({ "reason": "remote-connect" }),
    );
    res.map_err(|e| e.to_string())
}

#[tauri::command]
async fn disconnect_remote_machine(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    host: String,
) -> Result<RemoteMachineStatus, String> {
    let trimmed = host.trim().to_string();
    let res = state.remote_machines.disconnect_machine(&trimmed).await;
    let prefix = format!("remote::{trimmed}::");
    let pool = Arc::clone(&state.pty_pool);
    let _ = tokio::task::spawn_blocking(move || pool.terminate_direct_for_prefix(&prefix)).await;
    let statuses = state.remote_machines.list_statuses().await;
    let _ = app.emit("gato:remote-machines-changed", &statuses);
    let _ = app.emit(
        "gato:sessions-changed",
        serde_json::json!({ "reason": "remote-disconnect" }),
    );
    res.map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_remote_machine(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    host: String,
) -> Result<Vec<RemoteMachineStatus>, String> {
    let trimmed = host.trim().to_string();
    let statuses = state.remote_machines.remove_machine(&trimmed).await;
    let prefix = format!("remote::{trimmed}::");
    let pool = Arc::clone(&state.pty_pool);
    let _ = tokio::task::spawn_blocking(move || pool.terminate_direct_for_prefix(&prefix)).await;
    let _ = app.emit("gato:remote-machines-changed", &statuses);
    let _ = app.emit(
        "gato:sessions-changed",
        serde_json::json!({ "reason": "remote-remove" }),
    );
    Ok(statuses)
}

#[tauri::command]
async fn set_remote_machine_auto_connect(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    host: String,
    auto_connect: bool,
) -> Result<RemoteMachineStatus, String> {
    let status = state
        .remote_machines
        .set_auto_connect(&host, auto_connect)
        .await
        .map_err(|e| e.to_string())?;
    let statuses = state.remote_machines.list_statuses().await;
    let _ = app.emit("gato:remote-machines-changed", &statuses);
    Ok(status)
}

#[tauri::command]
async fn sync_remote_machines(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Vec<RemoteMachineStatus>, String> {
    let _ = state
        .remote_machines
        .auto_connect_enabled_machines_with_options(true)
        .await;
    let _ = state.remote_machines.fetch_all_connected_sessions().await;
    let statuses = state.remote_machines.list_statuses().await;
    let _ = app.emit("gato:remote-machines-changed", &statuses);
    let _ = app.emit(
        "gato:sessions-changed",
        serde_json::json!({ "reason": "remote-sync" }),
    );
    Ok(statuses)
}

#[tauri::command]
async fn install_remote_machine_gato(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    host: String,
    from_release: Option<bool>,
) -> Result<RemoteGatoInstallResult, String> {
    let res = state
        .remote_machines
        .install_remote_gato(&host, from_release.unwrap_or(false))
        .await;
    let statuses = state.remote_machines.list_statuses().await;
    let _ = app.emit("gato:remote-machines-changed", &statuses);
    let _ = app.emit(
        "gato:sessions-changed",
        serde_json::json!({ "reason": "remote-install" }),
    );
    res.map_err(|e| e.to_string())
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
            let mut fallback = state
                .bridge
                .fallback_read_sessions_from_disk_async(mux_panes)
                .await;
            let normalized_scope = scope.as_deref().map(str::trim).filter(|s| !s.is_empty());
            for sess in state.remote_machines.fetch_all_connected_sessions().await {
                let keep = match normalized_scope {
                    Some("live") => sess.trashed_at.is_none() && sess.archived_at.is_none(),
                    Some("trashed") => sess.trashed_at.is_some(),
                    _ => true,
                };
                if keep && !fallback.sessions.iter().any(|s| s.id == sess.id) {
                    fallback.sessions.push(sess);
                }
            }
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
    // Capture the live terminal screen/scrollback for BOTH agent and auxiliary
    // terminal panes BEFORE stopping so clicking the stopped session immediately
    // recalls where the dialogue and shell left off.
    let pool_for_snap = Arc::clone(&state.pty_pool);
    let sid_for_snap = id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Agent);
        pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Terminal);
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
    let app_dir = state.bridge.app_dir().to_path_buf();
    let sid_for_cleanup = id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        resume_state::delete_cached_chat_history(&app_dir, &sid_for_cleanup);
    })
    .await;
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
        // Capture live snapshots for BOTH agent and auxiliary terminal panes
        // BEFORE archiving/killing so viewing the archived session preserves history.
        let pool_for_snap = Arc::clone(&state.pty_pool);
        let sid_for_snap = id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Agent);
            pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Terminal);
        })
        .await;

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
) -> Result<PasteImageResponse, String> {
    state
        .bridge
        .paste_session_image(&id, &data_base64, mime.as_deref().unwrap_or("image/png"))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stage_local_files(
    state: State<'_, DesktopState>,
    session_id: String,
    paths: Vec<String>,
) -> Result<Vec<StagedFileResult>, String> {
    state
        .bridge
        .stage_local_files(&session_id, &paths)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn upload_session_file(
    state: State<'_, DesktopState>,
    session_id: String,
    filename: String,
    mime: Option<String>,
    data_base64: String,
) -> Result<StagedFileResult, String> {
    state
        .bridge
        .upload_session_file(&session_id, &filename, mime.as_deref(), &data_base64)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_upload_files() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(uploads::pick_upload_files)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_session_dir(
    state: State<'_, DesktopState>,
    session_id: String,
    rel_path: Option<String>,
    show_hidden: Option<bool>,
) -> Result<SessionDirResponse, String> {
    state
        .bridge
        .list_session_dir(
            &session_id,
            rel_path.as_deref(),
            show_hidden.unwrap_or(false),
        )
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
    id: Option<String>,
    session_id: Option<String>,
    path: String,
) -> Result<SessionFileContentResponse, String> {
    let resolved_id = id
        .or(session_id)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing session id".to_string())?;
    state
        .bridge
        .read_session_file(&resolved_id, &path)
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

#[tauri::command]
async fn close_terminal(
    state: State<'_, DesktopState>,
    session_id: String,
    index: u32,
) -> Result<OkResponse, String> {
    let term_key = pty_pool::make_pty_key_indexed(&session_id, PtyPaneKind::Terminal, index);
    let cterm_key =
        pty_pool::make_pty_key_indexed(&session_id, PtyPaneKind::ContainerTerminal, index);
    let pool = Arc::clone(&state.pty_pool);
    let _ = tokio::task::spawn_blocking(move || {
        pool.terminate_pty_key(&term_key, false);
        pool.terminate_pty_key(&cterm_key, false);
    })
    .await;

    // Kill daemon-managed extra terminal tabs (`index >= 1`). Index 0 is the shared
    // primary TUI shell (intentionally rejected by `DELETE /api/sessions/{id}/terminal`);
    // remote CLI-only / unmanaged SSH / offline daemon tabs are already cleaned up above.
    if index > 0 {
        let should_call_daemon = if let Some((host, _)) = parse_remote_session_id(&session_id) {
            state
                .remote_machines
                .get_endpoint_for_host(&host)
                .await
                .is_some()
        } else {
            true
        };
        if should_call_daemon {
            if let Err(err) = state.bridge.close_terminal(&session_id, index).await {
                tracing::debug!(
                    session_id = %session_id,
                    index,
                    error = %err,
                    "Daemon close_terminal returned error after local PTY cleanup"
                );
            }
        }
    }

    Ok(OkResponse { ok: true })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn sync_lazygit_theme(
    state: State<'_, DesktopState>,
    accent: String,
    border: String,
    waiting: String,
    selection: String,
    session_selection: String,
    diff_delete: String,
    is_light: bool,
    nerd_font: Option<bool>,
) -> Result<LazygitThemeSyncResponse, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    let input = LazygitThemeInput {
        accent,
        border,
        waiting,
        selection,
        session_selection,
        diff_delete,
        is_light,
        nerd_font: nerd_font.unwrap_or(true),
    };
    let path = tokio::task::spawn_blocking(move || {
        workspace_ops::write_lazygit_theme_yaml(&app_dir, &input)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    Ok(LazygitThemeSyncResponse {
        path: path.to_string_lossy().into_owned(),
    })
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

fn build_snapshot_session_output(
    app_dir: &std::path::Path,
    session_id: &str,
    lines: Option<usize>,
    format: Option<&str>,
) -> Option<SessionOutputResponse> {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine as _;

    let snap = session_snapshots::load_snapshot(app_dir, session_id, PtyPaneKind::Agent.as_str())?;
    let raw_bytes = BASE64.decode(&snap.data).ok()?;
    let raw_text = String::from_utf8_lossy(&raw_bytes);

    let want_ansi = format.is_some_and(|f| f.eq_ignore_ascii_case("ansi"));
    let full_content = if want_ansi {
        raw_text.into_owned()
    } else {
        transcript_reader::strip_ansi_for_transcript(&raw_text)
    };
    if full_content.trim().is_empty() {
        return None;
    }

    let max_lines = lines.unwrap_or(200).clamp(1, 5000);
    let all_lines: Vec<&str> = full_content.lines().collect();
    let start = all_lines.len().saturating_sub(max_lines);
    let sliced = &all_lines[start..];

    Some(SessionOutputResponse {
        lines: sliced.len(),
        format: if want_ansi {
            "ansi".to_string()
        } else {
            "text".to_string()
        },
        content: sliced.join("\n"),
    })
}

#[tauri::command]
async fn get_session_output(
    state: State<'_, DesktopState>,
    id: String,
    lines: Option<usize>,
    format: Option<String>,
) -> Result<SessionOutputResponse, String> {
    match state
        .bridge
        .get_session_output(&id, lines, format.as_deref())
        .await
    {
        Ok(resp) => Ok(resp),
        Err(daemon_err) => {
            let app_dir = state.bridge.app_dir().to_path_buf();
            let sid = id.clone();
            let fmt_owned = format.clone();
            let fallback = tokio::task::spawn_blocking(move || {
                build_snapshot_session_output(&app_dir, &sid, lines, fmt_owned.as_deref())
            })
            .await
            .ok()
            .flatten();
            if let Some(resp) = fallback {
                Ok(resp)
            } else {
                Err(daemon_err.to_string())
            }
        }
    }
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
    mut payload: SendChatPayload,
    source_tool: Option<String>,
) -> Result<SendChatResponse, String> {
    let resolved_source = payload
        .source_tool
        .as_deref()
        .or(source_tool.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop")
        .to_string();
    payload.source_tool = Some(resolved_source);
    state
        .bridge
        .send_chat_message(&payload)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn instruct_chat_agent(
    state: State<'_, DesktopState>,
    mut payload: InstructChatPayload,
    source_tool: Option<String>,
) -> Result<InstructChatResponse, String> {
    let resolved_source = payload
        .source_tool
        .as_deref()
        .or(source_tool.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop")
        .to_string();
    payload.source_tool = Some(resolved_source);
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
async fn list_session_media(
    root: String,
    artifact_dir: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<WorkspaceMediaEntry>, String> {
    tokio::task::spawn_blocking(move || {
        media_protocol::list_session_media(&root, artifact_dir.as_deref(), limit)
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
    terminal_index: u32,
    cols: u16,
    rows: u16,
) -> Option<anyhow::Result<serde_json::Value>> {
    match kind {
        PtyPaneKind::Terminal => Some(
            bridge
                .open_terminal_with_size(session_id, terminal_index, Some(cols), Some(rows))
                .await,
        ),
        PtyPaneKind::ContainerTerminal => Some(
            bridge
                .open_container_terminal_with_size(
                    session_id,
                    terminal_index,
                    Some(cols),
                    Some(rows),
                )
                .await,
        ),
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
    terminal_index: Option<u32>,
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
    let term_idx = terminal_index.unwrap_or(0);
    let key = pty_pool::make_pty_key_indexed(&session_id, kind, term_idx);
    let rt_handle = tokio::runtime::Handle::current();

    let already_warm = state.pty_pool.is_warm_alive(&key);
    let is_synced_remote = parse_remote_session_id(&session_id).is_some();

    // Hydrate missing metadata (`ssh_host`, `working_dir`, `tool`, `profile`) from
    // disk on cold attach across Agent, Terminal, AND Lazygit so unmanaged SSH
    // sessions always spawn on the remote host instead of locally in `$HOME`.
    let needs_disk_metadata = !already_warm
        && !is_synced_remote
        && ((kind == PtyPaneKind::Agent && tool.is_none())
            || working_dir
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            || ssh_host.is_none());

    let mut req = if needs_disk_metadata {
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
                if resolved_tool.is_none() && !disk.tool.is_empty() {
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
                terminal_index: term_idx,
                cols,
                rows,
                tool: resolved_tool,
                yolo_mode: resolved_yolo,
                ssh_host: resolved_ssh_host,
                ssh_remote_tmux: resolved_ssh_remote_tmux,
                profile: resolved_profile,
                remote_attach_cmd: None,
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
            terminal_index: term_idx,
            cols,
            rows,
            tool,
            yolo_mode: yolo_mode.unwrap_or(false),
            ssh_host,
            ssh_remote_tmux: ssh_remote_tmux.unwrap_or(false),
            profile,
            remote_attach_cmd: None,
        }
    };

    // Synced remote-machine sessions (`remote::<host>::<remote_id>`): attach
    // directly over SSH PTY to the live `gato` session on that host (and support
    // independent remote Shell tabs and theme-matched remote Lazygit in that session's working dir).
    if let Some((remote_host, remote_id)) = parse_remote_session_id(&session_id) {
        if !state.remote_machines.is_host_registered(&remote_host).await {
            return Err(format!(
                "Remote machine '{remote_host}' is not configured; connect it in Remote Machines"
            ));
        }
        // Only run daemon `ensure_session` when connected in daemon mode (fast loopback HTTP);
        // in CLI mode `build_remote_pty_command` already falls back to `gato session start`,
        // avoiding a redundant blocking SSH round-trip before spawning the interactive PTY.
        if !already_warm
            && kind == PtyPaneKind::Agent
            && state
                .remote_machines
                .get_endpoint_for_host(&remote_host)
                .await
                .is_some()
        {
            let _ = state.bridge.ensure_session(&session_id).await;
        }
        if let Some(cached) = state.remote_machines.lookup_cached_session(&session_id) {
            if req.working_dir.trim().is_empty() {
                req.working_dir = cached.project_path;
            }
            if req.profile.is_none() && !cached.profile.trim().is_empty() {
                req.profile = Some(cached.profile);
            }
        }
        let remote_bin = state
            .remote_machines
            .get_remote_bin_for_host(&remote_host)
            .await;
        let lg_theme = if kind == PtyPaneKind::Lazygit {
            let app_dir = state.bridge.app_dir().to_path_buf();
            tokio::task::spawn_blocking(move || {
                workspace_ops::load_lazygit_theme_for_remote(&app_dir)
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        req.ssh_host = Some(remote_host);
        req.remote_attach_cmd = Some(build_remote_pty_command_with_theme(
            kind,
            remote_bin.as_deref(),
            &remote_id,
            &req.working_dir,
            req.profile.as_deref(),
            lg_theme.as_ref().map(|(y, _)| y.as_str()),
            lg_theme.as_ref().is_some_and(|(_, is_light)| *is_light),
        ));
    }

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
            if let Some(res) =
                ensure_pane_via_daemon(&state.bridge, &session_id, kind, term_idx, cols, rows).await
            {
                match res {
                    Ok(_) => ensured_ok = true,
                    Err(e) => {
                        tracing::warn!(
                            session_id = %session_id,
                            pane_kind = kind.as_str(),
                            terminal_index = term_idx,
                            error = %e,
                            "Daemon ensure/open before PTY attach failed; attempting full fallback attach"
                        );
                        ensure_err = Some(e.to_string());
                    }
                }
            }

            let pool_full = Arc::clone(&state.pty_pool);
            tokio::task::spawn_blocking(move || {
                // When the daemon just created a new muxd/tmux pane, probe `LiveOnly`
                // briefly before falling back to `DirectPty` so newly spawned daemon
                // panes aren't raced by standalone DirectPty shells.
                if ensured_ok {
                    match pool_full.attach_with_mode(
                        req.clone(),
                        on_event.clone(),
                        Some(rt_handle.clone()),
                        AttachMode::LiveOnly,
                    ) {
                        Ok(res) => return Ok(res),
                        Err(err) if err.to_string().contains("No live ") => {
                            std::thread::sleep(std::time::Duration::from_millis(120));
                        }
                        Err(err) => return Err(err),
                    }
                }
                pool_full.attach_with_mode(req, on_event, Some(rt_handle), AttachMode::Full)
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
async fn pty_kill(state: State<'_, DesktopState>, key: String) -> Result<(), String> {
    let pool = Arc::clone(&state.pty_pool);
    tokio::task::spawn_blocking(move || pool.terminate_pty_key(&key, false))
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
// Cross-Agent Slash Command Discovery & Clean PTY Delivery
// ============================================================================

#[tauri::command]
async fn list_agent_slash_commands(
    tool: String,
    project_path: Option<String>,
) -> Result<Vec<slash_commands::AgentSlashCommand>, String> {
    tokio::task::spawn_blocking(move || {
        slash_commands::list_agent_slash_commands(&tool, project_path.as_deref())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_slash_command(
    state: State<'_, DesktopState>,
    id: String,
    command: String,
    revive: Option<bool>,
) -> Result<serde_json::Value, String> {
    let should_revive = revive.unwrap_or(true);
    match slash_commands::prepare_pty_slash_payload(&command) {
        slash_commands::SlashDeliveryPlan::LiteralKeys {
            payload,
            enter_delay_ms,
        } => {
            let pool = Arc::clone(&state.pty_pool);
            let sid = id.clone();
            let pay = payload.clone();
            let first = tokio::task::spawn_blocking(move || {
                pool.send_literal_slash_command(&sid, &pay, enter_delay_ms)
            })
            .await
            .map_err(|e| e.to_string())?;

            if matches!(first, Ok(true)) {
                return Ok(serde_json::json!({ "sent": true, "mode": "literal" }));
            }

            if should_revive {
                let _ = state.bridge.ensure_session(&id).await;
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                let pool_retry = Arc::clone(&state.pty_pool);
                let sid_retry = id.clone();
                let pay_retry = payload;
                let second = tokio::task::spawn_blocking(move || {
                    pool_retry.send_literal_slash_command(&sid_retry, &pay_retry, enter_delay_ms)
                })
                .await
                .map_err(|e| e.to_string())?;
                if matches!(second, Ok(true)) {
                    return Ok(serde_json::json!({ "sent": true, "mode": "literal" }));
                }
            }

            state
                .bridge
                .send_session_input(&id, &command, should_revive)
                .await
                .map_err(|e| e.to_string())
        }
        slash_commands::SlashDeliveryPlan::DaemonSend { message } => state
            .bridge
            .send_session_input(&id, &message, should_revive)
            .await
            .map_err(|e| e.to_string()),
    }
}

#[tauri::command]
async fn ask_side_question(
    state: State<'_, DesktopState>,
    request: SideQuestionRequest,
    on_event: Channel<SideQuestionEvent>,
) -> Result<(), String> {
    let manager = Arc::clone(&state.side_questions);
    side_question::run_side_question(manager, request, on_event).await
}

#[tauri::command]
async fn cancel_side_question(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<bool, String> {
    Ok(state.side_questions.cancel(&request_id))
}

// ============================================================================
// Prompt Queue, Session Usage & Workspace File Checkpoints (#13)
// ============================================================================

#[tauri::command]
async fn list_prompt_queue(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<PromptQueueResponse, String> {
    state
        .bridge
        .list_prompt_queue(&session_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn enqueue_prompt(
    state: State<'_, DesktopState>,
    session_id: String,
    prompt: String,
) -> Result<EnqueuePromptResponse, String> {
    state
        .bridge
        .enqueue_prompt(&session_id, &prompt)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn update_queued_prompt(
    state: State<'_, DesktopState>,
    session_id: String,
    item_id: String,
    prompt: String,
) -> Result<OkResponse, String> {
    state
        .bridge
        .update_queued_prompt(&session_id, &item_id, &prompt)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_queued_prompt(
    state: State<'_, DesktopState>,
    session_id: String,
    item_id: String,
) -> Result<OkResponse, String> {
    state
        .bridge
        .delete_queued_prompt(&session_id, &item_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn merge_send_prompt_queue(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<OkResponse, String> {
    state
        .bridge
        .merge_send_prompt_queue(&session_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_session_usage(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<SessionUsageResponse, String> {
    state
        .bridge
        .get_session_usage(&session_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_workspace_checkpoints(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<WorkspaceCheckpointsResponse, String> {
    state
        .bridge
        .list_workspace_checkpoints(&session_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn create_workspace_checkpoint(
    state: State<'_, DesktopState>,
    session_id: String,
    label: Option<String>,
) -> Result<CreateCheckpointResponse, String> {
    state
        .bridge
        .create_workspace_checkpoint(&session_id, label.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn restore_workspace_checkpoint(
    state: State<'_, DesktopState>,
    session_id: String,
    checkpoint_id: String,
) -> Result<RestoreCheckpointResponse, String> {
    state
        .bridge
        .restore_workspace_checkpoint(&session_id, &checkpoint_id)
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Git Write, PR/CI, Remote SSH Port Forwarding & Native Child Webview Preview
// ============================================================================

#[tauri::command]
async fn git_stage(
    state: State<'_, DesktopState>,
    session_id: String,
    path: Option<String>,
    hunk_patch: Option<String>,
    all: Option<bool>,
) -> Result<OkResponse, String> {
    state
        .bridge
        .git_stage(
            &session_id,
            path.as_deref(),
            hunk_patch.as_deref(),
            all.unwrap_or(false),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_unstage(
    state: State<'_, DesktopState>,
    session_id: String,
    path: Option<String>,
    hunk_patch: Option<String>,
    all: Option<bool>,
) -> Result<OkResponse, String> {
    state
        .bridge
        .git_unstage(
            &session_id,
            path.as_deref(),
            hunk_patch.as_deref(),
            all.unwrap_or(false),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_discard(
    state: State<'_, DesktopState>,
    session_id: String,
    path: String,
    hunk_patch: Option<String>,
) -> Result<OkResponse, String> {
    state
        .bridge
        .git_discard(&session_id, &path, hunk_patch.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_commit(
    state: State<'_, DesktopState>,
    session_id: String,
    message: String,
    amend: Option<bool>,
) -> Result<GitCommitResponse, String> {
    state
        .bridge
        .git_commit(&session_id, &message, amend.unwrap_or(false))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_push(
    state: State<'_, DesktopState>,
    session_id: String,
    force_with_lease: Option<bool>,
    set_upstream: Option<bool>,
) -> Result<GitPushResponse, String> {
    state
        .bridge
        .git_push(
            &session_id,
            force_with_lease.unwrap_or(false),
            set_upstream.unwrap_or(false),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_get_conflicts(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<GitConflictsResponse, String> {
    state
        .bridge
        .git_get_conflicts(&session_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_get_pr_checks(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<GitPrChecksResponse, String> {
    state
        .bridge
        .git_get_pr_checks(&session_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_get_failed_check_logs(
    state: State<'_, DesktopState>,
    session_id: String,
    run_id: Option<u64>,
) -> Result<GitFailedCheckLogsResponse, String> {
    state
        .bridge
        .git_get_failed_check_logs(&session_id, run_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_create_pr(
    state: State<'_, DesktopState>,
    session_id: String,
    title: String,
    body: Option<String>,
    base: Option<String>,
    draft: Option<bool>,
) -> Result<GitCreatePrResponse, String> {
    state
        .bridge
        .git_create_pr(
            &session_id,
            &title,
            body.as_deref(),
            base.as_deref(),
            draft.unwrap_or(false),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn git_merge_pr(
    state: State<'_, DesktopState>,
    session_id: String,
    method: Option<String>,
    delete_branch: Option<bool>,
) -> Result<GitMergePrResponse, String> {
    state
        .bridge
        .git_merge_pr(
            &session_id,
            method.as_deref(),
            delete_branch.unwrap_or(false),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn forward_remote_port(
    state: State<'_, DesktopState>,
    host: String,
    remote_port: u16,
) -> Result<ForwardedPortInfo, String> {
    state
        .remote_machines
        .forward_remote_port(&host, remote_port)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn preview_webview_open(
    app: tauri::AppHandle,
    label: String,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<OkResponse, String> {
    preview_webview::open(&app, &label, &url, x, y, width, height).map_err(|e| e.to_string())
}

#[tauri::command]
async fn preview_webview_bounds(
    app: tauri::AppHandle,
    label: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<OkResponse, String> {
    preview_webview::set_bounds(&app, &label, x, y, width, height).map_err(|e| e.to_string())
}

#[tauri::command]
async fn preview_webview_navigate(
    app: tauri::AppHandle,
    label: String,
    url: String,
) -> Result<OkResponse, String> {
    preview_webview::navigate(&app, &label, &url).map_err(|e| e.to_string())
}

#[tauri::command]
async fn preview_webview_eval(
    app: tauri::AppHandle,
    label: String,
    script: String,
) -> Result<OkResponse, String> {
    preview_webview::eval(&app, &label, &script).map_err(|e| e.to_string())
}

#[tauri::command]
async fn preview_webview_close(app: tauri::AppHandle, label: String) -> Result<OkResponse, String> {
    preview_webview::close(&app, &label).map_err(|e| e.to_string())
}

// ============================================================================
// Desktop Hub, Settings, Sounds, Caffeinate, Worktree Meta & Hibernation (#13)
// ============================================================================

#[tauri::command]
async fn get_settings_schema(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    state
        .bridge
        .get_settings_schema()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn update_setting(
    state: State<'_, DesktopState>,
    key: String,
    value: serde_json::Value,
) -> Result<OkResponse, String> {
    state
        .bridge
        .update_setting(&key, value)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_mcp_servers(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    state
        .bridge
        .list_mcp_servers()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_skills(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    state.bridge.list_skills().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_plugins(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    state.bridge.list_plugins().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_fleet_status(state: State<'_, DesktopState>) -> Result<serde_json::Value, String> {
    state
        .bridge
        .get_fleet_status()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_caffeinate_status(state: State<'_, DesktopState>) -> Result<CaffeinateStatus, String> {
    state
        .bridge
        .get_caffeinate_status(&state.caffeinate)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_caffeinate_enabled(
    state: State<'_, DesktopState>,
    enabled: bool,
) -> Result<CaffeinateStatus, String> {
    state
        .bridge
        .set_caffeinate_enabled(enabled, &state.caffeinate)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_notification_sounds(
    state: State<'_, DesktopState>,
) -> Result<NotificationSoundsResponse, String> {
    state
        .bridge
        .list_notification_sounds()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn play_notification_sound(
    state: State<'_, DesktopState>,
    sound: Option<String>,
) -> Result<OkResponse, String> {
    let app_dir = state.bridge.app_dir().to_path_buf();
    tokio::task::spawn_blocking(move || {
        workspace_ops::play_notification_sound_local(&app_dir, sound.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_session_checkpoint_meta(
    state: State<'_, DesktopState>,
    session_id: String,
    comment: Option<String>,
    workspace_status: Option<String>,
) -> Result<OkResponse, String> {
    state
        .bridge
        .set_session_checkpoint_meta(&session_id, comment.as_deref(), workspace_status.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn hibernate_session(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<OkResponse, String> {
    let pool_for_snap = Arc::clone(&state.pty_pool);
    let sid_for_snap = session_id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Agent);
        pool_for_snap.capture_and_save_live_snapshot(&sid_for_snap, PtyPaneKind::Terminal);
    })
    .await;
    state
        .pty_pool
        .terminate_direct_for_session(&session_id, &[PtyPaneKind::Agent]);
    state
        .bridge
        .hibernate_session(&session_id)
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Window Chrome & App Entrypoint
// ============================================================================

/// Parse a `#rgb` or `#rrggbb` theme background hex string into an opaque
/// native window color (`alpha = 255`), falling back to Kanagawa Wave (`#1f1f28`).
fn parse_opaque_window_color(hex: &str) -> tauri::window::Color {
    let clean = hex.trim().trim_start_matches('#');
    let parsed = match clean.len() {
        3 => {
            let r = u8::from_str_radix(&clean[0..1], 16).ok().map(|v| v * 17);
            let g = u8::from_str_radix(&clean[1..2], 16).ok().map(|v| v * 17);
            let b = u8::from_str_radix(&clean[2..3], 16).ok().map(|v| v * 17);
            r.zip(g).zip(b).map(|((r, g), b)| (r, g, b))
        }
        6 => {
            let r = u8::from_str_radix(&clean[0..2], 16).ok();
            let g = u8::from_str_radix(&clean[2..4], 16).ok();
            let b = u8::from_str_radix(&clean[4..6], 16).ok();
            r.zip(g).zip(b).map(|((r, g), b)| (r, g, b))
        }
        _ => None,
    };
    let (r, g, b) = parsed.unwrap_or((31, 31, 40));
    tauri::window::Color(r, g, b, 255)
}

/// Paint a crisp, 100% opaque native window background matching the active theme
/// (zero macOS vibrancy or translucent window chrome).
fn apply_opaque_window_background(window: &tauri::WebviewWindow, background_hex: &str) {
    let color = parse_opaque_window_color(background_hex);
    if let Err(e) = window.set_background_color(Some(color)) {
        tracing::debug!(error = %e, "Could not set native opaque window background color");
    }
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

    let remote_machines = Arc::new(RemoteMachineManager::new(app_dir.clone()));
    let remote_machines_for_boot = Arc::clone(&remote_machines);
    let remote_machines_for_exit = Arc::clone(&remote_machines);

    let bridge = Arc::new(GatoBridge::with_remote_machines(
        app_dir.clone(),
        Arc::clone(&remote_machines),
    ));
    let bridge_for_warmup = Arc::clone(&bridge);
    let pty_pool = Arc::new(PtyPool::new(app_dir.clone()));
    let pty_pool_for_watcher = Arc::clone(&pty_pool);
    let pty_pool_for_exit = Arc::clone(&pty_pool);
    let side_questions = Arc::new(SideQuestionManager::new());
    let side_questions_for_exit = Arc::clone(&side_questions);
    let caffeinate = Arc::new(DesktopCaffeinate::new());
    let caffeinate_for_exit = Arc::clone(&caffeinate);

    // Bind the authenticated loopback HTTP/1.1 Range media server synchronously
    // BEFORE `setup()` so `bootstrap()` always returns url+token with zero race.
    let prepared_media_server = match media_protocol::prepare_media_server() {
        Ok(srv) => Some(srv),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Could not bind loopback media server; falling back to gato-media:// scheme"
            );
            None
        }
    };
    let media_server_info = prepared_media_server.as_ref().map(|s| s.info.clone());

    let state = DesktopState {
        bridge,
        pty_pool,
        remote_machines,
        side_questions,
        caffeinate,
        media_server: media_server_info,
        _watcher: std::sync::Mutex::new(None),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .register_uri_scheme_protocol("gato-media", media_protocol::handle_request)
        .setup(move |app| {
            if let Some(window) = app.get_webview_window("main") {
                let initial_theme = config_reader::load_active_theme(&app_dir);
                apply_opaque_window_background(&window, &initial_theme.background);
            }
            if let Some(media_srv) = prepared_media_server {
                media_srv.spawn();
            }
            // Pre-warm `gato serve` discovery/adoption in parallel while WKWebView is
            // still loading HTML/JS so the daemon is already warm by first live sync!
            tauri::async_runtime::spawn(async move {
                let _ = bridge_for_warmup.ensure_daemon().await;
            });
            // Non-blocking remote machine auto-connect on launch + periodic
            // reconnect loop (recovers tunnels cleanly after laptop sleep).
            let app_for_remote = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if remote_machines_for_boot
                    .auto_connect_enabled_machines()
                    .await
                {
                    let statuses = remote_machines_for_boot.list_statuses().await;
                    let _ = app_for_remote.emit("gato:remote-machines-changed", &statuses);
                    let _ = app_for_remote.emit(
                        "gato:sessions-changed",
                        serde_json::json!({ "reason": "remote-auto-connect" }),
                    );
                }
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    if remote_machines_for_boot
                        .auto_connect_enabled_machines()
                        .await
                    {
                        let statuses = remote_machines_for_boot.list_statuses().await;
                        let _ = app_for_remote.emit("gato:remote-machines-changed", &statuses);
                        let _ = app_for_remote.emit(
                            "gato:sessions-changed",
                            serde_json::json!({ "reason": "remote-reconnect" }),
                        );
                    }
                }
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
            load_desktop_resume_state,
            save_desktop_resume_state,
            get_active_theme,
            list_available_themes,
            set_theme_preview,
            list_ssh_hosts,
            list_remote_machines,
            connect_remote_machine,
            disconnect_remote_machine,
            remove_remote_machine,
            set_remote_machine_auto_connect,
            sync_remote_machines,
            install_remote_machine_gato,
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
            stage_local_files,
            upload_session_file,
            pick_upload_files,
            list_session_dir,
            list_session_files,
            read_session_file,
            set_diff_base,
            open_external,
            get_git_quick_status,
            detect_project_actions,
            send_native_notification,
            fork_session,
            open_terminal,
            close_terminal,
            sync_lazygit_theme,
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
            list_session_media,
            get_session_chat_timeline,
            send_acp_prompt,
            cancel_acp_turn,
            switch_session_view,
            pty_attach,
            pty_write,
            pty_resize,
            pty_detach,
            pty_kill,
            pty_get_snapshot,
            list_installed_fonts,
            load_font_family_faces,
            load_font_face_bytes,
            list_agent_slash_commands,
            send_slash_command,
            ask_side_question,
            cancel_side_question,
            list_prompt_queue,
            enqueue_prompt,
            update_queued_prompt,
            delete_queued_prompt,
            merge_send_prompt_queue,
            get_session_usage,
            list_workspace_checkpoints,
            create_workspace_checkpoint,
            restore_workspace_checkpoint,
            git_stage,
            git_unstage,
            git_discard,
            git_commit,
            git_push,
            git_get_conflicts,
            git_get_pr_checks,
            git_get_failed_check_logs,
            git_create_pr,
            git_merge_pr,
            forward_remote_port,
            preview_webview_open,
            preview_webview_bounds,
            preview_webview_navigate,
            preview_webview_eval,
            preview_webview_close,
            get_settings_schema,
            update_setting,
            list_mcp_servers,
            list_skills,
            list_plugins,
            get_fleet_status,
            get_caffeinate_status,
            set_caffeinate_enabled,
            list_notification_sounds,
            play_notification_sound,
            set_session_checkpoint_meta,
            hibernate_session,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Gato Desktop");

    app.run(move |_app_handle, event| match event {
        RunEvent::ExitRequested { .. } => {
            tracing::debug!("Flushing terminal snapshots before exit request");
            pty_pool_for_exit.flush_all_snapshots_on_exit();
            let _ = resume_state::flush_pending_chat_history_saves(
                std::time::Duration::from_millis(200),
            );
        }
        RunEvent::Exit => {
            tracing::info!("Flushing snapshots and detaching all warm PTY clients before exit");
            pty_pool_for_exit.flush_all_snapshots_on_exit();
            let _ = resume_state::flush_pending_chat_history_saves(
                std::time::Duration::from_millis(200),
            );
            pty_pool_for_exit.detach_all();
            remote_machines_for_exit.disconnect_all_sync();
            side_questions_for_exit.cancel_all_sync();
            caffeinate_for_exit.stop_sync();
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn snapshot_session_output_fallback_strips_ansi_and_respects_lines_and_format() {
        let tmp = TempDir::new().expect("tempdir");
        assert!(build_snapshot_session_output(tmp.path(), "missing", None, Some("text")).is_none());

        let vt = b"\x1b[32mline 1\x1b[0m\r\n\x1b[33mline 2\x1b[0m\r\n\x1b[34mline 3\x1b[0m\r\n";
        session_snapshots::save_snapshot_sync(tmp.path(), "stopped-1", "agent", vt).unwrap();

        let text_out =
            build_snapshot_session_output(tmp.path(), "stopped-1", Some(2), Some("text"))
                .expect("text fallback");
        assert_eq!(text_out.format, "text");
        assert_eq!(text_out.lines, 2);
        assert_eq!(text_out.content, "line 2\nline 3");
        assert!(!text_out.content.contains('\x1b'));

        let ansi_out =
            build_snapshot_session_output(tmp.path(), "stopped-1", Some(10), Some("ansi"))
                .expect("ansi fallback");
        assert_eq!(ansi_out.format, "ansi");
        assert_eq!(ansi_out.lines, 3);
        assert!(ansi_out.content.contains("\x1b[32m"));
    }

    #[test]
    fn parse_opaque_window_color_always_sets_full_alpha() {
        assert_eq!(
            parse_opaque_window_color("#1f1f28"),
            tauri::window::Color(31, 31, 40, 255)
        );
        assert_eq!(
            parse_opaque_window_color("#fff"),
            tauri::window::Color(255, 255, 255, 255)
        );
        assert_eq!(
            parse_opaque_window_color("invalid"),
            tauri::window::Color(31, 31, 40, 255)
        );
    }
}
