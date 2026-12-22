//! New session dialog

mod group_input;
mod path_input;
mod render;
mod ssh_input;

#[cfg(test)]
mod tests;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::Instant;
use tui_input::backend::crossterm::EventHandler;
use tui_input::Input;

use super::DialogResult;
use crate::containers;
use crate::session::config::{load_config, update_app_state, DefaultTerminalMode, SandboxConfig};
use crate::session::profile_config::resolve_config_or_warn;
use crate::session::repo_config::HookProgress;
use crate::session::ssh::{
    normalize_remote_path, SshInfo, DEFAULT_REMOTE_PATH, REMOTE_SSH_TOOLS, SSH_SHELL_TOOL,
};
use crate::session::ssh_config::SshHostEntry;
#[cfg(test)]
use crate::session::Config;
use crate::tmux::AvailableTools;
use crate::tui::components::{
    DirPicker, DirPickerResult, GroupGhostCompletion, ListPicker, ListPickerResult,
};
use path_input::PathGhostCompletion;
use ssh_input::SshHostGhostCompletion;

pub(super) struct FieldHelp {
    pub(super) name: &'static str,
    pub(super) description: &'static str,
}

pub(super) const HELP_DIALOG_WIDTH: u16 = 85;

/// Index of the Base field in the worktree config overlay. Both the key and
/// mouse handlers need it to route a branch selection, so it lives here rather
/// than inside one handler.
const WT_BASE_BRANCH_FIELD: usize = 2;

pub(super) const FIELD_HELP: &[FieldHelp] = &[
    FieldHelp {
        name: "Mode",
        description: "Local or Remote (SSH) session (Left/Right/Space, or Ctrl+R from any field)",
    },
    FieldHelp {
        name: "Scratch",
        description: "Ctrl+T from any field: run in a fresh scratch dir (no project path needed)",
    },
    FieldHelp {
        name: "Profile",
        description: "Settings profile for session defaults (Left/Right to cycle)",
    },
    FieldHelp {
        name: "Host",
        description: "SSH alias, user@host, or user@host:port (Ctrl+P to browse ~/.ssh/config)",
    },
    FieldHelp {
        name: "Remote Path",
        description: "Working directory on remote host (defaults to ~)",
    },
    FieldHelp {
        name: "Title",
        description: "Session name (auto-generates if empty)",
    },
    FieldHelp {
        name: "Path",
        description: "Working directory for the session",
    },
    FieldHelp {
        name: "Tool",
        description: "Which AI tool to use (Ctrl+P to configure command and extra args)",
    },
    FieldHelp {
        name: "Structured",
        description: "Render as a structured (ACP) transcript; runs under gato serve",
    },
    FieldHelp {
        name: "YOLO Mode",
        description:
            "Skip permission prompts for autonomous operation (--dangerously-skip-permissions)",
    },
    FieldHelp {
        name: "Remote tmux",
        description: "Wrap remote command in tmux -L gato so it survives network drops",
    },
    FieldHelp {
        name: "Worktree",
        description:
            "Create a git worktree (Ctrl+P to configure name, branch mode, and extra repos)",
    },
    FieldHelp {
        name: "Sandbox",
        description: "Run session in a container for isolation (Ctrl+P to configure)",
    },
    FieldHelp {
        name: "Image",
        description: "Container image. Edit config.toml [sandbox] default_image to change default",
    },
    FieldHelp {
        name: "Environment",
        description: "Env vars: bare KEY passes host value, KEY=VALUE sets explicitly",
    },
    FieldHelp {
        name: "Group",
        description: "Optional grouping for organization (Ctrl+P to browse existing groups)",
    },
];

/// Single source of truth for main-form focusable field indices across Local
/// and Remote (SSH) modes. Shared by `handle_key`, `activate_focused_field`,
/// `focused_text_input_mut`, `render`, and unit tests so indices never drift.
#[derive(Debug, Clone, Copy)]
pub(super) struct FormFields {
    pub mode: usize,
    pub profile: usize,
    pub path: usize,
    pub ssh_host: usize,
    pub remote_path: usize,
    pub title: usize,
    pub tool: usize,
    pub structured: usize,
    pub yolo: usize,
    pub worktree: usize,
    pub sandbox: usize,
    pub remote_tmux: usize,
    pub group: usize,
    pub count: usize,
}

#[derive(Clone)]
pub struct NewSessionData {
    pub profile: String,
    pub title: String,
    pub path: String,
    pub group: String,
    pub tool: String,
    pub worktree_enabled: bool,
    pub worktree_branch: Option<String>,
    pub create_new_branch: bool,
    /// Branch the new worktree branch is based on. Only meaningful when
    /// `create_new_branch` is true; ignored otherwise. `None` falls
    /// back to the repository's default branch. See #948.
    pub base_branch: Option<String>,
    pub extra_repo_paths: Vec<String>,
    pub sandbox: bool,
    /// The sandbox image to use (always populated from the input field).
    pub sandbox_image: String,
    pub yolo_mode: bool,
    /// Additional environment entries for the container.
    /// `KEY` = pass through from host, `KEY=VALUE` = set explicitly.
    pub extra_env: Vec<String>,
    /// Extra arguments to append after the agent binary
    pub extra_args: String,
    /// Command override for the agent binary (replaces the default binary)
    pub command_override: String,
    /// Scratch session: provision a fresh directory under
    /// `<app_dir>/scratch/<id>/` and persist `instance.scratch = true`.
    /// Mutually exclusive with worktree mode.
    pub scratch: bool,
    /// One-shot fork seed carried when this session was opened as a fork of
    /// another. `None` for an ordinary new session.
    pub fork_seed: Option<crate::session::ForkSeed>,
    /// Durable worktree seed for a historical checkpoint fork. Ordinary
    /// dialog submissions leave this absent; the fleet workflow supplies it
    /// only after background manifest and artifact verification.
    pub checkpoint_seed: Option<crate::checkpoints::CheckpointSeed>,
    /// Create the session in the structured (ACP) view instead of a tmux
    /// terminal. Only submitted true for ACP-capable tools on serve builds;
    /// validated at submit time via
    /// `builder::structured::validate_structured_choice`.
    pub structured: bool,
    /// Remote SSH connection details when creating a Remote (SSH) session.
    /// `None` for Local sessions.
    pub ssh: Option<SshInfo>,
}

/// Single conversion point for turning wizard output into builder input.
/// Both creation paths (the synchronous `create_session` and the background
/// `CreationPoller`) go through this, so a newly added field cannot be
/// forwarded on one path and silently dropped on the other (the bug class
/// behind the hardcoded `fork_seed: None` regression). `profile` is the one
/// field deliberately not carried: builders take it as a separate argument.
/// `structured` is the other: the view is applied post-build via
/// `builder::structured::apply_structured_choice`, mirroring how the web
/// create handler applies `body.view` after `build_instance`, so both
/// creation paths must read it off `NewSessionData` before this conversion.
impl From<NewSessionData> for crate::session::builder::InstanceParams {
    fn from(data: NewSessionData) -> Self {
        Self {
            title: data.title,
            path: data.path,
            group: data.group,
            tool: data.tool,
            worktree_enabled: data.worktree_enabled,
            worktree_branch: data.worktree_branch,
            create_new_branch: data.create_new_branch,
            base_branch: data.base_branch,
            sandbox: data.sandbox,
            sandbox_image: data.sandbox_image,
            yolo_mode: data.yolo_mode,
            extra_env: data.extra_env,
            extra_args: data.extra_args,
            command_override: data.command_override,
            extra_repo_paths: data.extra_repo_paths,
            // The TUI dialog collects one base for the whole session; per-repo
            // bases are a CLI and web-wizard input for now (#3329).
            repo_base_branches: Vec::new(),
            scratch: data.scratch,
            fork_seed: data.fork_seed,
        }
    }
}

pub struct NewSessionDialog {
    pub(super) profile: String,
    pub(super) available_profiles: Vec<String>,
    /// Per-profile short descriptions, indexed in lockstep with
    /// `available_profiles`. `None` when a profile has no description
    /// configured. Surfaced as helper text under the profile name in the
    /// picker when one is set.
    pub(super) profile_descriptions: Vec<Option<String>>,
    pub(super) profile_index: usize,
    pub(super) title: Input,
    pub(super) path: Input,
    pub(super) group: Input,
    pub(super) tool_index: usize,
    pub(super) focused_field: usize,
    pub(super) available_tools: Vec<String>,
    pub(super) worktree_enabled: bool,
    pub(super) worktree_branch: Input,
    pub(super) create_new_branch: bool,
    /// Free-text "base branch" input shown in the worktree config
    /// overlay when "new branch" is on. Empty value = use repo
    /// default. See #948.
    pub(super) base_branch: Input,
    pub(super) sandbox_enabled: bool,
    pub(super) sandbox_image: Input,
    pub(super) docker_available: bool,
    pub(super) yolo_mode: bool,
    pub(super) yolo_mode_default: bool,
    /// Whether the session should be created in the structured (ACP) view.
    /// Only offered (and only submittable) when `structured_capable`.
    pub(super) structured_enabled: bool,
    /// Whether the currently selected tool can back a structured-view
    /// session (registry entry or `agent_acp_cmd`). Recomputed whenever
    /// the tool or profile changes; always false on non-serve builds.
    /// Gates the Structured field's visibility, so the field-index chains
    /// treat it exactly like `has_yolo` / `has_sandbox`.
    pub(super) structured_capable: bool,
    /// Additional repo paths for multi-repo workspace
    pub(super) workspace_repos: Vec<String>,
    /// Whether the workspace repos list is expanded (editing mode)
    pub(super) workspace_repos_expanded: bool,
    /// Currently selected index in the workspace repos list
    pub(super) workspace_repo_selected_index: usize,
    /// Input for editing/adding workspace repo entries
    pub(super) workspace_repo_editing_input: Option<Input>,
    /// Whether we are adding a new repo entry (vs editing existing)
    pub(super) workspace_repo_adding_new: bool,
    /// Ghost completion for workspace repo path editing
    pub(super) workspace_repo_ghost: Option<path_input::PathGhostCompletion>,
    /// Whether the dir picker was opened for a workspace repo (vs the main path)
    pub(super) workspace_repo_dir_picker_active: bool,
    /// Worktree configuration overlay mode (Ctrl+P on worktree field)
    pub(super) worktree_config_mode: bool,
    /// Focused field within the worktree config overlay (0=name, 1=new_branch, 2=extra_repos)
    pub(super) worktree_config_focused_field: usize,
    /// Extra environment entries (session-specific).
    /// `KEY` = pass through, `KEY=VALUE` = set explicitly.
    pub(super) extra_env: Vec<String>,
    /// True after the user edits the sandbox env list in this dialog.
    /// Inherited config is shown for review, but is not submitted as a
    /// per-session override unless this flips.
    pub(super) extra_env_overridden: bool,
    /// Whether the env list is expanded (editing mode)
    pub(super) env_list_expanded: bool,
    /// Currently selected index in the env list
    pub(super) env_selected_index: usize,
    /// Input for editing/adding env entries
    pub(super) env_editing_input: Option<Input>,
    /// Whether we are adding a new entry (vs editing existing)
    pub(super) env_adding_new: bool,
    /// Pre-computed label/value pairs for non-default inherited sandbox settings.
    pub(super) inherited_settings: Vec<(String, String)>,
    pub(super) sandbox_config_mode: bool,
    pub(super) sandbox_focused_field: usize,
    /// Tool configuration mode (Ctrl+P on tool field)
    pub(super) tool_config_mode: bool,
    pub(super) tool_config_focused_field: usize,
    /// Extra args for the selected tool (loaded from config)
    pub(super) extra_args: Input,
    /// Command override for the selected tool (loaded from config)
    pub(super) command_override: Input,
    pub(super) existing_groups: Vec<String>,
    pub(super) group_picker: ListPicker,
    pub(super) branch_picker: ListPicker,
    /// Picker over registered projects (global ∪ profile). Activated from
    /// the workspace_repos list with Ctrl+R; selection appends the
    /// project's path to `workspace_repos`.
    pub(super) projects_picker: ListPicker,
    /// Snapshot of registered projects at picker activation, parallel to
    /// the picker's display list, used to map the chosen name back to a path.
    pub(super) available_projects: Vec<crate::session::Project>,
    pub(super) dir_picker: DirPicker,
    pub(super) error_message: Option<String>,
    pub(super) show_help: bool,
    /// Whether the dialog is in loading state (creating session in background)
    pub(super) loading: bool,
    /// Spinner animation frame counter
    /// Whether hooks are being executed during loading
    pub(super) has_hooks: bool,
    /// The currently running hook command
    pub(super) current_hook: Option<String>,
    /// Accumulated output lines from hook execution
    pub(super) hook_output: Vec<String>,
    /// Temporary highlight state for invalid path input.
    pub(super) path_invalid_flash_until: Option<Instant>,
    /// Ghost text completion for the path field (fish-shell style).
    path_ghost: Option<PathGhostCompletion>,
    /// Single-entry cache of parent-directory subdirectories for path ghost
    /// completion so keystrokes in the same directory avoid re-reading disk.
    path_dir_cache: path_input::PathDirCache,
    /// Ghost text completion for the group field (fish-shell style).
    group_ghost: Option<GroupGhostCompletion>,
    /// Inline confirmation for creating a non-existent directory.
    /// None = inactive, Some(true) = Yes selected, Some(false) = No selected.
    pub(super) confirm_create_dir: Option<bool>,
    /// Scratch-session marker. When true, submission skips the path
    /// canonicalize/exists checks; the server (or `aoe add` CLI path)
    /// provisions a fresh scratch directory. Toggled with Ctrl+T from
    /// anywhere in the form. Mutually exclusive with worktree mode.
    pub(super) scratch: bool,
    /// One-shot fork seed when this dialog was opened as a fork. Carried
    /// verbatim into the resulting `NewSessionData` on submit; `None` for an
    /// ordinary new session.
    pub(super) fork_seed: Option<crate::session::ForkSeed>,
    /// Per-field hit rect captured by the renderer of the main form
    /// so a mouse click / hover can target the same cells the user
    /// sees. Each entry is `(focused_field_index, rect)`. Cleared and
    /// repopulated every frame; empty while an overlay (sandbox config,
    /// tool config, worktree config, loading, dir picker, etc.) is up,
    /// so a stray click during one of those modes won't snap focus to
    /// the underlying main-form field that used to sit there.
    pub(super) focusable_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// Rects for the sandbox-config overlay, keyed by
    /// `sandbox_focused_field`. Populated only when that overlay is up.
    pub(super) sandbox_config_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// Rects for the tool-config overlay, keyed by
    /// `tool_config_focused_field`.
    pub(super) tool_config_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// Rects for the worktree-config overlay, keyed by
    /// `worktree_config_focused_field`.
    pub(super) worktree_config_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// True when creating a Remote (SSH) session rather than a Local session.
    pub(super) remote_ssh: bool,
    /// SSH destination input (`alias`, `user@host`, `user@host:port`, ...).
    pub(super) ssh_host: Input,
    /// Remote working directory (defaults to `"~"`). Kept separate from `path`
    /// so toggling Local <-> Remote preserves both values.
    pub(super) remote_path: Input,
    /// Opt-in remote `tmux -L gato` persistence wrapper (default `false`).
    pub(super) remote_tmux: bool,
    /// Tool roster offered in Remote (SSH) mode (`REMOTE_SSH_TOOLS`).
    pub(super) remote_tools: Vec<String>,
    /// Selected index into `remote_tools`.
    pub(super) remote_tool_index: usize,
    /// Recently used SSH hosts (persisted + active sessions), merged ahead of
    /// `~/.ssh/config` aliases.
    pub(super) recent_ssh_hosts: Vec<String>,
    /// Discovered `~/.ssh/config` + recent hosts for autocomplete & picker.
    pub(super) ssh_host_entries: Vec<SshHostEntry>,
    /// Whether `ssh_host_entries` has been discovered/populated.
    pub(super) ssh_hosts_loaded: bool,
    /// Fuzzy host picker (`Ctrl+P` on Host field).
    pub(super) ssh_host_picker: ListPicker,
    /// Fish-shell-style inline ghost completion for `ssh_host`.
    ssh_host_ghost: Option<SshHostGhostCompletion>,
}

