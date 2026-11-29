//! Migration v026: rewrite previously-installed AoE host hook shell strings so
//! session-ID extraction invokes `gato __extract-session-id` (with fallback to
//! legacy `aoe __extract-session-id`).
//!
//! After the binary rename from `aoe` to `gato`, installs that only have `gato`
//! on `PATH` failed `command -v aoe` silently in Claude (`SessionStart`,
//! `UserPromptSubmit`) and Antigravity (`SessionStart`, `PreInvocation`) hooks,
//! preventing `session_id` sidecars from being written and blocking session
//! forking and auto-resume.
//!
//! Follows the exact same failure policy and target walk as v015 / v017:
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
        target: "migrations.v026",
        home = %home.display(),
        app_dir = %app_dir.display(),
        env_lists = env_lists.len(),
        "v026: scanning hook targets"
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
                    target: "migrations.v026",
                    agent = target.agent_name,
                    path = %target.path.display(),
                    "v026: rewrote AoE hook entries for gato binary lookup"
                );
            }
            Err(e) => {
                warn!(
                    target: "migrations.v026",
                    agent = target.agent_name,
                    path = %target.path.display(),
                    error = %e,
                    "v026: skipped (rewrite failed)"
                );
            }
        }
    }

    info!(target: "migrations.v026", count = rewritten, "v026: done");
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

    const PRE_GATO_CLAUDE_SID_CMD: &str = "sh -c '[ -n \"$AOE_INSTANCE_ID\" ] || exit 0; \
        command -v aoe >/dev/null 2>&1 || exit 0; \
        aoe __extract-session-id 2>/dev/null; exit 0 # aoe-hooks'";

    const PRE_GATO_ANTIGRAVITY_SID_CMD: &str =
        "sh -c 'printf {}; [ -n \"$AOE_INSTANCE_ID\" ] || exit 0; \
        command -v aoe >/dev/null 2>&1 || exit 0; \
        aoe __extract-session-id >/dev/null 2>&1; exit 0 # aoe-hooks'";

    #[test]
    fn rewrites_claude_and_antigravity_hooks_to_prefer_gato_with_aoe_fallback() {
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
                    "SessionStart": [{
                        "hooks": [{ "type": "command", "command": PRE_GATO_CLAUDE_SID_CMD }]
                    }],
                    "UserPromptSubmit": [{
                        "hooks": [
                            { "type": "command", "command": "echo user-kept" },
                            { "type": "command", "command": PRE_GATO_CLAUDE_SID_CMD }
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
                    "SessionStart": [{
                        "type": "command",
                        "command": PRE_GATO_ANTIGRAVITY_SID_CMD,
                        "timeout": 10
                    }],
                    "PreInvocation": [{
                        "type": "command",
                        "command": PRE_GATO_ANTIGRAVITY_SID_CMD,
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
        let claude_ss_cmd = claude_val["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            claude_ss_cmd.contains("gato __extract-session-id")
                && claude_ss_cmd.contains("aoe __extract-session-id"),
            "Claude SessionStart hook should invoke gato with aoe fallback: {claude_ss_cmd}"
        );
        let claude_ups_raw =
            serde_json::to_string(&claude_val["hooks"]["UserPromptSubmit"]).unwrap();
        assert!(
            claude_ups_raw.contains("echo user-kept"),
            "Claude user hook must be preserved"
        );

        let agy_val: Value = serde_json::from_str(&fs::read_to_string(&agy_path).unwrap()).unwrap();
        assert!(
            agy_val.get("user-group").is_some(),
            "Antigravity user group must be preserved"
        );
        let agy_ss = agy_val["aoe-status"]["SessionStart"][0]["command"]
            .as_str()
            .unwrap();
        let agy_pre = agy_val["aoe-status"]["PreInvocation"][0]["command"]
            .as_str()
            .unwrap();
        for (name, cmd) in [("SessionStart", agy_ss), ("PreInvocation", agy_pre)] {
            assert!(
                cmd.contains("gato __extract-session-id")
                    && cmd.contains("aoe __extract-session-id"),
                "Antigravity {name} hook should invoke gato with aoe fallback: {cmd}"
            );
        }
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
