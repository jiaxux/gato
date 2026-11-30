//! Handshake-only ACP catalog probe (plugin-picker model-discovery fix).
//!
//! The structured-session model / mode / thought-level pickers are fed by the
//! `config_options` an agent advertises. Those are cached per-agent in
//! [`crate::acp::option_catalog`], but only ever written as a side effect of a
//! *live* session (`src/server/mod.rs` on `ConfigOptionsUpdated`). So an agent
//! that has never run shows an empty picker, which reads as a bug.
//!
//! ACP puts the option set in the `session/new` response itself
//! (`NewSessionResponse.config_options`; claude-agent-acp emits models + modes +
//! thought-levels there, see #1403), so we can populate the catalog without a
//! conversation: spawn the adapter, run initialize + `session/new` against a
//! throwaway cwd, record the first advertised snapshot, and tear the process
//! down. No prompt turn is sent, so no tokens are spent. The probe reuses
//! [`AcpClient::spawn`] on the in-process stdio transport (`socket_path: None`),
//! so it leaves no detached runner or worker-registry entry behind.
//!
//! Everything here degrades to "undiscovered" rather than failing: an unknown
//! agent, an absent adapter, a handshake that needs credentials the daemon does
//! not have, or an adapter that never advertises options all return
//! `Ok(false)`.

use std::time::Duration;

use crate::acp::acp_client::{AcpClient, SpawnConfig};
use crate::acp::state::{AcpSessionId, Event};
use crate::acp::AgentRegistry;

