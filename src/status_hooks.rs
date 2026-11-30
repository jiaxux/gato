//! Local command hooks for session status transitions.

use std::collections::HashMap;
use std::path::Path;
#[cfg(not(test))]
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gato_settings_derive::SettingsSection;
use serde::{Deserialize, Serialize};

use crate::session::{Instance, Status};

/// Milliseconds a status must remain stable before hook commands run, so
/// rapid flickers (Running -> Waiting -> Running) don't fire spurious hooks.
#[cfg(not(test))]
const DEFAULT_DEBOUNCE_MS: u64 = 100;

/// Test-only debounce override so unit tests can exercise the synchronous
/// path (0) or a short debounce window without real 100ms sleeps. Tests
/// touching it are `#[serial]` because it is process-global, like the
/// recorded-launches buffer.
#[cfg(test)]
static TEST_DEBOUNCE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub fn set_test_debounce_ms(ms: u64) {
    TEST_DEBOUNCE_MS.store(ms, std::sync::atomic::Ordering::SeqCst);
}

fn effective_debounce_ms() -> u64 {
    #[cfg(test)]
    {
        TEST_DEBOUNCE_MS.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(not(test))]
    {
        DEFAULT_DEBOUNCE_MS
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, SettingsSection)]
#[setting_section(name = "status_hooks", category = "Status Hooks")]
pub struct StatusHookConfig {
    /// Run local commands when TUI sessions change status.
    #[serde(default)]
    #[setting(label = "Enabled", widget = "toggle")]
    pub enabled: bool,

    /// Shell command run when a session enters Starting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[setting(
        label = "On Starting",
        widget = "optional_text",
        web = "local_only:runs a local shell command on status change, a host execution surface"
    )]
    pub on_starting: Option<String>,

    /// Shell command run when a session enters Running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[setting(
        label = "On Running",
        widget = "optional_text",
        web = "local_only:runs a local shell command on status change, a host execution surface"
    )]
    pub on_running: Option<String>,

    /// Shell command run when a session enters Waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[setting(
        label = "On Waiting",
        widget = "optional_text",
        web = "local_only:runs a local shell command on status change, a host execution surface"
    )]
    pub on_waiting: Option<String>,

    /// Shell command run when a session enters Idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[setting(
        label = "On Idle",
        widget = "optional_text",
        web = "local_only:runs a local shell command on status change, a host execution surface"
    )]
    pub on_idle: Option<String>,

    /// Shell command run when a session enters Error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[setting(
        label = "On Error",
        widget = "optional_text",
        web = "local_only:runs a local shell command on status change, a host execution surface"
    )]
    pub on_error: Option<String>,

    /// Shell command run after the status-specific command on every status
    /// change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[setting(
        label = "On Any Change",
        widget = "optional_text",
        web = "local_only:runs a local shell command on status change, a host execution surface"
    )]
    pub on_change: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusHookContext {
    pub session_id: String,
    pub session_title: String,
    pub project_path: String,
    pub profile: String,
    pub tool: String,
    pub group_path: String,
    pub old_status: Status,
    pub new_status: Status,
    pub changed_at: DateTime<Utc>,
}

impl StatusHookContext {
    pub fn from_instance(
        instance: &Instance,
        old_status: Status,
        new_status: Status,
        changed_at: DateTime<Utc>,
    ) -> Self {
        Self {
            session_id: instance.id.clone(),
            session_title: instance.title.clone(),
            project_path: instance.project_path.clone(),
            profile: instance.effective_profile(),
            tool: instance.tool.clone(),
            group_path: instance.group_path.clone(),
            old_status,
            new_status,
            changed_at,
        }
    }

