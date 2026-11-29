//! Hidden `aoe __extract-session-id` subcommand.
//!
//! Reads a Claude hook payload from stdin, extracts the top-level
//! `session_id` UUID via `serde_json`, and writes it atomically through
//! `hooks::write_session_id_via_guard` (per-user hardened base, `*at`-anchored).
//!
//! Always exits 0: the hook runs synchronously on every Claude prompt
//! and a non-zero exit blocks the agent. Errors surface through
//! `tracing::debug!` instead. Stdin is capped at 1 MiB to bound memory.

use std::io::Read;

use anyhow::{anyhow, Result};
use clap::Args;

const STDIN_BYTE_CAP: u64 = 1 << 20;

#[derive(Args)]
pub struct ExtractSessionIdArgs {}

pub async fn run(_args: ExtractSessionIdArgs) -> Result<()> {
    let Ok(instance_id) = std::env::var("AOE_INSTANCE_ID") else {
        return Ok(());
    };
    if let Err(e) = crate::session::validate_instance_id(&instance_id) {
        tracing::debug!(
            target: "hooks.session_id",
            "rejecting unsafe AOE_INSTANCE_ID: {e}"
        );
        return Ok(());
    }
    let source_metadata = std::env::var("ANTIGRAVITY_SOURCE_METADATA").ok();
    if let Err(e) = run_inner_with_metadata(
        std::io::stdin().lock(),
        &instance_id,
        source_metadata.as_deref(),
    ) {
        tracing::debug!(target: "hooks.session_id", "extract failed: {e}");
    }
    Ok(())
}

#[cfg(test)]
fn run_inner<R: Read>(stdin: R, instance_id: &str) -> Result<()> {
    run_inner_with_metadata(stdin, instance_id, None)
}

fn parse_valid_uuid_field<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    let raw = value.get(key)?.as_str()?;
    uuid::Uuid::parse_str(raw).ok()?;
    Some(raw)
}

fn extract_root_conversation_id_from_metadata(source_metadata: Option<&str>) -> Option<String> {
    let raw = source_metadata?;
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    parse_valid_uuid_field(&parsed, "rootConversationId").map(str::to_string)
}