/// Shared logic for handling key events in an editable list (env keys or env values).
fn handle_editable_list_key(
    key: KeyEvent,
    items: &mut Vec<String>,
    expanded: &mut bool,
    selected_index: &mut usize,
    editing_input: &mut Option<Input>,
    adding_new: &mut bool,
    validate: impl Fn(&str, &[String]) -> bool,
) -> DialogResult<NewSessionData> {
    // Handle text input mode (editing or adding)
    if let Some(ref mut input) = editing_input {
        match key.code {
            KeyCode::Enter => {
                let value = input.value().trim().to_string();
                if validate(&value, items) {
                    if *adding_new {
                        items.push(value);
                        *selected_index = items.len().saturating_sub(1);
                    } else if *selected_index < items.len() {
                        items[*selected_index] = value;
                    }
                }
                *editing_input = None;
                *adding_new = false;
                return DialogResult::Continue;
            }
            KeyCode::Esc => {
                *editing_input = None;
                *adding_new = false;
                return DialogResult::Continue;
            }
            _ => {
                input.handle_event(&crossterm::event::Event::Key(key));
                return DialogResult::Continue;
            }
        }
    }

    match key.code {
        KeyCode::Esc => {
            *expanded = false;
            DialogResult::Continue
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if *selected_index > 0 {
                *selected_index -= 1;
            }
            DialogResult::Continue
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if *selected_index < items.len().saturating_sub(1) {
                *selected_index += 1;
            }
            DialogResult::Continue
        }
        KeyCode::Char('a') => {
            *editing_input = Some(Input::default());
            *adding_new = true;
            DialogResult::Continue
        }
        KeyCode::Char('d') => {
            if !items.is_empty() && *selected_index < items.len() {
                items.remove(*selected_index);
                if *selected_index > 0 && *selected_index >= items.len() {
                    *selected_index = items.len().saturating_sub(1);
                }
            }
            DialogResult::Continue
        }
        KeyCode::Enter => {
            if !items.is_empty() && *selected_index < items.len() {
                let current = items[*selected_index].clone();
                *editing_input = Some(Input::new(current));
                *adding_new = false;
            }
            DialogResult::Continue
        }
        _ => DialogResult::Continue,
    }
}

/// Whether `tool` can back a structured-view (ACP) session, judged against
/// the resolved config. Always false without the serve feature: the binary
/// then has no structured view to open, so the wizard must not offer one.
#[cfg(feature = "serve")]
fn compute_structured_capable(tool: &str, config: &crate::session::Config) -> bool {
    // Gated behind an opt-in setting: the structured view is still
    // maturing, so the new-session toggle is hidden unless the user
    // turned it on. Switching a terminal session into the structured view
    // is gated on the same setting (see `session_switch_view_target`).
    config.acp.offer_structured_in_new_session
        && crate::session::builder::structured::tool_acp_capable(tool, config)
}
#[cfg(not(feature = "serve"))]
fn compute_structured_capable(_tool: &str, _config: &crate::session::Config) -> bool {
    false
}

/// Build label/value pairs for non-default inherited sandbox settings.
fn build_inherited_settings(sandbox: &SandboxConfig) -> Vec<(String, String)> {
    let mut settings = Vec::new();
    if sandbox.mount_ssh {
        settings.push(("Mount SSH".to_string(), "yes".to_string()));
    }
    if !sandbox.extra_volumes.is_empty() {
        settings.push((
            "Extra Volumes".to_string(),
            format!("{} items", sandbox.extra_volumes.len()),
        ));
    }
    if !sandbox.volume_ignores.is_empty() {
        settings.push((
            "Volume Ignores".to_string(),
            format!("{} items", sandbox.volume_ignores.len()),
        ));
    }
    if let Some(ref cpu) = sandbox.cpu_limit {
        settings.push(("CPU Limit".to_string(), cpu.clone()));
    }
    if let Some(ref mem) = sandbox.memory_limit {
        settings.push(("Memory Limit".to_string(), mem.clone()));
    }
    if sandbox.default_terminal_mode == DefaultTerminalMode::Container {
        settings.push(("Terminal Mode".to_string(), "container".to_string()));
    }
    settings
}

fn default_remote_tools() -> Vec<String> {
    REMOTE_SSH_TOOLS.iter().map(|s| (*s).to_string()).collect()
}

impl NewSessionDialog {
    pub fn new(
        tools: AvailableTools,
        existing_groups: Vec<String>,
        profile: &str,
        available_profiles: Vec<String>,
    ) -> Self {
        let current_dir = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        let available_tools: Vec<String> = tools.available_list().to_vec();
        let remote_tools = default_remote_tools();
        let docker_available = containers::get_container_runtime().is_available();

        // Load resolved config (global + profile + repo overrides from cwd)
        let config = crate::session::repo_config::resolve_config_with_repo_or_warn(
            profile,
            std::path::Path::new(&current_dir),
        );
        let mut recent_ssh_hosts = load_config()
            .ok()
            .flatten()
            .map(|c| c.app_state.recent_ssh_hosts)
            .unwrap_or_default();
        merge_configured_remote_machine_hosts(&mut recent_ssh_hosts);

        // Determine default tool index based on config
        let tool_index = if let Some(ref default_tool) = config.session.default_tool {
            available_tools
                .iter()
                .position(|t| t == default_tool)
                .unwrap_or(0)
        } else {
            0
        };
        let remote_tool_index = if let Some(ref default_tool) = config.session.default_tool {
            remote_tools
                .iter()
                .position(|t| t == default_tool)
                .unwrap_or(0)
        } else {
            0
        };

        // Apply sandbox defaults from config (disabled for host-only agents like settl)
        let is_default_tool_host_only = available_tools
            .get(tool_index)
            .and_then(|t| crate::agents::get_agent(t))
            .is_some_and(|a| a.host_only);
        let sandbox_enabled =
            docker_available && config.sandbox.enabled_by_default && !is_default_tool_host_only;
        let worktree_enabled = config.worktree.enabled && !is_default_tool_host_only;
        let yolo_mode = config.session.yolo_mode_default;

        // Load extra args and command override for the default tool
        let selected_tool = available_tools
            .get(tool_index)
            .or_else(|| available_tools.first())
            .map(|s| s.as_str())
            .unwrap_or("claude");
        let extra_args_value = config
            .session
            .agent_extra_args
            .get(selected_tool)
            .cloned()
            .unwrap_or_default();
        let command_override_value = config.session.resolve_tool_command(selected_tool);
        let structured_capable = compute_structured_capable(selected_tool, &config);

        // Initialize env entries and inherited settings from config when sandbox is enabled
        let (extra_env, inherited_settings) = if sandbox_enabled {
            let inherited = build_inherited_settings(&config.sandbox);
            (config.sandbox.environment.clone(), inherited)
        } else {
            (Vec::new(), Vec::new())
        };

        let profile_index = available_profiles
            .iter()
            .position(|p| p == profile)
            .unwrap_or(0);

        // Resolve each profile's description from its on-disk config. Failures
        // fall through to None so a corrupted profile config does not break
        // the new-session picker.
        let profile_descriptions = available_profiles
            .iter()
            .map(|name| {
                crate::session::load_profile_config(name)
                    .ok()
                    .and_then(|c| c.description)
            })
            .collect();

        // Start focused on Profile (when multiple profiles exist) or Path so
        // pressing `n` lands immediately on the primary Local input while `Up`
        // or `Ctrl+R` reaches the top Mode toggle row.
        let initial_focus = 1;

        Self {
            profile: profile.to_string(),
            available_profiles,
            profile_descriptions,
            profile_index,
            title: Input::default(),
            path: Input::new(current_dir),
            group: Input::default(),
            tool_index,
            focused_field: initial_focus,
            available_tools,
            existing_groups,
            group_picker: ListPicker::new("Select Group"),
            branch_picker: ListPicker::new("Select Branch"),
            projects_picker: ListPicker::new("Add registered project"),
            available_projects: Vec::new(),
            dir_picker: DirPicker::new(),
            worktree_enabled,
            worktree_branch: Input::default(),
            create_new_branch: true,
            base_branch: Input::default(),
            workspace_repos: Vec::new(),
            workspace_repos_expanded: false,
            workspace_repo_selected_index: 0,
            workspace_repo_editing_input: None,
            workspace_repo_adding_new: false,
            workspace_repo_ghost: None,
            workspace_repo_dir_picker_active: false,
            worktree_config_mode: false,
            worktree_config_focused_field: 0,
            sandbox_enabled,
            sandbox_image: Input::new(config.sandbox.default_image.clone()),
            docker_available,
            yolo_mode,
            yolo_mode_default: yolo_mode,
            structured_enabled: false,
            structured_capable,
            extra_env,
            extra_env_overridden: false,
            env_list_expanded: false,
            env_selected_index: 0,
            env_editing_input: None,
            env_adding_new: false,
            inherited_settings,
            sandbox_config_mode: false,
            sandbox_focused_field: 0,
            tool_config_mode: false,
            tool_config_focused_field: 0,
            extra_args: Input::new(extra_args_value),
            command_override: Input::new(command_override_value),
            error_message: None,
            show_help: false,
            loading: false,
            has_hooks: false,
            current_hook: None,
            hook_output: Vec::new(),
            path_invalid_flash_until: None,
            path_ghost: None,
            path_dir_cache: path_input::PathDirCache::default(),
            group_ghost: None,
            confirm_create_dir: None,
            scratch: false,
            fork_seed: None,
            focusable_rects: Vec::new(),
            sandbox_config_rects: Vec::new(),
            tool_config_rects: Vec::new(),
            worktree_config_rects: Vec::new(),
            remote_ssh: false,
            ssh_host: Input::default(),
            remote_path: Input::new(DEFAULT_REMOTE_PATH.to_string()),
            remote_tmux: false,
            remote_tools,
            remote_tool_index,
            recent_ssh_hosts,
            ssh_host_entries: Vec::new(),
            ssh_hosts_loaded: false,
            ssh_host_picker: ListPicker::new("Select SSH Host"),
            ssh_host_ghost: None,
        }
    }

