//! Gato Desktop Tauri v2 entry library.
//!
//! Registers all cross-platform IPC commands, sets up native macOS Sidebar
//! vibrancy / Linux transparent window chrome, starts the shared-config
//! filesystem watcher, and cleanly detaches attach clients (without touching
//! `gato __muxd` / `tmux` sessions) while reaping owned direct PTYs on exit.

pub mod bridge;
pub mod config_reader;
pub mod models;
pub mod mux_native;
pub mod pty_pool;
pub mod watcher;
pub mod workspace_ops;

use std::sync::Arc;

use tauri::ipc::Channel;
use tauri::{Manager, RunEvent, State};

use crate::bridge::{GatoBridge, SharedBridge};
use crate::models::{
    AgentInfo, AppBootstrapInfo, ChatMessagesResponse, ChatPeersResponse, CreateSessionPayload,
    DeleteSessionOptions, DiffFileContent, DiffFilesResponse, GatoSession, InstructChatPayload,
    InstructChatResponse, ProfileInfo, PtyAttachResult, PtyEvent, PtyPaneKind, SendChatPayload,
    SendChatResponse, SessionFileContentResponse, SessionFilesResponse, SessionOutputResponse,
    SessionsEnvelope, SshHostEntry, ThemePalette, ThemeSummary,
};
use crate::pty_pool::{AttachRequest, PtyPool, SharedPtyPool};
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

    // Run all local TOML/theme/binary/mux-socket probes off the Tokio worker
    // thread in a single pass (parses `config.toml` + `state.toml` once!).
    let local_dir = app_dir.clone();
    let local_handle = tokio::task::spawn_blocking(move || {
        let cfg = config_reader::load_config_snapshot(&local_dir);
        let active_theme = config_reader::load_active_theme_from_snapshot(&local_dir, &cfg);
        let available_themes = config_reader::list_available_themes(&local_dir);
        let gato_binary = GatoBridge::find_gato_binary().map(|p| p.to_string_lossy().into_owned());
        let mux_status = pool.mux_status_snapshot(&cfg);
        (cfg, active_theme, available_themes, gato_binary, mux_status)
    });

    let daemon_res = state.bridge.ensure_daemon().await;
    let (cfg, active_theme, available_themes, gato_binary, mux_status) =
        local_handle.await.map_err(|e| e.to_string())?;

    let (daemon_url, daemon_running, daemon_error) = match daemon_res {
        Ok(ep) => (Some(ep.base_url), true, None),
        Err(e) => (None, false, Some(e.to_string())),
    };

    Ok(AppBootstrapInfo {
        app_dir: app_dir.to_string_lossy().into_owned(),
        platform: std::env::consts::OS.to_string(),
        daemon_url,
        daemon_running,
        daemon_error,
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
            let fallback = state.bridge.fallback_read_sessions_from_disk_async().await;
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
    state.pty_pool.terminate_direct_for_session(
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
        state.pty_pool.terminate_direct_for_session(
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
async fn send_native_notification(title: String, body: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || workspace_ops::send_native_notification(&title, &body))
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
// Zero-Lag 3-Backend Native PTY Commands (`NativeMux` / `Tmux` / `DirectPty`)
// ============================================================================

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

    // Fast path: if already warm & alive in the pool, skip HTTP `ensure_session` /
    // `open_terminal` completely (zero HTTP round-trips on warm re-attach!).
    let already_warm = state.pty_pool.is_warm_alive(&key);
    let direct_mode = if already_warm {
        false
    } else {
        let pool_for_pref = Arc::clone(&state.pty_pool);
        tokio::task::spawn_blocking(move || pool_for_pref.prefers_direct_mode())
            .await
            .unwrap_or(false)
    };

    if !already_warm && !direct_mode {
        match kind {
            PtyPaneKind::Terminal => {
                let _ = state.bridge.open_terminal(&session_id, 0).await;
            }
            PtyPaneKind::ContainerTerminal => {
                let _ = state.bridge.open_container_terminal(&session_id, 0).await;
            }
            PtyPaneKind::Agent => {
                let _ = state.bridge.ensure_session(&session_id).await;
            }
            PtyPaneKind::Lazygit => {}
        }
    }

    let pool = Arc::clone(&state.pty_pool);
    let bridge = Arc::clone(&state.bridge);

    tokio::task::spawn_blocking(move || {
        // Fill missing tool/ssh metadata from disk only if needed for DirectPty fallback.
        let mut resolved_tool = tool;
        let mut resolved_yolo = yolo_mode.unwrap_or(false);
        let mut resolved_ssh_host = ssh_host;
        let mut resolved_ssh_remote_tmux = ssh_remote_tmux.unwrap_or(false);
        let mut resolved_profile = profile;
        let mut resolved_title = title.unwrap_or_default();
        let mut resolved_workdir = working_dir.unwrap_or_default();

        if !already_warm && kind == PtyPaneKind::Agent && resolved_tool.is_none() {
            if let Some(disk) = bridge.lookup_session_from_disk(&session_id) {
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
        }

        let req = AttachRequest {
            session_id,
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
        };
        pool.attach(req, on_event, Some(rt_handle))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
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
        .setup(move |app| {
            if let Some(window) = app.get_webview_window("main") {
                apply_platform_window_effects(&window);
            }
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
            pty_attach,
            pty_write,
            pty_resize,
            pty_detach,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Gato Desktop");

    app.run(move |_app_handle, event| {
        if let RunEvent::Exit = event {
            tracing::info!("Detaching all warm PTY clients before exit");
            pty_pool_for_exit.detach_all();
        }
    });
}
