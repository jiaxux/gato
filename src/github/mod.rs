//! GitHub client foundation.
//!
//! One typed surface for talking to GitHub, shared by the TUI and the web
//! backend. The HTTP client and the error taxonomy live here so no other
//! module hits `api.github.com` directly.
//!
//! See `docs/github-integration.md` for the per-failure hints.

pub mod client;
pub mod error;

pub use client::{
    extract_actions_run_id, extract_pr_number_from_url, gh_failed_check_logs, gh_pr_checks,
    gh_pr_create, gh_pr_merge, parse_pr_view_json, FailedCheckLogsResponse, GitHubAsset,
    GitHubClient, GitHubClientConfig, GitHubCompare, GitHubCompareCommit, GitHubRelease,
    GitHubRepo, PrCheckItem, PrChecksResponse, PrCreateResult, PrMergeResult,
};
pub use error::{GitHubError, Result};

/// Default GitHub REST API base.
pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
/// User-Agent sent on every GitHub request (GitHub requires one).
pub const DEFAULT_USER_AGENT: &str = "agent-of-empires";