    /// Open the dialog directly in **Remote (SSH)** mode, focused on the Host
    /// field. Works even when no local coding agents are installed because
    /// Remote mode uses [`REMOTE_SSH_TOOLS`].
    pub fn open_remote(
        tools: AvailableTools,
        existing_groups: Vec<String>,
        profile: &str,
        available_profiles: Vec<String>,
        recent_ssh_hosts: Vec<String>,
    ) -> Self {
        let mut dialog = Self::new(tools, existing_groups, profile, available_profiles);
        dialog.set_recent_ssh_hosts(recent_ssh_hosts);
        dialog.enter_remote_ssh_mode(true);
        dialog
    }

    /// Replace the recent SSH host candidates used ahead of `~/.ssh/config`
    /// entries in host autocomplete and the `Ctrl+P` picker.
    pub fn set_recent_ssh_hosts(&mut self, mut hosts: Vec<String>) {
        merge_configured_remote_machine_hosts(&mut hosts);
        self.recent_ssh_hosts = hosts;
        self.ssh_hosts_loaded = false;
        if self.remote_ssh {
            self.recompute_ssh_host_ghost();
        }
    }

    /// Switch into Remote (SSH) mode and pre-fill the host input for a
    /// configured remote machine (e.g. pressing `n` on a remote machine group
    /// or session). Keeps existing constructors 100% backward-compatible.
    pub fn prefill_remote_machine(&mut self, host: &str) {
        let trimmed = host.trim();
        if !self.remote_ssh {
            self.enter_remote_ssh_mode(false);
        } else {
            self.ensure_ssh_hosts_loaded();
        }
        self.ssh_host = Input::new(trimmed.to_string());
        self.error_message = None;
        self.clear_ssh_host_ghost();
        let fields = self.form_fields();
        if trimmed.is_empty() {
            self.focused_field = fields.ssh_host;
            self.recompute_ssh_host_ghost();
        } else {
            self.focused_field = fields.remote_path;
        }
    }

    /// Switch into Remote (SSH) mode and pre-fill host, remote path, and
    /// `remote_tmux` (used by `N` / new-from-selection on an existing SSH
    /// session).
    pub fn set_ssh_prefill(&mut self, host: String, remote_path: String, remote_tmux: bool) {
        if !self.remote_ssh {
            self.enter_remote_ssh_mode(false);
        }
        self.ssh_host = Input::new(host);
        let normalized_path = normalize_remote_path(&remote_path);
        self.remote_path = Input::new(normalized_path);
        self.remote_tmux = remote_tmux;
        self.clear_ssh_host_ghost();
    }

    /// Enter Remote (SSH) mode, clearing local-only transient states and
    /// reloading tool config for the active remote tool.
    pub(super) fn enter_remote_ssh_mode(&mut self, focus_host: bool) {
        self.remote_ssh = true;
        self.scratch = false;
        self.structured_enabled = false;
        self.confirm_create_dir = None;
        self.path_invalid_flash_until = None;
        self.error_message = None;
        self.clear_path_ghost();
        self.clear_group_ghost();
        self.sandbox_config_mode = false;
        self.worktree_config_mode = false;
        self.tool_config_mode = false;
        if self.remote_path.value().trim().is_empty() {
            self.remote_path = Input::new(DEFAULT_REMOTE_PATH.to_string());
        }
        self.apply_selected_tool_side_effects();
        self.reload_tool_config();
        self.ensure_ssh_hosts_loaded();
        let fields = self.form_fields();
        if focus_host {
            self.focused_field = fields.ssh_host;
            self.recompute_ssh_host_ghost();
        } else if self.focused_field >= fields.count {
            self.focused_field = fields.ssh_host;
        }
    }

    /// Toggle between Local and Remote (SSH) mode.
    ///
    /// When `focus_primary_input` is true (e.g. `Ctrl+R`), focus jumps straight
    /// to Host (entering Remote) or Path (returning to Local). When false (e.g.
    /// cycling on the Mode row via Left/Right/Space), focus stays on Mode.
    pub(super) fn toggle_remote_ssh(&mut self, focus_primary_input: bool) {
        if !self.remote_ssh {
            self.enter_remote_ssh_mode(focus_primary_input);
            return;
        }

        // Guard: if opened via `Ctrl+K -> New remote SSH session` on a machine
        // with no locally installed agents, refuse switching to Local rather
        // than indexing an empty local tool list.
        if self.available_tools.is_empty() {
            self.error_message =
                Some("No local coding agents installed; stay in Remote (SSH) mode.".to_string());
            return;
        }

        self.remote_ssh = false;
        self.error_message = None;
        self.clear_ssh_host_ghost();
        self.clear_group_ghost();
        self.tool_config_mode = false;
        self.apply_selected_tool_side_effects();
        self.reload_tool_config();
        let fields = self.form_fields();
        if focus_primary_input {
            self.focused_field = fields.path;
            self.recompute_path_ghost();
        } else if self.focused_field >= fields.count {
            self.focused_field = fields.mode;
        }
    }

    /// Pre-fill the path field (e.g. from a selected session).
    pub fn set_path(&mut self, path: String) {
        self.path = Input::new(path);
        if !self.extra_env_overridden {
            self.reload_config_defaults();
        }
    }

    /// Pre-fill the group field (e.g. from a selected session or group).
    pub fn set_group(&mut self, group: String) {
        self.group = Input::new(group);
    }

    /// Pre-fill the title field (e.g. a "(fork)" suffix when forking).
    pub fn set_title(&mut self, title: String) {
        self.title = Input::new(title);
    }

    /// Seed this dialog as a fork (carried into the resulting NewSessionData).
    pub fn set_fork_from(&mut self, seed: crate::session::ForkSeed) {
        self.fork_seed = Some(seed);
    }

    /// Preselect a specific tool by name (e.g. so a fork or `N` on an SSH
    /// session opens on the parent's agent rather than the configured default).
    /// Applies the same per-tool side effects as cycling the tool field.
    pub fn set_tool(&mut self, tool: &str) {
        if self.remote_ssh {
            if let Some(index) = self.remote_tools.iter().position(|t| t == tool) {
                self.remote_tool_index = index;
            } else if !tool.trim().is_empty() {
                self.remote_tools.push(tool.trim().to_string());
                self.remote_tool_index = self.remote_tools.len() - 1;
            } else {
                return;
            }
        } else {
            let Some(index) = self.available_tools.iter().position(|t| t == tool) else {
                return;
            };
            self.tool_index = index;
        }
        self.apply_selected_tool_side_effects();
        self.reload_tool_config();
    }

    fn apply_selected_tool_side_effects(&mut self) {
        if self.selected_tool_is_shell() {
            self.yolo_mode = false;
        } else if self.selected_tool_always_yolo() {
            self.yolo_mode = true;
        } else {
            self.yolo_mode = self.yolo_mode_default;
        }
        if !self.remote_ssh && self.selected_tool_host_only() {
            self.sandbox_enabled = false;
            self.worktree_enabled = false;
            self.worktree_branch.reset();
        }
    }

    /// Move focus to the title field. Used by "new from selection", where the
    /// path (or SSH host + remote path) is pre-filled so the user lands
    /// directly on naming the session.
    pub fn focus_title(&mut self) {
        self.focused_field = self.title_field();
    }

    #[cfg(test)]
    pub fn path_value(&self) -> &str {
        self.path.value()
    }

    #[cfg(test)]
    pub fn group_value(&self) -> &str {
        self.group.value()
    }

    #[cfg(test)]
    pub fn is_remote_ssh(&self) -> bool {
        self.remote_ssh
    }

    #[cfg(test)]
    pub fn ssh_host_value(&self) -> &str {
        self.ssh_host.value()
    }

    #[cfg(test)]
    pub fn remote_path_value(&self) -> &str {
        self.remote_path.value()
    }

    #[cfg(test)]
    pub fn remote_tmux_enabled(&self) -> bool {
        self.remote_tmux
    }

    #[cfg(test)]
    pub(super) fn set_ssh_host_entries(&mut self, entries: Vec<SshHostEntry>) {
        self.ssh_host_entries = entries;
        self.ssh_hosts_loaded = true;
        if self.remote_ssh {
            self.recompute_ssh_host_ghost();
        }
    }

    #[cfg(test)]
    pub fn fork_seed(&self) -> Option<&crate::session::ForkSeed> {
        self.fork_seed.as_ref()
    }

    /// Test-only capability override: the test constructors skip config
    /// resolution, so structured capability is opted into per-test.
    #[cfg(test)]
    pub(super) fn set_structured_capable(&mut self, capable: bool) {
        self.structured_capable = capable;
        if !capable {
            self.structured_enabled = false;
        }
    }

    #[cfg(test)]
    pub fn selected_tool(&self) -> &str {
        self.active_tools()
            .get(self.active_tool_index())
            .map(|s| s.as_str())
            .unwrap_or("")
    }

    pub(super) fn active_tools(&self) -> &[String] {
        if self.remote_ssh {
            &self.remote_tools
        } else {
            &self.available_tools
        }
    }

    pub(super) fn active_tool_index(&self) -> usize {
        if self.remote_ssh {
            self.remote_tool_index
        } else {
            self.tool_index
        }
    }

    pub(super) fn selected_tool_name(&self) -> &str {
        let tools = self.active_tools();
        let idx = self.active_tool_index();
        tools
            .get(idx)
            .or_else(|| tools.first())
            .map(String::as_str)
            .unwrap_or("claude")
    }

    pub(super) fn selected_tool_is_shell(&self) -> bool {
        self.remote_ssh && self.selected_tool_name() == SSH_SHELL_TOOL
    }

    /// Push a hook progress message into the dialog state
    pub fn push_hook_progress(&mut self, progress: HookProgress) {
        match progress {
            HookProgress::Started(cmd) => {
                self.current_hook = Some(cmd);
            }
            HookProgress::Output(line) => {
                self.hook_output.push(line);
            }
        }
    }

