//! Profile-specific configuration with override support
//!
//! Profile configs allow per-profile overrides of global settings.
//! Fields set to None inherit from the global config.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;

use super::config::Config;
use super::get_profile_dir;

/// Profile-specific settings, stored as a sparse override tree (#1692).
///
/// Every override is a section table keyed by config-section name (e.g.
/// `sandbox`, `acp`) mirroring the `Config` JSON shape; an absent key
/// inherits the global value. There are no typed per-section structs: a field
/// is overridable purely by virtue of existing in the `Config` schema, so
/// adding one never touches this file. Merging is the generic recursive
/// [`merge_configs_generic`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileConfig {
    /// Short, human-readable description of what this profile does.
    /// Surfaced as helper text in the new-session profile picker (TUI + web).
    /// Profile-only: there is no global counterpart to inherit from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Sparse overrides, keyed by config section. Flattened so the on-disk TOML
    /// keeps the historical `[section]` table layout (no migration needed).
    #[serde(flatten)]
    pub overrides: serde_json::Map<String, serde_json::Value>,
}

impl ProfileConfig {
    /// The overrides as a JSON object, ready to merge onto a serialized
    /// `Config`. Excludes the profile-only `description`.
    fn overrides_value(&self) -> serde_json::Value {
        serde_json::Value::Object(self.overrides.clone())
    }
}

/// Load profile-specific config. Returns empty config if file doesn't exist.
///
/// Pure read: never creates the profile directory. Goes through the
/// non-creating path resolver so a GET `/api/settings?profile=<unknown>`
/// (which the dashboard fires on mount before profiles resolve) does
/// not pollute `profiles/` with a stub directory.
pub fn load_profile_config(profile: &str) -> Result<ProfileConfig> {
    let path = super::get_profile_dir_path(profile)?.join("config.toml");
    if !path.exists() {
        return Ok(ProfileConfig::default());
    }
    let content = fs::read_to_string(&path)?;
    if content.trim().is_empty() {
        return Ok(ProfileConfig::default());
    }
    let config: ProfileConfig = toml::from_str(&content)?;
    // Type-check the overrides by merging onto a default Config. The sparse map
    // accepts any JSON, so a wrong-typed value (e.g. `worktree.enabled = "yes"`)
    // would otherwise only surface as a panic at merge time; reject it here so
    // the caller warns and falls back to defaults.
    validate_overrides_typecheck(&config.overrides_value())?;
    Ok(config)
}

/// Merge a sparse override object onto a full serialized `Config::default()`,
/// yielding the resolved JSON that would land in memory if this profile were
/// applied. Shared prelude for [`validate_overrides_typecheck`] (which
/// re-deserializes it into `Config` to type-check) and
/// [`profile_config_ignored_keys`] (which runs `serde_ignored` to enumerate
/// unknown keys).
fn merged_onto_default(overrides: &serde_json::Value) -> Result<serde_json::Value> {
    let mut base = serde_json::to_value(Config::default())?;
    crate::session::settings_schema::merge_json(&mut base, overrides);
    Ok(base)
}

/// Confirm a sparse override object deserializes back into a [`Config`] when
/// merged onto the defaults. Used at load time so a malformed override file is
/// a graceful error rather than a merge-time panic.
pub(super) fn validate_overrides_typecheck(overrides: &serde_json::Value) -> Result<()> {
    let base = merged_onto_default(overrides)?;
    serde_json::from_value::<Config>(base)
        .map_err(|e| anyhow::anyhow!("invalid override value: {e}"))?;
    Ok(())
}

/// Dotted paths of keys in this profile that `Config` does not recognize
/// (unknown struct fields at any depth), so a typo like `[sandbox] privildged
/// = true` surfaces instead of being silently dropped. Runs `serde_ignored`
/// against the profile's overrides merged onto a default `Config`; a raw
/// `serde_ignored::deserialize::<ProfileConfig>` would report nothing, since
/// `#[serde(flatten)] overrides` absorbs every unknown key as valid JSON.
/// Map-keyed sections (`agents`, `tools`, `plugins`, `session.custom_agents`,
/// `acp.acp_defaults`, ...) never flag because their keys are entries, not
/// struct fields; nested struct-field typos inside them still do. Takes the
/// already-loaded `ProfileConfig` so the caller does not read+parse the
/// profile file a second time.
pub(crate) fn profile_config_ignored_keys(cfg: &ProfileConfig) -> Vec<String> {
    let Ok(base) = merged_onto_default(&cfg.overrides_value()) else {
        return Vec::new();
    };
    let mut ignored = Vec::new();
    let _ = serde_ignored::deserialize::<_, _, Config>(base, |path| {
        ignored.push(path.to_string());
    });
    ignored
}

/// Save profile-specific config
pub fn save_profile_config(profile: &str, config: &ProfileConfig) -> Result<()> {
    let path = get_profile_config_path(profile)?;
    let content = toml::to_string_pretty(config)?;
    super::atomic_write(&path, content.as_bytes())?;
    invalidate_profile_config_cache();
    Ok(())
}

