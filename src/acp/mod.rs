//! Acp: native rendering of structured agent state via ACP.
//!
//! Architecture summary (see design doc v4 for the full picture):
//!
//! - aoe is an ACP **client**.
//! - Backends are ACP **agents** spawned as subprocesses.
//! - Day-one backends: `claude-code` (Anthropic's official ACP adapter) and
//!   `aoe-agent` (our Node binary, Vercel AI SDK 6).
//! - File-system access (`fs/*`) and terminal execution (`terminal/*`) are
//!   delegated from the agent to aoe via ACP. aoe owns the disk; the agent
//!   only orchestrates the model.
//! - State lives behind a single-writer actor; all mutations flow through
//!   `state::apply_event`.

pub mod acp_client;
pub mod adapters;
#[cfg(feature = "serve")]
pub mod agent_compat;
pub mod agent_policy;
pub mod agent_profiles;
pub mod agent_registry;
pub mod approvals;
pub mod background_agent;
pub mod capability_probe;
pub mod client;
pub mod context_primer;
pub mod control_cache;
pub mod control_protocol;
pub mod dispatch;
pub mod elicitations;
pub mod event_store;
pub mod fs_handler;
pub mod install_hints;
pub mod mcp_config;
pub mod node;
/// Recall cache of per-agent ACP config options; consumed only by the web
/// dashboard defaults page, so it is compiled with the serve feature.
#[cfg(feature = "serve")]
pub mod option_catalog;
pub mod permissions;
pub mod protocol;
#[cfg(feature = "serve")]
pub mod sandbox;
pub mod session_paths;
pub mod session_tee;
pub mod state;
pub mod supervisor;
pub mod terminal_handler;
pub mod transcript;
#[cfg(feature = "serve")]
pub mod version_probe;

pub use agent_registry::{
    inherited_acp_base, pick_acp_agent_name, pinned_model_for_tool, AgentRegistry, AgentSpec,
};
pub use approvals::{Approval, ApprovalDecision, Nonce};
pub use state::{AcpState, Event};

/// Lowercase hex encoding without prefixes or separators.
pub(crate) fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
}

/// Lowercase hex-encoded SHA-256 digest of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    encode_hex_lower(&hasher.finalize())
}

/// Placeholder token used in built-in ACP agent commands to reference the
/// application's data directory at runtime.
pub const AOE_DATA_DIR_PLACEHOLDER: &str = "${aoe_data_dir}";

/// Substitute `${aoe_data_dir}` in `value` with `data_dir` when present.
pub fn substitute_data_dir(value: &str, data_dir: &std::path::Path) -> String {
    if value.contains(AOE_DATA_DIR_PLACEHOLDER) {
        value.replace(AOE_DATA_DIR_PLACEHOLDER, &data_dir.to_string_lossy())
    } else {
        value.to_string()
    }
}