    /// Set the dialog to loading state
    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
        if loading {
            self.error_message = None;
        }
    }

    /// Check if the dialog is in loading state
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Advance dialog timers (spinner and transient highlights).
    /// Returns true when visual state changed and the UI should redraw.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;

        if self.loading {
            // Spinner frame is computed from elapsed time by rattles,
            // so we just need to trigger a redraw
            changed = true;
        }

        if let Some(until) = self.path_invalid_flash_until {
            if Instant::now() >= until {
                self.path_invalid_flash_until = None;
                changed = true;
            }
        }

        changed
    }

    /// Currently selected profile. Falls back to the dialog's seeded
    /// `profile` when `available_profiles` is empty (or the index is
    /// stale), so an empty profile list never panics.
    pub(super) fn selected_profile(&self) -> &str {
        self.available_profiles
            .get(self.profile_index)
            .map(String::as_str)
            .unwrap_or(&self.profile)
    }

    /// Description for the currently selected profile, if one was configured.
    /// Indexed in lockstep with `available_profiles`; an out-of-bounds index
    /// (shouldn't happen in practice) yields `None` so the picker degrades
    /// gracefully instead of panicking.
    pub(super) fn selected_profile_description(&self) -> Option<&str> {
        self.profile_descriptions
            .get(self.profile_index)
            .and_then(|d| d.as_deref())
    }

    pub(super) fn has_profile_selection(&self) -> bool {
        self.available_profiles.len() > 1
    }

    fn resolve_config_for_path(&self, profile: &str) -> crate::session::Config {
        if self.remote_ssh {
            return resolve_config_or_warn(profile);
        }
        let path = self.path.value().trim();
        if path.is_empty() {
            resolve_config_or_warn(profile)
        } else {
            crate::session::repo_config::resolve_config_with_repo_or_warn(
                profile,
                std::path::Path::new(path),
            )
        }
    }

    fn refresh_inherited_sandbox_settings(&mut self) {
        if !self.sandbox_enabled || self.extra_env_overridden {
            return;
        }
        let config = self.resolve_config_for_path(&self.profile);
        self.extra_env = config.sandbox.environment.clone();
        self.inherited_settings = build_inherited_settings(&config.sandbox);
    }

    /// Whether the currently selected tool is always in YOLO mode (no opt-in needed).
    pub(super) fn selected_tool_always_yolo(&self) -> bool {
        let tool_name = self.selected_tool_name();
        crate::agents::get_agent(tool_name)
            .and_then(|a| a.yolo.as_ref())
            .is_some_and(|y| matches!(y, crate::agents::YoloMode::AlwaysYolo))
    }

    /// Whether the currently selected tool can only run on the host (no sandbox/worktree).
    pub(super) fn selected_tool_host_only(&self) -> bool {
        let tool_name = self.selected_tool_name();
        crate::agents::get_agent(tool_name).is_some_and(|a| a.host_only)
    }

    /// Compute the exact focusable field indices for the active dialog mode.
    ///
    /// Local order:  `mode(0), [profile], path, title, [tool], [structured], [yolo], [worktree], [sandbox], group`
    /// Remote order: `mode(0), [profile], ssh_host, remote_path, title, [tool], [yolo], remote_tmux, group`
    pub(super) fn form_fields(&self) -> FormFields {
        let mut fi = 0usize;
        let mode = fi;
        fi += 1;

        let profile = if self.has_profile_selection() {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let (path, ssh_host, remote_path) = if self.remote_ssh {
            let host = fi;
            fi += 1;
            let rpath = fi;
            fi += 1;
            (usize::MAX, host, rpath)
        } else {
            let p = fi;
            fi += 1;
            (p, usize::MAX, usize::MAX)
        };

        let title = fi;
        fi += 1;

        let tool = if self.active_tools().len() > 1 {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let structured = if !self.remote_ssh && self.structured_capable {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let has_yolo = !self.selected_tool_is_shell() && !self.selected_tool_always_yolo();
        let yolo = if has_yolo {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let is_host_only = self.selected_tool_host_only();
        let worktree = if !self.remote_ssh && !is_host_only {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let sandbox = if !self.remote_ssh && self.docker_available && !is_host_only {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let remote_tmux = if self.remote_ssh {
            let f = fi;
            fi += 1;
            f
        } else {
            usize::MAX
        };

        let group = fi;
        fi += 1;

        FormFields {
            mode,
            profile,
            path,
            ssh_host,
            remote_path,
            title,
            tool,
            structured,
            yolo,
            worktree,
            sandbox,
            remote_tmux,
            group,
            count: fi,
        }
    }

    /// The field index of the local path field (`usize::MAX` in Remote SSH mode).
    pub(super) fn path_field(&self) -> usize {
        self.form_fields().path
    }

    /// The field index of the title field.
    pub(super) fn title_field(&self) -> usize {
        self.form_fields().title
    }

    /// Re-resolve config defaults when the profile changes.
    /// Resets tool, yolo, sandbox, and env settings but preserves user inputs
    /// (title, path, host, remote_path, group, worktree).
    fn reload_config_defaults(&mut self) {
        let profile = self.selected_profile().to_string();
        self.profile = profile.clone();
        let config = self.resolve_config_for_path(&profile);

        // Reset tool indices
        self.tool_index = if let Some(ref default_tool) = config.session.default_tool {
            self.available_tools
                .iter()
                .position(|t| t == default_tool)
                .unwrap_or(0)
        } else {
            0
        };
        self.remote_tool_index = if let Some(ref default_tool) = config.session.default_tool {
            self.remote_tools
                .iter()
                .position(|t| t == default_tool)
                .unwrap_or(0)
        } else {
            0
        };

        // Reset sandbox/yolo defaults
        self.yolo_mode_default = config.session.yolo_mode_default;
        self.yolo_mode = if self.selected_tool_is_shell() {
            false
        } else if self.selected_tool_always_yolo() {
            true
        } else {
            self.yolo_mode_default
        };
        if !self.remote_ssh {
            self.sandbox_enabled = self.docker_available
                && config.sandbox.enabled_by_default
                && !self.selected_tool_host_only();
            self.worktree_enabled = config.worktree.enabled && !self.selected_tool_host_only();

            // Reset sandbox image from resolved config (includes profile overrides)
            self.sandbox_image = Input::new(config.sandbox.default_image.clone());

            // Reset env entries and inherited settings
            if self.sandbox_enabled {
                self.extra_env = config.sandbox.environment.clone();
                self.inherited_settings = build_inherited_settings(&config.sandbox);
            } else {
                self.extra_env.clear();
                self.inherited_settings.clear();
            }
            self.extra_env_overridden = false;
        }

        // Reset extra args and command override for new default tool
        let selected_tool = self.selected_tool_name().to_string();
        self.extra_args = Input::new(
            config
                .session
                .agent_extra_args
                .get(&selected_tool)
                .cloned()
                .unwrap_or_default(),
        );
        self.command_override = Input::new(config.session.resolve_tool_command(&selected_tool));
        self.structured_capable =
            !self.remote_ssh && compute_structured_capable(&selected_tool, &config);
        if !self.structured_capable {
            self.structured_enabled = false;
        }
        self.tool_config_mode = false;
        self.tool_config_focused_field = 0;

        // Reset expanded states
        self.env_list_expanded = false;
        self.env_editing_input = None;
        self.sandbox_config_mode = false;
        self.sandbox_focused_field = 0;
        self.worktree_config_mode = false;
        self.worktree_config_focused_field = 0;
    }

    #[cfg(test)]
    pub(super) fn new_with_config(tools: Vec<&str>, path: String, config: Config) -> Self {
        let tools: Vec<String> = tools.iter().map(|s| s.to_string()).collect();
        let remote_tools = default_remote_tools();
        let tool_index = if let Some(ref default_tool) = config.session.default_tool {
            tools.iter().position(|t| t == default_tool).unwrap_or(0)
        } else {
            0
        };
        let remote_tool_index = if let Some(ref default_tool) = config.session.default_tool {
            remote_tools
                .iter()
                .position(|t| t == default_tool)
                .unwrap_or(0)
        } else {
            0
        };

        Self {
            profile: "default".to_string(),
            available_profiles: vec!["default".to_string()],
            profile_descriptions: vec![None],
            profile_index: 0,
            title: Input::default(),
            path: Input::new(path),
            group: Input::default(),
            tool_index,
            focused_field: 1, // path (mode is 0)
            available_tools: tools,
            existing_groups: Vec::new(),
            group_picker: ListPicker::new("Select Group"),
            branch_picker: ListPicker::new("Select Branch"),
            projects_picker: ListPicker::new("Add registered project"),
            available_projects: Vec::new(),
            dir_picker: DirPicker::new(),
            worktree_enabled: config.worktree.enabled,
            worktree_branch: Input::default(),
            create_new_branch: true,
            base_branch: Input::default(),
            workspace_repos: Vec::new(),
            workspace_repos_expanded: false,
            workspace_repo_selected_index: 0,
            workspace_repo_editing_input: None,
            workspace_repo_adding_new: false,
            workspace_repo_ghost: None,
            workspace_repo_dir_picker_active: false,
            worktree_config_mode: false,
            worktree_config_focused_field: 0,
            sandbox_enabled: false,
            sandbox_image: Input::new(config.sandbox.default_image.clone()),
            docker_available: false,
            yolo_mode: false,
            yolo_mode_default: false,
            // Test constructors skip config resolution, so capability is
            // opted into per-test via `set_structured_capable`.
            structured_enabled: false,
            structured_capable: false,
            extra_env: Vec::new(),
            extra_env_overridden: false,
            env_list_expanded: false,
            env_selected_index: 0,
            env_editing_input: None,
            env_adding_new: false,
            inherited_settings: Vec::new(),
            sandbox_config_mode: false,
            sandbox_focused_field: 0,
            tool_config_mode: false,
            tool_config_focused_field: 0,
            extra_args: Input::default(),
            command_override: Input::default(),
            error_message: None,
            show_help: false,
            loading: false,
            has_hooks: false,
            current_hook: None,
            hook_output: Vec::new(),
            path_invalid_flash_until: None,
            path_ghost: None,
            path_dir_cache: path_input::PathDirCache::default(),
            group_ghost: None,
            confirm_create_dir: None,
            scratch: false,
            fork_seed: None,
            focusable_rects: Vec::new(),
            sandbox_config_rects: Vec::new(),
            tool_config_rects: Vec::new(),
            worktree_config_rects: Vec::new(),
            remote_ssh: false,
            ssh_host: Input::default(),
            remote_path: Input::new(DEFAULT_REMOTE_PATH.to_string()),
            remote_tmux: false,
            remote_tools,
            remote_tool_index,
            recent_ssh_hosts: Vec::new(),
            ssh_host_entries: Vec::new(),
            ssh_hosts_loaded: true,
            ssh_host_picker: ListPicker::new("Select SSH Host"),
            ssh_host_ghost: None,
        }
    }

    #[cfg(test)]
    pub(super) fn new_with_tools(tools: Vec<&str>, path: String) -> Self {
        Self {
            profile: "default".to_string(),
            available_profiles: vec!["default".to_string()],
            profile_descriptions: vec![None],
            profile_index: 0,
            title: Input::default(),
            path: Input::new(path),
            group: Input::default(),
            tool_index: 0,
            focused_field: 1, // path (mode is 0)
            available_tools: tools.iter().map(|s| s.to_string()).collect(),
            existing_groups: Vec::new(),
            group_picker: ListPicker::new("Select Group"),
            branch_picker: ListPicker::new("Select Branch"),
            projects_picker: ListPicker::new("Add registered project"),
            available_projects: Vec::new(),
            dir_picker: DirPicker::new(),
            worktree_enabled: false,
            worktree_branch: Input::default(),
            create_new_branch: true,
            base_branch: Input::default(),
            workspace_repos: Vec::new(),
            workspace_repos_expanded: false,
            workspace_repo_selected_index: 0,
            workspace_repo_editing_input: None,
            workspace_repo_adding_new: false,
            workspace_repo_ghost: None,
            workspace_repo_dir_picker_active: false,
            worktree_config_mode: false,
            worktree_config_focused_field: 0,
            sandbox_enabled: false,
            sandbox_image: Input::new(
                containers::get_container_runtime().effective_default_image(),
            ),
            docker_available: false,
            yolo_mode: false,
            yolo_mode_default: false,
            structured_enabled: false,
            structured_capable: false,
            extra_env: Vec::new(),
            extra_env_overridden: false,
            env_list_expanded: false,
            env_selected_index: 0,
            env_editing_input: None,
            env_adding_new: false,
            inherited_settings: Vec::new(),
            sandbox_config_mode: false,
            sandbox_focused_field: 0,
            tool_config_mode: false,
            tool_config_focused_field: 0,
            extra_args: Input::default(),
            command_override: Input::default(),
            error_message: None,
            show_help: false,
            loading: false,
            has_hooks: false,
            current_hook: None,
            hook_output: Vec::new(),
            path_invalid_flash_until: None,
            path_ghost: None,
            path_dir_cache: path_input::PathDirCache::default(),
            group_ghost: None,
            confirm_create_dir: None,
            scratch: false,
            fork_seed: None,
            focusable_rects: Vec::new(),
            sandbox_config_rects: Vec::new(),
            tool_config_rects: Vec::new(),
            worktree_config_rects: Vec::new(),
            remote_ssh: false,
            ssh_host: Input::default(),
            remote_path: Input::new(DEFAULT_REMOTE_PATH.to_string()),
            remote_tmux: false,
            remote_tools: default_remote_tools(),
            remote_tool_index: 0,
            recent_ssh_hosts: Vec::new(),
            ssh_host_entries: Vec::new(),
            ssh_hosts_loaded: true,
            ssh_host_picker: ListPicker::new("Select SSH Host"),
            ssh_host_ghost: None,
        }
    }

    pub fn set_error(&mut self, error: String) {
        self.error_message = Some(error);
    }
}

/// Label shown in the registered-projects picker. Includes scope so users
/// can disambiguate when the same name exists across scopes (rare; the
/// merger dedupes by path, not name).
pub(crate) fn project_picker_label(p: &crate::session::Project) -> String {
    format!("{} [{}]  {}", p.name, p.scope.as_str(), p.path)
}

impl NewSessionDialog {
    /// Route a left-click on the main form. Returns `Some(Continue)`
    /// when the click landed on a focusable field (focus moves and,
    /// for checkbox / cycler rows, the value advances the same way
    /// Space / Left+Right would). Returns `None` when the click missed
    /// every captured rect or when the dialog is in an overlay mode
    /// where the main-form rects don't apply (the renderer leaves
    /// `focusable_rects` empty in those modes).
    ///
    /// The overlay modes (sandbox/tool/worktree config, dir picker,
    /// group/branch/projects picker, help) are still keyboard-only;
    /// `handle_click` only fires on the top-level form.
    pub fn handle_click(&mut self, col: u16, row: u16) -> Option<DialogResult<NewSessionData>> {
        let pos = ratatui::layout::Position::from((col, row));

        // Full-screen states that own all input (mirrors `handle_key`'s
        // ordering): the loading overlay and the help overlay. Swallow the
        // click so it can't land on form / overlay rects painted underneath.
        if self.loading || self.show_help {
            return Some(DialogResult::Continue);
        }

        // List pickers (ssh host / group / branch / projects) float over every
        // other surface (main form AND config overlays), so route their
        // clicks first. Otherwise the worktree config overlay below
        // would swallow clicks meant for the branch picker that pops
        // up from inside it.
        if self.ssh_host_picker.is_active() {
            match self.ssh_host_picker.handle_click(col, row) {
                ListPickerResult::Continue | ListPickerResult::Cancelled => {
                    return Some(DialogResult::Continue);
                }
                ListPickerResult::Selected(value) => {
                    self.apply_picked_ssh_host(&value);
                    return Some(DialogResult::Continue);
                }
            }
        }
        if self.group_picker.is_active() {
            match self.group_picker.handle_click(col, row) {
                ListPickerResult::Continue | ListPickerResult::Cancelled => {
                    return Some(DialogResult::Continue);
                }
                ListPickerResult::Selected(value) => {
                    self.group = Input::new(value);
                    self.clear_group_ghost();
                    return Some(DialogResult::Continue);
                }
            }
        }
        if self.branch_picker.is_active() {
            match self.branch_picker.handle_click(col, row) {
                ListPickerResult::Continue | ListPickerResult::Cancelled => {
                    return Some(DialogResult::Continue);
                }
                ListPickerResult::Selected(value) => {
                    self.apply_branch_selection(value);
                    return Some(DialogResult::Continue);
                }
            }
        }
        if self.projects_picker.is_active() {
            match self.projects_picker.handle_click(col, row) {
                ListPickerResult::Continue | ListPickerResult::Cancelled => {
                    return Some(DialogResult::Continue);
                }
                ListPickerResult::Selected(value) => {
                    // Same path as the Enter-key handler in the
                    // worktree-config overlay, so mouse and keyboard
                    // selection leave identical state.
                    self.apply_picked_project(&value);
                    return Some(DialogResult::Continue);
                }
            }
        }
        // The directory picker floats over the main form and the worktree
        // config overlay but is keyboard-only; swallow clicks so they can't
        // fall through to the rects behind it.
        if self.dir_picker.is_active() {
            return Some(DialogResult::Continue);
        }
        // The create-directory confirmation is modal over the main form.
        if self.confirm_create_dir.is_some() {
            return Some(DialogResult::Continue);
        }

        // Config overlays (sandbox / tool / worktree) take precedence
        // over the main form: their rects are populated only while
        // their mode is active.
        if self.sandbox_config_mode {
            if let Some(hit) = self
                .sandbox_config_rects
                .iter()
                .find(|(_, rect)| rect.contains(pos))
                .map(|(f, _)| *f)
            {
                self.sandbox_focused_field = hit;
            }
            return Some(DialogResult::Continue);
        }
        if self.tool_config_mode {
            if let Some(hit) = self
                .tool_config_rects
                .iter()
                .find(|(_, rect)| rect.contains(pos))
                .map(|(f, _)| *f)
            {
                self.tool_config_focused_field = hit;
            }
            return Some(DialogResult::Continue);
        }
        if self.worktree_config_mode {
            if let Some(hit) = self
                .worktree_config_rects
                .iter()
                .find(|(_, rect)| rect.contains(pos))
                .map(|(f, _)| *f)
            {
                self.worktree_config_focused_field = hit;
                // Field index 1 is the new-branch checkbox in the
                // worktree-config overlay; a click toggles it like Space
                // would on the keyboard.
                if hit == 1 {
                    self.create_new_branch = !self.create_new_branch;
                }
            }
            return Some(DialogResult::Continue);
        }

        let hit_field = self
            .focusable_rects
            .iter()
            .find(|(_, rect)| rect.contains(pos))
            .map(|(field, _)| *field)?;
        self.focused_field = hit_field;
        self.activate_focused_field();
        Some(DialogResult::Continue)
    }

    /// Hover only updates the active picker's row highlight (menu-style
    /// behavior the user expects). It deliberately does NOT move focus
    /// between form fields; main form or any of the config overlays.
    /// Stealing focus from the field the user is typing into just
    /// because the mouse cursor drifts across the dialog is jarring.
    /// Click still sets focus.
    pub fn handle_hover(&mut self, col: u16, row: u16) -> bool {
        if self.loading
            || self.show_help
            || self.dir_picker.is_active()
            || self.confirm_create_dir.is_some()
        {
            return false;
        }
        if self.ssh_host_picker.is_active() {
            return self.ssh_host_picker.handle_hover(col, row);
        }
        if self.group_picker.is_active() {
            return self.group_picker.handle_hover(col, row);
        }
        if self.branch_picker.is_active() {
            return self.branch_picker.handle_hover(col, row);
        }
        if self.projects_picker.is_active() {
            return self.projects_picker.handle_hover(col, row);
        }
        false
    }

    /// Perform the focused field's primary action: toggle a checkbox,
    /// cycle a picker. Text fields (path, host, remote path, title, group) have
    /// no primary action and are left alone. Mirrors the per-field branches of
    /// `handle_key`'s Space / Left / Right handlers so a click produces
    /// byte-identical state changes.
    fn activate_focused_field(&mut self) {
        let fields = self.form_fields();

        if self.focused_field == fields.mode {
            self.toggle_remote_ssh(false);
        } else if self.focused_field == fields.profile {
            if self.available_profiles.len() > 1 {
                self.profile_index = (self.profile_index + 1) % self.available_profiles.len();
                // Mirror the keyboard cycle: pick up the new profile's
                // defaults (sandbox, yolo, hooks, tool override) so the
                // dialog reflects what a submit would actually create.
                self.reload_config_defaults();
            }
        } else if self.focused_field == fields.tool {
            self.cycle_tool(true);
        } else if self.focused_field == fields.structured {
            self.structured_enabled = !self.structured_enabled;
        } else if self.focused_field == fields.yolo {
            self.yolo_mode = !self.yolo_mode;
        } else if self.focused_field == fields.remote_tmux {
            self.remote_tmux = !self.remote_tmux;
        } else if self.focused_field == fields.worktree {
            // Mirror the keyboard handler: worktree and scratch are
            // mutually exclusive, so a click on the worktree row while
            // scratch is on surfaces an inline hint rather than
            // silently toggling.
            if self.scratch {
                self.error_message = Some(
                    "Worktree is disabled in scratch mode. Press Ctrl+T to leave scratch first."
                        .to_string(),
                );
            } else {
                self.worktree_enabled = !self.worktree_enabled;
                if !self.worktree_enabled {
                    self.worktree_config_mode = false;
                }
            }
        } else if self.focused_field == fields.sandbox {
            self.sandbox_enabled = !self.sandbox_enabled;
            if self.sandbox_enabled {
                let config = self.resolve_config_for_path(&self.profile);
                self.extra_env = config.sandbox.environment.clone();
                self.inherited_settings = build_inherited_settings(&config.sandbox);
                self.extra_env_overridden = false;
            } else {
                self.extra_env.clear();
                self.extra_env_overridden = false;
                self.env_list_expanded = false;
                self.env_editing_input = None;
                self.inherited_settings.clear();
                self.sandbox_config_mode = false;
            }
        }
        // Path / Host / Remote Path / Title / Group: focus change only, no toggle action.
    }

    fn cycle_tool(&mut self, forward: bool) {
        if self.remote_ssh {
            let len = self.remote_tools.len();
            if len <= 1 {
                return;
            }
            self.remote_tool_index = if forward {
                (self.remote_tool_index + 1) % len
            } else if self.remote_tool_index == 0 {
                len - 1
            } else {
                self.remote_tool_index - 1
            };
        } else {
            let len = self.available_tools.len();
            if len <= 1 {
                return;
            }
            self.tool_index = if forward {
                (self.tool_index + 1) % len
            } else if self.tool_index == 0 {
                len - 1
            } else {
                self.tool_index - 1
            };
        }
        self.apply_selected_tool_side_effects();
        self.reload_tool_config();
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        // When loading, only allow Esc to cancel
        if self.loading {
            if matches!(key.code, KeyCode::Esc) {
                self.loading = false;
                return DialogResult::Cancel;
            }
            return DialogResult::Continue;
        }

        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
                self.show_help = false;
            }
            return DialogResult::Continue;
        }

        // Delegate to sandbox config mode handler when active
        if self.sandbox_config_mode {
            return self.handle_sandbox_config_key(key);
        }

        // Delegate to tool config mode handler when active
        if self.tool_config_mode {
            return self.handle_tool_config_key(key);
        }

        // Delegate to worktree config mode handler when active
        if self.worktree_config_mode {
            return self.handle_worktree_config_key(key);
        }

        if self.confirm_create_dir.is_some() {
            return self.handle_confirm_create_dir_key(key);
        }

        if self.ssh_host_picker.is_active() {
            if let ListPickerResult::Selected(value) = self.ssh_host_picker.handle_key(key) {
                self.apply_picked_ssh_host(&value);
            }
            return DialogResult::Continue;
        }

        if self.group_picker.is_active() {
            if let ListPickerResult::Selected(value) = self.group_picker.handle_key(key) {
                self.group = Input::new(value);
                self.clear_group_ghost();
            }
            return DialogResult::Continue;
        }

        if self.branch_picker.is_active() {
            if let ListPickerResult::Selected(value) = self.branch_picker.handle_key(key) {
                self.apply_branch_selection(value);
            }
            return DialogResult::Continue;
        }

        if self.dir_picker.is_active() {
            return self.handle_dir_picker_key(key);
        }

        // Ctrl+R toggles Local <-> Remote (SSH) mode from anywhere on the main
        // form, paralleling Ctrl+T for Scratch.
        if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.toggle_remote_ssh(true);
            return DialogResult::Continue;
        }

        // Ctrl+T toggles the scratch-session mode from anywhere in the
        // Local form. Disabled in Remote (SSH) mode.
        if key.code == KeyCode::Char('t') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if self.remote_ssh {
                self.error_message = Some(
                    "Scratch mode is only available for Local sessions. Press Ctrl+R to switch to Local."
                        .to_string(),
                );
                return DialogResult::Continue;
            }
            self.scratch = !self.scratch;
            if self.scratch {
                self.worktree_enabled = false;
                self.workspace_repos.clear();
                self.workspace_repos_expanded = false;
            }
            self.error_message = None;
            return DialogResult::Continue;
        }

        let fields = self.form_fields();
        let max_field = fields.count;

        // Ctrl+P opens a context-sensitive picker/config overlay
        if key.code == KeyCode::Char('p') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if self.focused_field == fields.ssh_host {
                self.open_ssh_host_picker();
                return DialogResult::Continue;
            }
            if self.focused_field == fields.path {
                let path_value = self.path.value().trim().to_string();
                let initial = if path_value.is_empty() {
                    last_browse_dir().unwrap_or_default()
                } else {
                    path_value
                };
                self.dir_picker.activate(&initial);
                return DialogResult::Continue;
            }
            if self.focused_field == fields.tool {
                self.tool_config_mode = true;
                self.tool_config_focused_field = 0;
                return DialogResult::Continue;
            }
            if self.focused_field == fields.group && !self.existing_groups.is_empty() {
                self.group_picker.activate(self.existing_groups.clone());
                return DialogResult::Continue;
            }
            if self.focused_field == fields.worktree {
                self.worktree_config_mode = true;
                self.worktree_config_focused_field = 0;
                self.error_message = None;
                return DialogResult::Continue;
            }
            if self.focused_field == fields.sandbox && self.sandbox_enabled {
                self.refresh_inherited_sandbox_settings();
                self.sandbox_config_mode = true;
                self.sandbox_focused_field = 0;
                return DialogResult::Continue;
            }
        }

        if self.handle_path_shortcuts(key) {
            return DialogResult::Continue;
        }

        if self.handle_ssh_host_shortcuts(key, fields.ssh_host) {
            return DialogResult::Continue;
        }

        if self.handle_group_shortcuts(key, fields.group) {
            return DialogResult::Continue;
        }

        match key.code {
            KeyCode::Char('?') => {
                self.show_help = true;
                DialogResult::Continue
            }
            KeyCode::Esc => {
                self.error_message = None;
                DialogResult::Cancel
            }
            KeyCode::Enter => {
                self.error_message = None;
                if self.remote_ssh {
                    match SshInfo::from_input(
                        self.ssh_host.value(),
                        None,
                        None,
                        None,
                        self.remote_tmux,
                    ) {
                        Ok(ssh_info) => return self.build_remote_submit_result(ssh_info),
                        Err(e) => {
                            self.error_message = Some(e.to_string());
                            self.focused_field = fields.ssh_host;
                            return DialogResult::Continue;
                        }
                    }
                }
                // Scratch sessions skip the path-existence check: the
                // server (or `aoe add` CLI) provisions the scratch dir on
                // submit.
                if !self.scratch {
                    let path_str = self.path.value().trim().to_string();
                    let resolved = path_input::expand_tilde(&path_str);
                    if !std::path::Path::new(&resolved).exists() {
                        self.confirm_create_dir = Some(false);
                        return DialogResult::Continue;
                    }
                }
                if !self.validate_structured() {
                    return DialogResult::Continue;
                }
                self.build_submit_result()
            }
            KeyCode::Tab | KeyCode::Down => {
                if self.focused_field == fields.path {
                    self.clear_path_ghost();
                }
                if self.focused_field == fields.ssh_host {
                    self.clear_ssh_host_ghost();
                }
                if self.focused_field == fields.group {
                    self.clear_group_ghost();
                }
                self.focused_field = (self.focused_field + 1) % max_field;
                if self.focused_field == fields.path {
                    self.recompute_path_ghost();
                }
                if self.focused_field == fields.ssh_host {
                    self.recompute_ssh_host_ghost();
                }
                if self.focused_field == fields.group {
                    self.recompute_group_ghost();
                }
                DialogResult::Continue
            }
            KeyCode::BackTab | KeyCode::Up => {
                if self.focused_field == fields.path {
                    self.clear_path_ghost();
                }
                if self.focused_field == fields.ssh_host {
                    self.clear_ssh_host_ghost();
                }
                if self.focused_field == fields.group {
                    self.clear_group_ghost();
                }
                self.focused_field = if self.focused_field == 0 {
                    max_field - 1
                } else {
                    self.focused_field - 1
                };
                if self.focused_field == fields.path {
                    self.recompute_path_ghost();
                }
                if self.focused_field == fields.ssh_host {
                    self.recompute_ssh_host_ghost();
                }
                if self.focused_field == fields.group {
                    self.recompute_group_ghost();
                }
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.mode =>
            {
                self.toggle_remote_ssh(false);
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.profile =>
            {
                if self.available_profiles.len() > 1 {
                    if key.code == KeyCode::Left {
                        self.profile_index = if self.profile_index == 0 {
                            self.available_profiles.len() - 1
                        } else {
                            self.profile_index - 1
                        };
                    } else {
                        self.profile_index =
                            (self.profile_index + 1) % self.available_profiles.len();
                    }
                    self.reload_config_defaults();
                }
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.tool =>
            {
                self.cycle_tool(key.code != KeyCode::Left);
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.worktree =>
            {
                // Scratch and worktree are mutually exclusive. Without this
                // guard the user could Ctrl+T (scratch on, worktree forced
                // off) then Space the worktree row back on, and submit a
                // payload the server rejects with 400. Surface the conflict
                // here instead of trusting the server-side mutex to catch
                // every UI path.
                if self.scratch {
                    self.error_message = Some(
                        "Worktree is disabled in scratch mode. Press Ctrl+T to leave scratch first.".to_string(),
                    );
                    return DialogResult::Continue;
                }
                self.worktree_enabled = !self.worktree_enabled;
                if !self.worktree_enabled {
                    self.worktree_config_mode = false;
                }
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.sandbox =>
            {
                self.sandbox_enabled = !self.sandbox_enabled;
                if self.sandbox_enabled {
                    let config = self.resolve_config_for_path(&self.profile);
                    self.extra_env = config.sandbox.environment.clone();
                    self.inherited_settings = build_inherited_settings(&config.sandbox);
                    self.extra_env_overridden = false;
                } else {
                    self.extra_env.clear();
                    self.extra_env_overridden = false;
                    self.env_list_expanded = false;
                    self.env_editing_input = None;
                    self.inherited_settings.clear();
                    self.sandbox_config_mode = false;
                }
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.yolo =>
            {
                self.yolo_mode = !self.yolo_mode;
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.structured =>
            {
                self.structured_enabled = !self.structured_enabled;
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.focused_field == fields.remote_tmux =>
            {
                self.remote_tmux = !self.remote_tmux;
                DialogResult::Continue
            }
            _ => {
                if let Some(input) = self.focused_text_input_mut() {
                    input.handle_event(&crossterm::event::Event::Key(key));
                    self.error_message = None;
                    if self.focused_field == fields.path {
                        self.path_invalid_flash_until = None;
                        self.recompute_path_ghost();
                    }
                    if self.focused_field == fields.ssh_host {
                        self.recompute_ssh_host_ghost();
                    }
                    if self.focused_field == fields.group {
                        self.recompute_group_ghost();
                    }
                }
                DialogResult::Continue
            }
        }
    }

    /// Handle key events when in sandbox configuration mode.
    fn handle_sandbox_config_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        // Sandbox config fields: 0=image, 1=env (inherited is always-visible, not focusable)
        const SANDBOX_IMAGE: usize = 0;
        const SANDBOX_ENV: usize = 1;
        const SANDBOX_MAX: usize = 2;

        // Handle env list editing when expanded
        if self.env_list_expanded && self.sandbox_focused_field == SANDBOX_ENV {
            return self.handle_env_list_key(key);
        }

        match key.code {
            KeyCode::Esc => {
                self.sandbox_config_mode = false;
                DialogResult::Continue
            }
            KeyCode::Char('?') => {
                self.show_help = true;
                DialogResult::Continue
            }
            KeyCode::Enter if self.sandbox_focused_field == SANDBOX_ENV => {
                self.env_list_expanded = true;
                self.env_selected_index = 0;
                DialogResult::Continue
            }
            KeyCode::Enter => {
                self.sandbox_config_mode = false;
                DialogResult::Continue
            }
            KeyCode::Tab | KeyCode::Down => {
                self.sandbox_focused_field = (self.sandbox_focused_field + 1) % SANDBOX_MAX;
                DialogResult::Continue
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.sandbox_focused_field = if self.sandbox_focused_field == 0 {
                    SANDBOX_MAX - 1
                } else {
                    self.sandbox_focused_field - 1
                };
                DialogResult::Continue
            }
            _ => {
                // Text input for image field only
                if self.sandbox_focused_field == SANDBOX_IMAGE {
                    self.sandbox_image
                        .handle_event(&crossterm::event::Event::Key(key));
                }
                DialogResult::Continue
            }
        }
    }

    /// Handle key events when in tool configuration mode. `?` opens the help
    /// overlay (new-session only); everything else delegates to the shared
    /// tool-config component.
    fn handle_tool_config_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        if key.code == KeyCode::Char('?') {
            self.show_help = true;
            return DialogResult::Continue;
        }
        match crate::tui::components::handle_tool_config_key(
            key,
            &mut self.command_override,
            &mut self.extra_args,
            &mut self.tool_config_focused_field,
        ) {
            crate::tui::components::ToolConfigOutcome::Close => self.tool_config_mode = false,
            crate::tui::components::ToolConfigOutcome::Continue => {}
        }
        DialogResult::Continue
    }

    /// Resolve a label chosen from the project picker back to the underlying
    /// project entry and append its path to the workspace repos list.
    fn apply_picked_project(&mut self, value: &str) {
        if let Some(project) = self
            .available_projects
            .iter()
            .find(|p| project_picker_label(p) == value)
        {
            let expanded = path_input::expand_tilde(&project.path);
            if !self
                .workspace_repos
                .iter()
                .any(|p| path_input::expand_tilde(p) == expanded)
            {
                self.workspace_repos.push(expanded);
            }
            self.workspace_repos_expanded = true;
            self.workspace_repo_selected_index = self.workspace_repos.len().saturating_sub(1);
        }
    }

    /// Store a branch the user picked. The picker serves both the Name and
    /// Base fields, so the focused field decides where the value lands; every
    /// entry point (keyboard and mouse) has to route through here or a
    /// selection made from Base overwrites Name instead. The focused field only
    /// means "Base" while the overlay is open, so a picker opened from anywhere
    /// else still lands in Name.
    fn apply_branch_selection(&mut self, value: String) {
        if self.worktree_config_mode && self.worktree_config_focused_field == WT_BASE_BRANCH_FIELD {
            self.base_branch = Input::new(value);
        } else {
            self.worktree_branch = Input::new(value);
        }
    }

    /// Build and activate the branch picker (Ctrl+P anywhere in the worktree
    /// overlay bar the extra-repos list). The path field holds what the user
    /// typed, so
    /// it needs the same tilde expansion the submit and create-dir paths do;
    /// without it `~/repo` never opens and the picker silently did nothing.
    /// Failures surface inline instead of being swallowed. See #3166.
    fn open_branch_picker(&mut self) {
        let path_str = self.path.value().trim().to_string();
        if path_str.is_empty() {
            self.error_message = Some("Set the project path before picking a branch.".into());
            return;
        }
        let resolved = path_input::expand_tilde(&path_str);
        match crate::git::diff::list_branches(std::path::Path::new(&resolved)) {
            Ok(branches) if !branches.is_empty() => {
                self.error_message = None;
                self.branch_picker.activate(branches);
            }
            Ok(_) => {
                self.error_message = Some(format!("No branches found in {}.", path_str));
            }
            Err(e) => {
                self.error_message = Some(format!("Cannot list branches in {}: {}", path_str, e));
            }
        }
    }

    /// Build and activate the registered-projects picker (Ctrl+R on the
    /// extra-repos field). Filters out the primary repo and any paths already
    /// in the workspace_repos list to avoid the builder's duplicate-name guard.
    fn open_projects_picker(&mut self) {
        let primary = self.path.value().trim().to_string();
        let merged = crate::session::projects::load_merged(&self.profile).unwrap_or_default();
        self.available_projects = merged
            .into_iter()
            .filter(|p| p.path != primary && !self.workspace_repos.contains(&p.path))
            .collect();
        if self.available_projects.is_empty() {
            self.error_message = Some(
                "No registered projects available. Add one with `gato project add <path>`.".into(),
            );
        } else {
            let labels: Vec<String> = self
                .available_projects
                .iter()
                .map(project_picker_label)
                .collect();
            self.projects_picker.activate(labels);
        }
    }

    /// Route a key to the open directory picker. The picker serves both the
    /// main-form Path field and the worktree overlay's Extra Repos editor
    /// (`workspace_repo_dir_picker_active`), so the selection lands in
    /// whichever input opened it.
    fn handle_dir_picker_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        match self.dir_picker.handle_key(key) {
            DirPickerResult::Selected(path) => {
                persist_last_browse_dir(&path);
                if self.workspace_repo_dir_picker_active {
                    self.workspace_repo_editing_input = Some(Input::new(path));
                    self.recompute_workspace_repo_ghost();
                    self.workspace_repo_dir_picker_active = false;
                } else {
                    self.path = Input::new(path);
                    self.recompute_path_ghost();
                }
            }
            DirPickerResult::Cancelled => {
                self.workspace_repo_dir_picker_active = false;
            }
            DirPickerResult::Continue => {}
        }
        DialogResult::Continue
    }

    /// Handle key events when in worktree configuration mode.
    fn handle_worktree_config_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        // Worktree config fields: 0=name, 1=new_branch checkbox,
        // 2=base_branch, 3=extra_repos list
        const WT_NAME: usize = 0;
        const WT_NEW_BRANCH: usize = 1;
        const WT_EXTRA_REPOS: usize = 3;
        const WT_MAX: usize = 4;

        // Ctrl+P on an Extra Repos entry opens the directory picker on top
        // of this overlay; it must own the keyboard while open or keys leak
        // into the input hidden behind it.
        if self.dir_picker.is_active() {
            return self.handle_dir_picker_key(key);
        }

        if self.branch_picker.is_active() {
            if let ListPickerResult::Selected(value) = self.branch_picker.handle_key(key) {
                self.apply_branch_selection(value);
            }
            return DialogResult::Continue;
        }

        if self.projects_picker.is_active() {
            if let ListPickerResult::Selected(value) = self.projects_picker.handle_key(key) {
                self.apply_picked_project(&value);
            }
            return DialogResult::Continue;
        }

        // Handle workspace repos list editing when expanded
        if self.workspace_repos_expanded && self.worktree_config_focused_field == WT_EXTRA_REPOS {
            return self.handle_workspace_repos_list_key(key);
        }

        match key.code {
            KeyCode::Esc => {
                self.worktree_config_mode = false;
                self.error_message = None;
                DialogResult::Continue
            }
            KeyCode::Char('?') => {
                self.show_help = true;
                DialogResult::Continue
            }
            // Ctrl+P opens the branch picker. The hint row advertises it for
            // every field that is not the extra-repos list, so the guard has to
            // cover the New Branch checkbox too or the key is a silent no-op
            // there. Selection routes through `branch_picker` for all of them,
            // so we disambiguate after selection by checking the focused field.
            // See `branch_picker` handling at the top of this function.
            KeyCode::Char('p')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(
                        self.worktree_config_focused_field,
                        WT_NAME | WT_NEW_BRANCH | WT_BASE_BRANCH_FIELD
                    ) =>
            {
                self.open_branch_picker();
                DialogResult::Continue
            }
            // Ctrl+R on extra_repos field opens the registered-projects picker.
            // Selection appends the project's path to the workspace_repos list.
            KeyCode::Char('r')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && self.worktree_config_focused_field == WT_EXTRA_REPOS =>
            {
                self.open_projects_picker();
                DialogResult::Continue
            }
            KeyCode::Enter if self.worktree_config_focused_field == WT_EXTRA_REPOS => {
                self.workspace_repos_expanded = true;
                self.workspace_repo_selected_index = 0;
                DialogResult::Continue
            }
            KeyCode::Enter => {
                self.worktree_config_mode = false;
                self.error_message = None;
                DialogResult::Continue
            }
            KeyCode::Tab | KeyCode::Down => {
                self.worktree_config_focused_field =
                    (self.worktree_config_focused_field + 1) % WT_MAX;
                DialogResult::Continue
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.worktree_config_focused_field = if self.worktree_config_focused_field == 0 {
                    WT_MAX - 1
                } else {
                    self.worktree_config_focused_field - 1
                };
                DialogResult::Continue
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                if self.worktree_config_focused_field == WT_NEW_BRANCH =>
            {
                self.create_new_branch = !self.create_new_branch;
                DialogResult::Continue
            }
            _ if self.worktree_config_focused_field == WT_NAME => {
                self.worktree_branch
                    .handle_event(&crossterm::event::Event::Key(key));
                DialogResult::Continue
            }
            _ if self.worktree_config_focused_field == WT_BASE_BRANCH_FIELD => {
                self.base_branch
                    .handle_event(&crossterm::event::Event::Key(key));
                DialogResult::Continue
            }
            _ => DialogResult::Continue,
        }
    }

    /// Handle key events when the env list is expanded
    fn handle_env_list_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        let validate =
            |value: &str, list: &[String]| !value.is_empty() && !list.contains(&value.to_string());
        let snapshot: Vec<String> = self.extra_env.clone();
        let result = handle_editable_list_key(
            key,
            &mut self.extra_env,
            &mut self.env_list_expanded,
            &mut self.env_selected_index,
            &mut self.env_editing_input,
            &mut self.env_adding_new,
            validate,
        );

        // Validate the current entry if the list changed
        if self.extra_env != snapshot {
            self.extra_env_overridden = true;
            self.error_message = self
                .extra_env
                .get(self.env_selected_index)
                .and_then(|entry| crate::session::validate_env_entry(entry));
        }

        result
    }

    /// Handle key events when the workspace repos list is expanded
    fn handle_workspace_repos_list_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        // When actively editing a repo path, handle path-specific keys first
        if self.workspace_repo_editing_input.is_some() {
            // Ctrl+P: open dir picker for repo path
            if key.code == KeyCode::Char('p') && key.modifiers.contains(KeyModifiers::CONTROL) {
                let initial = self
                    .workspace_repo_editing_input
                    .as_ref()
                    .map(|i| i.value().trim().to_string())
                    .unwrap_or_default();
                let initial = if initial.is_empty() {
                    last_browse_dir().unwrap_or_else(|| {
                        std::env::current_dir()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_else(|_| ".".to_string())
                    })
                } else {
                    initial
                };
                self.workspace_repo_dir_picker_active = true;
                self.dir_picker.activate(&initial);
                return DialogResult::Continue;
            }

            // Right/End at end of input: accept ghost text
            if matches!(key.code, KeyCode::Right | KeyCode::End)
                && key.modifiers == KeyModifiers::NONE
            {
                if let Some(ref input) = self.workspace_repo_editing_input {
                    let cursor = input.cursor();
                    let char_len = input.value().chars().count();
                    if cursor >= char_len {
                        if let Some(ghost) = self.workspace_repo_ghost.take() {
                            if let Some(ref mut input) = self.workspace_repo_editing_input {
                                let value = input.value().to_string();
                                let cursor_char = input.cursor().min(value.chars().count());
                                if ghost.input_snapshot == value
                                    && ghost.cursor_snapshot == cursor_char
                                {
                                    let mut new_value = value;
                                    new_value.push_str(&ghost.ghost_text);
                                    *input = Input::new(new_value);
                                    self.workspace_repo_ghost = path_input::compute_path_ghost(
                                        input,
                                        &mut self.path_dir_cache,
                                    );
                                    return DialogResult::Continue;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Intercept 'a' to pre-populate with the expanded cwd (like the main path field)
        if self.workspace_repo_editing_input.is_none()
            && key.code == KeyCode::Char('a')
            && key.modifiers == KeyModifiers::NONE
        {
            let cwd = std::env::current_dir()
                .map(|p| {
                    let mut s = path_input::collapse_tilde(&p.to_string_lossy());
                    if !s.ends_with('/') {
                        s.push('/');
                    }
                    s
                })
                .unwrap_or_default();
            self.workspace_repo_editing_input = Some(Input::new(cwd));
            self.workspace_repo_adding_new = true;
            self.recompute_workspace_repo_ghost();
            return DialogResult::Continue;
        }

        // Compare tilde-expanded forms so `~/repo` can't sneak in as a
        // duplicate of an existing `/home/me/repo` entry (entries are stored
        // expanded once editing finishes, below).
        let validate = |value: &str, list: &[String]| {
            if value.is_empty() {
                return false;
            }
            let expanded = path_input::expand_tilde(value);
            !list
                .iter()
                .any(|entry| path_input::expand_tilde(entry) == expanded)
        };

        // Wrap the generic handler to add tilde expansion and ghost recomputation
        let had_input = self.workspace_repo_editing_input.is_some();
        let was_adding = self.workspace_repo_adding_new;
        let edit_index = self.workspace_repo_selected_index;
        let result = handle_editable_list_key(
            key,
            &mut self.workspace_repos,
            &mut self.workspace_repos_expanded,
            &mut self.workspace_repo_selected_index,
            &mut self.workspace_repo_editing_input,
            &mut self.workspace_repo_adding_new,
            validate,
        );

        // If editing just finished (Enter pressed), expand tilde in the stored value
        if had_input && self.workspace_repo_editing_input.is_none() {
            let idx = if was_adding {
                self.workspace_repos.len().saturating_sub(1)
            } else {
                edit_index
            };
            if let Some(entry) = self.workspace_repos.get_mut(idx) {
                *entry = path_input::expand_tilde(entry);
            }
            self.workspace_repo_ghost = None;
        }

        // If still editing, recompute ghost
        if self.workspace_repo_editing_input.is_some() {
            self.recompute_workspace_repo_ghost();
        } else {
            self.workspace_repo_ghost = None;
        }

        result
    }

    fn reload_tool_config(&mut self) {
        let profile = self.selected_profile().to_string();
        let config = resolve_config_or_warn(&profile);
        let tool = self.selected_tool_name().to_string();
        self.extra_args = Input::new(
            config
                .session
                .agent_extra_args
                .get(&tool)
                .cloned()
                .unwrap_or_default(),
        );
        self.command_override = Input::new(config.session.resolve_tool_command(&tool));
        self.structured_capable = !self.remote_ssh && compute_structured_capable(&tool, &config);
        if !self.structured_capable {
            self.structured_enabled = false;
        }
    }

    /// Main-form text input under focus, or `None` when focus sits on a
    /// non-text row (checkbox / cycler). Returning `None` ensures a paste or
    /// stray key on a toggle row is a no-op instead of silently landing in Title.
    fn focused_text_input_mut(&mut self) -> Option<&mut Input> {
        let fields = self.form_fields();
        match self.focused_field {
            n if n == fields.title => Some(&mut self.title),
            n if n == fields.path => Some(&mut self.path),
            n if n == fields.ssh_host => Some(&mut self.ssh_host),
            n if n == fields.remote_path => Some(&mut self.remote_path),
            n if n == fields.group => Some(&mut self.group),
            _ => None,
        }
    }

    /// Route bracketed paste to the same input the keyboard would target,
    /// following `handle_key`'s precedence. Overlays that own input but have
    /// no text field (loading, help, create-dir confirm, list / dir pickers)
    /// swallow the paste instead of leaking it into the form behind them.
    pub fn handle_paste(&mut self, text: &str) {
        if self.loading || self.show_help {
            return;
        }

        if self.sandbox_config_mode {
            // Sandbox overlay: 0 = image, 1 = env list (editable when an
            // entry is being added / edited).
            if let Some(ref mut input) = self.env_editing_input {
                super::paste_into_input(input, text);
            } else if self.sandbox_focused_field == 0 {
                super::paste_into_input(&mut self.sandbox_image, text);
            }
            return;
        }

        if self.tool_config_mode {
            let target = if self.tool_config_focused_field == 0 {
                &mut self.command_override
            } else {
                &mut self.extra_args
            };
            super::paste_into_input(target, text);
            return;
        }

        if self.worktree_config_mode {
            // Pickers float over the worktree overlay and own input.
            if self.dir_picker.is_active()
                || self.branch_picker.is_active()
                || self.projects_picker.is_active()
            {
                return;
            }
            if let Some(ref mut input) = self.workspace_repo_editing_input {
                super::paste_into_input(input, text);
                self.recompute_workspace_repo_ghost();
                return;
            }
            match self.worktree_config_focused_field {
                0 => super::paste_into_input(&mut self.worktree_branch, text),
                WT_BASE_BRANCH_FIELD => super::paste_into_input(&mut self.base_branch, text),
                // New-branch checkbox / collapsed extra-repos list: no text.
                _ => {}
            }
            return;
        }

        if self.confirm_create_dir.is_some()
            || self.ssh_host_picker.is_active()
            || self.group_picker.is_active()
            || self.branch_picker.is_active()
            || self.projects_picker.is_active()
            || self.dir_picker.is_active()
        {
            return;
        }

        let Some(target) = self.focused_text_input_mut() else {
            return;
        };
        super::paste_into_input(target, text);
        let fields = self.form_fields();
        if self.focused_field == fields.path {
            self.recompute_path_ghost();
        } else if self.focused_field == fields.ssh_host {
            self.recompute_ssh_host_ghost();
        } else if self.focused_field == fields.group {
            self.recompute_group_ghost();
        }
    }

    /// Validate an explicit structured-view choice at submit time (adapter
    /// installed, tool still capable), surfacing a refusal as the dialog's
    /// inline error instead of a broken session. True when the submit may
    /// proceed. Runs before any worktree / scratch / container work so a
    /// refusal can't orphan resources (same ordering as the CLI).
    fn validate_structured(&mut self) -> bool {
        if self.remote_ssh || !(self.structured_enabled && self.structured_capable) {
            return true;
        }
        #[cfg(feature = "serve")]
        {
            let profile = self.selected_profile().to_string();
            let config = self.resolve_config_for_path(&profile);
            let tool = self.selected_tool_name().to_string();
            if let Err(msg) = crate::session::builder::structured::validate_structured_choice(
                &tool,
                self.command_override.value(),
                &config,
            ) {
                self.error_message = Some(msg);
                return false;
            }
        }
        true
    }

    fn build_remote_submit_result(&self, ssh_info: SshInfo) -> DialogResult<NewSessionData> {
        let tool = self.selected_tool_name().to_string();
        let yolo_mode = if tool == SSH_SHELL_TOOL {
            false
        } else {
            self.yolo_mode || self.selected_tool_always_yolo()
        };
        DialogResult::Submit(NewSessionData {
            profile: self.selected_profile().to_string(),
            title: self.title.value().trim().to_string(),
            path: normalize_remote_path(self.remote_path.value()),
            group: self.group.value().trim().to_string(),
            tool,
            worktree_enabled: false,
            worktree_branch: None,
            create_new_branch: false,
            base_branch: None,
            extra_repo_paths: Vec::new(),
            sandbox: false,
            sandbox_image: String::new(),
            yolo_mode,
            extra_env: Vec::new(),
            extra_args: self.extra_args.value().trim().to_string(),
            command_override: self.command_override.value().trim().to_string(),
            scratch: false,
            fork_seed: None,
            checkpoint_seed: None,
            structured: false,
            ssh: Some(ssh_info),
        })
    }

    fn build_submit_result(&self) -> DialogResult<NewSessionData> {
        let title_value = self.title.value().trim();
        let final_title = title_value.to_string();
        let worktree_value = self.worktree_branch.value().trim();
        let worktree_branch = if self.worktree_enabled && !worktree_value.is_empty() {
            Some(worktree_value.to_string())
        } else {
            None
        };
        let base_value = self.base_branch.value().trim();
        let base_branch =
            if self.worktree_enabled && self.create_new_branch && !base_value.is_empty() {
                Some(base_value.to_string())
            } else {
                None
            };
        DialogResult::Submit(NewSessionData {
            profile: self.selected_profile().to_string(),
            title: final_title,
            // Scratch sessions send an empty path; the server / `aoe add`
            // CLI provisions a fresh scratch directory keyed on the instance id.
            path: if self.scratch {
                String::new()
            } else {
                self.path.value().trim().to_string()
            },
            group: self.group.value().trim().to_string(),
            tool: self.selected_tool_name().to_string(),
            worktree_enabled: !self.scratch && self.worktree_enabled,
            worktree_branch,
            create_new_branch: self.create_new_branch,
            base_branch,
            extra_repo_paths: if !self.scratch && self.worktree_enabled {
                self.workspace_repos.clone()
            } else {
                Vec::new()
            },
            sandbox: self.sandbox_enabled,
            sandbox_image: self.sandbox_image.value().trim().to_string(),
            yolo_mode: self.yolo_mode || self.selected_tool_always_yolo(),
            extra_env: if self.sandbox_enabled && self.extra_env_overridden {
                self.extra_env.clone()
            } else {
                Vec::new()
            },
            extra_args: self.extra_args.value().trim().to_string(),
            command_override: self.command_override.value().trim().to_string(),
            scratch: self.scratch,
            fork_seed: self.fork_seed.clone(),
            checkpoint_seed: None,
            structured: self.structured_enabled && self.structured_capable,
            ssh: None,
        })
    }

    fn handle_confirm_create_dir_key(&mut self, key: KeyEvent) -> DialogResult<NewSessionData> {
        let selected = self.confirm_create_dir.as_mut().unwrap();
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                *selected = true;
                DialogResult::Continue
            }
            KeyCode::Right | KeyCode::Char('l') => {
                *selected = false;
                DialogResult::Continue
            }
            KeyCode::Tab => {
                *selected = !*selected;
                DialogResult::Continue
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.confirm_create_dir = None;
                self.try_create_dir_and_submit()
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.confirm_create_dir = None;
                self.focused_field = self.path_field();
                DialogResult::Continue
            }
            KeyCode::Enter => {
                let yes = *selected;
                self.confirm_create_dir = None;
                if yes {
                    self.try_create_dir_and_submit()
                } else {
                    self.focused_field = self.path_field();
                    DialogResult::Continue
                }
            }
            _ => DialogResult::Continue,
        }
    }

    fn try_create_dir_and_submit(&mut self) -> DialogResult<NewSessionData> {
        if !self.validate_structured() {
            return DialogResult::Continue;
        }
        let path_str = self.path.value().trim().to_string();
        let resolved = path_input::expand_tilde(&path_str);
        match std::fs::create_dir_all(&resolved) {
            Ok(()) => self.build_submit_result(),
            Err(e) => {
                self.error_message = Some(format!("Failed to create directory: {}", e));
                self.focused_field = self.path_field();
                DialogResult::Continue
            }
        }
    }
}

fn last_browse_dir() -> Option<String> {
    let cfg = load_config().ok().flatten()?;
    let path = cfg.app_state.last_browse_dir?;
    if path.is_dir() {
        Some(path.to_string_lossy().to_string())
    } else {
        None
    }
}

fn merge_remote_machine_hosts_from_dir(app_dir: &std::path::Path, hosts: &mut Vec<String>) {
    for machine in crate::session::remote_machines::load_remote_machines(app_dir) {
        let trimmed = machine.host.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !hosts.iter().any(|h| h.eq_ignore_ascii_case(trimmed)) {
            hosts.push(trimmed.to_string());
        }
    }
}

fn merge_configured_remote_machine_hosts(hosts: &mut Vec<String>) {
    if let Ok(app_dir) = crate::session::remote_machines::resolve_shared_app_dir() {
        merge_remote_machine_hosts_from_dir(&app_dir, hosts);
    }
}

fn persist_last_browse_dir(selected: &str) {
    let path = std::path::PathBuf::from(selected);
    let dir = if path.is_dir() {
        path
    } else if let Some(parent) = path.parent() {
        parent.to_path_buf()
    } else {
        return;
    };
    let result = update_app_state(|state| {
        state.last_browse_dir = Some(dir);
    });
    if let Err(e) = result {
        tracing::warn!(target: "tui.dialog", "Failed to save last_browse_dir: {}", e);
    }
}

#[cfg(test)]
mod remote_machine_tests {
    use super::*;
    use crate::session::remote_machines::{save_remote_machines, RemoteMachineConfig};

    #[test]
    fn prefill_remote_machine_switches_to_remote_mode_and_populates_host() {
        let mut dialog = NewSessionDialog::new_with_tools(vec!["claude"], "/tmp".into());
        assert!(!dialog.is_remote_ssh());
        assert_eq!(dialog.ssh_host_value(), "");

        dialog.prefill_remote_machine("  p16  ");

        assert!(dialog.is_remote_ssh());
        assert_eq!(dialog.ssh_host_value(), "p16");
        assert_eq!(dialog.remote_path_value(), DEFAULT_REMOTE_PATH);
        assert_eq!(dialog.focused_field, dialog.form_fields().remote_path);
        assert!(dialog.error_message.is_none());
        assert!(!dialog.scratch);
        assert!(!dialog.structured_enabled);
    }

    #[test]
    fn prefill_remote_machine_empty_host_focuses_ssh_host_field() {
        let mut dialog = NewSessionDialog::new_with_tools(vec!["claude"], "/tmp".into());
        dialog.prefill_remote_machine("   ");

        assert!(dialog.is_remote_ssh());
        assert_eq!(dialog.ssh_host_value(), "");
        assert_eq!(dialog.focused_field, dialog.form_fields().ssh_host);
    }

    #[test]
    fn prefill_remote_machine_submits_remote_ssh_info() {
        let mut dialog = NewSessionDialog::new_with_tools(vec!["claude"], "/tmp".into());
        dialog.prefill_remote_machine("p16");

        let res = dialog.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match res {
            DialogResult::Submit(data) => {
                let ssh = data.ssh.expect("remote submit must include ssh info");
                assert_eq!(ssh.host, "p16");
                assert_eq!(data.path, "~");
            }
            other => panic!(
                "expected Submit, got {}",
                matches!(other, DialogResult::Cancel)
            ),
        }
    }

    #[test]
    #[serial_test::serial]
    fn new_session_dialog_seeds_ssh_host_entries_from_remote_machines_json() {
        let temp = tempfile::TempDir::new().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app_dir = crate::session::remote_machines::resolve_shared_app_dir().unwrap();
        save_remote_machines(
            &app_dir,
            &[
                RemoteMachineConfig {
                    host: "p16".to_string(),
                    label: "p16".to_string(),
                    auto_connect: true,
                    remote_bin: None,
                    last_connected_at: None,
                    via: None,
                },
                RemoteMachineConfig {
                    host: "ubuntu@gpu-box.internal:2222".to_string(),
                    label: "gpu-box".to_string(),
                    auto_connect: true,
                    remote_bin: None,
                    last_connected_at: None,
                    via: None,
                },
            ],
        )
        .unwrap();

        let mut dialog = NewSessionDialog::new(
            AvailableTools::with_tools(&["claude"]),
            Vec::new(),
            "default",
            vec!["default".to_string()],
        );
        dialog.enter_remote_ssh_mode(true);
        assert!(
            dialog.ssh_host_entries.iter().any(|e| e.alias == "p16"),
            "configured machine p16 must be seeded into ssh_host_entries"
        );
        assert!(
            dialog
                .ssh_host_entries
                .iter()
                .any(|e| e.alias == "ubuntu@gpu-box.internal:2222"),
            "configured machine with user/port must be seeded into ssh_host_entries"
        );

        // Replacing recent_ssh_hosts must still retain configured remote machines
        // and deduplicate case-insensitively.
        dialog.set_recent_ssh_hosts(vec!["P16".to_string(), "devbox".to_string()]);
        dialog.ensure_ssh_hosts_loaded();
        let p16_count = dialog
            .ssh_host_entries
            .iter()
            .filter(|e| e.alias.eq_ignore_ascii_case("p16"))
            .count();
        assert_eq!(p16_count, 1, "p16 must be deduplicated case-insensitively");
        assert!(dialog.ssh_host_entries.iter().any(|e| e.alias == "devbox"));
        assert!(dialog
            .ssh_host_entries
            .iter()
            .any(|e| e.alias == "ubuntu@gpu-box.internal:2222"));
    }
}