struct CachedResolvedConfig {
    entry_gen: u64,
    global_gen: u64,
    profile_stamp: super::lua_config::FileStamp,
    cityhall_mode: bool,
    config: Config,
}

const RESOLVED_CONFIG_CACHE_MAX_ENTRIES: usize = 32;

static RESOLVED_ENTRY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static RESOLVED_CONFIG_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(std::path::PathBuf, String), CachedResolvedConfig>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Tracks the last `entry_gen` installed into `tmux::status_rules` per profile
/// so `resolve_config` cache hits skip redundant write locks and regex
/// recompilations.
static LAST_INSTALLED_STATUS_RULES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

pub(crate) fn invalidate_profile_config_cache() {
    {
        let mut cache = RESOLVED_CONFIG_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cache.clear();
    }
    {
        let mut installed = LAST_INSTALLED_STATUS_RULES
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        installed.clear();
    }
}

fn ensure_status_rules_installed(profile: &str, entry_gen: u64, config: &Config) {
    {
        let installed = LAST_INSTALLED_STATUS_RULES
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if installed.get(profile) == Some(&entry_gen) {
            return;
        }
    }
    crate::tmux::status_rules::install_from_config(profile, config);
    {
        let mut installed = LAST_INSTALLED_STATUS_RULES
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if installed.len() >= RESOLVED_CONFIG_CACHE_MAX_ENTRIES && !installed.contains_key(profile)
        {
            installed.clear();
        }
        installed.insert(profile.to_string(), entry_gen);
    }
}

/// Get the path to a profile's config file. This goes through the
/// creating [`get_profile_dir`] because the only remaining caller is
/// [`save_profile_config`], which needs the directory to exist before
/// the atomic write.
pub fn get_profile_config_path(profile: &str) -> Result<std::path::PathBuf> {
    Ok(get_profile_dir(profile)?.join("config.toml"))
}

/// Check if a profile has any overrides set
pub fn profile_has_overrides(config: &ProfileConfig) -> bool {
    config.description.is_some() || !config.overrides.is_empty()
}

/// Force the config values CityHall client mode depends on when
/// `AOE_CITYHALL_MODE` is set. These are hidden from the CityHall settings UI,
/// so pinning them at config-resolution time is the single place they are set:
/// a high worker ceiling and worktree sessions enabled by default. Idempotent;
/// a no-op when the flag is unset. See #7. (Worktree path templates are left at
/// their defaults; sensible CityHall paths are TBD with the container work.)
pub fn apply_cityhall_overrides(config: &mut Config) {
    if std::env::var_os("AOE_CITYHALL_MODE").is_none() {
        return;
    }
    config.acp.max_concurrent_workers = 50;
    config.worktree.enabled = true;
}

/// Load effective config for a profile (global + profile overrides merged)
pub fn resolve_config(profile: &str) -> Result<Config> {
    let (global, global_gen) = Config::load_with_generation()?;
    let app_dir = super::get_app_dir()?;
    let profile_path = super::get_profile_dir_path(profile)?.join("config.toml");
    let profile_stamp = super::lua_config::FileStamp::for_path(&profile_path);
    let cityhall_mode = std::env::var_os("AOE_CITYHALL_MODE").is_some();
    let cache_key = (app_dir, profile.to_string());

    let cached_hit = {
        let mut cache = RESOLVED_CONFIG_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cache.get_mut(&cache_key).and_then(|cached| {
            if cached.global_gen == global_gen
                && cached.cityhall_mode == cityhall_mode
                && cached
                    .profile_stamp
                    .matches_and_upgrade(&profile_stamp, &profile_path)
            {
                Some((cached.entry_gen, cached.config.clone()))
            } else {
                None
            }
        })
    };

    if let Some((entry_gen, config)) = cached_hit {
        ensure_status_rules_installed(profile, entry_gen, &config);
        return Ok(config);
    }

    let profile_config = load_profile_config(profile)?;
    let mut config = merge_configs(global, &profile_config);
    apply_cityhall_overrides(&mut config);
    let entry_gen = RESOLVED_ENTRY_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    {
        let mut cache = RESOLVED_CONFIG_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if cache.len() >= RESOLVED_CONFIG_CACHE_MAX_ENTRIES && !cache.contains_key(&cache_key) {
            cache.clear();
        }
        cache.insert(
            cache_key,
            CachedResolvedConfig {
                entry_gen,
                global_gen,
                profile_stamp,
                cityhall_mode,
                config: config.clone(),
            },
        );
    }
    // (Re)install the declarative status-rule registry from the effective
    // config outside the cache lock. The status poll hot path never loads
    // config, so this resolve, which every polling surface passes through at
    // startup, is where `[[agents.<name>.status_rules]]` edits become visible.
    ensure_status_rules_installed(profile, entry_gen, &config);
    Ok(config)
}

