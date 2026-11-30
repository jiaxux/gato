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
        "v026",
        "v026: rewrote AoE hook entries for gato binary lookup",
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
