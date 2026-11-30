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
use std::path::Path;

pub fn run() -> Result<()> {
    let home =
        dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot determine home directory"))?;
    let app_dir = crate::session::get_app_dir()?;
    run_in(&home, &app_dir)
}

pub(crate) fn run_in(home: &Path, app_dir: &Path) -> Result<()> {
    super::helpers::rewrite_all_hooks_in(
        home,
        app_dir,
        "v027",
        "v027: rewrote AoE hook entries for atomic status writes and subagent guard",
        super::helpers::rewrite_hook_target,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::fs;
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
