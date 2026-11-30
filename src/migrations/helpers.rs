//! Shared helpers for config-walking and hook-rewriting migrations.
//!
//! Centralizes the global + per-profile `config.toml` walk and the canonical
//! host hook-target rewriter shared by v015, v017, v018, v026, and v027.

use anyhow::Result;
use std::fs;
use std::path::Path;
use tracing::{debug, info, warn};

use crate::hooks::{
    has_aoe_marker, install_hooks, iter_hook_targets_in, HookInstallTarget, HookTarget,
    HookTargetKind,
};

/// Invoke `f` on `<app_dir>/config.toml` and every `<app_dir>/profiles/*/config.toml`.
pub(super) fn for_each_config_path(
    app_dir: &Path,
    mut f: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    f(&app_dir.join("config.toml"))?;

    let profiles_dir = app_dir.join("profiles");
    if profiles_dir.exists() {
        for entry in fs::read_dir(&profiles_dir)? {
            let entry = entry?;
            if entry.path().is_dir() {
                f(&entry.path().join("config.toml"))?;
            }
        }
    }

    Ok(())
}

/// Invoke `f` on every `<app_dir>/profiles/*/sessions.json` plus the legacy
/// top-level `<app_dir>/sessions.json`.
pub(super) fn for_each_sessions_path(
    app_dir: &Path,
    mut f: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let profiles_dir = app_dir.join("profiles");
    if profiles_dir.exists() {
        for entry in fs::read_dir(&profiles_dir)? {
            let entry = entry?;
            if entry.path().is_dir() {
                f(&entry.path().join("sessions.json"))?;
            }
        }
    }
    f(&app_dir.join("sessions.json"))
}

/// Read `environment` arrays from raw TOML (global config + each profile).
/// Migrations run before the live process commits to the current `Config`
/// schema, so we deliberately avoid `Config::load()` here.
pub(super) fn collect_env_lists(app_dir: &Path) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    if let Some(env) = read_environment_from_toml(&app_dir.join("config.toml")) {
        out.push(env);
    }
    let profiles_dir = app_dir.join("profiles");
    let Ok(entries) = fs::read_dir(&profiles_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            if let Some(env) = read_environment_from_toml(&entry.path().join("config.toml")) {
                out.push(env);
            }
        }
    }
    out
}

/// Best-effort `environment = [...]` extractor. Returns `None` on any
/// I/O or parse failure (warn-and-continue convention).
fn read_environment_from_toml(path: &Path) -> Option<Vec<String>> {
    let content = fs::read_to_string(path).ok()?;
    let table: toml::Value = toml::from_str(&content).ok()?;
    let env = table.get("environment")?.as_array()?;
    Some(
        env.iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
    )
}

/// Rewrite one AoE-marked host hook target to the current canonical hook shape.
pub(super) fn rewrite_hook_target(target: &HookTarget) -> Result<()> {
    match target.kind {
        HookTargetKind::JsonSettings | HookTargetKind::CodexJson => {
            install_hooks(&target.path, &target.events, HookInstallTarget::Host)
        }
        // `iter_hook_targets_in` never emits `CodexToml`; legacy Codex TOML
        // hooks are stripped by v018.
        HookTargetKind::CodexToml => Ok(()),
        HookTargetKind::Sidecar(sidecar) => {
            // Deliberately skip `sidecar.post_install_host` (e.g. Kiro's
            // `set_kiro_default_agent_if_builtin`): migrations reconcile files,
            // never external launcher state.
            (sidecar.install)(&target.path, HookInstallTarget::Host, &target.events)
        }
    }
}

pub(super) struct HookRewriteSummary {
    pub(super) rewritten: usize,
    pub(super) any_failure: bool,
}

/// Walk every reachable host hook target under `home` / `app_dir`, rewriting
/// any file that already carries an AoE marker. Per-target failures are logged
/// and never abort boot.
pub(super) fn rewrite_all_hooks_in(
    home: &Path,
    app_dir: &Path,
    migration: &str,
    rewritten_msg: &str,
    mut rewrite: impl FnMut(&HookTarget) -> Result<()>,
) -> HookRewriteSummary {
    let env_lists = collect_env_lists(app_dir);
    debug!(
        target: "migrations",
        migration,
        home = %home.display(),
        app_dir = %app_dir.display(),
        env_lists = env_lists.len(),
        "scanning hook targets"
    );

    let mut rewritten = 0usize;
    let mut any_failure = false;
    for target in iter_hook_targets_in(home, &env_lists) {
        if !has_aoe_marker(&target) {
            continue;
        }
        match rewrite(&target) {
            Ok(()) => {
                rewritten += 1;
                info!(
                    target: "migrations",
                    migration,
                    agent = target.agent_name,
                    path = %target.path.display(),
                    "{rewritten_msg}"
                );
            }
            Err(e) => {
                any_failure = true;
                warn!(
                    target: "migrations",
                    migration,
                    agent = target.agent_name,
                    path = %target.path.display(),
                    error = %e,
                    "skipped hook target (rewrite failed)"
                );
            }
        }
    }

    info!(target: "migrations", migration, count = rewritten, "hook rewrite done");
    HookRewriteSummary {
        rewritten,
        any_failure,
    }
}