    pub fn env_vars(&self) -> [(&'static str, String); 9] {
        [
            ("AOE_SESSION_ID", self.session_id.clone()),
            ("AOE_SESSION_TITLE", self.session_title.clone()),
            ("AOE_PROJECT_PATH", self.project_path.clone()),
            ("AOE_PROFILE", self.profile.clone()),
            ("AOE_TOOL", self.tool.clone()),
            ("AOE_GROUP_PATH", self.group_path.clone()),
            ("AOE_OLD_STATUS", self.old_status.as_str().to_string()),
            ("AOE_NEW_STATUS", self.new_status.as_str().to_string()),
            ("AOE_STATUS_CHANGED_AT", self.changed_at.to_rfc3339()),
        ]
    }
}

pub fn commands_for_transition(old: Status, new: Status, config: &StatusHookConfig) -> Vec<String> {
    if !config.enabled || old == new {
        return Vec::new();
    }

    let mut commands = Vec::new();
    let specific = match new {
        Status::Starting => config.on_starting.as_deref(),
        Status::Running => config.on_running.as_deref(),
        Status::Waiting => config.on_waiting.as_deref(),
        Status::Idle => config.on_idle.as_deref(),
        Status::Error => config.on_error.as_deref(),
        Status::Unknown | Status::Stopped | Status::Deleting | Status::Creating => None,
    };
    if let Some(cmd) = non_empty_command(specific) {
        commands.push(cmd.to_string());
    }
    if let Some(cmd) = non_empty_command(config.on_change.as_deref()) {
        commands.push(cmd.to_string());
    }
    commands
}

pub fn has_configured_commands(config: &StatusHookConfig) -> bool {
    config.enabled
        && [
            config.on_starting.as_deref(),
            config.on_running.as_deref(),
            config.on_waiting.as_deref(),
            config.on_idle.as_deref(),
            config.on_error.as_deref(),
            config.on_change.as_deref(),
        ]
        .into_iter()
        .any(|cmd| non_empty_command(cmd).is_some())
}

pub fn run_for_transition(
    instance: &Instance,
    old: Status,
    new: Status,
    config: &StatusHookConfig,
) {
    if !config.enabled || old == new {
        return;
    }

    let changed_at = Utc::now();
    let commands = commands_for_transition(old, new, config);
    let debounce_ms = effective_debounce_ms();
    if debounce_ms > 0 {
        run_debounced_transition(instance, old, new, changed_at, commands, debounce_ms);
        return;
    }

    if commands.is_empty() {
        return;
    }
    spawn_transition_commands(instance, old, new, changed_at, commands);
}

fn non_empty_command(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn spawn_transition_commands(
    instance: &Instance,
    old: Status,
    new: Status,
    changed_at: DateTime<Utc>,
    commands: Vec<String>,
) {
    let context = StatusHookContext::from_instance(instance, old, new, changed_at);
    // Keep one transition's commands in one worker so `on_change` cannot race
    // ahead of the status-specific hook.
    spawn_hook_commands(commands, context);
}

/// Evict settled debounce entries older than this so deleted/ephemeral sessions
/// do not grow the global map unboundedly across long-lived TUI/server runs.
const DEBOUNCE_ENTRY_TTL: Duration = Duration::from_secs(600);
const MAX_DEBOUNCE_ENTRIES: usize = 512;

#[derive(Debug, Clone)]
struct DebounceEntry {
    stable_status: Status,
    generation: u64,
    pending_status: Option<Status>,
    last_touched: Instant,
}

fn debounce_state() -> &'static Mutex<HashMap<String, DebounceEntry>> {
    static STATE: OnceLock<Mutex<HashMap<String, DebounceEntry>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_debounce_state() -> std::sync::MutexGuard<'static, HashMap<String, DebounceEntry>> {
    debounce_state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn prune_debounce_state(state: &mut HashMap<String, DebounceEntry>, now: Instant) {
    state.retain(|_, entry| {
        entry.pending_status.is_some()
            || now.saturating_duration_since(entry.last_touched) < DEBOUNCE_ENTRY_TTL
    });
    if state.len() > MAX_DEBOUNCE_ENTRIES {
        let mut idle_entries: Vec<(String, Instant)> = state
            .iter()
            .filter(|(_, entry)| entry.pending_status.is_none())
            .map(|(id, entry)| (id.clone(), entry.last_touched))
            .collect();
        idle_entries.sort_by_key(|(_, touched)| *touched);
        let to_drop = state.len().saturating_sub(MAX_DEBOUNCE_ENTRIES);
        for (id, _) in idle_entries.into_iter().take(to_drop) {
            state.remove(&id);
        }
    }
}

fn run_debounced_transition(
    instance: &Instance,
    old: Status,
    new: Status,
    changed_at: DateTime<Utc>,
    commands: Vec<String>,
    debounce_ms: u64,
) {
    let session_id = instance.id.clone();
    let now = Instant::now();
    let mut state = lock_debounce_state();
    prune_debounce_state(&mut state, now);

    if matches!(new, Status::Deleting | Status::Stopped) && commands.is_empty() {
        state.remove(&session_id);
        return;
    }

    let entry = state.entry(session_id.clone()).or_insert(DebounceEntry {
        stable_status: old,
        generation: 0,
        pending_status: None,
        last_touched: now,
    });
    entry.generation = entry.generation.wrapping_add(1);
    entry.last_touched = now;
    let generation = entry.generation;
    let stable_status = entry.stable_status;

    if new == stable_status {
        entry.pending_status = None;
        return;
    }

    if commands.is_empty() {
        entry.stable_status = new;
        entry.pending_status = None;
        return;
    }

    entry.pending_status = Some(new);
    drop(state);

    let instance = instance.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(debounce_ms));
        let mut state = lock_debounce_state();
        let should_run = match state.get_mut(&session_id) {
            Some(entry) if entry.generation == generation && entry.pending_status == Some(new) => {
                if matches!(new, Status::Deleting | Status::Stopped) {
                    state.remove(&session_id);
                } else {
                    entry.stable_status = new;
                    entry.pending_status = None;
                    entry.last_touched = Instant::now();
                }
                true
            }
            _ => false,
        };
        drop(state);

        if should_run {
            let context =
                StatusHookContext::from_instance(&instance, stable_status, new, changed_at);
            run_hook_commands_inline(commands, context);
        }
    });
}

