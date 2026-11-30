//! Data migrations for handling breaking changes across versions.
//!
//! Each migration is a one-time transformation that runs when upgrading from
//! an older version. Migrations are numbered sequentially and run in order.
//!
//! To add a new migration:
//! 1. Create a new module `vNNN_description.rs`
//! 2. Implement the migration function
//! 3. Add it to the `MIGRATIONS` array below

mod helpers;
mod v001_xdg_linux;
mod v002_seed_sandbox_from_volumes;
mod v003_yolo_mode_config;
mod v004_unified_environment;
mod v005_cockpit_defaults;
mod v006_unlimited_cockpit_history;
mod v007_serve_log_to_legacy;
mod v008_lock_in_default_profile;
mod v009_update_check_mode;
mod v010_drop_legacy_live_send_exit_chord;
mod v011_relocate_sandbox_image;
mod v012_acp_rename;
mod v013_strip_profile_theme;
mod v014_rename_default_theme;
mod v015_rewrite_hook_strings;
mod v016_clear_archived_tmux_gone_error;
mod v017_rewrite_hook_strings_for_per_user_base;
mod v018_strip_codex_config_toml_hooks;
mod v019_move_acp_defaults_to_acp;
mod v020_move_tui_branch_suffix_to_row_tag;
mod v021_split_app_state_to_state_toml;
mod v022_prune_tuning_settings;
mod v023_clear_structured_container_error;
mod v024_backfill_detect_as;
mod v025_reenable_confirm_delete;
mod v026_rewrite_hook_strings_for_gato_binary;
mod v027_rewrite_hook_strings_for_atomic_status_and_subagent_guard;

use anyhow::Result;
use std::fs;
use std::path::PathBuf;
use tracing::{debug, info};

const CURRENT_VERSION: u32 = 27;
const VERSION_FILE: &str = ".schema_version";
const MIGRATIONS_LOCK_FILE: &str = ".migrations.lock";

struct Migration {
    version: u32,
    name: &'static str,
    run: fn() -> Result<()>,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "xdg_linux",
        run: v001_xdg_linux::run,
    },
    Migration {
        version: 2,
        name: "seed_sandbox_from_volumes",
        run: v002_seed_sandbox_from_volumes::run,
    },
    Migration {
        version: 3,
        name: "yolo_mode_config",
        run: v003_yolo_mode_config::run,
    },
    Migration {
        version: 4,
        name: "unified_environment",
        run: v004_unified_environment::run,
    },
    Migration {
        version: 5,
        name: "acp_defaults",
        run: v005_cockpit_defaults::run,
    },
    Migration {
        version: 6,
        name: "unlimited_cockpit_history",
        run: v006_unlimited_cockpit_history::run,
    },
    Migration {
        version: 7,
        name: "serve_log_to_legacy",
        run: v007_serve_log_to_legacy::run,
    },
    Migration {
        version: 8,
        name: "lock_in_default_profile",
        run: v008_lock_in_default_profile::run,
    },
    Migration {
        version: 9,
        name: "update_check_mode",
        run: v009_update_check_mode::run,
    },
    Migration {
        version: 10,
        name: "drop_legacy_live_send_exit_chord",
        run: v010_drop_legacy_live_send_exit_chord::run,
    },
    Migration {
        version: 11,
        name: "relocate_sandbox_image",
        run: v011_relocate_sandbox_image::run,
    },
    Migration {
        version: 12,
        name: "acp_rename",
        run: v012_acp_rename::run,
    },
    Migration {
        version: 13,
        name: "strip_profile_theme",
        run: v013_strip_profile_theme::run,
    },
    Migration {
        version: 14,
        name: "rename_default_theme",
        run: v014_rename_default_theme::run,
    },
    Migration {
        version: 15,
        name: "rewrite_hook_strings",
        run: v015_rewrite_hook_strings::run,
    },
    Migration {
        version: 16,
        name: "clear_archived_tmux_gone_error",
        run: v016_clear_archived_tmux_gone_error::run,
    },
    Migration {
        version: 17,
        name: "rewrite_hook_strings_for_per_user_base",
        run: v017_rewrite_hook_strings_for_per_user_base::run,
    },
    Migration {
        version: 18,
        name: "strip_codex_config_toml_hooks",
        run: v018_strip_codex_config_toml_hooks::run,
    },
    Migration {
        version: 19,
        name: "move_acp_defaults_to_acp",
        run: v019_move_acp_defaults_to_acp::run,
    },
    Migration {
        version: 20,
        name: "move_tui_branch_suffix_to_row_tag",
        run: v020_move_tui_branch_suffix_to_row_tag::run,
    },
    Migration {
        version: 21,
        name: "split_app_state_to_state_toml",
        run: v021_split_app_state_to_state_toml::run,
    },
    Migration {
        version: 22,
        name: "prune_tuning_settings",
        run: v022_prune_tuning_settings::run,
    },
    Migration {
        version: 23,
        name: "clear_structured_container_error",
        run: v023_clear_structured_container_error::run,
    },
    Migration {
        version: 24,
        name: "backfill_detect_as",
        run: v024_backfill_detect_as::run,
    },
    Migration {
        version: 25,
        name: "reenable_confirm_delete",
        run: v025_reenable_confirm_delete::run,
    },
    Migration {
        version: 26,
        name: "rewrite_hook_strings_for_gato_binary",
        run: v026_rewrite_hook_strings_for_gato_binary::run,
    },
    Migration {
        version: 27,
        name: "rewrite_hook_strings_for_atomic_status_and_subagent_guard",
        run: v027_rewrite_hook_strings_for_atomic_status_and_subagent_guard::run,
    },
];

