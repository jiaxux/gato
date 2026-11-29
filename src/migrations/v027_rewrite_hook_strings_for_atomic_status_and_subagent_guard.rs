//! Migration v027: rewrite previously-installed AoE host hook shell strings so
//! status writes use atomic temp-file + `mv` (eliminating zero-byte truncation
//! races that logged `Unexpected hook status value: ""` and flickered
//! `Running -> Idle -> Running`), and Antigravity's `Stop` hook guards against
//! child subagent/swarm-worker `Stop` events clobbering the parent session's
//! status to `idle`.
//!
//! Follows the exact same failure policy and target walk as v015 / v017 / v026:
//! per-target rewrite errors are logged via `tracing::warn!` and never abort
//! boot.

use anyhow::Result;
use std::fs;
use std::path::Path;
use tracing::{debug, info, warn};

use crate::hooks::{
    has_aoe_marker, install_codex_hooks_with_preserved_state, install_hooks, iter_hook_targets_in,
    snapshot_codex_hooks_state, HookInstallTarget, HookTarget, HookTargetKind,
};

pub fn run() -> Result<()> {
    let home =
        dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot determine home directory"))?;
    let app_dir = crate::session::get_app_dir()?;
    run_in(&home, &app_dir)
}

pub(crate) fn run_in(home: &Path, app_dir: &Path) -> Result<()> {
    let env_lists = collect_env_lists(app_dir);
    debug!(
        target: "migrations.v027",
        home = %home.display(),
        app_dir = %app_dir.display(),
        env_lists = env_lists.len(),
        "v027: scanning hook targets"
    );

    let mut rewritten = 0usize;
    for target in iter_hook_targets_in(home, &env_lists) {
        if !has_aoe_marker(&target) {
            continue;
        }
        match rewrite_one(&target) {
            Ok(()) => {
                rewritten += 1;
                info!(
                    target: "migrations.v027",
                    agent = target.agent_name,
                    path = %target.path.display(),
                    "v027: rewrote AoE hook entries for atomic status writes and subagent guard"
                );
            }
            Err(e) => {
                warn!(
                    target: "migrations.v027",
                    agent = target.agent_name,
                    path = %target.path.display(),
                    error = %e,
                    "v027: skipped (rewrite failed)"
                );
            }
        }
    }

    info!(target: "migrations.v027", count = rewritten, "v027: done");
    Ok(())
}

fn rewrite_one(target: &HookTarget) -> Result<()> {
    match target.kind {
        HookTargetKind::JsonSettings | HookTargetKind::CodexJson => {
            install_hooks(&target.path, &target.events, HookInstallTarget::Host)
        }
        HookTargetKind::CodexToml => {
            let preserved = snapshot_codex_hooks_state(&target.path)?;
            install_codex_hooks_with_preserved_state(
                &target.path,
                &target.events,
                preserved,
                HookInstallTarget::Host,
            )
        }
        HookTargetKind::Sidecar(sidecar) => {
            (sidecar.install)(&target.path, HookInstallTarget::Host, &target.events)
        }
    }
}

fn collect_env_lists(app_dir: &Path) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    if let Some(env) = read_environment_from_toml(&app_dir.join("config.toml")) {
        out.push(env);
    }
    let profiles_dir = app_dir.join("profiles");
    let Ok(entries) = fs::read_dir(&profiles_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if let Some(env) = read_environment_from_toml(&entry.path().join("config.toml")) {
                out.push(env);
            }
        }
    }
    out
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use tempfile::TempDir;

    const NON_ATOMIC_CLAUDE_STOP_CMD: &str = "sh -c 'unset IFS; set -f; umask 077; \
        [ -n \"$AOE_INSTANCE_ID\" ] || exit 0; \
        D=\"/tmp/aoe-hooks-501/$AOE_INSTANCE_ID\"; \
        printf idle > \"$D/status\" 2>/dev/null; exit 0 # aoe-hooks'";

    const NON_ATOMIC_ANTIGRAVITY_STOP_CMD: &str =
        "sh -c 'printf {}; unset IFS; set -f; umask 077; \
        [ -n \"$AOE_INSTANCE_ID\" ] || exit 0; \
        D=\"/tmp/aoe-hooks-501/$AOE_INSTANCE_ID\"; \
        printf idle > \"$D/status\" 2>/dev/null; exit 0 # aoe-hooks'";

    #[test]
    fn rewrites_claude_and_antigravity_hooks_for_atomic_status_and_subagent_guard() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let app_dir = home.join(".agent-of-empires");
        fs::create_dir_all(&app_dir).unwrap();

        let claude_path = home.join(".claude/settings.json");
        fs::create_dir_all(claude_path.parent().unwrap()).unwrap();
        fs::write(
            &claude_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "hooks": {
                    "Stop": [{
                        "hooks": [
                            { "type": "command", "command": "echo user-stop-kept" },
                            { "type": "command", "command": NON_ATOMIC_CLAUDE_STOP_CMD }
                        ]
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let agy_path = home.join(".gemini/config/hooks.json");
        fs::create_dir_all(agy_path.parent().unwrap()).unwrap();
        fs::write(
            &agy_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "user-group": {
                    "Stop": [{ "type": "command", "command": "echo keep-me" }]
                },
                "aoe-status": {
                    "Stop": [{
                        "type": "command",
                        "command": NON_ATOMIC_ANTIGRAVITY_STOP_CMD,
                        "timeout": 10
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        run_in(home, &app_dir).unwrap();

        let claude_val: Value =
            serde_json::from_str(&fs::read_to_string(&claude_path).unwrap()).unwrap();
        let claude_stop_raw = serde_json::to_string(&claude_val["hooks"]["Stop"]).unwrap();
        assert!(
            claude_stop_raw.contains("echo user-stop-kept"),
            "Claude user hook must be preserved"
        );
        assert!(
            claude_stop_raw.contains(".status.$$.tmp")
                && claude_stop_raw.contains("mv \\\"$D/.status.$$.tmp\\\" \\\"$D/status\\\""),
            "Claude Stop hook must use atomic tmp+mv status write: {claude_stop_raw}"
        );

        let agy_val: Value = serde_json::from_str(&fs::read_to_string(&agy_path).unwrap()).unwrap();
        assert!(
            agy_val.get("user-group").is_some(),
            "Antigravity user group must be preserved"
        );
        let agy_stop = agy_val["aoe-status"]["Stop"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            agy_stop.contains(".status.$$.tmp") && agy_stop.contains("mv \"$D/.status.$$.tmp\""),
            "Antigravity Stop hook must write status atomically: {agy_stop}"
        );
        assert!(
            agy_stop.contains("rootConversationId")
                && agy_stop.contains("ANTIGRAVITY_SOURCE_METADATA"),
            "Antigravity Stop hook must include subagent rootConversationId guard: {agy_stop}"
        );
        let agy_pre = agy_val["aoe-status"]["PreInvocation"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            agy_pre.contains(".status.$$.tmp"),
            "Antigravity PreInvocation hook must write status atomically: {agy_pre}"
        );
    }

    #[test]
    fn skips_targets_without_aoe_marker() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let app_dir = home.join(".agent-of-empires");
        fs::create_dir_all(&app_dir).unwrap();

        let agy_path = home.join(".gemini/config/hooks.json");
        fs::create_dir_all(agy_path.parent().unwrap()).unwrap();
        let original = r#"{"user-only":{"Stop":[{"type":"command","command":"echo hi"}]}}"#;
        fs::write(&agy_path, original).unwrap();

        run_in(home, &app_dir).unwrap();

        assert_eq!(fs::read_to_string(&agy_path).unwrap(), original);
    }
}