/// Whole-spawn bound: initialize + `session/new` must complete within this or
/// the adapter is treated as undiscovered.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for the first `ConfigOptionsUpdated` after `session/new`.
/// claude queues it in the `session/new` response so it is usually immediate;
/// this only bounds adapters that push it as a follow-up notification.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Probe `agent`'s advertised option catalog via a handshake-only ACP session
/// and record it into [`crate::acp::option_catalog`]. Returns `Ok(true)` when a
/// non-empty snapshot was recorded, `Ok(false)` when the agent is unknown, its
/// adapter is not installed, the handshake failed, or no options arrived in
/// time. Never sends a prompt turn.
pub async fn probe_agent(agent: &str) -> anyhow::Result<bool> {
    // Registry agents only. The picker is populated from the static registry,
    // and a custom agent's `agent_acp_cmd` can carry hostnames or secrets we
    // should not blind-spawn from a settings GET.
    let registry = AgentRegistry::defaults();
    let Some(mut spec) = registry.get(agent).cloned() else {
        return Ok(false);
    };
    // Offload sync PATH lookup, data-dir resolution, and tempdir creation off
    // the async runtime.
    let prep = tokio::task::spawn_blocking(
        move || -> anyhow::Result<Option<(crate::acp::AgentSpec, tempfile::TempDir)>> {
            // Absent adapter would just ENOENT at exec; skip the spawn entirely.
            if !crate::cli::acp::command_present(&spec.command) {
                return Ok(None);
            }
            if spec.command.contains(crate::acp::AOE_DATA_DIR_PLACEHOLDER) {
                if let Ok(data_dir) = crate::session::get_app_dir() {
                    spec.command = crate::acp::substitute_data_dir(&spec.command, &data_dir);
                }
            }
            // Throwaway absolute cwd: `session/new` requires an existing absolute
            // directory, but a handshake writes nothing to it. Dropped on return.
            let tmp = tempfile::tempdir()?;
            Ok(Some((spec, tmp)))
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("probe prep task panicked: {e}"))??;
    let Some((spec, tmp)) = prep else {
        return Ok(false);
    };

    let config = SpawnConfig {
        wrapper_substitution: None,
        agent_key: agent.to_string(),
        tool: agent.to_string(),
        spec,
        cwd: tmp.path().to_path_buf(),
        additional_dirs: Vec::new(),
        // Same as the reconciler/session-spawn paths: auth comes from the
        // daemon's inherited environment, not this field.
        provider_env: Vec::new(),
        host_environment: Vec::new(),
        default_effort: None,
        default_effort_explicit: false,
        default_mode: None,
        // In-process stdio: no detached runner, no persistent worker entry.
        socket_path: None,
        stored_acp_session_id: None,
        fork_from: None,
        sandbox_info: None,
        source_profile: None,
        mcp_servers: Vec::new(),
        seed_history_replay: false,
        artifact_dir: None,
    };

    // Probe-scoped id so it never collides with a real structured-view worker.
    let session_id = AcpSessionId(format!("__probe__{agent}"));

    // Pass `SPAWN_TIMEOUT` directly into `spawn_with_timeout` (and rely on its
    // `StdioHandshakeGuard`) so a wedged handshake kills the child process and
    // aborts the connection task rather than leaking it.
    let mut client = match AcpClient::spawn_with_timeout(config, session_id, SPAWN_TIMEOUT).await {
        Ok(client) => client,
        Err(e) => {
            tracing::debug!(target: "acp.probe", agent, error = %e, "probe handshake failed");
            return Ok(false);
        }
    };

    let mut real_acp_session_id: Option<String> = None;
    let recorded = tokio::time::timeout(
        DRAIN_TIMEOUT,
        drain_first_snapshot(&mut client, agent, &mut real_acp_session_id),
    )
    .await
    .unwrap_or(false);

    // Best-effort teardown using the adapter's real `acp_session_id` (captured
    // from `Event::AcpSessionAssigned`), never our synthetic `__probe__` id.
    if let Some(real_id) = real_acp_session_id {
        let _ = client.delete_session(real_id).await;
    }
    let _ = client.shutdown().await;
    Ok(recorded)
}

/// Drain events until both the first non-empty `ConfigOptionsUpdated` has been
/// recorded and `Event::AcpSessionAssigned` has supplied the adapter's real
/// `acp_session_id` (recording into `acp_session_id` in place so even a
/// timeout retains it for cleanup). Returns `true` if options were recorded.
async fn drain_first_snapshot(
    client: &mut AcpClient,
    agent: &str,
    acp_session_id: &mut Option<String>,
) -> bool {
    let mut recorded = false;
    while let Some(event) = client.next_event().await {
        match event {
            Event::AcpSessionAssigned { acp_session_id: id } => {
                *acp_session_id = Some(id);
                if recorded {
                    return true;
                }
            }
            Event::ConfigOptionsUpdated { options } => {
                if options.is_empty() || recorded {
                    continue;
                }
                let agent = agent.to_string();
                let now = chrono::Utc::now().to_rfc3339();
                let _ = tokio::task::spawn_blocking(move || {
                    crate::acp::option_catalog::record(&agent, &options, now)
                })
                .await;
                recorded = true;
                if acp_session_id.is_some() {
                    return true;
                }
            }
            _ => {}
        }
    }
    recorded
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent that is not in the registry never spawns a process; the probe
    /// degrades to `Ok(false)` immediately. Keeps the happy path (which spawns a
    /// real adapter) out of the hermetic unit suite.
    #[tokio::test]
    async fn unknown_agent_never_spawns() {
        assert!(!probe_agent("definitely-not-an-agent-xyz")
            .await
            .expect("unknown agent is a clean no-op"));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn drain_first_snapshot_captures_real_acp_session_id_regardless_of_order() {
        use crate::acp::state::{ConfigOptionCategory, ConfigOptionDescriptor};

        struct EnvGuard {
            home: Option<std::ffi::OsString>,
            xdg: Option<std::ffi::OsString>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.home.take() {
                    Some(v) => std::env::set_var("HOME", v),
                    None => std::env::remove_var("HOME"),
                }
                match self.xdg.take() {
                    Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                    None => std::env::remove_var("XDG_CONFIG_HOME"),
                }
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let _guard = EnvGuard {
            home: std::env::var_os("HOME"),
            xdg: std::env::var_os("XDG_CONFIG_HOME"),
        };
        std::env::set_var("HOME", tmp.path());
        std::env::set_var("XDG_CONFIG_HOME", tmp.path().join(".config"));

        let (mut client, tx) = AcpClient::fake_for_test(AcpSessionId("__probe__test-agent".into()));
        tx.send(Event::ConfigOptionsUpdated {
            options: vec![ConfigOptionDescriptor {
                id: "model".into(),
                name: "Model".into(),
                description: None,
                category: ConfigOptionCategory::Model,
                current_value: "m1".into(),
                options: Vec::new(),
            }],
        })
        .await
        .unwrap();
        tx.send(Event::AcpSessionAssigned {
            acp_session_id: "adapter-real-sid-42".into(),
        })
        .await
        .unwrap();
        drop(tx);

        let mut captured = None;
        let recorded = drain_first_snapshot(&mut client, "test-agent-probe", &mut captured).await;
        assert!(recorded);
        assert_eq!(captured.as_deref(), Some("adapter-real-sid-42"));
    }
}