/// Like [`resolve_config`], but logs a warning on failure and returns defaults
/// instead of propagating the error.
pub fn resolve_config_or_warn(profile: &str) -> Config {
    match resolve_config(profile) {
        Ok(config) => config,
        Err(e) => {
            tracing::warn!(target: "session.profile",
                "Failed to load config for profile '{}', using defaults: {e}",
                profile
            );
            let mut fallback = Config::default();
            apply_cityhall_overrides(&mut fallback);
            // Keep the status-rule registry consistent with the config the
            // caller proceeds with: a failed resolve must not leave this
            // profile's rules from an earlier successful resolve installed.
            // Clear the last-installed marker so a later successful resolve
            // will reinstall.
            {
                let mut installed = LAST_INSTALLED_STATUS_RULES
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                installed.remove(profile);
            }
            crate::tmux::status_rules::install_from_config(profile, &fallback);
            fallback
        }
    }
}

/// Merge profile overrides into global config.
///
/// Delegates to [`merge_configs_generic`]: the profile's sparse override tree is
/// JSON-merged onto the global config, so adding a config field never touches
/// this function.
pub fn merge_configs(global: Config, profile: &ProfileConfig) -> Config {
    if profile.overrides.is_empty() {
        return global;
    }
    merge_configs_generic(&global, &profile.overrides_value())
}

/// Generic single-source merge (#1692): serialize the global config to JSON,
/// apply the overrides as a sparse JSON merge (object keys recurse, scalars and
/// arrays replace), and deserialize back into a typed [`Config`].
///
/// This works for every section without per-field arms, so adding a config
/// field never touches a merge function. If unchecked or incompatible
/// overrides fail to deserialize, logs a warning and returns `global.clone()`
/// rather than panicking.
pub fn merge_configs_generic(global: &Config, overrides: &serde_json::Value) -> Config {
    let mut base = match serde_json::to_value(global) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                target: "session.profile",
                "Failed to serialize global config during merge: {e}"
            );
            return global.clone();
        }
    };
    crate::session::settings_schema::merge_json(&mut base, overrides);
    match serde_json::from_value(base) {
        Ok(merged) => merged,
        Err(e) => {
            tracing::warn!(
                target: "session.profile",
                "Failed to deserialize merged config overrides; keeping global config: {e}"
            );
            global.clone()
        }
    }
}

/// Validate Docker volume format (`host:container[:options]`)
pub fn validate_volume_format(volume: &str) -> Result<(), String> {
    if volume.is_empty() {
        return Err("Volume cannot be empty".to_string());
    }

    let parts: Vec<&str> = volume.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return Err("Volume must be in format host:container[:options]".to_string());
    }

    if parts[0].is_empty() || parts[1].is_empty() {
        return Err("Host and container paths cannot be empty".to_string());
    }

    Ok(())
}

/// Validate a sandbox env entry: bare `KEY` or `KEY=VALUE`. The key is
/// letters, digits, and underscores and must not start with a digit; the
/// value (after `=`) is unconstrained. Mirrors the dashboard's client-side
/// check so the schema drives both surfaces.
pub fn validate_env_format(entry: &str) -> Result<(), String> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*(=.*)?$").unwrap());
    if RE.is_match(entry) {
        Ok(())
    } else {
        Err("Must be KEY or KEY=VALUE (letters, digits, underscores)".to_string())
    }
}

/// Validate a `host:container` port mapping (digits only on both sides).
pub fn validate_port_mapping_format(mapping: &str) -> Result<(), String> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\d+:\d+$").unwrap());
    if RE.is_match(mapping) {
        Ok(())
    } else {
        Err("Must be port:port (e.g. 3000:3000)".to_string())
    }
}

/// Validate a container network mode (`sandbox.network`). Empty (unset),
/// `none`, `bridge`, or a named network matching Docker's network-name grammar
/// are accepted. `host` is rejected outright because sharing the host network
/// namespace defeats sandbox isolation, and the `container:`/`ns:` namespace
/// forms are rejected by the name grammar (they contain a colon).
pub fn validate_network_format(network: &str) -> Result<(), String> {
    if network.is_empty() {
        return Ok(());
    }
    if network.eq_ignore_ascii_case("host") {
        return Err("host network mode defeats sandbox isolation and is not allowed".to_string());
    }
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_.-]*$").unwrap());
    if RE.is_match(network) {
        Ok(())
    } else {
        Err("Must be 'none', 'bridge', or a network name".to_string())
    }
}

/// Validate Docker memory limit format (e.g., "512m", "2g")
pub fn validate_memory_limit(limit: &str) -> Result<(), String> {
    if limit.is_empty() {
        return Ok(());
    }

    // Require a unit suffix. A bare number is bytes to Docker, which is almost
    // never intended and falls below Docker's ~6MB floor anyway, so reject it
    // up front with a message that matches the field's "512m"/"8g" examples
    // (issue #2083 smoke test).
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\d+[bkmgBKMG]$").unwrap());
    if RE.is_match(limit) {
        Ok(())
    } else {
        Err("Memory limit must be a number followed by b, k, m, or g (e.g. 512m, 8g)".to_string())
    }
}