#[cfg(not(test))]
fn spawn_hook_commands(commands: Vec<String>, context: StatusHookContext) {
    std::thread::spawn(move || {
        run_hook_commands_inline(commands, context);
    });
}

#[cfg(not(test))]
fn run_hook_commands_inline(commands: Vec<String>, context: StatusHookContext) {
    let project_path = PathBuf::from(&context.project_path);
    for command in commands {
        let result = run_hook_command_blocking(&command, &context, &project_path);
        if let Err(e) = result {
            tracing::warn!(
                target: "hooks.status_hooks",
                session_id = %context.session_id,
                new_status = %context.new_status.as_str(),
                "status hook failed: {}",
                e
            );
        }
    }
}

#[cfg(test)]
fn spawn_hook_commands(commands: Vec<String>, context: StatusHookContext) {
    run_hook_commands_inline(commands, context);
}

#[cfg(test)]
fn run_hook_commands_inline(commands: Vec<String>, context: StatusHookContext) {
    let mut launches = recorded_launches()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for command in commands {
        launches.push(RecordedLaunch {
            command,
            context: context.clone(),
        });
    }
}

/// Upper bound on how long a single status hook may block its worker
/// thread. A misconfigured hook (e.g. one that opens a foreground GUI
/// app, hangs on stdin, or `tail -f`s a log) would otherwise leak the
/// worker thread for the life of the TUI. 30s is generous for sound players
/// and notifier CLIs, short enough that a steady stream of long-stuck hooks
/// doesn't accumulate indefinitely.
const HOOK_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

fn run_hook_command_blocking(
    command: &str,
    context: &StatusHookContext,
    project_path: &Path,
) -> std::io::Result<()> {
    run_hook_command_blocking_with_timeout(command, context, project_path, HOOK_COMMAND_TIMEOUT)
}

fn run_hook_command_blocking_with_timeout(
    command: &str,
    context: &StatusHookContext,
    project_path: &Path,
    timeout: Duration,
) -> std::io::Result<()> {
    let mut cmd = build_command(command, context, project_path);
    match crate::process::run_with_timeout_process_group(&mut cmd, timeout)? {
        Some(output) if output.status.success() => Ok(()),
        Some(output) => Err(std::io::Error::other(format!(
            "command exited with status {:?}",
            output.status.code()
        ))),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("command timed out after {}ms", timeout.as_millis()),
        )),
    }
}