fn run_inner_with_metadata<R: Read>(
    stdin: R,
    instance_id: &str,
    source_metadata: Option<&str>,
) -> Result<()> {
    let mut buf = String::new();
    stdin.take(STDIN_BYTE_CAP).read_to_string(&mut buf)?;
    let value: serde_json::Value = serde_json::from_str(&buf)?;

    // Claude/standard hooks carry top-level `session_id`; keep that path isolated
    // from Antigravity's `ANTIGRAVITY_SOURCE_METADATA` env.
    if let Some(session_id_val) = value.get("session_id") {
        let sid = session_id_val
            .as_str()
            .ok_or_else(|| anyhow!("payload top-level `session_id` is not a string"))?;
        uuid::Uuid::parse_str(sid)?;
        return crate::hooks::write_session_id_via_guard(instance_id, sid);
    }

    // Antigravity subagents and swarm workers inherit `AOE_INSTANCE_ID` from the
    // parent `agy` process while executing with a child `conversationId`. Prefer
    // the main conversation's `rootConversationId` (from stdin or
    // `ANTIGRAVITY_SOURCE_METADATA`) so worker hooks never clobber the parent
    // session's resume target.
    if let Some(root_cid) = parse_valid_uuid_field(&value, "rootConversationId") {
        return crate::hooks::write_session_id_via_guard(instance_id, root_cid);
    }

    let has_antigravity_cid =
        value.get("conversationId").is_some() || value.get("parentConversationId").is_some();
    if has_antigravity_cid {
        if let Some(root_cid) = extract_root_conversation_id_from_metadata(source_metadata) {
            return crate::hooks::write_session_id_via_guard(instance_id, &root_cid);
        }
        if let Some(parent_cid) = parse_valid_uuid_field(&value, "parentConversationId") {
            return crate::hooks::write_session_id_via_guard(instance_id, parent_cid);
        }
    }

    let sid = value
        .get("conversationId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            anyhow!("payload has no top-level string `session_id` or `conversationId`")
        })?;
    uuid::Uuid::parse_str(sid)?;
    crate::hooks::write_session_id_via_guard(instance_id, sid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_support::BaseGuard;
    use std::os::unix::fs::PermissionsExt;

    fn extract(payload: &str, instance_id: &str) -> Result<()> {
        run_inner(payload.as_bytes(), instance_id)
    }

    fn read_sidecar(base: &std::path::Path, instance_id: &str) -> Option<String> {
        std::fs::read_to_string(base.join(instance_id).join("session_id")).ok()
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn top_level_wins_over_nested() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let nested = "11111111-2222-3333-4444-555555555555";
        let top = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let payload = format!(r#"{{"context":{{"session_id":"{nested}"}},"session_id":"{top}"}}"#);
        extract(&payload, "nested_first").unwrap();
        assert_eq!(read_sidecar(&base, "nested_first").as_deref(), Some(top));
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn extracts_compact_payload() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let payload = format!(r#"{{"session_id":"{uuid}","cwd":"/x"}}"#);
        extract(&payload, "compact").unwrap();
        assert_eq!(read_sidecar(&base, "compact").as_deref(), Some(uuid));
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn extracts_antigravity_conversation_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let uuid = "ec33ebf9-0cba-4100-8142-c61503f6c587";
        let payload = format!(r#"{{"conversationId":"{uuid}","hookEventName":"SessionStart"}}"#);
        extract(&payload, "antigravity_cid").unwrap();
        assert_eq!(
            read_sidecar(&base, "antigravity_cid").as_deref(),
            Some(uuid)
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn extracts_multi_line_payload() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let payload = format!("{{\n  \"session_id\":\"{uuid}\",\n  \"cwd\":\"/x\"\n}}");
        extract(&payload, "multi_line").unwrap();
        assert_eq!(read_sidecar(&base, "multi_line").as_deref(), Some(uuid));
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn accepts_uppercase_uuid() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let uuid = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE";
        let payload = format!(r#"{{"session_id":"{uuid}"}}"#);
        extract(&payload, "uppercase").unwrap();
        assert_eq!(read_sidecar(&base, "uppercase").as_deref(), Some(uuid));
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn ignores_user_prompt_injection() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let real = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let fake = "11111111-2222-3333-4444-555555555555";
        let payload = format!(r#"{{"session_id":"{real}","prompt":"\"session_id\":\"{fake}\""}}"#);
        extract(&payload, "prompt_injection").unwrap();
        assert_eq!(
            read_sidecar(&base, "prompt_injection").as_deref(),
            Some(real)
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn errors_when_no_session_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let payload = r#"{"cwd":"/x","other":"value"}"#;
        let err = extract(payload, "no_sid").unwrap_err();
        assert!(err.to_string().contains("session_id"), "got: {err}");
        assert!(read_sidecar(&base, "no_sid").is_none());
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn errors_on_malformed_json() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let err = extract("not json {{{", "malformed").unwrap_err();
        assert!(read_sidecar(&base, "malformed").is_none(), "got: {err}");
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn errors_on_empty_stdin() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let err = extract("", "empty").unwrap_err();
        assert!(read_sidecar(&base, "empty").is_none(), "got: {err}");
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn rejects_non_uuid_string() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let payload = r#"{"session_id":"not-a-uuid"}"#;
        let err = extract(payload, "bad_uuid").unwrap_err();
        assert!(read_sidecar(&base, "bad_uuid").is_none(), "got: {err}");
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn rejects_non_string_session_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let payload = r#"{"session_id":12345}"#;
        let err = extract(payload, "non_string").unwrap_err();
        assert!(err.to_string().contains("session_id"), "got: {err}");
        assert!(read_sidecar(&base, "non_string").is_none());
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn oversized_garbage_yields_no_sidecar() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let oversized = "x".repeat(STDIN_BYTE_CAP as usize * 2);
        let _ = extract(&oversized, "oversized");
        assert!(read_sidecar(&base, "oversized").is_none());
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn does_not_hang_on_infinite_stdin() {
        struct InfiniteReader;
        impl Read for InfiniteReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(b'x');
                Ok(buf.len())
            }
        }
        let (_g, base, _tmp) = BaseGuard::ready();
        let result = run_inner(InfiniteReader, "infinite");
        assert!(result.is_err(), "should reject after the 1 MiB cap");
        assert!(read_sidecar(&base, "infinite").is_none());
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn antigravity_subagent_prefers_root_conversation_id_from_metadata() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let root = "2b513164-5cde-4f52-8bbb-c3b873ef662e";
        let worker = "25d03310-6768-4ebe-b84a-4bb032d19c1c";
        let payload = format!(r#"{{"conversationId":"{worker}","hookEventName":"PreInvocation"}}"#);
        let meta = format!(
            r#"{{"tool":{{"conversationId":"{worker}"}},"conversationId":"{worker}","rootConversationId":"{root}","contentKind":"CONTENT_KIND_CONVERSATION"}}"#
        );
        run_inner_with_metadata(payload.as_bytes(), "agy_worker_meta", Some(&meta)).unwrap();
        assert_eq!(
            read_sidecar(&base, "agy_worker_meta").as_deref(),
            Some(root),
            "subagent hook must persist rootConversationId rather than clobbering with worker UUID"
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn antigravity_subagent_prefers_stdin_root_conversation_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let root = "2b513164-5cde-4f52-8bbb-c3b873ef662e";
        let worker = "2535a1f7-5e87-40cb-abfa-928d7533aecf";
        let payload = format!(
            r#"{{"conversationId":"{worker}","rootConversationId":"{root}","hookEventName":"SessionStart"}}"#
        );
        extract(&payload, "agy_worker_stdin").unwrap();
        assert_eq!(
            read_sidecar(&base, "agy_worker_stdin").as_deref(),
            Some(root)
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn antigravity_subagent_falls_back_to_parent_conversation_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let parent = "2b513164-5cde-4f52-8bbb-c3b873ef662e";
        let worker = "2535a1f7-5e87-40cb-abfa-928d7533aecf";
        let payload = format!(
            r#"{{"conversationId":"{worker}","parentConversationId":"{parent}","hookEventName":"PreInvocation"}}"#
        );
        extract(&payload, "agy_worker_parent").unwrap();
        assert_eq!(
            read_sidecar(&base, "agy_worker_parent").as_deref(),
            Some(parent)
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn antigravity_malformed_metadata_falls_back_to_conversation_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let cid = "ec33ebf9-0cba-4100-8142-c61503f6c587";
        let payload = format!(r#"{{"conversationId":"{cid}","hookEventName":"SessionStart"}}"#);
        run_inner_with_metadata(payload.as_bytes(), "agy_bad_meta", Some("{broken json")).unwrap();
        assert_eq!(read_sidecar(&base, "agy_bad_meta").as_deref(), Some(cid));

        let bad_uuid_meta = r#"{"rootConversationId":"not-a-uuid"}"#;
        run_inner_with_metadata(payload.as_bytes(), "agy_bad_uuid_meta", Some(bad_uuid_meta))
            .unwrap();
        assert_eq!(
            read_sidecar(&base, "agy_bad_uuid_meta").as_deref(),
            Some(cid)
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn claude_session_id_ignores_antigravity_source_metadata() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let claude_sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let agy_root = "2b513164-5cde-4f52-8bbb-c3b873ef662e";
        let payload = format!(r#"{{"session_id":"{claude_sid}"}}"#);
        let meta = format!(r#"{{"rootConversationId":"{agy_root}"}}"#);
        run_inner_with_metadata(payload.as_bytes(), "claude_isolated", Some(&meta)).unwrap();
        assert_eq!(
            read_sidecar(&base, "claude_isolated").as_deref(),
            Some(claude_sid)
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn extract_uses_dir_guard_with_symlink_decoy() {
        let (_g, base, tmp) = BaseGuard::ready();
        let decoy = tmp.path().join("decoy_session_id");
        std::fs::write(&decoy, b"do not overwrite").unwrap();
        let inst = "decoy_leaf";
        std::fs::create_dir(base.join(inst)).unwrap();
        std::fs::set_permissions(base.join(inst), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&decoy, base.join(inst).join("session_id")).unwrap();
        let payload = r#"{"session_id":"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"}"#;
        let _ = extract(payload, inst);
        assert_eq!(
            std::fs::read_to_string(&decoy).unwrap(),
            "do not overwrite",
            "decoy bytes must be intact"
        );
    }
}