/// Validate check interval is positive
pub fn validate_check_interval(hours: u64) -> Result<(), String> {
    if hours == 0 {
        Err("Check interval must be greater than 0".to_string())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Build a `ProfileConfig` from a sparse override object (the on-disk shape).
    fn profile_from(overrides: serde_json::Value) -> ProfileConfig {
        serde_json::from_value(overrides).expect("profile override deserializes")
    }

    #[test]
    fn validate_network_accepts_empty_none_bridge_and_named() {
        assert!(validate_network_format("").is_ok());
        assert!(validate_network_format("none").is_ok());
        assert!(validate_network_format("bridge").is_ok());
        assert!(validate_network_format("egress-proxy").is_ok());
        assert!(validate_network_format("my_net.1").is_ok());
    }

    #[test]
    fn validate_network_rejects_host_and_namespace_forms() {
        assert!(validate_network_format("host").is_err());
        assert!(validate_network_format("HOST").is_err());
        assert!(validate_network_format("container:abc").is_err());
        assert!(validate_network_format("ns:/var/run/netns/x").is_err());
        assert!(validate_network_format("has space").is_err());
    }

    #[test]
    fn test_profile_config_default() {
        let config = ProfileConfig::default();
        assert!(config.description.is_none());
        assert!(config.overrides.is_empty());
    }

    #[test]
    fn test_profile_config_serialization_empty() {
        let config = ProfileConfig::default();
        let serialized = toml::to_string(&config).unwrap();
        // Empty config should serialize to empty (skip_serializing_if + empty map).
        assert!(serialized.trim().is_empty());
    }

    #[test]
    fn test_profile_config_serialization_partial() {
        let config = profile_from(json!({"updates": {"update_check_mode": "off"}}));
        let serialized = toml::to_string_pretty(&config).unwrap();
        assert!(serialized.contains("[updates]"));
        assert!(serialized.contains("update_check_mode = \"off\""));
    }

    #[test]
    fn test_profile_config_deserialization() {
        let toml = r#"
            [updates]
            update_check_mode = "off"

            [sandbox]
            enabled_by_default = true
        "#;

        let config: ProfileConfig = toml::from_str(toml).unwrap();
        let ov = serde_json::to_value(&config).unwrap();
        assert_eq!(ov["updates"]["update_check_mode"], json!("off"));
        assert_eq!(ov["sandbox"]["enabled_by_default"], json!(true));
    }

    #[test]
    fn test_merge_configs_no_overrides() {
        let global = Config::default();
        let profile = ProfileConfig::default();
        let merged = merge_configs(global.clone(), &profile);

        assert_eq!(
            merged.updates.update_check_mode,
            global.updates.update_check_mode
        );
        assert_eq!(merged.worktree.enabled, global.worktree.enabled);
    }

    #[test]
    fn test_merge_configs_with_overrides() {
        use crate::session::config::UpdateCheckMode;
        let global = Config::default();
        let profile = profile_from(json!({
            "updates": {"update_check_mode": "off"},
            "worktree": {"enabled": true},
        }));

        let merged = merge_configs(global, &profile);

        assert_eq!(merged.updates.update_check_mode, UpdateCheckMode::Off);
        // auto_update_plugins should retain the global default since it is
        // not overridden.
        assert!(!merged.updates.auto_update_plugins);
        assert!(merged.worktree.enabled);
    }

    #[test]
    fn test_merge_configs_with_status_hook_overrides() {
        let mut global = Config::default();
        global.status_hooks.enabled = false;
        global.status_hooks.on_waiting = Some("global-waiting".to_string());
        global.status_hooks.on_idle = Some("global-idle".to_string());

        let profile = profile_from(json!({
            "status_hooks": {"enabled": true, "on_waiting": "profile-waiting"}
        }));

        let merged = merge_configs(global, &profile);
        assert!(merged.status_hooks.enabled);
        assert_eq!(
            merged.status_hooks.on_waiting.as_deref(),
            Some("profile-waiting")
        );
        assert_eq!(merged.status_hooks.on_idle.as_deref(), Some("global-idle"));
    }

    #[test]
    fn test_merge_configs_with_agent_status_map_overrides() {
        let mut global = Config::default();
        global
            .agents
            .entry("claude".to_string())
            .or_default()
            .status_map
            .insert("Stop".to_string(), crate::agents::HookStatus::Idle);
        global
            .agents
            .entry("claude".to_string())
            .or_default()
            .status_map
            .insert("PreToolUse".to_string(), crate::agents::HookStatus::Running);

        let profile = profile_from(json!({
            "agents": {"claude": {"status_map": {"Stop": "error"}}}
        }));

        let merged = merge_configs(global, &profile);
        let status_map = &merged.agents["claude"].status_map;
        assert_eq!(
            status_map.get("PreToolUse"),
            Some(&crate::agents::HookStatus::Running)
        );
        assert_eq!(
            status_map.get("Stop"),
            Some(&crate::agents::HookStatus::Error)
        );
    }

    #[test]
    fn test_profile_has_overrides() {
        let empty = ProfileConfig::default();
        assert!(!profile_has_overrides(&empty));

        let with_override = profile_from(json!({"theme": {"name": "dark"}}));
        assert!(profile_has_overrides(&with_override));
    }

    #[test]
    fn test_validate_volume_format() {
        assert!(validate_volume_format("/host:/container").is_ok());
        assert!(validate_volume_format("/host:/container:ro").is_ok());
        assert!(validate_volume_format("").is_err());
        assert!(validate_volume_format("/only-one").is_err());
        assert!(validate_volume_format(":/container").is_err());
        assert!(validate_volume_format("/host:").is_err());
    }

    #[test]
    fn test_validate_memory_limit() {
        assert!(validate_memory_limit("").is_ok()); // empty == no limit
        assert!(validate_memory_limit("512m").is_ok());
        assert!(validate_memory_limit("2g").is_ok());
        assert!(validate_memory_limit("8G").is_ok());
        // A unit suffix is required: a bare number (bytes to Docker) is rejected.
        assert!(validate_memory_limit("1024").is_err());
        assert!(validate_memory_limit("12").is_err());
        assert!(validate_memory_limit("invalid").is_err());
        assert!(validate_memory_limit("512mb").is_err());
    }

    #[test]
    fn test_validate_check_interval() {
        assert!(validate_check_interval(1).is_ok());
        assert!(validate_check_interval(24).is_ok());
        assert!(validate_check_interval(0).is_err());
    }

    /// A profile's `[tmux]` block overrides per field and inherits the rest.
    /// One table rather than a test per field: the merge is generic over the
    /// sparse JSON, so the interesting axis is which keys the profile carries.
    #[test]
    fn test_merge_configs_tmux_setting_overrides() {
        use crate::session::config::TmuxSettingMode::{Auto, Disabled, Enabled};
        let default = Config::default();
        assert_eq!(
            (
                default.tmux.status_bar,
                default.tmux.mouse,
                default.tmux.clipboard
            ),
            (Auto, Auto, Auto)
        );

        // (global status_bar/mouse/clipboard, profile block, expected merged)
        let cases = [
            (
                (Auto, Auto, Auto),
                json!({"tmux": {"mouse": "enabled"}}),
                (Auto, Enabled, Auto),
            ),
            (
                (Auto, Enabled, Auto),
                json!({"tmux": {"mouse": "disabled"}}),
                (Auto, Disabled, Auto),
            ),
            // Keys the profile omits inherit the global value rather than
            // reverting to the field default.
            (
                (Auto, Enabled, Enabled),
                json!({"tmux": {"status_bar": "enabled"}}),
                (Enabled, Enabled, Enabled),
            ),
            (
                (Auto, Auto, Enabled),
                json!({"tmux": {"clipboard": "disabled"}}),
                (Auto, Auto, Disabled),
            ),
            // An unrelated section in the profile leaves `[tmux]` alone.
            (
                (Enabled, Enabled, Enabled),
                json!({"session": {"auto_yes": true}}),
                (Enabled, Enabled, Enabled),
            ),
        ];
        for ((status_bar, mouse, clipboard), block, expected) in cases {
            let mut global = Config::default();
            global.tmux.status_bar = status_bar;
            global.tmux.mouse = mouse;
            global.tmux.clipboard = clipboard;
            let merged = merge_configs(global, &profile_from(block.clone()));
            assert_eq!(
                (
                    merged.tmux.status_bar,
                    merged.tmux.mouse,
                    merged.tmux.clipboard
                ),
                expected,
                "{block}"
            );
        }
    }

    /// #3207: [`resolve_tmux_setting`] must read the config it is handed, so a
    /// call site passing the profile-merged config gets the profile's answer.
    /// The resolvers used to call `Config::load_or_warn()` internally, which
    /// made a profile `[tmux]` block inert no matter what a caller resolved.
    /// `Enabled` / `Disabled` are used rather than `Auto` so the assertions do
    /// not depend on whether the host has a `~/.tmux.conf`.
    ///
    /// Iterates [`TmuxSetting::ALL`], so a new managed option is covered by
    /// this invariant without editing the loop. The setup above stays manual
    /// per field: it has to name the `[tmux]` keys it flips. Without it a new
    /// row would resolve as `Auto`, the profile assertion (== `ForceOff`)
    /// would fail deterministically (Auto is never ForceOff), and the global
    /// one (== `Apply`) would additionally depend on the host's tmux config.
    #[test]
    #[serial_test::serial]
    fn test_tmux_decisions_follow_the_config_they_are_given() {
        use crate::session::config::{
            resolve_tmux_setting, TmuxSetting, TmuxSettingAction, TmuxSettingMode,
        };
        // The resolver probes the user's tmux config on every call, even for
        // explicit modes; isolate HOME so the probe stays off the real files.
        let tmp = tempfile::TempDir::new().unwrap();
        let _home = crate::session::test_support::isolate_home(tmp.path());
        let mut global = Config::default();
        global.tmux.mouse = TmuxSettingMode::Enabled;
        global.tmux.status_bar = TmuxSettingMode::Enabled;
        global.tmux.clipboard = TmuxSettingMode::Enabled;
        global.tmux.escape_time = TmuxSettingMode::Enabled;

        let profile = profile_from(json!({
            "tmux": {
                "mouse": "disabled",
                "status_bar": "disabled",
                "clipboard": "disabled",
                "escape_time": "disabled"
            }
        }));
        let merged = merge_configs(global.clone(), &profile);

        for setting in TmuxSetting::ALL {
            assert_eq!(
                resolve_tmux_setting(setting, &global),
                TmuxSettingAction::Apply,
                "{setting:?} global"
            );
            assert_eq!(
                resolve_tmux_setting(setting, &merged),
                TmuxSettingAction::ForceOff,
                "{setting:?} profile"
            );
        }
    }

    #[test]
    fn test_merge_configs_with_volume_ignores_override() {
        let global = Config::default();
        assert!(global.sandbox.volume_ignores.is_empty());

        let profile =
            profile_from(json!({"sandbox": {"volume_ignores": ["target", "node_modules"]}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(
            merged.sandbox.volume_ignores,
            vec!["target", "node_modules"]
        );
    }

    #[test]
    fn test_merge_configs_volume_ignores_inherits_when_not_overridden() {
        let mut global = Config::default();
        global.sandbox.volume_ignores = vec!["target".to_string()];

        let profile = profile_from(json!({"sandbox": {"enabled_by_default": true}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.sandbox.volume_ignores, vec!["target"]);
        assert!(merged.sandbox.enabled_by_default);
    }

    #[test]
    fn test_volume_ignores_override_serialization() {
        let config = profile_from(json!({"sandbox": {"volume_ignores": ["target", ".venv"]}}));
        let serialized = toml::to_string_pretty(&config).unwrap();
        assert!(serialized.contains("volume_ignores"));

        let deserialized: ProfileConfig = toml::from_str(&serialized).unwrap();
        let ov = serde_json::to_value(&deserialized).unwrap();
        assert_eq!(ov["sandbox"]["volume_ignores"], json!(["target", ".venv"]));
    }

    #[test]
    fn test_tmux_config_override_serialization() {
        let config = profile_from(json!({
            "tmux": {"status_bar": "enabled", "mouse": "enabled", "clipboard": "enabled"}
        }));
        let serialized = toml::to_string_pretty(&config).unwrap();
        assert!(serialized.contains("[tmux]"));
        assert!(serialized.contains(r#"mouse = "enabled""#));

        let deserialized: ProfileConfig = toml::from_str(&serialized).unwrap();
        let ov = serde_json::to_value(&deserialized).unwrap();
        assert_eq!(ov["tmux"]["mouse"], json!("enabled"));
    }

    #[test]
    fn test_merge_configs_with_theme_override() {
        let global = Config::default();
        let profile = profile_from(json!({"theme": {"name": "tokyo-night"}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.theme.name, "tokyo-night");
    }

    #[test]
    fn test_merge_configs_theme_inherits_when_not_overridden() {
        let mut global = Config::default();
        global.theme.name = "catppuccin-latte".to_string();

        let profile = ProfileConfig::default();
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.theme.name, "catppuccin-latte");
    }

    #[test]
    fn test_sandbox_override_string_shorthand() {
        // Regression: a single string stands in for a one-element list, coerced
        // by the target `SandboxConfig`'s `string_or_vec` deserializer on merge.
        let toml = r#"
            [sandbox]
            environment = "ANTHROPIC_API_KEY"
            extra_volumes = "/data:/data:ro"
            volume_ignores = "node_modules"
            port_mappings = "3000:3000"
        "#;
        let config: ProfileConfig = toml::from_str(toml).unwrap();
        let merged = merge_configs(Config::default(), &config);
        assert_eq!(merged.sandbox.environment, vec!["ANTHROPIC_API_KEY"]);
        assert_eq!(merged.sandbox.extra_volumes, vec!["/data:/data:ro"]);
        assert_eq!(merged.sandbox.volume_ignores, vec!["node_modules"]);
        assert_eq!(merged.sandbox.port_mappings, vec!["3000:3000"]);
    }

    #[test]
    fn test_hooks_override_string_shorthand() {
        // Regression: HooksConfig accepts a plain string, coerced on merge.
        let toml = r#"
            [hooks]
            on_create = "npm install"
            on_launch = "npm start"
        "#;
        let config: ProfileConfig = toml::from_str(toml).unwrap();
        let merged = merge_configs(Config::default(), &config);
        assert_eq!(merged.hooks.on_create, vec!["npm install"]);
        assert_eq!(merged.hooks.on_launch, vec!["npm start"]);
    }

    #[test]
    fn test_environment_override_round_trips() {
        let toml_in = r#"
            environment = ["CLAUDE_CONFIG_DIR=/home/me/.claude-accounts/work", "GH_TOKEN"]
        "#;
        let config: ProfileConfig = toml::from_str(toml_in).unwrap();
        let merged = merge_configs(Config::default(), &config);
        assert_eq!(
            merged.environment,
            vec![
                "CLAUDE_CONFIG_DIR=/home/me/.claude-accounts/work".to_string(),
                "GH_TOKEN".to_string(),
            ]
        );

        let out = toml::to_string_pretty(&config).unwrap();
        assert!(out.contains("CLAUDE_CONFIG_DIR=/home/me/.claude-accounts/work"));
        assert!(out.contains("GH_TOKEN"));
    }

    #[test]
    fn test_environment_string_shorthand_deserializes() {
        // A single string stands in for a one-element list, coerced on merge.
        let toml_in = r#"environment = "FOO=bar""#;
        let config: ProfileConfig = toml::from_str(toml_in).unwrap();
        let merged = merge_configs(Config::default(), &config);
        assert_eq!(merged.environment, vec!["FOO=bar".to_string()]);
    }

    #[test]
    fn test_environment_override_promotes_profile_has_overrides() {
        let profile = ProfileConfig::default();
        assert!(!profile_has_overrides(&profile));
        let profile = profile_from(json!({"environment": ["FOO=bar"]}));
        assert!(profile_has_overrides(&profile));
    }

    #[test]
    fn test_merge_configs_replaces_global_environment() {
        let global = Config {
            environment: vec!["FROM_GLOBAL=1".to_string()],
            ..Default::default()
        };
        let profile = profile_from(json!({"environment": ["FROM_PROFILE=2"]}));
        let merged = merge_configs(global, &profile);
        // Profile env replaces (matches sandbox.environment semantics).
        assert_eq!(merged.environment, vec!["FROM_PROFILE=2".to_string()]);
    }

    #[test]
    fn test_description_round_trips() {
        let toml_in = r#"description = "Read-only review profile""#;
        let config: ProfileConfig = toml::from_str(toml_in).unwrap();
        assert_eq!(
            config.description.as_deref(),
            Some("Read-only review profile"),
        );

        let serialized = toml::to_string_pretty(&config).unwrap();
        assert!(serialized.contains("Read-only review profile"));
    }

    #[test]
    fn test_description_default_is_none() {
        let config = ProfileConfig::default();
        assert!(config.description.is_none());
        let serialized = toml::to_string(&config).unwrap();
        assert!(serialized.trim().is_empty());
    }

    #[test]
    fn test_description_promotes_profile_has_overrides() {
        let mut profile = ProfileConfig::default();
        assert!(!profile_has_overrides(&profile));
        profile.description = Some("My profile".to_string());
        assert!(profile_has_overrides(&profile));
    }

    #[test]
    fn test_merge_configs_inherits_global_environment_when_profile_none() {
        let global = Config {
            environment: vec!["FROM_GLOBAL=1".to_string()],
            ..Default::default()
        };
        let profile = ProfileConfig::default();
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.environment, vec!["FROM_GLOBAL=1".to_string()]);
    }

    // Replace (not extend) semantics for the Vec sandbox overrides.
    #[test]
    fn test_merge_configs_replaces_extra_volumes() {
        let mut global = Config::default();
        global.sandbox.extra_volumes = vec!["/from-global:/g".to_string()];

        let profile = profile_from(json!({"sandbox": {"extra_volumes": ["/from-profile:/p"]}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.sandbox.extra_volumes, vec!["/from-profile:/p"]);
    }

    #[test]
    fn test_merge_configs_extra_volumes_inherits_when_none() {
        let mut global = Config::default();
        global.sandbox.extra_volumes = vec!["/from-global:/g".to_string()];

        let profile = profile_from(json!({"sandbox": {"enabled_by_default": true}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.sandbox.extra_volumes, vec!["/from-global:/g"]);
    }

    #[test]
    fn test_merge_configs_replaces_port_mappings() {
        let mut global = Config::default();
        global.sandbox.port_mappings = vec!["3000:3000".to_string()];

        let profile =
            profile_from(json!({"sandbox": {"port_mappings": ["8080:8080", "9090:9090"]}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.sandbox.port_mappings, vec!["8080:8080", "9090:9090"]);
    }

    #[test]
    fn test_merge_configs_port_mappings_inherits_when_none() {
        let mut global = Config::default();
        global.sandbox.port_mappings = vec!["3000:3000".to_string()];

        let profile = profile_from(json!({"sandbox": {"cpu_limit": "2"}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.sandbox.port_mappings, vec!["3000:3000"]);
    }

    #[test]
    fn test_merge_configs_with_acp_overrides() {
        let global = Config::default();

        let profile = profile_from(json!({"acp": {
            "default_agent": "claude-code",
            "max_concurrent_workers": 9,
            "replay_events": 1024,
            "node_path": "/opt/node",
        }}));

        let merged = merge_configs(global, &profile);
        assert_eq!(merged.acp.default_agent, "claude-code");
        assert_eq!(merged.acp.max_concurrent_workers, 9);
        assert_eq!(merged.acp.replay_events, 1024);
        assert_eq!(merged.acp.node_path, "/opt/node");
        // Not overridden: inherits global default.
        assert!(merged.acp.show_tool_durations);
    }

    #[test]
    fn test_merge_configs_acp_inherits_when_none() {
        let mut global = Config::default();
        global.acp.default_agent = "from-global".to_string();
        global.acp.max_concurrent_workers = 7;

        let profile = profile_from(json!({"acp": {"replay_events": 42}}));
        let merged = merge_configs(global, &profile);
        assert_eq!(merged.acp.replay_events, 42);
        assert_eq!(merged.acp.default_agent, "from-global");
        assert_eq!(merged.acp.max_concurrent_workers, 7);
    }

    #[test]
    fn generic_merge_inherits_with_empty_overrides() {
        let mut global = Config::default();
        global.acp.max_concurrent_workers = 7;
        let generic = merge_configs_generic(&global, &json!({}));
        assert_eq!(
            serde_json::to_value(&global).unwrap(),
            serde_json::to_value(&generic).unwrap(),
        );
    }

    // #7: CityHall overrides pin the worker ceiling and worktree default, but
    // only when AOE_CITYHALL_MODE is set. Serial because it toggles a process
    // env var.
    #[test]
    #[serial_test::serial]
    fn cityhall_overrides_gate_on_the_env_flag() {
        std::env::remove_var("AOE_CITYHALL_MODE");
        let mut off = Config::default();
        off.worktree.enabled = false;
        apply_cityhall_overrides(&mut off);
        assert!(!off.worktree.enabled, "no override without the flag");

        std::env::set_var("AOE_CITYHALL_MODE", "1");
        let mut on = Config::default();
        apply_cityhall_overrides(&mut on);
        std::env::remove_var("AOE_CITYHALL_MODE");
        assert_eq!(on.acp.max_concurrent_workers, 50);
        assert!(on.worktree.enabled);
    }

    #[test]
    #[serial_test::serial]
    fn resolve_config_caches_and_invalidates_on_global_lua_profile_and_cityhall_changes() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        std::env::remove_var("AOE_CITYHALL_MODE");

        let app_dir = crate::session::get_app_dir().unwrap();
        std::fs::create_dir_all(&app_dir).unwrap();
        let config_path = app_dir.join("config.toml");
        let lua_path = app_dir.join("init.lua");
        let profile = "cache-test";
        let profile_dir = crate::session::get_profile_dir(profile).unwrap();
        let profile_path = profile_dir.join("config.toml");

        std::fs::write(&config_path, "[acp]\nshow_tool_durations = false\n").unwrap();
        std::fs::write(&lua_path, "gato.setup({ theme = { name = 'nord' } })\n").unwrap();
        std::fs::write(&profile_path, "[acp]\nmax_concurrent_workers = 4\n").unwrap();

        let first = resolve_config(profile).unwrap();
        assert!(!first.acp.show_tool_durations);
        assert_eq!(first.theme.name, "nord");
        assert_eq!(first.acp.max_concurrent_workers, 4);

        // Repeat call hits the cache and returns identical effective values.
        let second = resolve_config(profile).unwrap();
        assert!(!second.acp.show_tool_durations);
        assert_eq!(second.theme.name, "nord");
        assert_eq!(second.acp.max_concurrent_workers, 4);

        // Editing global config.toml invalidates global + resolved caches immediately.
        std::fs::write(&config_path, "[acp]\nshow_tool_durations = true\n").unwrap();
        let after_global = resolve_config(profile).unwrap();
        assert!(after_global.acp.show_tool_durations);

        // Editing init.lua invalidates global + resolved caches immediately.
        std::fs::write(&lua_path, "gato.setup({ theme = { name = 'gruvbox' } })\n").unwrap();
        let after_lua = resolve_config(profile).unwrap();
        assert_eq!(after_lua.theme.name, "gruvbox");

        // Editing profile config.toml invalidates resolved cache immediately.
        std::fs::write(&profile_path, "[acp]\nmax_concurrent_workers = 11\n").unwrap();
        let after_profile = resolve_config(profile).unwrap();
        assert_eq!(after_profile.acp.max_concurrent_workers, 11);

        // Toggling AOE_CITYHALL_MODE changes the resolved cache key without disk writes.
        std::env::set_var("AOE_CITYHALL_MODE", "1");
        let with_cityhall = resolve_config(profile).unwrap();
        std::env::remove_var("AOE_CITYHALL_MODE");
        assert_eq!(with_cityhall.acp.max_concurrent_workers, 50);
        assert!(with_cityhall.worktree.enabled);

        let after_cityhall = resolve_config(profile).unwrap();
        assert_eq!(after_cityhall.acp.max_concurrent_workers, 11);
    }

    #[test]
    fn merge_configs_generic_returns_global_instead_of_panicking_on_bad_override() {
        let mut global = Config::default();
        global.default_profile = "work".to_string();
        let bad_override = json!({ "worktree": { "enabled": "not-a-bool" } });
        let merged = merge_configs_generic(&global, &bad_override);
        assert_eq!(merged.default_profile, "work");
    }
}