/// The data-schema version this build targets, i.e. the version every install
/// converges to after a successful startup (migration failures abort boot, so a
/// running install is always at this version). Surfaced in telemetry as a coarse
/// version-health signal; see `crate::telemetry`.
pub fn current_schema_version() -> u32 {
    CURRENT_VERSION
}

/// Check whether there are any pending migrations to run.
pub fn has_pending_migrations() -> bool {
    get_current_version() < CURRENT_VERSION
}

/// Run all pending migrations. Call this early in app startup.
///
/// Serialized across processes via `<app_dir>/.migrations.lock` so concurrent
/// startups during an upgrade never race across migrations or `.schema_version`.
pub fn run_migrations() -> Result<()> {
    // Fast unlocked path when already on CURRENT_VERSION.
    let initial = get_current_version();
    debug!("Current schema version: {}", initial);
    if initial >= CURRENT_VERSION {
        return Ok(());
    }

    let app_dir = crate::session::get_app_dir()?;
    let _lock = crate::util::exclusive_lock(&app_dir.join(MIGRATIONS_LOCK_FILE))?;

    // Re-check under the lock in case a concurrent process just completed them.
    let current = get_current_version();
    debug!("Current schema version (locked): {}", current);
    if current >= CURRENT_VERSION {
        return Ok(());
    }

    for migration in MIGRATIONS {
        if migration.version > current {
            let start = std::time::Instant::now();
            info!(
                target: "migrations",
                version = migration.version,
                name = migration.name,
                "running migration"
            );
            (migration.run)()?;
            set_version(migration.version)?;
            info!(
                target: "migrations",
                version = migration.version,
                name = migration.name,
                duration_ms = start.elapsed().as_millis() as u64,
                "migration completed"
            );
        }
    }

    Ok(())
}

/// Get the current schema version by checking all possible locations.
fn get_current_version() -> u32 {
    get_current_version_in(&get_all_possible_dirs())
}

fn get_current_version_in(dirs: &[PathBuf]) -> u32 {
    for dir in dirs {
        let version_file = dir.join(VERSION_FILE);
        if let Ok(content) = fs::read_to_string(&version_file) {
            if let Ok(version) = content.trim().parse::<u32>() {
                return version;
            }
        }
    }
    0
}

/// Write the version to the current app directory.
fn set_version(version: u32) -> Result<()> {
    let dir = crate::session::get_app_dir()?;
    let version_file = dir.join(VERSION_FILE);
    crate::session::atomic_write(&version_file, version.to_string().as_bytes())?;
    debug!("Updated schema version to {}", version);
    Ok(())
}

/// Returns all directories where app data might exist (for migration discovery),
/// including Armada and legacy Agent of Empires fallback locations so installs
/// upgrading in place (e.g. `~/.agent-of-empires`) do not re-run migrations
/// from version 0 on every launch.
fn get_all_possible_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let xdg = crate::session::xdg_config_base().ok();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let xdg: Option<PathBuf> = None;

    possible_dirs_from(home.as_deref(), xdg.as_deref())
}

fn possible_dirs_from(
    home: Option<&std::path::Path>,
    xdg: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    // Order matches `session::get_app_dir_path`: newest brand first (gato ->
    // armada -> legacy agent-of-empires), checking both XDG and home-dotfile
    // locations without creating any directories.
    let pairs = [
        (
            crate::session::APP_DIR_NAME_XDG,
            crate::session::APP_DIR_NAME_OTHER,
        ),
        (
            crate::session::ARMADA_APP_DIR_NAME_XDG,
            crate::session::ARMADA_APP_DIR_NAME_OTHER,
        ),
        (
            crate::session::LEGACY_APP_DIR_NAME_XDG,
            crate::session::LEGACY_APP_DIR_NAME_OTHER,
        ),
    ];

    for (xdg_name, dot_name) in pairs {
        if let Some(base) = xdg {
            dirs.push(base.join(xdg_name));
        }
        if let Some(h) = home {
            dirs.push(h.join(dot_name));
        }
    }

    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_migrations_are_sequential() {
        let mut prev = 0;
        for m in MIGRATIONS {
            assert!(
                m.version > prev,
                "Migration {} should be > {}",
                m.version,
                prev
            );
            prev = m.version;
        }
    }

    #[test]
    fn test_current_version_matches_last_migration() {
        if let Some(last) = MIGRATIONS.last() {
            assert_eq!(CURRENT_VERSION, last.version);
        }
    }

    #[test]
    fn test_get_current_version_finds_legacy_agent_of_empires_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let xdg = home.join(".config");

        let legacy = home.join(crate::session::LEGACY_APP_DIR_NAME_OTHER);
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join(VERSION_FILE), "25").unwrap();

        let dirs = possible_dirs_from(Some(home), Some(&xdg));
        assert_eq!(get_current_version_in(&dirs), 25);

        // A newer gato dir takes precedence over the legacy fallback.
        let gato = home.join(crate::session::APP_DIR_NAME_OTHER);
        fs::create_dir_all(&gato).unwrap();
        fs::write(gato.join(VERSION_FILE), "26").unwrap();
        assert_eq!(get_current_version_in(&dirs), 26);
    }
}