fn build_command(
    command: &str,
    context: &StatusHookContext,
    project_path: &Path,
) -> std::process::Command {
    let mut child = std::process::Command::new(crate::session::user_shell());
    child
        .arg("-c")
        .arg(command)
        .current_dir(project_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .env("SSH_ASKPASS", "true");
    for (key, value) in context.env_vars() {
        child.env(key, value);
    }
    child
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedLaunch {
    pub command: String,
    pub context: StatusHookContext,
}

#[cfg(test)]
fn recorded_launches() -> &'static std::sync::Mutex<Vec<RecordedLaunch>> {
    static LAUNCHES: std::sync::OnceLock<std::sync::Mutex<Vec<RecordedLaunch>>> =
        std::sync::OnceLock::new();
    LAUNCHES.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

#[cfg(test)]
pub fn take_recorded_launches() -> Vec<RecordedLaunch> {
    std::mem::take(
        &mut *recorded_launches()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

#[cfg(test)]
pub fn reset_debounce_state() {
    lock_debounce_state().clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    fn wait_for_recorded_launch_count(expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if recorded_launches()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len()
                == expected
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// RAII guard restoring the test debounce override to 0 (the synchronous
    /// path other tests rely on) even when an assertion panics.
    struct DebounceOverride;

    impl DebounceOverride {
        fn set(ms: u64) -> Self {
            set_test_debounce_ms(ms);
            Self
        }
    }

    impl Drop for DebounceOverride {
        fn drop(&mut self) {
            set_test_debounce_ms(0);
        }
    }

    #[test]
    fn default_config_is_disabled() {
        let config = StatusHookConfig::default();
        assert!(!config.enabled);
        assert!(commands_for_transition(Status::Running, Status::Waiting, &config).is_empty());
    }

    #[test]
    fn deserializes_toml_config() {
        let config: StatusHookConfig = toml::from_str(
            r#"
            enabled = true
            on_waiting = "notify-send waiting"
            on_change = "~/bin/aoe-hook"
            "#,
        )
        .unwrap();
        assert!(config.enabled);
        assert_eq!(config.on_waiting.as_deref(), Some("notify-send waiting"));
        assert_eq!(config.on_change.as_deref(), Some("~/bin/aoe-hook"));
    }

    /// Regression: the schema used to expose `debounce_ms`. It is gone now
    /// (the debounce is a fixed internal constant); configs read between
    /// upgrade and migration must still deserialize cleanly.
    #[test]
    fn legacy_debounce_ms_is_ignored() {
        let config: StatusHookConfig = toml::from_str(
            r#"
            enabled = true
            debounce_ms = 500
            on_waiting = "notify-send waiting"
            "#,
        )
        .expect("legacy debounce_ms should not error");
        assert!(config.enabled);
    }

    #[test]
    fn resolves_specific_command_before_catch_all() {
        let config = StatusHookConfig {
            enabled: true,
            on_waiting: Some("waiting-command".to_string()),
            on_change: Some("change-command".to_string()),
            ..Default::default()
        };
        assert_eq!(
            commands_for_transition(Status::Running, Status::Waiting, &config),
            vec!["waiting-command".to_string(), "change-command".to_string()]
        );
    }

    #[test]
    fn skips_empty_commands_and_same_status() {
        let config = StatusHookConfig {
            enabled: true,
            on_waiting: Some("  ".to_string()),
            on_change: Some("change-command".to_string()),
            ..Default::default()
        };
        assert!(commands_for_transition(Status::Waiting, Status::Waiting, &config).is_empty());
        assert_eq!(
            commands_for_transition(Status::Running, Status::Waiting, &config),
            vec!["change-command".to_string()]
        );
    }

    #[test]
    #[serial]
    fn debounces_stable_transition() {
        reset_debounce_state();
        take_recorded_launches();
        let _debounce = DebounceOverride::set(10);

        let mut instance = Instance::new("Debounce Stable", "/tmp/project");
        instance.id = "debounce-stable".to_string();
        let config = StatusHookConfig {
            enabled: true,
            on_waiting: Some("notify-waiting".to_string()),
            ..Default::default()
        };

        let observed_before = Utc::now();
        run_for_transition(&instance, Status::Running, Status::Waiting, &config);
        let observed_after = Utc::now();
        assert!(take_recorded_launches().is_empty());

        wait_for_recorded_launch_count(1);
        let launches = take_recorded_launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].command, "notify-waiting");
        assert_eq!(launches[0].context.old_status, Status::Running);
        assert_eq!(launches[0].context.new_status, Status::Waiting);
        assert!(launches[0].context.changed_at >= observed_before);
        assert!(launches[0].context.changed_at <= observed_after);
    }

    #[test]
    #[serial]
    fn debounce_cancels_flicker_back_to_stable_status() {
        reset_debounce_state();
        take_recorded_launches();
        let _debounce = DebounceOverride::set(10);

        let mut instance = Instance::new("Debounce Flicker", "/tmp/project");
        instance.id = "debounce-flicker".to_string();
        let config = StatusHookConfig {
            enabled: true,
            on_waiting: Some("notify-waiting".to_string()),
            ..Default::default()
        };

        run_for_transition(&instance, Status::Running, Status::Waiting, &config);
        run_for_transition(&instance, Status::Waiting, Status::Running, &config);

        std::thread::sleep(Duration::from_millis(30));
        assert!(take_recorded_launches().is_empty());
    }

    #[test]
    #[serial]
    fn debounce_coalesces_to_latest_pending_status() {
        reset_debounce_state();
        take_recorded_launches();
        let _debounce = DebounceOverride::set(10);

        let mut instance = Instance::new("Debounce Latest", "/tmp/project");
        instance.id = "debounce-latest".to_string();
        let config = StatusHookConfig {
            enabled: true,
            on_waiting: Some("notify-waiting".to_string()),
            on_idle: Some("notify-idle".to_string()),
            ..Default::default()
        };

        run_for_transition(&instance, Status::Running, Status::Waiting, &config);
        run_for_transition(&instance, Status::Waiting, Status::Idle, &config);

        wait_for_recorded_launch_count(1);
        let launches = take_recorded_launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].command, "notify-idle");
        assert_eq!(launches[0].context.old_status, Status::Running);
        assert_eq!(launches[0].context.new_status, Status::Idle);
    }

    #[test]
    fn builds_context_env_vars() {
        let mut instance = Instance::new("Build API", "/tmp/project");
        instance.id = "abc123".to_string();
        instance.tool = "codex".to_string();
        instance.group_path = "Backend".to_string();
        instance.source_profile = "work".to_string();
        let changed_at = DateTime::parse_from_rfc3339("2026-05-20T10:11:12Z")
            .unwrap()
            .with_timezone(&Utc);
        let context = StatusHookContext::from_instance(
            &instance,
            Status::Running,
            Status::Waiting,
            changed_at,
        );
        let env = context.env_vars();
        assert!(env.contains(&("AOE_SESSION_ID", "abc123".to_string())));
        assert!(env.contains(&("AOE_SESSION_TITLE", "Build API".to_string())));
        assert!(env.contains(&("AOE_PROJECT_PATH", "/tmp/project".to_string())));
        assert!(env.contains(&("AOE_PROFILE", "work".to_string())));
        assert!(env.contains(&("AOE_TOOL", "codex".to_string())));
        assert!(env.contains(&("AOE_GROUP_PATH", "Backend".to_string())));
        assert!(env.contains(&("AOE_OLD_STATUS", "running".to_string())));
        assert!(env.contains(&("AOE_NEW_STATUS", "waiting".to_string())));
        assert!(env.contains(&(
            "AOE_STATUS_CHANGED_AT",
            "2026-05-20T10:11:12+00:00".to_string()
        )));
    }

    #[test]
    #[serial]
    fn debounce_evicts_deleted_and_stopped_sessions() {
        reset_debounce_state();
        take_recorded_launches();
        let _debounce = DebounceOverride::set(10);

        let mut instance = Instance::new("Evict Me", "/tmp/project");
        instance.id = "evict-session".to_string();
        let config = StatusHookConfig {
            enabled: true,
            on_waiting: Some("notify-waiting".to_string()),
            ..Default::default()
        };

        run_for_transition(&instance, Status::Running, Status::Waiting, &config);
        wait_for_recorded_launch_count(1);
        assert!(lock_debounce_state().contains_key("evict-session"));

        run_for_transition(&instance, Status::Waiting, Status::Deleting, &config);
        assert!(
            !lock_debounce_state().contains_key("evict-session"),
            "Deleting transition with no commands must evict debounce state"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_hook_command_timeout_kills_descendant_process_group() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("child.pid");
        let mut instance = Instance::new("Timeout Hook", tmp.path().to_str().unwrap());
        instance.id = "timeout-hook".to_string();
        let ctx = StatusHookContext::from_instance(
            &instance,
            Status::Running,
            Status::Waiting,
            Utc::now(),
        );

        let cmd = format!("sleep 30 & echo $! > \"{}\"; wait", pid_file.display());
        let err = run_hook_command_blocking_with_timeout(
            &cmd,
            &ctx,
            tmp.path(),
            Duration::from_millis(250),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);

        // Also exercise the default-timeout wrapper on a fast command.
        run_hook_command_blocking("true", &ctx, tmp.path()).expect("true should succeed");

        if let Ok(pid_text) = std::fs::read_to_string(&pid_file) {
            if let Ok(child_pid) = pid_text.trim().parse::<i32>() {
                // Give kernel a brief moment to reap the killed descendant.
                let mut alive = true;
                for _ in 0..20 {
                    let rc = unsafe { libc::kill(child_pid, 0) };
                    if rc != 0
                        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                    {
                        alive = false;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                assert!(
                    !alive,
                    "descendant process {child_pid} must be terminated on hook timeout"
                );
            }
        }
    }
}
